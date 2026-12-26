//! O tipo `bytes` (LE-021, AEP-0041): uma sequência imutável de bytes, compacta.
//!
//! PORQUÊ: uma `list` de inteiros gasta ≈ 54 B por byte. Aqui um byte é um byte, e uma fatia
//! partilha o buffer em vez de o copiar.
//!
//! Escolhas:
//! - **`Arc`, não `Rc`.** O resto do `Value` usa `Rc`, mas bytes imutáveis podem atravessar canais e
//!   workers sem cópia, e o contador atómico só se paga ao clonar o valor.
//! - **`b[a..c]` é estrito** (E0502 fora dos limites); `b.slice(a, c)` satura, como nas listas e
//!   strings.
//! - **Uma fatia mantém vivo o buffer inteiro.** Para guardar um bocado pequeno de um buffer grande há
//!   o `copy()`.

use crate::codes::{err, Code};
use crate::num;
use crate::value::{type_name, Value};
use ayize_parser::num::NumKind;
use ayize_stdlib::cursor::Cursor;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

/// Um buffer partilhado e o intervalo que este valor vê.
#[derive(Clone)]
pub struct Bytes {
    buf: Arc<Vec<u8>>,
    start: usize,
    end: usize,
}

impl Bytes {
    pub fn new(v: Vec<u8>) -> Bytes {
        let end = v.len();
        Bytes { buf: Arc::new(v), start: 0, end }
    }

    /// A fatia `[a, b)` deste valor, sem copiar. `None` se não couber.
    pub fn slice(&self, a: usize, b: usize) -> Option<Bytes> {
        (a <= b && b <= self.len())
            .then(|| Bytes { buf: self.buf.clone(), start: self.start + a, end: self.start + b })
    }
}

impl std::ops::Deref for Bytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.buf[self.start..self.end]
    }
}

impl PartialEq for Bytes {
    fn eq(&self, o: &Bytes) -> bool {
        **self == **o
    }
}

impl Eq for Bytes {}

/// Pelo conteúdo, como o `==` (dois buffers iguais são a mesma chave de um conjunto).
impl std::hash::Hash for Bytes {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        (**self).hash(h)
    }
}

/// Como o literal que o produz: `b"GET\r\n\xff"`.
impl std::fmt::Display for Bytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "b\"{}\"", ayize_parser::ast::escape_bytes(self))
    }
}

impl std::fmt::Debug for Bytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self}")
    }
}

pub(crate) fn value(v: Vec<u8>) -> Value {
    Value::Bytes(Bytes::new(v))
}

/// Os bytes de um `bytes`, uma `string` (UTF-8) ou uma lista de inteiros 0..=255.
pub(crate) fn from_value(v: &Value, what: &str) -> Result<Bytes, String> {
    match v {
        Value::Bytes(b) => Ok(b.clone()),
        Value::Str(s) => Ok(Bytes::new(s.as_bytes().to_vec())),
        Value::List(_) => crate::modules::as_bytes(Some(v)).map(|b| Bytes::new(b.into_owned())),
        other => Err(err(
            Code::E0531,
            format!("{what} expects bytes, a string or a list of ints 0..=255, got {}", type_name(other)),
        )),
    }
}

fn arity(args: &[Value], n: usize, what: &str) -> Result<(), String> {
    if args.len() == n {
        return Ok(());
    }
    Err(err(Code::E0581, format!("`{what}` expects {n} argument(s), got {}", args.len())))
}

/// A posição de `needle` em `hay` (a vazia está em 0).
fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    match needle {
        [] => Some(0),
        [b] => hay.iter().position(|x| x == b),
        [first, ..] => {
            // Salta de candidato em candidato pelo primeiro byte.
            let mut at = 0;
            while let Some(i) = hay[at..].iter().position(|x| x == first) {
                if hay[at + i..].starts_with(needle) {
                    return Some(at + i);
                }
                at += i + 1;
            }
            None
        }
    }
}

