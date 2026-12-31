//! Colector de ciclos síncrono por *trial deletion* (AEP-0032 F1, protótipo P-MEM-1).
//!
//! PORQUÊ: os valores do interpretador são `Rc<RefCell<…>>`. A contagem de referências liberta
//! tudo o que é acíclico no instante em que deixa de ser usado, mas um ciclo (`xs.push(xs)`,
//! `n.next = n`, ou o `let f = fn(x) => x + i` que liga o escopo à closure que o captura) nunca
//! chega a zero e fica para sempre (B1 da auditoria). Este módulo encontra esses ciclos sem
//! precisar de saber quais são as raízes: é o algoritmo do CPython (e o de Bacon–Rajan), que
//! deduz que um grupo de contentores é lixo quando *todas* as referências fortes que eles têm são
//! explicadas por arestas entre eles próprios.
//!
//! Ligado por omissão desde a F2. `AYIZE_GC=0` desliga-o (a saída de emergência): os ganchos
//! passam a ser uma leitura de um atómico e mais nada, e `runtime.gc()` não liberta nada.
//!
//! ## Candidatos
//!
//! O Bacon–Rajan regista um contentor quando o seu contador desce sem chegar a zero. O `Rc` da
//! std não deixa interceptar os decrementos sem trocar o tipo de todos os contentores do `Value`
//! (e isso colide com o trabalho das green threads, AEP-0029). Usamos uma regra equivalente para
//! o que interessa: **um ciclo só se fecha por uma mutação**. Um contentor acabado de construir só
//! aponta para valores mais antigos do que ele, por isso construir nunca cria um ciclo; é preciso
//! guardar uma referência num contentor que já existe (`push`, `x[i] = v`, `s.f = v`, `let`/`=`
//! num escopo), e que essa referência já alcance o contentor ([`may_reach`]). Esse contentor (o alvo da mutação) passa a candidato. Assim, todo o ciclo tem
//! pelo menos um nó no registo. Os candidatos que sobrevivem a uma recolha ficam no registo (um
//! ciclo vivo pode morrer mais tarde sem nova mutação), e saem quando morrem ou são recolhidos.
//!
//! ## Gerações
//!
//! Uma recolha nova só olha para os candidatos desde a anterior e não entra nos que já
//! sobreviveram (contam como vivos: retém de mais, nunca liberta de mais). A completa junta os
//! dois; corre quando os candidatos novos igualam o trabalho da última completa, em
//! `runtime.gc()`, no `AYIZE_MEMLIMIT` e no fim de uma tarefa.
//!
//! ## Recolha
//!
//! 1. A partir dos candidatos vivos, descobre o subgrafo alcançável pelas arestas fortes
//!    conhecidas. Não entra no escopo global (está vivo por definição) nem num contentor
//!    emprestado neste momento (`RefCell` ocupado): esses ficam vivos "por decreto".
//! 2. Para cada nó, `refs = strong_count − 1 (o nosso clone) − arestas internas`. Um nó com
//!    `refs > 0` tem uma referência de fora do subgrafo (a stack de Rust, outra tarefa, um valor
//!    opaco): está vivo.
//! 3. Tudo o que é alcançável a partir de um nó vivo está vivo. O resto é lixo.
//! 4. Esvazia os contentores mutáveis do lixo: os ciclos partem-se e o `Rc` liberta o resto.
//!
//! Porque é seguro: uma aresta que não vemos (um `Value` dentro de um `Object` opaco, uma
//! referência na stack de Rust) só pode **aumentar** as `refs` de um nó, logo só pode fazer o
//! colector reter de mais, nunca libertar de mais. A memória fica protegida pelo `RefCell`: só se
//! esvazia um contentor com `try_borrow_mut`, e qualquer `&Value` vivo em Rust ou vem de um
//! empréstimo activo (que faz falhar o `try_borrow_mut`) ou de um `Rc` dono (que conta nas
//! `refs`). Os nós imutáveis (tuplo, `Result`, payload de enum, itens de módulo) entram na
//! contagem mas nunca são tocados: todo o ciclo passa por um contentor mutável, e esvaziá-lo
//! chega.
//!
//! ## Tarefas
//!
//! O registo é por thread do SO (o `Rc` não atravessa threads; os valores atravessam `spawn` e
//! canais por cópia). Com várias tarefas na mesma thread, os valores das outras tarefas são
//! referenciados pelas suas stacks e contam como externos: ficam vivos.

use crate::env::Env;
use crate::items::Items;
use crate::value::{NativeClosure, OrderedMap, OrderedSet, Value};
use std::any::Any;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};

type ListRc = Rc<RefCell<Items>>;
type SetRc = Rc<RefCell<OrderedSet>>;
type MapRc = Rc<RefCell<OrderedMap<Value>>>;
type FieldsRc = Rc<RefCell<HashMap<String, Value>>>;

/// Limiar base de disparo: novos candidatos desde a última recolha. O mesmo valor de ordem de
/// grandeza do `gen0` do CPython (700). Sobe com o trabalho da última recolha (ver `collect`).
pub const BASE_THRESHOLD: usize = 1000;

/// Mínimo de candidatos novos entre duas recolhas completas (as que voltam a olhar para os
/// sobreviventes).
const FULL_THRESHOLD: usize = 10 * BASE_THRESHOLD;

/// Teto de nós por recolha. Acima disto, os nós que faltam ficam por explorar (conservador:
/// retém de mais, nunca liberta de mais) e a pausa fica limitada.
const MAX_NODES: usize = 1 << 20;

// ───────────────────────────── activação ─────────────────────────────

