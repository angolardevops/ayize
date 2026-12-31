//! A fronteira entre tarefas: `Value` → [`OwnedValue`] e volta (AEP-0066, fase 2).
//!
//! Os dados atravessam por CÓPIA. Um `struct` que tenha lá dentro um recurso (um socket, um ponteiro do C)
//! atravessa por MUDANÇA DE DONO: duas cópias do estado de uma ligação escreveriam as duas no mesmo socket. A
//! mudança tem dois tempos. [`Crossing::copy`] prepara o valor e não toca no original; [`Crossing::commit`]
//! esvazia o original, e só se chama depois de o envio ter resultado: um `send` num canal fechado, ou o caso de
//! um `select` que não foi escolhido, não tiram nada a ninguém.
//!
//! O que se esvazia é o valor, e não a variável de quem envia: todas as referências que a tarefa tenha dão E0571
//! quando se usam. Contar referências no envio era mais simples, mas a contagem depende de que temporários a
//! máquina virtual ainda tem num registo, e o mesmo programa podia passar ou falhar.

use crate::codes::{err, Code};
use crate::sched::OwnedValue;
use crate::task_ctx;
use crate::value::{type_name, Value};
use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

type Fields = Rc<RefCell<HashMap<String, Value>>>;

/// O único campo de um struct que já mudou de tarefa: guarda o nome do que tinha o recurso. Nenhum nome da
/// linguagem começa por `@`.
const MOVED: &str = "@moved";

/// Um recurso que já mudou de tarefa e a que esta ainda tem uma referência: o objecto, e o campo onde estava.
pub(crate) type MovedResource = (Weak<dyn Any>, String);

fn refuse(msg: String) -> String {
    err(Code::E0571, msg)
}

/// Os objectos que mudam de dono dentro de um struct.
fn is_resource(type_name: &str) -> bool {
    matches!(type_name, "TcpStream" | "TcpListener" | "UdpSocket" | crate::ffi::PTR)
}

/// Um valor a caminho de outra tarefa. Um só por envio, mesmo com vários argumentos: é assim que se vê que o
/// mesmo recurso vai duas vezes.
#[derive(Default)]
pub(crate) struct Crossing {
    /// Os contentores abertos, para achar ciclos.
    open: Vec<*const ()>,
    /// Onde se está: `Pool.main`, `[2]`.
    path: Vec<String>,
    /// Quantos structs estão abertos.
    structs: usize,
    /// Os structs que mudam de dono, e o campo onde cada um tem o recurso.
    moving: Vec<(Fields, String)>,
    /// Os recursos que levam, e onde cada um estava.
    resources: Vec<(Rc<dyn Any>, String)>,
}

impl Crossing {
    pub(crate) fn copy_all(&mut self, vs: &[Value]) -> Result<Vec<OwnedValue>, String> {
        vs.iter().map(|v| self.copy(v)).collect()
    }

    /// O equivalente transferível de `v`, ou E0571 com o campo que o impede.
    pub(crate) fn copy(&mut self, v: &Value) -> Result<OwnedValue, String> {
        Ok(match v {
            Value::Nil => OwnedValue::Nil,
            Value::Int(n) => OwnedValue::Int(*n),
            Value::Num(k, bits) => OwnedValue::Num(*k, *bits),
            Value::Decimal(d) => OwnedValue::Decimal(**d),
            Value::Float(x) => OwnedValue::Float(*x),
            Value::Bool(b) => OwnedValue::Bool(*b),
            Value::Str(s) => OwnedValue::Str((**s).clone()),
            Value::Bytes(b) => OwnedValue::Bytes(b.clone()), // sem cópia: o buffer é imutável
            Value::List(xs) => {
                self.enter(Rc::as_ptr(xs) as *const (), v)?;
                let r = self.items(&xs.borrow());
                self.open.pop();
                OwnedValue::List(r?)
            }
            Value::Set(xs) => {
                self.enter(Rc::as_ptr(xs) as *const (), v)?;
                let r = self.items(xs.borrow().as_slice());
                self.open.pop();
                OwnedValue::Set(r?)
            }
            Value::Map(m) => {
                self.enter(Rc::as_ptr(m) as *const (), v)?;
                let r: Result<_, String> = m.borrow().iter().map(|(k, x)| Ok((k.clone(), self.at(format!("[\"{k}\"]"), x)?))).collect();
                self.open.pop();
                OwnedValue::Map(r?)
            }
            Value::Struct { type_name, fields } => {
                self.enter(Rc::as_ptr(fields) as *const (), v)?;
                let r = self.structure(type_name, fields);
                self.open.pop();
                r?
            }
            Value::Tuple(xs) => OwnedValue::Tuple(self.items(xs)?),
            Value::Enum { enum_name, variant, payload } => OwnedValue::Enum {
                enum_name: (**enum_name).clone(),
                variant: (**variant).clone(),
                payload: self.items(payload)?,
            },
            Value::Result(ok, x) => OwnedValue::Result(*ok, Box::new(self.copy(x)?)),
            Value::Channel(c) => OwnedValue::Chan(c.clone()),
            Value::Object { type_name, data } => self.object(type_name, data)?,
            other => return Err(self.cannot(type_name(other))),
        })
    }