/// O que `contains`/`index_of`/`starts_with` procuram: bytes, ou um só byte como inteiro.
fn needle(args: &[Value], what: &str) -> Result<Bytes, String> {
    arity(args, 1, what)?;
    match &args[0] {
        Value::Bytes(b) => Ok(b.clone()),
        Value::Int(n) => match u8::try_from(*n) {
            Ok(b) => Ok(Bytes::new(vec![b])),
            Err(_) => Err(err(Code::E0534, format!("{what}: byte out of range (0..=255): {n}"))),
        },
        other => Err(err(Code::E0531, format!("{what} expects bytes or an int 0..=255, got {}", type_name(other)))),
    }
}

/// Os métodos que percorrem o buffer: sobre dados grandes, correm fora do token do escalonador.
pub(crate) const HEAVY: &[&str] = &["to_str", "to_list", "hex", "base64", "contains", "index_of", "copy"];

pub(crate) fn method(b: &Bytes, name: &str, args: &[Value]) -> Result<Value, String> {
    let str_val = |s: String| Value::Str(Rc::new(s));
    let none = |v: Value| arity(args, 0, name).map(|()| v);
    match name {
        "is_empty" => none(Value::Bool(b.is_empty())),
        "to_str" => {
            arity(args, 0, name)?;
            Ok(match std::str::from_utf8(b) {
                Ok(s) => Value::Result(true, Rc::new(str_val(s.to_string()))),
                Err(e) => Value::Result(
                    false,
                    Rc::new(str_val(format!("not valid UTF-8: invalid byte at position {}", e.valid_up_to()))),
                ),
            })
        }
        "to_list" => {
            arity(args, 0, name)?;
            Ok(Value::List(Rc::new(RefCell::new(b.iter().map(|x| Value::Int(*x as i64)).collect()))))
        }
        "hex" => {
            arity(args, 0, name)?;
            Ok(str_val(ayize_stdlib::encoding::hex_encode(b)))
        }
        "base64" => {
            arity(args, 0, name)?;
            Ok(str_val(ayize_stdlib::encoding::base64_encode(b)))
        }
        "copy" => {
            arity(args, 0, name)?;
            Ok(value(b.to_vec()))
        }
        "slice" => {
            arity(args, 2, name)?;
            let at = |v: &Value| match v {
                Value::Int(n) if *n >= 0 => Ok(usize::try_from(*n).unwrap_or(usize::MAX).min(b.len())),
                _ => Err(err(Code::E0546, "`slice` expects two non-negative integers")),
            };
            let (x, y) = (at(&args[0])?, at(&args[1])?);
            b.slice(x, y)
                .map(Value::Bytes)
                .ok_or_else(|| err(Code::E0546, format!("`slice` start ({x}) is after end ({y})")))
        }
        "contains" => Ok(Value::Bool(find(b, &needle(args, name)?).is_some())),
        "index_of" => Ok(Value::Int(find(b, &needle(args, name)?).map_or(-1, |i| i as i64))),
        "starts_with" => Ok(Value::Bool(b.starts_with(&needle(args, name)?))),
        "ends_with" => Ok(Value::Bool(b.ends_with(&needle(args, name)?))),
        other => Err(err(
            Code::E0542,
            format!(
                "bytes has no method `{other}` (bytes are immutable; methods: len, is_empty, slice, copy, contains, \
                 index_of, starts_with, ends_with, to_str, to_list, hex, base64 — to build bytes use bytes.builder())"
            ),
        )),
    }
}

/// `b[a..c]`/`b[a..=c]`: estrito.
pub fn index_range(b: &Bytes, a: i64, end: i64, inclusive: bool) -> Result<Value, String> {
    let to = if inclusive { end.checked_add(1) } else { Some(end) };
    let r = match (usize::try_from(a), to.map(usize::try_from)) {
        (Ok(x), Some(Ok(y))) => b.slice(x, y),
        _ => None,
    };
    r.map(Value::Bytes).ok_or_else(|| {
        let dots = if inclusive { "..=" } else { ".." };
        err(Code::E0502, format!("slice {a}{dots}{end} out of range: the bytes have {} elements", b.len()))
    })
}

// ── módulo `bytes` ───────────────────────────────────────────────────────────

/// `bytes.from(x)` → `bytes`, de uma string (UTF-8), de uma lista de inteiros ou de outro `bytes`.
pub(crate) fn bytes_from(args: &[Value]) -> Result<Value, String> {
    arity(args, 1, "bytes.from")?;
    from_value(&args[0], "bytes.from").map(Value::Bytes)
}