/// 0 = por ler `AYIZE_GC`; 1 = desligado; 2 = ligado.
static STATE: AtomicU8 = AtomicU8::new(0);

/// O colector está ligado (a omissão; `AYIZE_GC=0` desliga)? Uma leitura de um atómico.
#[inline]
pub fn enabled() -> bool {
    match STATE.load(Ordering::Relaxed) {
        2 => true,
        1 => false,
        _ => init_state(),
    }
}

#[cold]
fn init_state() -> bool {
    // Por omissão ligado (F2); só `AYIZE_GC=0` o desliga.
    let on = std::env::var("AYIZE_GC").map(|v| v.trim() != "0").unwrap_or(true);
    STATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
    on
}

/// Liga ou desliga o colector neste processo, ignorando `AYIZE_GC` (para os testes e para as
/// ferramentas que medem com e sem colector no mesmo processo).
pub fn set_enabled(on: bool) {
    STATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
}

// ───────────────────────────── `ayize test --leaks` ─────────────────────────────

static LEAK_CHECK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Liga a verificação de fugas por teste (`ayize test --leaks`). Liga também o colector: sem
/// ele não há candidatos, e a verificação dava sempre verde.
pub fn set_leak_check(on: bool) {
    LEAK_CHECK.store(on, Ordering::Relaxed);
    if on {
        set_enabled(true);
    }
}

/// A verificação de fugas por teste está ligada?
pub fn leak_check() -> bool {
    LEAK_CHECK.load(Ordering::Relaxed)
}

/// Corre um teste e conta os contentores que ele deixou em ciclos: recolhe antes (o lixo de
/// antes não conta), corre `f`, recolhe depois. Tudo o que o colector libertou entretanto,
/// incluindo as recolhas por limiar a meio do teste, eram contentores inalcançáveis que a
/// contagem de referências sozinha nunca libertaria. `f` deve devolver só o resultado do teste
/// (sem o valor de retorno), para que este não segure nada durante a contagem.
pub fn count_leaks<R>(f: impl FnOnce() -> R) -> (R, u64) {
    collect();
    let before = with_state(|g| g.stats.freed);
    let r = f();
    collect();
    let after = with_state(|g| g.stats.freed);
    (r, after - before)
}

/// A mensagem de falha de um teste com fugas (E0584).
pub fn leak_message(n: u64) -> String {
    ayize_stdlib::codes::err(
        ayize_stdlib::codes::Code::E0584,
        format!(
            "leak: {n} container(s) were left in reference cycles when the test ended \
             (unreachable; only the cycle collector frees them)"
        ),
    )
}

// ───────────────────────────── nós ─────────────────────────────

/// Um contentor no grafo de referências, com uma referência forte.
#[derive(Clone)]
enum Node {
    List(ListRc),
    Set(SetRc),
    Map(MapRc),
    Fields(FieldsRc),
    Scope(Env),
    // Imutáveis: contam para as `refs`, mas nunca são esvaziados.
    Tuple(Rc<Vec<Value>>),
    Payload(Rc<Vec<Value>>),
    Res(Rc<Value>),
    Kw(Rc<Vec<(String, Value)>>),
    Items(Rc<HashMap<String, Value>>),
    /// A closure é um nó próprio: vários `Value` partilham-na, e o escopo dela só tem uma referência daí.
    Fun(Rc<crate::value::Closure>),
    // Objectos da stdlib que guardam `Value`s (`deque`, `heap`): contentores mutáveis.
    Deque(Rc<crate::ds::DequeCell>),
    Heap(Rc<crate::ds::HeapCell>),
    // Imutáveis para o colector (contam, nunca são esvaziados): closures nativas que prendem
    // `Value`s, e os objectos da stdlib de [`is_holder`].
    Native(Rc<NativeClosure>),
    Holder(Rc<dyn Any>),
}

/// Um candidato no registo: só os contentores mutáveis (os alvos de mutações).
enum WeakNode {
    List(Weak<RefCell<Items>>),
    Set(Weak<RefCell<OrderedSet>>),
    Map(Weak<RefCell<OrderedMap<Value>>>),
    Fields(Weak<RefCell<HashMap<String, Value>>>),
    Scope(Weak<RefCell<crate::env::Scope>>),
    Deque(Weak<crate::ds::DequeCell>),
    Heap(Weak<crate::ds::HeapCell>),
}

impl WeakNode {
    fn upgrade(&self) -> Option<Node> {
        Some(match self {
            WeakNode::List(w) => Node::List(w.upgrade()?),
            WeakNode::Set(w) => Node::Set(w.upgrade()?),
            WeakNode::Map(w) => Node::Map(w.upgrade()?),
            WeakNode::Fields(w) => Node::Fields(w.upgrade()?),
            WeakNode::Scope(w) => Node::Scope(w.upgrade()?),
            WeakNode::Deque(w) => Node::Deque(w.upgrade()?),
            WeakNode::Heap(w) => Node::Heap(w.upgrade()?),
        })
    }
}

impl WeakNode {
    /// O endereço do contentor, válido mesmo que ele já tenha morrido.
    fn key(&self) -> usize {
        fn at<T: ?Sized>(w: &Weak<T>) -> usize {
            w.as_ptr() as *const () as usize
        }
        match self {
            WeakNode::List(w) => at(w),
            WeakNode::Set(w) => at(w),
            WeakNode::Map(w) => at(w),
            WeakNode::Fields(w) => at(w),
            WeakNode::Scope(w) => at(w),
            WeakNode::Deque(w) => at(w),
            WeakNode::Heap(w) => at(w),
        }
    }
}

fn addr<T: ?Sized>(rc: &Rc<T>) -> usize {
    Rc::as_ptr(rc) as *const () as usize
}