    /// Entra num contentor. Um que se contém a si próprio não tem cópia finita, e copiá-lo esgotava a stack.
    fn enter(&mut self, ptr: *const (), v: &Value) -> Result<(), String> {
        if self.open.contains(&ptr) {
            return Err(refuse(format!(
                "a cyclic value cannot cross a channel (channels transfer data by copy — a self-referential {} has no finite copy)",
                type_name(v)
            )));
        }
        self.open.push(ptr);
        Ok(())
    }

    fn at(&mut self, step: String, v: &Value) -> Result<OwnedValue, String> {
        self.path.push(step);
        let r = self.copy(v);
        self.path.pop();
        r
    }

    fn items(&mut self, xs: &[Value]) -> Result<Vec<OwnedValue>, String> {
        let mut out = Vec::with_capacity(xs.len());
        for (i, x) in xs.iter().enumerate() {
            // O caminho só serve as mensagens de um struct: uma lista de números não paga um texto por elemento.
            let plain = matches!(x, Value::Int(_) | Value::Float(_) | Value::Str(_) | Value::Num(..) | Value::Bool(_));
            out.push(if plain { self.copy(x)? } else { self.at(format!("[{i}]"), x)? });
        }
        Ok(out)
    }

    fn structure(&mut self, name: &str, fields: &Fields) -> Result<OwnedValue, String> {
        if let Some(e) = moved_struct(name, fields) {
            return Err(e);
        }
        if self.moving.iter().any(|(m, _)| Rc::ptr_eq(m, fields)) {
            return Err(refuse(format!(
                "the same `{name}` is sent twice{}: it holds a resource, and a resource has one owner",
                self.place()
            )));
        }
        let (before, outer) = (self.resources.len(), std::mem::take(&mut self.path));
        self.structs += 1;
        let map = fields.borrow();
        // Por ordem de nome, para o erro ser sempre o mesmo.
        let mut names: Vec<&String> = map.keys().collect();
        names.sort();
        let label = if outer.is_empty() { name.to_string() } else { outer.concat() };
        let copied = names.into_iter().map(|k| {
            self.path = vec![format!("{label}.{k}")];
            Ok((k.clone(), self.copy(&map[k])?))
        });
        let copied: Result<Vec<_>, String> = copied.collect();
        self.structs -= 1;
        self.path = outer;
        let first = self.resources.get(before).map(|(_, place)| place.clone());
        let moves = first.is_some();
        self.moving.extend(first.map(|place| (fields.clone(), place)));
        Ok(OwnedValue::Struct { type_name: name.to_string(), fields: copied?, moves })
    }

    fn object(&mut self, type_name: &str, data: &Rc<dyn Any>) -> Result<OwnedValue, String> {
        if let Some(e) = moved_object(data) {
            return Err(e);
        }
        if type_name == "Task" {
            return Err(refuse(
                "a `Task` cannot cross a channel or a `spawn` (wait for it and pass the result: `t.wait()?`)".into(),
            ));
        }
        let owned = if let Some(s) = data.downcast_ref::<std::sync::Arc<ayize_stdlib::net::Sock>>() {
            // Fora de um struct, um socket é partilhado: fecha quando a última tarefa o largar.
            OwnedValue::Sock(s.clone())
        } else if let Some(c) = data.downcast_ref::<ayize_stdlib::context::Context>() {
            OwnedValue::Ctx(c.clone())
        } else if let Some(k) = data.downcast_ref::<ayize_stdlib::secret::Key>() {
            OwnedValue::Key(k.clone())
        } else if let Some(l) = data.downcast_ref::<ayize_ffi::Lib>() {
            OwnedValue::Lib(l.clone())
        } else if let (Some(p), true) = (data.downcast_ref::<ayize_ffi::Ptr>(), self.structs > 0) {
            OwnedValue::Ptr(p.clone())
        } else if let ("Queue", Some(id)) = (type_name, data.downcast_ref::<usize>()) {
            OwnedValue::Handle(type_name.to_string(), *id)
        } else if type_name == crate::ffi::PTR {
            return Err(refuse(format!("a {type_name} crosses a channel only inside a struct, which then moves to the other task")));
        } else {
            return Err(self.cannot(type_name));
        };
        if self.structs > 0 && is_resource(type_name) {
            self.resources.push((data.clone(), self.path.concat()));
        }
        Ok(owned)
    }

    fn place(&self) -> String {
        if self.path.is_empty() { String::new() } else { format!(" (in `{}`)", self.path.concat()) }
    }