/// `bytes.read(caminho)` → `Result<bytes>`: o ficheiro inteiro, um byte por byte. (O
/// `io.read_bytes` devolve uma lista de inteiros, e muda-lo partia código — AEP-0041.)
pub(crate) fn bytes_read(args: &[Value]) -> Result<Value, String> {
    arity(args, 1, "bytes.read")?;
    let Value::Str(path) = &args[0] else {
        return Err(err(Code::E0531, format!("bytes.read expects a path string, got {}", type_name(&args[0]))));
    };
    let path: &str = path;
    Ok(match crate::conc::blocking(|| ayize_stdlib::io::read_bytes(path)) {
        Ok(b) => Value::Result(true, Rc::new(value(b))),
        Err(e) => Value::Result(false, Rc::new(Value::Str(Rc::new(format!("bytes.read failed: {e}"))))),
    })
}

/// O conteúdo de um `BytesBuilder`.
pub(crate) type BuilderCell = RefCell<Vec<u8>>;

/// `bytes.builder()` → um `BytesBuilder` vazio.
pub(crate) fn bytes_builder(args: &[Value]) -> Result<Value, String> {
    arity(args, 0, "bytes.builder")?;
    Ok(Value::Object { type_name: Rc::new("BytesBuilder".into()), data: Rc::new(BuilderCell::default()) })
}

pub(crate) fn builder_method(c: &BuilderCell, name: &str, args: &[Value]) -> Result<Value, String> {
    match name {
        "push" => {
            arity(args, 1, name)?;
            match &args[0] {
                Value::Int(n) => match u8::try_from(*n) {
                    Ok(b) => c.borrow_mut().push(b),
                    Err(_) => return Err(err(Code::E0534, format!("push: byte out of range (0..=255): {n}"))),
                },
                other => {
                    return Err(err(
                        Code::E0531,
                        format!("push expects an int 0..=255, got {} (use extend for bytes)", type_name(other)),
                    ))
                }
            }
            Ok(Value::Nil)
        }
        "extend" => {
            arity(args, 1, name)?;
            match &args[0] {
                Value::Str(s) => c.borrow_mut().extend_from_slice(s.as_bytes()),
                v => {
                    let b = from_value(v, "extend")?;
                    c.borrow_mut().extend_from_slice(&b);
                }
            }
            Ok(Value::Nil)
        }
        "len" => arity(args, 0, name).map(|()| Value::Int(c.borrow().len() as i64)),
        // Entrega o buffer sem o copiar; o builder fica vazio.
        "build" => arity(args, 0, name).map(|()| value(std::mem::take(&mut *c.borrow_mut()))),
        other => {
            Err(err(Code::E0542, format!("BytesBuilder has no method `{other}` (try push, extend, len, build)")))
        }
    }
}

/// O conteúdo de um `BytesReader`: o buffer e onde a leitura vai.
pub(crate) struct Reader {
    bytes: Bytes,
    at: RefCell<Cursor>,
}

/// `bytes.reader(b)` → um `BytesReader`, para ler campos de dados que vieram de fora.
pub(crate) fn bytes_reader(args: &[Value]) -> Result<Value, String> {
    arity(args, 1, "bytes.reader")?;
    let Value::Bytes(b) = &args[0] else {
        return Err(err(
            Code::E0531,
            format!("bytes.reader expects bytes, got {} (`bytes.from(x)` converts)", type_name(&args[0])),
        ));
    };
    let reader = Reader { bytes: b.clone(), at: RefCell::default() };
    Ok(Value::Object { type_name: Rc::new("BytesReader".into()), data: Rc::new(reader) })
}