impl Node {
    fn key(&self) -> usize {
        match self {
            Node::List(r) => addr(r),
            Node::Set(r) => addr(r),
            Node::Map(r) => addr(r),
            Node::Fields(r) => addr(r),
            Node::Scope(r) => addr(r),
            Node::Tuple(r) | Node::Payload(r) => addr(r),
            Node::Res(r) => addr(r),
            Node::Kw(r) => addr(r),
            Node::Items(r) => addr(r),
            Node::Fun(r) => addr(r),
            Node::Deque(r) => addr(r),
            Node::Heap(r) => addr(r),
            Node::Native(r) => addr(r),
            Node::Holder(r) => addr(r),
        }
    }

    fn strong(&self) -> usize {
        match self {
            Node::List(r) => Rc::strong_count(r),
            Node::Set(r) => Rc::strong_count(r),
            Node::Map(r) => Rc::strong_count(r),
            Node::Fields(r) => Rc::strong_count(r),
            Node::Scope(r) => Rc::strong_count(r),
            Node::Tuple(r) | Node::Payload(r) => Rc::strong_count(r),
            Node::Res(r) => Rc::strong_count(r),
            Node::Kw(r) => Rc::strong_count(r),
            Node::Items(r) => Rc::strong_count(r),
            Node::Fun(r) => Rc::strong_count(r),
            Node::Deque(r) => Rc::strong_count(r),
            Node::Heap(r) => Rc::strong_count(r),
            Node::Native(r) => Rc::strong_count(r),
            Node::Holder(r) => Rc::strong_count(r),
        }
    }

    fn downgrade(&self) -> Option<WeakNode> {
        Some(match self {
            Node::List(r) => WeakNode::List(Rc::downgrade(r)),
            Node::Set(r) => WeakNode::Set(Rc::downgrade(r)),
            Node::Map(r) => WeakNode::Map(Rc::downgrade(r)),
            Node::Fields(r) => WeakNode::Fields(Rc::downgrade(r)),
            Node::Scope(r) => WeakNode::Scope(Rc::downgrade(r)),
            Node::Deque(r) => WeakNode::Deque(Rc::downgrade(r)),
            Node::Heap(r) => WeakNode::Heap(Rc::downgrade(r)),
            _ => return None,
        })
    }