    fn cannot(&self, what: &str) -> String {
        refuse(format!(
            "a value of type {what} cannot cross a channel{} (only data, structs, channels, queues, sockets, contexts and secret keys)",
            self.place()
        ))
    }

    /// O valor chegou ao outro lado: esta tarefa deixa de poder usar o que mudou de dono.
    pub(crate) fn commit(self) {
        for (fields, place) in self.moving {
            // Largado fora do `borrow_mut`: um destrutor do C pode demorar.
            let old = fields.replace(HashMap::from([(MOVED.to_string(), Value::Str(Rc::new(place)))]));
            drop(old);
        }
        for (data, place) in self.resources {
            // Mais alguém nesta tarefa o tem (`let s = net.dial(..)?`, posto depois num struct).
            if Rc::strong_count(&data) > 1 {
                task_ctx::with(|t| {
                    let mut moved = t.moved.borrow_mut();
                    moved.retain(|(w, _)| w.strong_count() > 0);
                    moved.push((Rc::downgrade(&data), place));
                });
            }
        }
    }
}

/// O erro de usar um struct que já mudou de tarefa. `None` se não mudou.
pub(crate) fn moved_struct(name: &str, fields: &Fields) -> Option<String> {
    let fields = fields.borrow();
    is_moved(&fields).then(|| {
        let place = fields.get(MOVED).map(crate::value::display).unwrap_or_default();
        refuse(format!(
            "this `{name}` was moved to another task, because `{place}` is a resource: only the task that received it can use it"
        ))
    })
}

pub(crate) fn is_moved(fields: &HashMap<String, Value>) -> bool {
    fields.len() == 1 && fields.contains_key(MOVED)
}

/// O mesmo para um socket ou um ponteiro que ia dentro de um struct.
pub(crate) fn moved_object(data: &Rc<dyn Any>) -> Option<String> {
    task_ctx::with(|t| {
        let moved = t.moved.borrow();
        let ptr = Rc::as_ptr(data) as *const ();
        let (_, place) = moved.iter().find(|(w, _)| w.as_ptr() as *const () == ptr)?;
        Some(refuse(format!("this value was moved to another task, in `{place}`: only the task that received it can use it")))
    })
}

/// Reconstrói um `Value` (com `Rc` fresco) a partir do valor transferido.
pub fn from_owned(o: OwnedValue) -> Value {
    let all = |xs: Vec<OwnedValue>| xs.into_iter().map(from_owned).collect::<Vec<_>>();
    let object = |tag: &str, data: Rc<dyn Any>| Value::Object { type_name: Rc::new(tag.to_string()), data };
    match o {
        OwnedValue::Nil => Value::Nil,
        OwnedValue::Int(n) => Value::Int(n),
        OwnedValue::Num(k, bits) => Value::Num(k, bits),
        OwnedValue::Decimal(d) => crate::decimal::value(d),
        OwnedValue::Float(x) => Value::Float(x),
        OwnedValue::Bool(b) => Value::Bool(b),
        OwnedValue::Str(s) => Value::Str(Rc::new(s)),
        OwnedValue::Bytes(b) => Value::Bytes(b),
        OwnedValue::List(xs) => Value::list(all(xs)),
        OwnedValue::Set(xs) => Value::Set(Rc::new(RefCell::new(xs.into_iter().map(from_owned).collect()))),
        OwnedValue::Tuple(xs) => Value::Tuple(Rc::new(all(xs))),
        OwnedValue::Map(m) => {
            Value::Map(Rc::new(RefCell::new(m.into_iter().map(|(k, v)| (k, from_owned(v))).collect())))
        }
        OwnedValue::Struct { type_name, fields, .. } => Value::Struct {
            type_name: Rc::new(type_name),
            fields: Rc::new(RefCell::new(fields.into_iter().map(|(k, v)| (k, from_owned(v))).collect())),
        },
        OwnedValue::Enum { enum_name, variant, payload } => Value::Enum {
            enum_name: Rc::new(enum_name),
            variant: Rc::new(variant),
            payload: Rc::new(all(payload)),
        },
        OwnedValue::Result(ok, x) => Value::Result(ok, Rc::new(from_owned(*x))),
        OwnedValue::Chan(c) => Value::Channel(c),
        OwnedValue::Handle(tag, id) => object(&tag, Rc::new(id)),
        OwnedValue::Sock(s) => object(s.kind().type_name(), Rc::new(s)),
        OwnedValue::Ctx(c) => object("Context", Rc::new(c)),
        OwnedValue::Key(k) => crate::crypto::value(k),
        OwnedValue::Lib(l) => object(crate::ffi::LIB, Rc::new(l)),
        OwnedValue::Ptr(p) => object(crate::ffi::PTR, Rc::new(p)),
    }
}