/// Ler para lá do fim é um `Err`, e não um erro de runtime: um pacote curto é culpa de quem o mandou, e não
/// pode terminar a tarefa que o recebeu.
pub(crate) fn reader_method(r: &Reader, name: &str, args: &[Value]) -> Result<Value, String> {
    let mut at = r.at.borrow_mut();
    let result = |x: Result<Value, String>| match x {
        Ok(v) => Value::Result(true, Rc::new(v)),
        Err(e) => Value::Result(false, Rc::new(Value::Str(Rc::new(e)))),
    };
    let count = || {
        arity(args, 1, name)?;
        num::as_int(&args[0]).ok_or_else(|| err(Code::E0531, format!("{name} expects an int, got {}", type_name(&args[0]))))
    };
    let mut uint = |k: NumKind, size: u8, big: bool| {
        arity(args, 0, name)?;
        Ok(result(at.uint(&r.bytes, size, big).map(|n| Value::Num(k, n))))
    };
    match name {
        "u8" => uint(NumKind::U8, 1, true),
        "u16_be" => uint(NumKind::U16, 2, true),
        "u16_le" => uint(NumKind::U16, 2, false),
        "u32_be" => uint(NumKind::U32, 4, true),
        "u32_le" => uint(NumKind::U32, 4, false),
        "u64_be" => uint(NumKind::U64, 8, true),
        "u64_le" => uint(NumKind::U64, 8, false),
        "take" => {
            let part = at.take(&r.bytes, count()?);
            Ok(result(part.map(|p| r.bytes.slice(p.start, p.end).map_or(Value::Nil, Value::Bytes))))
        }
        "skip" => Ok(result(at.take(&r.bytes, count()?).map(|_| Value::Nil))),
        "left" => arity(args, 0, name).map(|()| Value::Int(at.left(&r.bytes) as i64)),
        "pos" => arity(args, 0, name).map(|()| Value::Int(at.pos() as i64)),
        "end" => arity(args, 0, name).map(|()| result(at.end(&r.bytes).map(|()| Value::Nil))),
        other => Err(err(
            Code::E0542,
            format!(
                "BytesReader has no method `{other}` (try u8, u16_be, u16_le, u32_be, u32_le, u64_be, u64_le, take, \
                 skip, left, pos, end)"
            ),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fatias_partilham_o_buffer() {
        let b = Bytes::new((0..=9).collect());
        let s = b.slice(2, 8).unwrap().slice(1, 3).unwrap();
        assert_eq!(&*s, &[3, 4]);
        assert!(Arc::ptr_eq(&b.buf, &s.buf));
        assert!(b.slice(3, 11).is_none() && b.slice(4, 3).is_none());
        assert_eq!(&*b.slice(10, 10).unwrap(), &[] as &[u8]);
        assert!(index_range(&b, -1, 3, false).unwrap_err().contains("E0502"));
        assert!(index_range(&b, 0, i64::MAX, true).unwrap_err().contains("E0502"));
        assert_eq!(index_range(&b, 0, 9, true).unwrap(), Value::Bytes(b));
    }

    /// Um canal e um worker recebem o MESMO buffer, não uma cópia.
    #[test]
    fn atravessa_sem_copiar() {
        let b = Bytes::new(vec![1, 2, 3]);
        let v = Value::Bytes(b.slice(1, 3).unwrap());
        for got in [
            crate::conc::from_owned(crate::conc::to_owned(&v).unwrap()),
            crate::parallel::from_send(&crate::parallel::to_send(&v).unwrap()),
        ] {
            let Value::Bytes(g) = got else { panic!("{got:?}") };
            assert!(Arc::ptr_eq(&g.buf, &b.buf));
            assert_eq!(&*g, &[2, 3]);
        }
    }

    #[test]
    fn erros_com_codigo() {
        let b = Bytes::new(b"ab".to_vec());
        for (r, code) in [
            (method(&b, "push", &[Value::Int(1)]), "E0542"),
            (method(&b, "contains", &[Value::Int(256)]), "E0534"),
            (method(&b, "contains", &[Value::Nil]), "E0531"),
            (method(&b, "slice", &[Value::Int(2), Value::Int(1)]), "E0546"),
            (method(&b, "hex", &[Value::Nil]), "E0581"),
            (bytes_from(&[Value::Int(3)]), "E0531"),
            (builder_method(&BuilderCell::default(), "push", &[Value::Int(-1)]), "E0534"),
            (builder_method(&BuilderCell::default(), "pop", &[]), "E0542"),
        ] {
            let e = r.unwrap_err();
            assert!(e.starts_with(code), "{code}: {e}");
        }
    }

    #[test]
    fn procura() {
        assert_eq!(find(b"aab", b"ab"), Some(1));
        assert_eq!(find(b"aaa", b"ab"), None);
        assert_eq!(find(b"", b""), Some(0));
        assert_eq!(find(b"ab", b"abc"), None);
    }
}