    /// Visita as arestas fortes deste nó. Devolve `false` se o nó não pode ser lido agora
    /// (`RefCell` emprestado para escrita) ou não deve ser explorado (o escopo global): o
    /// chamador trata-o como vivo.
    fn visit(&self, g: &mut dyn FnMut(Edge<'_>)) -> bool {
        let f = &mut |v: &Value| g(Edge::Val(v));
        match self {
            Node::List(r) => match r.try_borrow() {
                Ok(b) => b.iter().for_each(&mut *f),
                Err(_) => return false,
            },
            Node::Set(r) => match r.try_borrow() {
                Ok(b) => b.iter().for_each(&mut *f),
                Err(_) => return false,
            },
            Node::Map(r) => match r.try_borrow() {
                Ok(b) => b.values().for_each(&mut *f),
                Err(_) => return false,
            },
            Node::Fields(r) => match r.try_borrow() {
                Ok(b) => b.values().for_each(&mut *f),
                Err(_) => return false,
            },
            Node::Scope(r) => match r.try_borrow() {
                Ok(s) => {
                    // Um só `FnMut` para as duas espécies de aresta (o `g` é único).
                    let mut parent: Option<Env> = None;
                    if !s.gc_visit(f, &mut |e| parent = Some(e.clone())) {
                        return false;
                    }
                    drop(s);
                    if let Some(p) = parent {
                        g(Edge::Env(&p));
                    }
                    return true;
                }
                Err(_) => return false,
            },
            Node::Tuple(r) | Node::Payload(r) => r.iter().for_each(&mut *f),
            Node::Res(r) => f(r),
            Node::Kw(r) => r.iter().for_each(|(_, v)| f(v)),
            Node::Items(r) => r.values().for_each(&mut *f),
            Node::Fun(r) => g(Edge::Env(&r.env)),
            Node::Deque(r) => match r.try_borrow() {
                Ok(b) => b.iter().for_each(&mut *f),
                Err(_) => return false,
            },
            Node::Heap(r) => match r.try_borrow() {
                Ok(b) => crate::ds::heap_gc_visit(&b, f),
                Err(_) => return false,
            },
            Node::Native(r) => {
                r.captures.iter().for_each(&mut *f);
                if let Some(h) = &r.held {
                    // Dois donos de verdade: este campo e o thunk, que o segura por dentro.
                    g(Edge::Held(h));
                    g(Edge::Held(h));
                }
            }
            Node::Holder(r) => {
                return match r.downcast_ref::<crate::fp::IterObj>() {
                    Some(it) => it.gc_visit(g),
                    None => crate::modules::gc_visit(&**r, f),
                }
            }
        }
        true
    }

    /// Esvazia um contentor mutável e devolve o que tirou (largado depois, fora do empréstimo).
    fn take(&self) -> Option<Box<dyn std::any::Any>> {
        Some(match self {
            Node::List(r) => Box::new(std::mem::take(&mut *r.try_borrow_mut().ok()?)),
            Node::Set(r) => Box::new(std::mem::take(&mut *r.try_borrow_mut().ok()?)),
            Node::Map(r) => Box::new(std::mem::replace(&mut *r.try_borrow_mut().ok()?, OrderedMap::new())),
            Node::Fields(r) => Box::new(std::mem::take(&mut *r.try_borrow_mut().ok()?)),
            Node::Scope(r) => Box::new(r.try_borrow_mut().ok()?.gc_take()),
            Node::Deque(r) => Box::new(std::mem::take(&mut *r.try_borrow_mut().ok()?)),
            Node::Heap(r) => Box::new(crate::ds::heap_gc_take(&mut *r.try_borrow_mut().ok()?)),
            _ => return None,
        })
    }
}

/// Uma aresta forte: um `Value` guardado num contentor, o pai de um escopo, os valores presos por
/// uma closure nativa, ou o iterador de onde outro puxa.
pub(crate) enum Edge<'a> {
    Val(&'a Value),
    Env(&'a Env),
    Held(&'a Rc<Vec<Value>>),
    Holder(Rc<dyn Any>),
}

impl Edge<'_> {
    fn key(&self) -> Option<usize> {
        match self {
            Edge::Val(v) => key_of(v),
            Edge::Env(e) => Some(addr(e)),
            Edge::Held(h) => Some(addr(h)),
            Edge::Holder(o) => Some(addr(o)),
        }
    }
    fn node(&self) -> Option<Node> {
        match self {
            Edge::Val(v) => node_of(v),
            Edge::Env(e) => Some(Node::Scope((*e).clone())),
            Edge::Held(h) => Some(Node::Payload((*h).clone())),
            Edge::Holder(o) => Some(Node::Holder(o.clone())),
        }
    }
}

/// O nó para o qual um `Value` aponta (se aponta para um contentor).
fn node_of(v: &Value) -> Option<Node> {
    Some(match v {
        Value::List(r) => Node::List(r.clone()),
        Value::Set(r) => Node::Set(r.clone()),
        Value::Map(r) => Node::Map(r.clone()),
        Value::Struct { fields, .. } => Node::Fields(fields.clone()),
        Value::Closure(c) => Node::Fun(c.clone()),
        Value::Tuple(r) => Node::Tuple(r.clone()),
        Value::Enum { payload, .. } => Node::Payload(payload.clone()),
        Value::Result(_, r) => Node::Res(r.clone()),
        Value::KwArgs(r) => Node::Kw(r.clone()),
        Value::Module { items, .. } => Node::Items(items.clone()),
        Value::Object { type_name, data } => match type_name.as_str() {
            "Deque" => Node::Deque(Rc::downcast::<crate::ds::DequeCell>(data.clone()).ok()?),
            "Heap" => Node::Heap(Rc::downcast::<crate::ds::HeapCell>(data.clone()).ok()?),
            _ if is_holder(&**data) => Node::Holder(data.clone()),
            _ => return None,
        },
        Value::NativeClosure(r) if holds_values(r) => Node::Native(r.clone()),
        _ => return None,
    })
}

/// Um objecto da stdlib que guarda `Value`s sem poder ser alvo de uma mutação: um iterador, ou um
/// dos de `modules::gc_holds_values`. Um tipo que falte aqui é opaco: o que ele guarda conta como
/// tendo um dono de fora, por isso o colector retém de mais, nunca liberta de mais.
fn is_holder(data: &dyn Any) -> bool {
    data.is::<crate::fp::IterObj>() || crate::modules::gc_holds_values(data)
}

/// A closure nativa prende `Value`s que o colector vê? (O `reflect` não prende nenhum.)
fn holds_values(nc: &NativeClosure) -> bool {
    nc.held.is_some() || !nc.captures.is_empty()
}

/// A chave (endereço) do nó para o qual `v` aponta, sem clonar.
fn key_of(v: &Value) -> Option<usize> {
    Some(match v {
        Value::List(r) => addr(r),
        Value::Set(r) => addr(r),
        Value::Map(r) => addr(r),
        Value::Struct { fields, .. } => addr(fields),
        Value::Closure(c) => addr(c),
        Value::Tuple(r) => addr(r),
        Value::Enum { payload, .. } => addr(payload),
        Value::Result(_, r) => addr(r),
        Value::KwArgs(r) => addr(r),
        Value::Module { items, .. } => addr(items),
        // Só os objectos que guardam `Value`s; o resto é folha (opaco) e fica retido.
        Value::Object { type_name, data } if is_container_object(type_name, data) => addr(data),
        Value::NativeClosure(r) if holds_values(r) => addr(r),
        _ => return None,
    })
}

/// Um `Value::Object` que o colector sabe ler (`deque`, `heap`, ou um [`is_holder`])? Confirma o
/// tipo Rust, não só o nome, para que a chave e o nó (`node_of`) concordem sempre.
fn is_container_object(type_name: &str, data: &Rc<dyn std::any::Any>) -> bool {
    match type_name {
        "Deque" => data.is::<crate::ds::DequeCell>(),
        "Heap" => data.is::<crate::ds::HeapCell>(),
        _ => is_holder(&**data),
    }
}

/// Quantos valores se visitam, no máximo, para decidir se uma mutação pode fechar um ciclo.
const REACH_BUDGET: usize = 16;

/// Guardar `v` no contentor de endereço `target` (0 = um escopo) pode fechar um ciclo? Só se `v` já
/// alcança `target`: se não alcança, esta mutação não fecha nada, e a que um dia fechar será
/// vista por esta mesma regra. Procura até [`REACH_BUDGET`] valores; `true` se encontra o alvo,
/// uma closure ou um objecto (podem levar a qualquer escopo), um contentor emprestado, ou se o
/// orçamento acaba (conservador). Assim, guardar dados aninhados pequenos não custa um registo.
///
/// É o caminho quente do colector (corre em cada `let` e `push` de um contentor): os escalares
/// saem na primeira comparação, sem chamada.
fn may_reach(v: &Value, target: usize, budget: &mut usize) -> bool {
    #[inline(always)]
    fn any<'a>(it: impl Iterator<Item = &'a Value>, target: usize, budget: &mut usize) -> bool {
        for x in it {
            if *budget == 0 {
                return true;
            }
            *budget -= 1;
            if !is_leaf(x) && may_reach(x, target, budget) {
                return true;
            }
        }
        false
    }
    match v {
        Value::List(r) => addr(r) == target || r.try_borrow().map_or(true, |b| any(b.iter(), target, budget)),
        Value::Set(r) => addr(r) == target || r.try_borrow().map_or(true, |b| any(b.iter(), target, budget)),
        Value::Map(r) => addr(r) == target || r.try_borrow().map_or(true, |b| any(b.values(), target, budget)),
        Value::Struct { fields: r, .. } => {
            addr(r) == target || r.try_borrow().map_or(true, |b| any(b.values(), target, budget))
        }
        // Imutáveis: nunca são o alvo de uma mutação.
        Value::Tuple(r) | Value::Enum { payload: r, .. } => any(r.iter(), target, budget),
        Value::Result(_, r) => any(std::iter::once(&**r), target, budget),
        _ => key_of(v).is_some(),
    }
}

/// Um valor que não guarda outros (os casos comuns; os raros caem no `key_of`).
#[inline(always)]
fn is_leaf(v: &Value) -> bool {
    matches!(v, Value::Int(_) | Value::Float(_) | Value::Num(..) | Value::Decimal(_) | Value::Bool(_) | Value::Str(_) | Value::Bytes(_) | Value::Nil)
}

/// Hasher para as chaves de nó (endereços): o SipHash da std é caro e aqui não há entrada
/// hostil (os endereços vêm do alocador).
#[derive(Default)]
struct PtrHasher(u64);

impl std::hash::Hasher for PtrHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ b as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
    }
    fn write_usize(&mut self, x: usize) {
        // Os endereços são múltiplos de 8: mistura os bits altos para baixo.
        let h = (x as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = h ^ (h >> 32);
    }
}

type PtrBuild = std::hash::BuildHasherDefault<PtrHasher>;

// ───────────────────────────── registo ─────────────────────────────

#[derive(Default)]
struct Registry {
    /// Candidatos desde a última recolha.
    young: Vec<WeakNode>,
    /// O último registado: um laço que muda sempre o mesmo contentor não o repete. Outras
    /// repetições são inofensivas (a recolha junta-as) e custam menos do que um conjunto.
    last: usize,
    /// Candidatos que sobreviveram a pelo menos uma recolha. (Enquanto o `Weak` existir, o
    /// endereço não é reutilizado: uma chave velha nunca passa a ser outro contentor.)
    old: Vec<WeakNode>,
    old_keys: HashSet<usize, PtrBuild>,
    /// Limiar de candidatos novos da próxima recolha (0 = ainda sem recolhas: [`BASE_THRESHOLD`]).
    threshold: usize,
    /// Candidatos vistos por recolhas novas desde a última completa, e quantos disparam a próxima.
    since_full: usize,
    full_threshold: usize,
}

impl Registry {
    fn candidates(&self) -> usize {
        self.young.len() + self.old.len()
    }
}

/// Recolhas e contentores libertados no processo inteiro. O [`GcStats`] é de uma tarefa, e o
/// `runtime.stats()` tem de contar todas.
static TOTAL_RUNS: AtomicU64 = AtomicU64::new(0);
static TOTAL_FREED: AtomicU64 = AtomicU64::new(0);
static TOTAL_NS: AtomicU64 = AtomicU64::new(0);

/// `(recolhas, contentores libertados)` por todas as tarefas desde o arranque.
pub(crate) fn totals() -> (u64, u64) {
    (TOTAL_RUNS.load(Ordering::Relaxed), TOTAL_FREED.load(Ordering::Relaxed))
}

/// O tempo de todas as recolhas do processo. Com várias threads soma as de cada uma, e pode passar o do relógio.
pub(crate) fn total_time() -> std::time::Duration {
    std::time::Duration::from_nanos(TOTAL_NS.load(Ordering::Relaxed))
}

/// Estatísticas acumuladas desta tarefa (para `runtime.gc_stats()` e para os testes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GcStats {
    /// Recolhas feitas.
    pub runs: u64,
    /// Contentores libertados por todas as recolhas.
    pub freed: u64,
    /// Candidatos no registo agora.
    pub candidates: u64,
    /// Nós explorados na última recolha.
    pub last_nodes: u64,
    /// Duração da última recolha, em nanossegundos.
    pub last_ns: u64,
    /// Duração da recolha mais longa, em nanossegundos.
    pub max_ns: u64,
}

/// O estado do colector de UMA tarefa. Vive no `TaskCtx` (AEP-0029) e viaja com a tarefa: os
/// candidatos são `Weak` de valores dela, com contadores não atómicos. Num `thread_local!`, as
/// corrotinas `green` que partilham uma thread misturavam os registos, e uma tarefa percorria e
/// esvaziava contentores de outra.
#[derive(Default)]
pub(crate) struct GcState {
    reg: Registry,
    stats: GcStats,
    collecting: bool,
    pauses: Vec<u64>,
}

/// Acesso ao estado do colector da tarefa corrente (criado no primeiro uso). `f` só mexe nos
/// campos: não larga valores nem recolhe, porque o estado está emprestado.
fn with_state<R>(f: impl FnOnce(&mut GcState) -> R) -> R {
    crate::task_ctx::with(|t| f(t.gc.borrow_mut().get_or_insert_with(Box::default)))
}

/// Quantas pausas se guardam para [`take_pauses`] (as mais antigas ficam; o resto conta só nas
/// estatísticas).
const MAX_PAUSES: usize = 1 << 16;

/// As durações (ns) das recolhas desta tarefa desde a última chamada — para medir o p99 da
/// pausa (critério do LE-003). Esvazia a lista.
pub fn take_pauses() -> Vec<u64> {
    with_state(|g| std::mem::take(&mut g.pauses))
}

/// Regista `node` como candidato e recolhe se o limiar foi passado. Chamado depois da mutação,
/// já sem empréstimos da célula alvo.
fn note(node: Node) {
    let Some(w) = node.downgrade() else { return };
    let key = node.key();
    drop(node);
    // `None` = nada a fazer; `Some(completa)` = recolher já.
    let due = with_state(|g| {
        let r = &mut g.reg;
        if r.last != key && !r.old_keys.contains(&key) {
            r.last = key;
            r.young.push(w);
        }
        (r.young.len() >= r.threshold.max(BASE_THRESHOLD))
            .then(|| r.since_full + r.young.len() >= r.full_threshold.max(FULL_THRESHOLD))
    });
    if let Some(full) = due {
        collect_generation(full);
    }
}

/// Gancho, parte 1 (escopos): guardar `v` no escopo `env` pode fechar um ciclo? Lê-se ANTES da
/// mutação (o `v` costuma ser movido). Um escopo só está num ciclo se alguém guardado o segurar
/// (uma closure que o captura, um escopo filho): com UMA referência forte, a de quem o executa,
/// não está. É o caso de quase todos os `let`, que assim só pagam a leitura de um contador.
#[inline]
pub fn tracks_env(env: &Env, v: &Value) -> bool {
    !is_leaf(v) && Rc::strong_count(env) > 1 && enabled() && may_reach(v, 0, &mut { REACH_BUDGET })
}

/// Gancho, parte 1 (contentores): guardar `v` no contentor cujo `Rc` é `c` pode fechar um ciclo?
#[inline]
pub fn tracks_in<T: ?Sized>(c: &Rc<T>, v: &Value) -> bool {
    !is_leaf(v) && enabled() && would_track(c, v)
}

/// A regra de [`tracks_in`] sem olhar para a flag (os testes usam-na sem ligar o colector no
/// processo inteiro).
fn would_track<T: ?Sized>(c: &Rc<T>, v: &Value) -> bool {
    may_reach(v, addr(c), &mut { REACH_BUDGET })
}

/// Gancho, parte 2: `container` recebeu um valor para o qual `tracks` deu `true` (push,
/// `x[i] = v`, `s.f = v`, `set.add(v)`). Chamado DEPOIS da mutação, sem empréstimos activos da
/// célula: pode disparar uma recolha.
#[cold]
#[inline(never)]
pub fn note_container(container: &Value) {
    if let Some(n) = node_of(container) {
        note(n);
    }
}

/// Como [`note_container`], para um escopo que recebeu um valor (`let`, `=`).
#[cold]
#[inline(never)]
pub fn note_env(env: &Env) {
    note(Node::Scope(env.clone()));
}

/// As estatísticas desta tarefa.
pub fn stats() -> GcStats {
    with_state(|g| GcStats { candidates: g.reg.candidates() as u64, ..g.stats })
}

// ───────────────────────────── recolha ─────────────────────────────

/// Recolhe os ciclos inalcançáveis a partir dos candidatos desta tarefa. Devolve o número de
/// contentores libertados. Síncrono; seguro em qualquer ponto em que o interpretador não tenha
/// um `RefCell` de valor emprestado à espera de ser escrito (esses ficam vivos e são revistos na
/// próxima recolha). É a recolha completa: olha para as duas gerações.
pub fn collect() -> usize {
    collect_generation(true)
}

/// Uma recolha: só dos candidatos novos, ou (`full`) de todos.
fn collect_generation(full: bool) -> usize {
    if with_state(|g| std::mem::replace(&mut g.collecting, true)) {
        return 0; // reentrada (um `Drop` que corre código): a recolha de fora trata disso
    }
    let t0 = std::time::Instant::now();
    // Numa recolha nova, `old_keys` são os nós em que não se entra; numa completa fica vazio.
    let (entries, old_keys) = with_state(|g| {
        let r = &mut g.reg;
        r.last = 0; // o endereço pode ser reutilizado depois da recolha
        let mut entries = std::mem::take(&mut r.young);
        if full {
            r.since_full = 0;
            r.old_keys.clear();
            entries.append(&mut r.old);
        } else {
            r.since_full += entries.len();
        }
        (entries, std::mem::take(&mut r.old_keys))
    });

    // 1. Candidatos vivos (os mortos saem do registo e o seu `RcBox` é libertado aqui).
    let mut nodes: Vec<Node> = Vec::with_capacity(entries.len());
    let mut index: HashMap<usize, usize, PtrBuild> =
        HashMap::with_capacity_and_hasher(entries.len(), PtrBuild::default());
    for w in &entries {
        if let Some(n) = w.upgrade() {
            index.entry(n.key()).or_insert_with(|| {
                nodes.push(n);
                nodes.len() - 1
            });
        }
    }
    drop(entries);
    let n_candidates = nodes.len();

    // Descobre o subgrafo. `explored[i]` = as arestas de `i` foram vistas (e serão contadas).
    let mut explored: Vec<bool> = Vec::with_capacity(nodes.len());
    let mut i = 0;
    let mut work = 0usize;
    while i < nodes.len() {
        let node = nodes[i].clone();
        let mut found: Vec<Node> = Vec::new();
        let ok = node.visit(&mut |e| {
            work += 1;
            if let Some(k) = e.key() {
                if !index.contains_key(&k) && !old_keys.contains(&k) && nodes.len() + found.len() < MAX_NODES {
                    if let Some(n) = e.node() {
                        index.insert(k, nodes.len() + found.len());
                        found.push(n);
                    }
                }
            }
        });
        drop(node);
        explored.push(ok);
        nodes.extend(found);
        i += 1;
    }

    // 2. `refs`: referências que não vêm de arestas internas exploradas.
    let mut refs: Vec<isize> = nodes.iter().map(|n| n.strong() as isize - 1).collect();
    for (i, node) in nodes.iter().enumerate() {
        if !explored[i] {
            continue;
        }
        node.visit(&mut |e| {
            if let Some(j) = e.key().and_then(|k| index.get(&k)) {
                refs[*j] -= 1;
            }
        });
    }

    // 3. Vivos: com `refs > 0`, não explorados, e o que deles se alcança.
    let mut live = vec![false; nodes.len()];
    let mut stack: Vec<usize> = Vec::new();
    for i in 0..nodes.len() {
        if refs[i] > 0 || !explored[i] {
            live[i] = true;
            stack.push(i);
        }
    }
    while let Some(i) = stack.pop() {
        if !explored[i] {
            continue;
        }
        nodes[i].visit(&mut |e| {
            if let Some(&j) = e.key().and_then(|k| index.get(&k)) {
                if !live[j] {
                    live[j] = true;
                    stack.push(j);
                }
            }
        });
    }

    // 4. Esvazia o lixo; os candidatos vivos voltam ao registo.
    let mut trash: Vec<Box<dyn std::any::Any>> = Vec::new();
    let mut freed = 0usize;
    let mut survivors: Vec<WeakNode> = Vec::new();
    for (i, node) in nodes.iter().enumerate() {
        if live[i] {
            if i < n_candidates {
                if let Some(w) = node.downgrade() {
                    survivors.push(w);
                }
            }
        } else {
            freed += 1;
            if let Some(t) = node.take() {
                trash.push(t);
            }
        }
    }
    let n_nodes = nodes.len();
    drop(live);
    drop(refs);
    drop(index);
    // Largar o conteúdo primeiro (ainda seguramos cada nó), depois os nós: os `Drop` correm
    // com o registo já consistente e sem nenhum empréstimo nosso activo.
    with_state(|g| {
        let r = &mut g.reg;
        r.old_keys = old_keys;
        for w in survivors {
            if r.old_keys.insert(w.key()) {
                r.old.push(w);
            }
        }
        // Limiares adaptativos: o trabalho de cada recolha é pago por outras tantas mutações
        // novas (uma fracção dele, na recolha nova), para que o custo amortizado seja O(1).
        r.threshold = BASE_THRESHOLD.max(work / 8);
        if full {
            r.full_threshold = FULL_THRESHOLD.max(work).max(r.old.len());
        }
    });
    drop(trash);
    drop(nodes);

    TOTAL_RUNS.fetch_add(1, Ordering::Relaxed);
    TOTAL_FREED.fetch_add(freed as u64, Ordering::Relaxed);
    let ns = t0.elapsed().as_nanos() as u64;
    TOTAL_NS.fetch_add(ns, Ordering::Relaxed);
    if crate::trace::on() {
        crate::trace::gc(crate::conc::scheduled_task(), ns, freed as u64);
    }
    with_state(|g| {
        if g.pauses.len() < MAX_PAUSES {
            g.pauses.push(ns);
        }
        let st = &mut g.stats;
        st.runs += 1;
        st.freed += freed as u64;
        st.last_nodes = n_nodes as u64;
        st.last_ns = ns;
        st.max_ns = st.max_ns.max(ns);
        g.collecting = false;
    });
    freed
}

/// A última recolha de uma tarefa, quando ela acaba (`conc::teardown_env`).
///
/// PORQUÊ: o registo morre com a tarefa. Os ciclos fechados desde a última recolha por limiar
/// (até [`BASE_THRESHOLD`]) ficavam sem ninguém que os encontrasse, e perdiam-se por cada tarefa.
/// No `http.serve`, em que uma ligação é uma tarefa e acaba ao fim de 1000 pedidos, um handler
/// com `let f = fn…` podia nunca chegar ao limiar e perder a memória de todos os pedidos.
///
/// Uma tarefa que nunca fechou um ciclo não tem candidatos e não paga nada.
pub(crate) fn collect_at_task_end() {
    let pending = crate::task_ctx::with(|t| t.gc.borrow().as_ref().is_some_and(|g| g.reg.candidates() > 0));
    if pending {
        collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(items: Vec<Value>) -> Value {
        Value::list(items)
    }

    #[test]
    fn young_collection_skips_old_nodes_and_full_frees_them() {
        collect();
        let cycle = || {
            let a = list(vec![]);
            let Value::List(r) = &a else { unreachable!() };
            r.borrow_mut().push(a.clone());
            note_container(&a);
            (Rc::downgrade(r), a)
        };
        let (old, held) = cycle();
        assert_eq!(collect_generation(false), 0, "ainda tem um dono na stack");
        drop(held); // agora é lixo, mas já é velho
        let (young, held) = cycle();
        drop(held);
        assert_eq!(collect_generation(false), 1, "só o ciclo novo");
        assert!(young.upgrade().is_none());
        assert!(old.upgrade().is_some(), "o velho espera pela recolha completa");
        assert_eq!(collect(), 1);
        assert!(old.upgrade().is_none());
    }

    /// Sem ninguém chamar `runtime.gc()`, o lixo que envelheceu acaba por ser recolhido.
    #[test]
    fn full_collection_is_eventually_automatic() {
        collect();
        let mut old = Vec::new();
        for i in 0..3 * FULL_THRESHOLD {
            let a = list(vec![]);
            let Value::List(r) = &a else { unreachable!() };
            r.borrow_mut().push(a.clone());
            note_container(&a); // a recolha dispara aqui dentro, com `a` ainda viva
            if i < FULL_THRESHOLD {
                old.push(Rc::downgrade(r));
            }
        }
        assert!(old.iter().all(|w| w.upgrade().is_none()), "sobrou lixo velho");
    }

    #[test]
    fn self_referencing_list_is_freed() {
        collect();
        let xs = list(vec![Value::Int(1)]);
        let Value::List(rc) = &xs else { unreachable!() };
        let weak = Rc::downgrade(rc);
        rc.borrow_mut().push(xs.clone());
        note_container(&xs);
        drop(xs);
        assert!(weak.upgrade().is_some(), "o ciclo mantém-se vivo sem recolha");
        assert_eq!(collect(), 1);
        assert!(weak.upgrade().is_none(), "a recolha liberta o ciclo");
    }

    #[test]
    fn externally_held_cycle_survives_and_dies_later() {
        collect();
        let a = list(vec![]);
        let b = list(vec![a.clone()]);
        let Value::List(ra) = &a else { unreachable!() };
        ra.borrow_mut().push(b.clone());
        note_container(&a);
        let weak = Rc::downgrade(ra);
        drop(b);
        assert_eq!(collect(), 0, "`a` ainda tem um dono na stack");
        assert!(weak.upgrade().is_some());
        drop(a);
        // Sem mutação nova: o sobrevivente ficou no registo e é recolhido agora.
        assert_eq!(collect(), 2);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn acyclic_values_are_untouched() {
        collect();
        let inner = list(vec![Value::Int(7)]);
        let outer = list(vec![]);
        let Value::List(ro) = &outer else { unreachable!() };
        ro.borrow_mut().push(inner.clone());
        note_container(&outer);
        assert_eq!(collect(), 0);
        assert_eq!(crate::value::display(&outer), "[[7]]");
    }

    /// Teste de stress (LE-003, "correcção"): grafos aleatórios de listas, mapas e structs com
    /// ciclos, algumas raízes seguradas por fora. Depois de recolher, tudo o que é alcançável a
    /// partir das raízes está intacto e tudo o resto foi libertado.
    #[test]
    fn random_cycles_stress() {
        for seed in 1..=200u64 {
            collect();
            let mut st = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            let mut rnd = |n: usize| {
                st ^= st << 13;
                st ^= st >> 7;
                st ^= st << 17;
                (st % n as u64) as usize
            };
            let k = 20 + rnd(60);
            let nodes: Vec<Value> = (0..k)
                .map(|i| match i % 3 {
                    0 => list(vec![Value::Int(i as i64)]),
                    1 => Value::Map(Rc::new(RefCell::new(OrderedMap::new()))),
                    _ => Value::Struct {
                        type_name: Rc::new("N".into()),
                        fields: Rc::new(RefCell::new(HashMap::new())),
                    },
                })
                .collect();
            let mut edges: Vec<Vec<usize>> = vec![Vec::new(); k];
            for e in 0..k * 2 {
                let (a, b) = (rnd(k), rnd(k));
                edges[a].push(b);
                let v = nodes[b].clone();
                // A mesma regra dos ganchos do interpretador: decide ANTES de guardar.
                let track = match &nodes[a] {
                    Value::List(r) => would_track(r, &v),
                    Value::Map(r) => would_track(r, &v),
                    Value::Struct { fields, .. } => would_track(fields, &v),
                    _ => unreachable!(),
                };
                match &nodes[a] {
                    Value::List(r) => r.borrow_mut().push(v),
                    Value::Map(r) => {
                        r.borrow_mut().insert(format!("e{e}"), v);
                    }
                    Value::Struct { fields, .. } => {
                        fields.borrow_mut().insert(format!("e{e}"), v);
                    }
                    _ => unreachable!(),
                }
                if track {
                    note_container(&nodes[a]);
                }
                if rnd(10) == 0 {
                    collect(); // recolhas a meio, com tudo ainda seguro por fora
                }
            }
            let roots: Vec<usize> = (0..k).filter(|_| rnd(5) == 0).collect();
            // Alcançáveis a partir das raízes (no grafo que construímos).
            let mut reach = vec![false; k];
            let mut stack = roots.clone();
            while let Some(i) = stack.pop() {
                if !std::mem::replace(&mut reach[i], true) {
                    stack.extend(edges[i].iter().copied());
                }
            }
            let weak: Vec<WeakNode> = nodes.iter().map(|v| node_of(v).unwrap().downgrade().unwrap()).collect();
            let held: Vec<Value> = roots.iter().map(|&i| nodes[i].clone()).collect();
            drop(nodes);
            collect();
            for i in 0..k {
                let alive = weak[i].upgrade();
                assert_eq!(alive.is_some(), reach[i], "seed {seed}: nó {i} (alcançável = {})", reach[i]);
                if let Some(n) = alive {
                    // Intacto: o número de arestas guardadas não mudou.
                    let mut out = 0;
                    n.visit(&mut |_| out += 1);
                    let own = if i % 3 == 0 { 1 } else { 0 }; // o `Int` inicial da lista
                    assert_eq!(out, edges[i].len() + own, "seed {seed}: nó {i} foi esvaziado");
                }
            }
            drop(held);
            collect();
            assert!(weak.iter().all(|w| w.upgrade().is_none()), "seed {seed}: sobrou lixo");
        }
    }
}
