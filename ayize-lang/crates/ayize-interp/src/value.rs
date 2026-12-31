//! Os valores de runtime do interpretador.

use crate::env::Env;
use crate::items::Items;
use ayize_parser::num::NumKind;
use ayize_parser::ast::Block;
use ayize_stdlib::secret::Key;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// Mapa string → valor com **ordem de inserção** (invariante #2, determinismo) e
/// acesso por chave **O(1) médio**.
///
/// PORQUÊ: o `Value::Map` era um `Vec<(String, Value)>` com pesquisa linear — 100k
/// inserções levavam 7,7 s (quadrático; auditoria 2026-12). Aqui as entradas
/// continuam num `Vec` (a ordem que o `display`/JSON/iteração vêem) e um índice
/// `HashMap<chave, posição>` dá o lookup. A superfície imita a do `Vec` (`iter`,
/// `len`, `push`, `remove(pos)`, `into_iter`, …) para a migração ser mecânica;
/// os acessos por chave (`get`/`get_mut`/`insert`/`remove_key`) são os rápidos.
///
/// Invariante: chaves únicas. `push` de uma chave existente SUBSTITUI o valor na
/// posição original (semântica de mapa). `remove` é O(n) (preserva a ordem).
/// `iter_mut` expõe as entradas — quem chama NÃO pode alterar as chaves.
#[derive(Clone, Default)]
pub struct OrderedMap<V> {
    entries: Vec<(String, V)>,
    index: HashMap<String, usize>,
}

impl<V> OrderedMap<V> {
    pub fn new() -> Self {
        OrderedMap { entries: Vec::new(), index: HashMap::new() }
    }
    pub fn with_capacity(n: usize) -> Self {
        OrderedMap { entries: Vec::with_capacity(n), index: HashMap::with_capacity(n) }
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn iter(&self) -> std::slice::Iter<'_, (String, V)> {
        self.entries.iter()
    }
    /// As entradas por ordem; as CHAVES não podem ser alteradas (o índice ficaria errado).
    pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, (String, V)> {
        self.entries.iter_mut()
    }
    pub fn as_slice(&self) -> &[(String, V)] {
        &self.entries
    }
    pub fn first(&self) -> Option<&(String, V)> {
        self.entries.first()
    }
    pub fn last(&self) -> Option<&(String, V)> {
        self.entries.last()
    }
    pub fn get(&self, key: &str) -> Option<&V> {
        self.index.get(key).map(|&i| &self.entries[i].1)
    }
    pub fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        match self.index.get(key) {
            Some(&i) => Some(&mut self.entries[i].1),
            None => None,
        }
    }
    pub fn contains_key(&self, key: &str) -> bool {
        self.index.contains_key(key)
    }
    pub fn position(&self, key: &str) -> Option<usize> {
        self.index.get(key).copied()
    }
    /// Insere ou substitui (mantendo a posição original). Devolve o valor anterior.
    pub fn insert(&mut self, key: String, v: V) -> Option<V> {
        match self.index.get(&key) {
            Some(&i) => Some(std::mem::replace(&mut self.entries[i].1, v)),
            None => {
                self.index.insert(key.clone(), self.entries.len());
                self.entries.push((key, v));
                None
            }
        }
    }
    /// Compatível com `Vec::push`, mas com semântica de mapa (ver o tipo).
    pub fn push(&mut self, (key, v): (String, V)) {
        self.insert(key, v);
    }
    /// Remove a entrada na posição `pos` (O(n): preserva a ordem). Panica fora dos
    /// limites, como `Vec::remove` — quem chama valida a posição.
    pub fn remove(&mut self, pos: usize) -> (String, V) {
        let e = self.entries.remove(pos);
        self.index.remove(&e.0);
        for (i, (k, _)) in self.entries.iter().enumerate().skip(pos) {
            if let Some(slot) = self.index.get_mut(k) {
                *slot = i;
            }
        }
        e
    }
    pub fn remove_key(&mut self, key: &str) -> Option<V> {
        self.position(key).map(|p| self.remove(p).1)
    }
    pub fn clear(&mut self) {
        self.entries.clear();
        self.index.clear();
    }
    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.entries.iter().map(|(k, _)| k)
    }
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.entries.iter().map(|(_, v)| v)
    }
    pub fn into_vec(self) -> Vec<(String, V)> {
        self.entries
    }
}

impl<V> std::ops::Index<usize> for OrderedMap<V> {
    type Output = (String, V);
    /// Entrada na posição `i` (ordem de inserção), como `vec[i]`. Só leitura.
    fn index(&self, i: usize) -> &(String, V) {
        &self.entries[i]
    }
}

impl<V: PartialEq> PartialEq for OrderedMap<V> {
    /// Igualdade ORDENADA (como o `Vec` anterior): mesmas entradas pela mesma ordem.
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
    }
}

impl<V: std::fmt::Debug> std::fmt::Debug for OrderedMap<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.entries.fmt(f)
    }
}

impl<V> FromIterator<(String, V)> for OrderedMap<V> {
    fn from_iter<I: IntoIterator<Item = (String, V)>>(it: I) -> Self {
        let mut m = OrderedMap::new();
        m.extend(it);
        m
    }
}

impl<V> Extend<(String, V)> for OrderedMap<V> {
    fn extend<I: IntoIterator<Item = (String, V)>>(&mut self, it: I) {
        for kv in it {
            self.push(kv);
        }
    }
}

impl<V> From<Vec<(String, V)>> for OrderedMap<V> {
    fn from(v: Vec<(String, V)>) -> Self {
        v.into_iter().collect()
    }
}

impl<V> IntoIterator for OrderedMap<V> {
    type Item = (String, V);
    type IntoIter = std::vec::IntoIter<(String, V)>;
    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

impl<'a, V> IntoIterator for &'a OrderedMap<V> {
    type Item = &'a (String, V);
    type IntoIter = std::slice::Iter<'a, (String, V)>;
    fn into_iter(self) -> Self::IntoIter {
        self.entries.iter()
    }
}

/// Chave HASHÁVEL de um elemento de conjunto. Só os valores IMUTÁVEIS e com
/// igualdade estrutural simples a têm (int/bool/nil/str/bytes/float-não-NaN/tuplo/enum
/// destes); os restantes (listas, mapas, NaN, …) caem num caminho linear.
/// Variantes diferentes nunca são iguais em `Value::eq` (`1 != 1.0`), e o
/// discriminante da chave preserva isso.
#[derive(Clone, PartialEq, Eq, Hash)]
enum SetKey {
    /// O valor, seja qual for o tipo inteiro (`u8(1) == 1`). `i128` porque o `u64` não cabe em 64 bits com sinal.
    Int(i128),
    Bool(bool),
    Nil,
    Str(Rc<String>),
    Bytes(crate::bytes::Bytes),
    /// Bits do float, com `-0.0` normalizado para `0.0` (`-0.0 == 0.0` em IEEE).
    Float(u64),
    /// Só os que têm parte decimal, sem zeros à direita: `5.00` é o inteiro 5.
    Decimal(i128, u32),
    Tuple(Vec<SetKey>),
    Enum(Rc<String>, Rc<String>, Vec<SetKey>),
    Channel(usize),
}

fn set_key(v: &Value) -> Option<SetKey> {
    Some(match v {
        Value::Int(i) => SetKey::Int((*i).into()),
        Value::Num(k, _) if k.is_int() => SetKey::Int(crate::num::as_int(v)?),
        Value::Num(..) => return set_key(&Value::Float(crate::num::as_f64(v)?)),
        Value::Decimal(d) => match d.key() {
            (n, 0) => SetKey::Int(n),
            (m, scale) => SetKey::Decimal(m, scale),
        },
        Value::Bool(b) => SetKey::Bool(*b),
        Value::Nil => SetKey::Nil,
        Value::Str(s) => SetKey::Str(s.clone()),
        Value::Bytes(b) => SetKey::Bytes(b.clone()),
        Value::Float(f) if f.is_nan() => return None,
        Value::Float(f) => SetKey::Float(if *f == 0.0 { 0 } else { f.to_bits() }),
        Value::Tuple(xs) => SetKey::Tuple(xs.iter().map(set_key).collect::<Option<_>>()?),
        Value::Enum { enum_name, variant, payload } => SetKey::Enum(
            enum_name.clone(),
            variant.clone(),
            payload.iter().map(set_key).collect::<Option<_>>()?,
        ),
        Value::Channel(c) => SetKey::Channel(c.id()),
        _ => return None,
    })
}

/// Conjunto com **ordem de inserção** (invariante #2) e pertença **O(1) médio**
/// para os elementos hasháveis (ver `SetKey`). PORQUÊ: era um `Vec` com pesquisa
/// linear — `add` em ciclo era quadrático (auditoria 2026-12, #12). Os elementos
/// não-hasháveis (listas, mapas, NaN, …) continuam a ser comparados por `==`, mas
/// só entre si (nunca são iguais a um hashável).
///
/// Invariante: elementos únicos. `push`/`insert` ignoram duplicados.
#[derive(Clone, Default)]
pub struct OrderedSet {
    items: Vec<Value>,
    index: HashMap<SetKey, usize>,
    /// Posições dos elementos SEM chave (pesquisa linear).
    unkeyed: Vec<usize>,
}

impl OrderedSet {
    pub fn new() -> Self {
        OrderedSet::default()
    }
    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    pub fn iter(&self) -> std::slice::Iter<'_, Value> {
        self.items.iter()
    }
    pub fn as_slice(&self) -> &[Value] {
        &self.items
    }
    pub fn to_vec(&self) -> Vec<Value> {
        self.items.clone()
    }
    pub fn position(&self, v: &Value) -> Option<usize> {
        match set_key(v) {
            Some(k) => self.index.get(&k).copied(),
            None => self.unkeyed.iter().copied().find(|&i| self.items[i] == *v),
        }
    }
    pub fn contains(&self, v: &Value) -> bool {
        self.position(v).is_some()
    }
    /// Acrescenta `v` SEM testar pertença — quem chama garante que está ausente
    /// (ex.: testou com `contains` sob um `borrow()` antes do `borrow_mut()`, para
    /// não comparar um conjunto cíclico consigo próprio com a célula emprestada).
    pub fn push_absent(&mut self, v: Value) {
        let i = self.items.len();
        match set_key(&v) {
            Some(k) => {
                self.index.insert(k, i);
            }
            None => self.unkeyed.push(i),
        }
        self.items.push(v);
    }
    /// Insere se ausente; devolve se inseriu.
    pub fn insert(&mut self, v: Value) -> bool {
        if self.contains(&v) {
            return false;
        }
        self.push_absent(v);
        true
    }
    /// Como `insert`, ignorando o resultado (superfície de `Vec::push`).
    pub fn push(&mut self, v: Value) {
        self.insert(v);
    }
    /// Remove o elemento na posição `pos` (O(n): preserva a ordem e re-indexa).
    pub fn remove(&mut self, pos: usize) -> Value {
        let v = self.items.remove(pos);
        self.reindex();
        v
    }
    pub fn clear(&mut self) {
        self.items.clear();
        self.index.clear();
        self.unkeyed.clear();
    }
    fn reindex(&mut self) {
        self.index.clear();
        self.unkeyed.clear();
        for (i, v) in self.items.iter().enumerate() {
            match set_key(v) {
                Some(k) => {
                    self.index.insert(k, i);
                }
                None => self.unkeyed.push(i),
            }
        }
    }
}

impl FromIterator<Value> for OrderedSet {
    fn from_iter<I: IntoIterator<Item = Value>>(it: I) -> Self {
        let mut s = OrderedSet::new();
        for v in it {
            s.insert(v);
        }
        s
    }
}

impl From<Vec<Value>> for OrderedSet {
    fn from(v: Vec<Value>) -> Self {
        v.into_iter().collect()
    }
}

impl<'a> IntoIterator for &'a OrderedSet {
    type Item = &'a Value;
    type IntoIter = std::slice::Iter<'a, Value>;
    fn into_iter(self) -> Self::IntoIter {
        self.items.iter()
    }
}

impl std::fmt::Debug for OrderedSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.items.fmt(f)
    }
}

/// O que uma [`Value::Closure`] guarda.
pub struct Closure {
    pub name: Rc<str>,
    pub params: std::sync::Arc<[ayize_parser::name::Name]>,
    pub body: std::sync::Arc<Block>,
    pub env: Env,
    /// As anotações a verificar em cada chamada (`None` = nenhuma).
    pub(crate) sig: Option<std::sync::Arc<crate::typing::Sig>>,
    /// O bytecode dela, quando compensa compilá-la (`vm`).
    pub(crate) code: crate::vm::Slot,
}

#[derive(Clone)]
pub enum Value {
    Int(i64),
    Float(f64),
    /// Um número de tamanho fixo (`u8`, `i32`, `f32`…): os bits lêem-se com `crate::num`.
    Num(NumKind, u64),
    /// Um número de base 10 (AEP-0074). Atrás de um `Rc` para o `Value` não crescer.
    Decimal(Rc<ayize_decimal::Decimal>),
    Bool(bool),
    Str(Rc<String>),
    /// Bytes imutáveis, com fatias sem cópia (LE-021). Literal `b"..."`.
    Bytes(crate::bytes::Bytes),
    Nil,
    List(Rc<RefCell<Items>>),
    /// Conjunto de elementos únicos (por igualdade), ordem de inserção preservada.
    /// Literal `set{...}`; partilhado e mutável (interior mutability).
    Set(Rc<RefCell<OrderedSet>>),
    /// Tuplo imutável de tamanho fixo: `(a, b, ...)`. Heterogéneo.
    Tuple(Rc<Vec<Value>>),
    /// Mapa de chaves string → valores, com ordem de inserção preservada (como os
    /// objetos JSON). Partilhado e mutável.
    Map(Rc<RefCell<OrderedMap<Value>>>),
    /// Argumentos nomeados sintetizados por `eval_call_args` — distinto de `Map`
    /// para que `extract_kwargs` não confunda mapas passados pelo utilizador com
    /// o envelope de kwargs gerado internamente. Nunca visível ao código `.az`.
    KwArgs(Rc<Vec<(String, Value)>>),
    /// Instância de um `type` (struct): nome do tipo + campos mutáveis partilhados.
    Struct {
        type_name: Rc<String>,
        fields: Rc<RefCell<HashMap<String, Value>>>,
    },
    /// Um `Result`: `true` = `Ok(v)`, `false` = `Err(v)`. Erros como VALORES
    /// (estilo Rust); o operador `?` desempacota `Ok` e propaga `Err`.
    Result(bool, Rc<Value>),
    /// Uma closure: a função + o environment onde foi definida (captura). O `name`
    /// é o nome da função/método de origem — usado para os tracebacks de runtime.
    ///
    /// Partilhada: chamar uma função começa por ler a variável dela, e copiar aqui os quatro campos
    /// (com a lista de parâmetros) custava mais do que a chamada (LE-016).
    Closure(Rc<Closure>),
    /// Função nativa (implementada em Rust): print, len, ...
    Native(fn(&[Value]) -> Value),
    /// Função nativa **falível** de um módulo da stdlib — pode devolver um erro
    /// (ex.: argumentos do tipo errado, parse inválido).
    NativeFn(fn(&[Value]) -> Result<Value, String>),
    /// Uma closure **nativa com captura** (AEP-0022 Fase 3): um callback do backend
    /// compilado (uma `AyClosure` nativa: `fn_ptr` + ambiente) embrulhado como um
    /// `Value` chamável pelo interpretador. Ao contrário de `Native`/`NativeFn` (que
    /// são `fn`s puros, sem captura), carrega estado capturado num `dyn Fn` boxado —
    /// é o trampolim que deixa uma função da stdlib interpretada chamar de volta o
    /// código nativo. Criada na ponte (`ayize-rt-std`); chamada por `eval::call`.
    NativeClosure(Rc<NativeClosure>),
    /// Um módulo da stdlib importado (`import log`) — um namespace de funções
    /// nativas acessíveis por `log.info(...)`.
    Module {
        name: Rc<String>,
        items: Rc<HashMap<String, Value>>,
    },
    /// Um objeto **opaco** da stdlib (ex.: `Duration`, `Stopwatch`) — guarda um
    /// valor Rust qualquer com um rótulo de tipo; os métodos de instância
    /// (`dt.millis()`) são despachados pela ponte (`modules::call_method`).
    Object {
        type_name: Rc<String>,
        data: Rc<dyn std::any::Any>,
    },
    /// Um canal de concorrência: um handle **contado** ([`ChanRef`]) para o id no
    /// `Scheduler` partilhado — o slot é reciclado quando o último handle morre.
    /// Criado por `chan()`, usado com `c <- v` (send) e `<- c` (recv).
    Channel(crate::sched::ChanRef),
    /// Um valor de um `enum` (tipo-soma): a variante + os seus campos.
    Enum {
        enum_name: Rc<String>,
        variant: Rc<String>,
        payload: Rc<Vec<Value>>,
    },
    /// Um construtor de variante com campos (`Circle`) — chamável: `Circle(2.0)`.
    /// As variantes nulárias (`Empty`) resolvem diretamente para `Value::Enum`.
    EnumCtor {
        enum_name: Rc<String>,
        variant: Rc<String>,
        arity: usize,
    },
}

/// Um struct ou um enum do código compilado, dentro de um [`Value::Object`]. O interpretador não lhe vê
/// os campos: um método como o `map` só o guarda, o entrega à função ou o compara.
pub struct NativeCell(pub Box<dyn NativeValue>);

/// O que a ponte (`ayize-rt-std`) sabe fazer com uma [`NativeCell`].
pub trait NativeValue: std::any::Any {
    /// O `==` da linguagem.
    fn same(&self, other: &dyn NativeValue) -> bool;
    fn as_any(&self) -> &dyn std::any::Any;
}

/// O conteúdo de uma [`Value::NativeClosure`]: um callback chamável que carrega estado
/// capturado (o trampolim para o código nativo, AEP-0022 Fase 3). A função interior
/// marshala os args `Value → AyValue`, chama o `fn_ptr` nativo com o ambiente capturado,
/// e marshala o resultado de volta. Vive fora do `ayize-rt` (só um `dyn Fn`), por isso o
/// `ayize-interp` não ganha nenhuma dependência do runtime nativo.
pub struct NativeClosure {
    /// O thunk: recebe os `Value` args e despacha pela aridade real (1 para `map`/`filter`/…;
    /// 2 para `reduce`) para o `fn_ptr` nativo, devolvendo o `Value` resultado (ou um `Err` com a
    /// mensagem/código). Fecha sobre o `fn_ptr` + ambiente nativos. É o caminho de chamada
    /// SAME-THREAD (HOFs de lista, `retry`) — inalterado.
    pub thunk: Box<NativeClosureThunk>,
    /// O endereço da função içada (lambda-lifted) — `0` se a closure NÃO é *snapshotável* para
    /// outra thread (ex.: a do interpretador da MIR, que não tem `fn_ptr` nativo). Quando `!= 0`,
    /// a closure pode atravessar a fronteira de threads (`parallel.*`): em vez de partilhar o
    /// ambiente nativo (refcount NÃO-atómico), cada worker recebe uma CÓPIA das `captures` e
    /// reconstrói o ambiente nativo localmente (via o despachador registado), por-chamada.
    pub fn_ptr: usize,
    /// As capturas (variáveis livres) já marshaladas para `Value` (deep-copyáveis/`Send`-snapshot
    /// via `to_send`). Vazio se não houver capturas. Só usado no caminho de envio (`parallel.*`);
    /// o caminho same-thread usa o `thunk`. Preenchido pela ponte (`ayize-rt-std`).
    pub captures: Vec<Value>,
    /// A aridade DECLARADA da lambda içada (`-1` se a célula não a fixou). Imprescindível no
    /// caminho de ENVIO (`parallel.*`): a worker reconstrói a chamada a partir do `fn_ptr` (que
    /// despacha pela ABI escolhida por `args.len()`), por isso TEM de revalidar a aridade antes
    /// de invocar — senão uma lambda de aridade ≠ a esperada lê um parâmetro não passado (UB /
    /// null-deref), exatamente o que o `thunk` same-thread já evita. Ver `ayize_rt_closure_arity`.
    pub arity: i64,
    /// Os `Value`s que o `thunk` prende (`func.compose`/`partial`), partilhados com ele por este
    /// mesmo `Rc`: exactamente DOIS donos, este campo e o thunk. É assim que o colector de ciclos
    /// ([`crate::gc`]) vê através de um `dyn Fn`. `None` se o thunk não prende nenhum ou se o que
    /// prende é opaco (o ambiente nativo do AOT).
    pub held: Option<Rc<Vec<Value>>>,
}

/// O tipo do thunk de um [`NativeClosure`]: um `Fn` que mapeia os `Value` args para um `Value`
/// resultado (ou `Err`). Alias para legibilidade (e para satisfazer `clippy::type_complexity`).
pub type NativeClosureThunk = dyn Fn(&[Value]) -> Result<Value, String>;

/// A assinatura do despachador nativo: chama a função içada `fn_ptr` com as `captures`
/// (reconstruídas num ambiente nativo THREAD-LOCAL) e os `args`, devolvendo o `Value` resultado.
/// É instalado UMA vez pela ponte (`ayize-rt-std`, que conhece o ABI nativo) via
/// [`set_native_dispatch`] — assim o `ayize-interp` reconstrói um `NativeClosure` numa worker
/// (em `from_send`) sem ganhar dependência do `ayize-rt`.
pub type NativeDispatch = fn(usize, &[Value], &[Value]) -> Result<Value, String>;

static NATIVE_DISPATCH: std::sync::OnceLock<NativeDispatch> = std::sync::OnceLock::new();

/// Instala o despachador nativo (idempotente — a 1.ª chamada vence). Chamado pela ponte
/// (`ayize-rt-std`) quando constrói o primeiro `NativeClosure`.
pub fn set_native_dispatch(f: NativeDispatch) {
    let _ = NATIVE_DISPATCH.set(f);
}

/// Chama a função içada `fn_ptr` com `captures` + `args` pelo despachador registado. Usado por
/// `from_send` para reconstruir a chamada de um `NativeClosure` numa worker thread. Se o
/// despachador não estiver registado (não devia, se há um `NativeClosure`), devolve `Err`.
pub fn call_native_dispatch(fn_ptr: usize, captures: &[Value], args: &[Value]) -> Result<Value, String> {
    match NATIVE_DISPATCH.get() {
        Some(f) => f(fn_ptr, captures, args),
        None => Err("native dispatch not registered".to_string()),
    }
}

impl Value {
    /// Uma lista nova.
    pub fn list(xs: Vec<Value>) -> Value {
        Value::List(Rc::new(RefCell::new(xs.into())))
    }
}

/// O tipo da biblioteca cujos métodos `v` tem, como `ayize_parser::stdlib` o nomeia.
pub(crate) fn methods_of(v: &Value) -> Option<&str> {
    Some(match v {
        Value::List(_) => "list",
        Value::Set(_) => "set",
        Value::Map(_) => "map",
        Value::Str(_) => "string",
        Value::Tuple(_) => "tuple",
        Value::Bytes(_) => "bytes",
        Value::Result(..) => "Result",
        Value::Decimal(_) => "decimal",
        Value::Float(_) | Value::Num(NumKind::F32, _) => "float",
        Value::Object { type_name, .. } => type_name,
        _ => return None,
    })
}

/// Como [`type_name`], com o nome do próprio objecto (`Column`, `Frame`) em vez de `object`.
pub(crate) fn kind_name(v: &Value) -> &str {
    match v {
        Value::Object { type_name, .. } => type_name,
        v => type_name(v),
    }
}

/// Nome legível do tipo de um valor — para mensagens de erro que apontam a causa
/// (ex.: "operação `+` inválida entre inteiro e booleano").
pub fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Int(_) => "integer",
        Value::Float(_) => "float",
        Value::Num(k, _) => k.name(),
        Value::Decimal(_) => "decimal",
        Value::Bool(_) => "boolean",
        Value::Str(_) => "string",
        Value::Bytes(_) => "bytes",
        Value::Nil => "nil",
        Value::List(_) => "list",
        Value::Set(_) => "set",
        Value::Tuple(_) => "tuple",
        Value::Map(_) => "map",
        Value::KwArgs(_) => "kwargs",
        Value::Struct { .. } => "struct",
        Value::Result(..) => "result",
        Value::Closure(_) => "function",
        Value::Native(_) | Value::NativeFn(_) => "native function",
        Value::NativeClosure(_) => "function",
        Value::Module { .. } if crate::num::callable(v).is_some() => "type",
        Value::Module { .. } => "module",
        Value::Object { .. } => "object",
        Value::Channel(_) => "channel",
        Value::Enum { .. } => "enum",
        Value::EnumCtor { .. } => "enum constructor",
    }
}

/// Representação amigável de um valor (para `print`, ao contrário do `Debug`). Um `Frame` ou uma
/// `Column` são uma tabela; dentro de outro valor, uma linha (ver [`display_nested`]).
pub fn display(v: &Value) -> String {
    if let Value::Object { data, .. } = v {
        if let Some(t) = crate::modules::table_text(data) {
            return t;
        }
    }
    display_nested(v)
}

/// A representação de um valor dentro de uma lista, de um mapa…: numa só linha.
pub fn display_nested(v: &Value) -> String {
    display_guarded(v, &mut Vec::new(), false)
}

/// A forma de depuração de `"${x:?}"`: como o [`display`], mas com as strings entre aspas,
/// também dentro de listas, mapas e structs (`["a", "b"]` não se confunde com `[a, b]`).
pub fn debug_display(v: &Value) -> String {
    display_guarded(v, &mut Vec::new(), true)
}

/// `"${v:spec}"` (AEP-0048, §1). O erro é o de um formato que não serve para o valor.
pub fn format_with(v: &Value, spec: &ayize_parser::fmtspec::FormatSpec) -> Result<String, String> {
    use ayize_parser::fmtspec::Arg;
    let arg = match v {
        Value::Int(n) => Arg::Int(i128::from(*n)),
        Value::Float(x) => Arg::Float(*x),
        Value::Str(s) => Arg::Str(s),
        Value::Num(..) => match (crate::num::as_int(v), crate::num::as_f64(v)) {
            (Some(n), _) => Arg::Int(n),
            // um `f32` formata-se pelo texto mais curto (`0.1`), como no `print`
            (None, Some(x)) => Arg::Float(crate::num::shortest(x as f32)),
            (None, None) => Arg::Other { display: display(v), debug: debug_display(v), kind: type_name(v) },
        },
        other => Arg::Other { display: display(other), debug: debug_display(other), kind: type_name(other) },
    };
    spec.apply(&arg)
}

/// Limite de profundidade de contentores no `display` — protege a stack de Rust contra
/// aninhamento patológico (não-cíclico) construído em ciclo; ciclos verdadeiros são
/// detetados por identidade (`<cycle>`), muito antes deste limite.
const MAX_DISPLAY_DEPTH: usize = 256;

/// `display` com deteção de CICLOS por identidade de `Rc`: um contentor partilhado
/// (list/set/map/struct) que já está a ser impresso nesta cadeia imprime `<cycle>` em
/// vez de recursar sem fim — `xs.push(xs)` seguido de `print(xs)` abortava o processo
/// inteiro por stack overflow (o guard de profundidade do `call` não cobre isto).
fn display_guarded(v: &Value, seen: &mut Vec<*const ()>, dbg: bool) -> String {
    // Entra no contentor só se ainda não estiver na cadeia atual; devolve None em ciclo.
    fn enter(seen: &mut Vec<*const ()>, ptr: *const ()) -> Option<()> {
        if seen.contains(&ptr) {
            return None;
        }
        seen.push(ptr);
        Some(())
    }
    if seen.len() >= MAX_DISPLAY_DEPTH {
        return "…".to_string();
    }
    match v {
        Value::Int(n) => n.to_string(),
        // Floats com valor inteiro mostram `.0` (ex.: `2.0`, não `2`) para serem
        // distinguíveis de inteiros — o dtype importa em trabalho numérico/ML.
        Value::Float(x) => {
            if x.is_finite() && x.fract() == 0.0 {
                format!("{x:.1}")
            } else {
                x.to_string()
            }
        }
        Value::Num(k, bits) => crate::num::text(*k, *bits),
        Value::Decimal(d) => d.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Str(s) if dbg => ayize_parser::fmtspec::quote(s),
        Value::Str(s) => s.to_string(),
        Value::Bytes(b) => b.to_string(),
        Value::Nil => "nil".to_string(),
        Value::List(xs) => {
            let Some(()) = enter(seen, Rc::as_ptr(xs) as *const ()) else {
                return "<cycle>".to_string();
            };
            let items: Vec<String> = xs.borrow().iter().map(|x| display_guarded(x, seen, dbg)).collect();
            seen.pop();
            format!("[{}]", items.join(", "))
        }
        Value::Tuple(xs) => {
            let items: Vec<String> = xs.iter().map(|x| display_guarded(x, seen, dbg)).collect();
            format!("({})", items.join(", "))
        }
        Value::Map(m) => {
            let Some(()) = enter(seen, Rc::as_ptr(m) as *const ()) else {
                return "<cycle>".to_string();
            };
            let items: Vec<String> = m
                .borrow()
                .iter()
                .map(|(k, v)| {
                    let k = if dbg { ayize_parser::fmtspec::quote(&k.to_string()) } else { k.to_string() };
                    format!("{k}: {}", display_guarded(v, seen, dbg))
                })
                .collect();
            seen.pop();
            format!("{{{}}}", items.join(", "))
        }
        Value::KwArgs(_) => "<kwargs>".into(),
        Value::Struct { type_name, fields } => {
            let Some(()) = enter(seen, Rc::as_ptr(fields) as *const ()) else {
                return "<cycle>".to_string();
            };
            let f = fields.borrow();
            if crate::crossing::is_moved(&f) {
                seen.pop();
                return format!("{type_name} <moved to another task>");
            }
            // ordem estável (alfabética) para uma saída determinística.
            let mut keys: Vec<&String> = f.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .iter()
                .map(|k| format!("{k}: {}", display_guarded(&f[*k], seen, dbg)))
                .collect();
            drop(f);
            seen.pop();
            format!("{} {{ {} }}", crate::typing::shown(type_name), parts.join(", "))
        }
        Value::Result(true, v) => format!("Ok({})", display_guarded(v, seen, dbg)),
        Value::Result(false, v) => format!("Err({})", display_guarded(v, seen, dbg)),
        Value::Closure(_) => "<fn>".to_string(),
        Value::Native(_) | Value::NativeFn(_) => "<native>".to_string(),
        // Um callback nativo (trampolim) imprime como uma função (`<fn>`) — espelha o
        // `Display` de uma closure `.az`, que é o que ele representa do lado nativo.
        Value::NativeClosure(_) => "<fn>".to_string(),
        Value::Module { name, .. } if crate::num::callable(v).is_some() => format!("<type {name}>"),
        Value::Module { name, .. } => format!("<module {name}>"),
        Value::Set(s) => {
            let Some(()) = enter(seen, Rc::as_ptr(s) as *const ()) else {
                return "<cycle>".to_string();
            };
            let items: Vec<String> = s.borrow().iter().map(|x| display_guarded(x, seen, dbg)).collect();
            seen.pop();
            format!("set{{{}}}", items.join(", "))
        }
        Value::Object { type_name, data } if type_name.as_str() == "Deque" => {
            let Some(d) = data.downcast_ref::<crate::ds::DequeCell>() else {
                return "<Deque>".to_string();
            };
            let Some(()) = enter(seen, Rc::as_ptr(data) as *const ()) else {
                return "<cycle>".to_string();
            };
            let items: Vec<String> = crate::ds::deque_items(d).iter().map(|x| display_guarded(x, seen, dbg)).collect();
            seen.pop();
            format!("deque([{}])", items.join(", "))
        }
        Value::Object { type_name, data } if type_name.as_str() == "Heap" => match data.downcast_ref::<crate::ds::HeapCell>() {
            Some(h) => crate::ds::heap_display(h),
            None => "<Heap>".to_string(),
        },
        Value::Object { type_name, data } => {
            match crate::modules::timestamp(v) {
                Some(t) => ayize_stdlib::datetime::rfc3339(t.0),
                None => crate::modules::table_summary(data).unwrap_or_else(|| format!("<{type_name}>")),
            }
        }
        Value::Channel(c) => format!("<channel {}>", c.id()),
        Value::Enum { variant, payload, .. } => {
            if payload.is_empty() {
                variant.to_string()
            } else {
                let parts: Vec<String> = payload.iter().map(|x| display_guarded(x, seen, dbg)).collect();
                format!("{variant}({})", parts.join(", "))
            }
        }
        Value::EnumCtor { variant, .. } => format!("<ctor {variant}>"),
    }
}

// A igualdade estrutural sobre contentores PARTILHADOS (list/map/set/struct) tem de
// terminar mesmo com CICLOS (`xs.push(xs); xs == xs`): (1) o mesmo `Rc` é trivialmente
// igual a si próprio (fast path, sem recursão); (2) um par de contentores distintos já
// em comparação nesta cadeia é assumido igual (igualdade coindutiva/bisimulação — a
// resposta correta para estruturas cíclicas, e o que impede a recursão infinita).
thread_local! {
    static EQ_IN_PROGRESS: RefCell<Vec<(*const (), *const ())>> = const { RefCell::new(Vec::new()) };
}

/// Compara dois contentores `Rc`-partilhados com o guarda de ciclos descrito acima.
fn eq_shared<T: ?Sized>(a: &Rc<T>, b: &Rc<T>, cmp: impl FnOnce() -> bool) -> bool {
    let (pa, pb) = (Rc::as_ptr(a) as *const (), Rc::as_ptr(b) as *const ());
    if std::ptr::eq(pa, pb) {
        return true;
    }
    let cycling = EQ_IN_PROGRESS.with(|s| {
        let mut s = s.borrow_mut();
        if s.contains(&(pa, pb)) {
            true
        } else {
            s.push((pa, pb));
            false
        }
    });
    if cycling {
        return true;
    }
    // Pop via guarda RAII: se `cmp` entrar em pânico e o pânico for apanhado
    // (workers do parallel, FinishGuard do scheduler), um par obsoleto ficaria no
    // memo thread-local e uma comparação futura de contentores realocados nos
    // mesmos endereços devolveria `true` em silêncio — o pior tipo de falha.
    struct PopOnDrop;
    impl Drop for PopOnDrop {
        fn drop(&mut self) {
            EQ_IN_PROGRESS.with(|s| {
                s.borrow_mut().pop();
            });
        }
    }
    let _pop = PopOnDrop;
    cmp()
}

impl PartialEq for Value {
    fn eq(&self, other: &Value) -> bool {
        use Value::*;
        match (self, other) {
            (Int(a), Int(b)) => a == b,
            (Float(a), Float(b)) => a == b,
            (Num(..), Int(_) | Float(_) | Num(..)) | (Int(_) | Float(_), Num(..)) => crate::num::same(self, other),
            (Decimal(_), Decimal(_) | Int(_) | Num(..)) | (Int(_) | Num(..), Decimal(_)) => {
                crate::decimal::cmp(self, other) == Some(std::cmp::Ordering::Equal)
            }
            (Bool(a), Bool(b)) => a == b,
            (Str(a), Str(b)) => a == b,
            (Bytes(a), Bytes(b)) => a == b,
            (Nil, Nil) => true,
            (List(a), List(b)) => eq_shared(a, b, || *a.borrow() == *b.borrow()),
            (Tuple(a), Tuple(b)) => a == b,
            (Map(a), Map(b)) => eq_shared(a, b, || *a.borrow() == *b.borrow()),
            (KwArgs(a), KwArgs(b)) => a == b,
            (
                Struct {
                    type_name: ta,
                    fields: fa,
                },
                Struct {
                    type_name: tb,
                    fields: fb,
                },
            ) => ta == tb && eq_shared(fa, fb, || *fa.borrow() == *fb.borrow()),
            (Result(oa, a), Result(ob, b)) => oa == ob && a == b,
            (Channel(a), Channel(b)) => a == b,
            (
                Enum { enum_name: ea, variant: va, payload: pa },
                Enum { enum_name: eb, variant: vb, payload: pb },
            ) => ea == eb && va == vb && pa == pb,
            // Dois conjuntos são iguais se contêm os mesmos elementos (sem ordem).
            (Set(a), Set(b)) => eq_shared(a, b, || {
                let (a, b) = (a.borrow(), b.borrow());
                a.len() == b.len() && a.iter().all(|x| b.contains(x))
            }),
            // Dois `Timestamp` do mesmo instante, as chaves públicas do `crypto` e os structs do código
            // compilado; os outros objectos nunca são iguais.
            (Object { data: a, .. }, Object { data: b, .. }) => {
                let t = crate::modules::timestamp;
                (t(self).is_some() && t(self) == t(other))
                    || a.downcast_ref::<Key>().is_some_and(|a| b.downcast_ref::<Key>() == Some(a))
                    || matches!((a.downcast_ref(), b.downcast_ref()), (Some(NativeCell(a)), Some(NativeCell(b))) if a.same(b.as_ref()))
            }
            _ => false, // closures e nativas nunca são iguais
        }
    }
}

// O `Debug` recursa pelos mesmos contentores partilhados que o `display` — precisa do
// mesmo teto: um valor cíclico em `{:?}` (mensagens de erro, logs) abortaria o processo.
thread_local! {
    static DEBUG_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use Value::*;
        let depth = DEBUG_DEPTH.with(|d| d.get());
        if depth >= MAX_DISPLAY_DEPTH {
            return write!(f, "…");
        }
        DEBUG_DEPTH.with(|d| d.set(depth + 1));
        // Guarda RAII: repõe a profundidade mesmo se um write! sair com Err.
        struct Restore(usize);
        impl Drop for Restore {
            fn drop(&mut self) {
                DEBUG_DEPTH.with(|d| d.set(self.0));
            }
        }
        let _restore = Restore(depth);
        match self {
            Int(n) => write!(f, "Int({n})"),
            Float(x) => write!(f, "Float({x})"),
            Num(k, bits) => write!(f, "{}({})", k.name(), crate::num::text(*k, *bits)),
            Decimal(d) => write!(f, "Decimal({d})"),
            Bool(b) => write!(f, "Bool({b})"),
            Str(s) => write!(f, "Str({s:?})"),
            Bytes(b) => write!(f, "Bytes({b})"),
            Nil => write!(f, "Nil"),
            List(xs) => write!(f, "List({:?})", xs.borrow()),
            Set(xs) => write!(f, "Set({:?})", xs.borrow()),
            Tuple(xs) => write!(f, "Tuple({xs:?})"),
            Map(m) => write!(f, "Map({:?})", m.borrow()),
            KwArgs(k) => write!(f, "KwArgs({k:?})"),
            Struct { type_name, fields } => write!(f, "Struct({}, {:?})", crate::typing::shown(type_name), fields.borrow()),
            Result(true, v) => write!(f, "Ok({v:?})"),
            Result(false, v) => write!(f, "Err({v:?})"),
            Closure(_) => write!(f, "<closure>"),
            Native(_) | NativeFn(_) => write!(f, "<native>"),
            NativeClosure(_) => write!(f, "<native-closure>"),
            Module { name, .. } => write!(f, "<module {name}>"),
            Object { type_name, .. } => write!(f, "<{type_name}>"),
            Channel(c) => write!(f, "<channel {}>", c.id()),
            Enum { variant, payload, .. } => write!(f, "Enum({variant}, {payload:?})"),
            EnumCtor { variant, .. } => write!(f, "<ctor {variant}>"),
        }
    }
}

#[cfg(test)]
mod cycle_tests {
    use super::*;

    fn lista(vals: Vec<Value>) -> Value {
        Value::list(vals)
    }

    #[test]
    fn um_valor_nao_cresce() {
        // A etiqueta e três `Rc` (um enum), como antes dos números de tamanho fixo (AEP-0043, F2).
        assert_eq!(std::mem::size_of::<Value>(), 32);
    }

    #[test]
    fn display_de_lista_ciclica_termina_com_marcador() {
        // `let xs = [1]  xs.push(xs)  print(xs)` — abortava o processo (stack overflow).
        let xs = lista(vec![Value::Int(1)]);
        if let Value::List(cell) = &xs {
            cell.borrow_mut().push(xs.clone());
        }
        assert_eq!(display(&xs), "[1, <cycle>]");
    }

    #[test]
    fn igualdade_de_valores_ciclicos_termina() {
        // Mesmo Rc: trivialmente igual (fast path, sem recursão).
        let xs = lista(vec![Value::Int(1)]);
        if let Value::List(cell) = &xs {
            cell.borrow_mut().push(xs.clone());
        }
        assert!(xs == xs.clone());
        // Dois cíclicos DISTINTOS mas bisimilares: iguais (igualdade coindutiva).
        let a = lista(vec![Value::Int(1)]);
        if let Value::List(cell) = &a {
            let inner = a.clone();
            cell.borrow_mut().push(inner);
        }
        let b = lista(vec![Value::Int(1)]);
        if let Value::List(cell) = &b {
            let inner = b.clone();
            cell.borrow_mut().push(inner);
        }
        assert!(a == b);
        // E um par cíclico com conteúdo diferente é DIFERENTE.
        let c = lista(vec![Value::Int(2)]);
        if let Value::List(cell) = &c {
            let inner = c.clone();
            cell.borrow_mut().push(inner);
        }
        assert!(a != c);
    }

    #[test]
    fn debug_de_valor_ciclico_termina() {
        let xs = lista(vec![Value::Int(1)]);
        if let Value::List(cell) = &xs {
            cell.borrow_mut().push(xs.clone());
        }
        let s = format!("{xs:?}");
        assert!(s.contains('…'), "Debug cíclico deve truncar: {}", &s[..40.min(s.len())]);
    }

    #[test]
    fn display_de_mapa_e_struct_ciclicos_termina() {
        let m = Value::Map(Rc::new(RefCell::new(vec![("k".to_string(), Value::Int(1))].into())));
        if let Value::Map(cell) = &m {
            let inner = m.clone();
            cell.borrow_mut().push(("self".to_string(), inner));
        }
        assert_eq!(display(&m), "{k: 1, self: <cycle>}");
    }

    #[test]
    fn ordered_map_ordem_e_lookup() {
        let mut m: OrderedMap<i32> = OrderedMap::new();
        m.insert("b".into(), 1);
        m.insert("a".into(), 2);
        assert_eq!(m.insert("b".into(), 3), Some(1)); // substitui, mantém a posição
        m.push(("c".into(), 4));
        assert_eq!(m.keys().cloned().collect::<Vec<_>>(), ["b", "a", "c"]);
        assert_eq!(m.remove_key("b"), Some(3));
        assert_eq!(m.get("c"), Some(&4)); // o índice foi re-calculado após o remove
        assert_eq!(m.position("c"), Some(1));
        m.insert("b".into(), 5);
        assert_eq!(m.keys().cloned().collect::<Vec<_>>(), ["a", "c", "b"]);
        assert_eq!(m[2], ("b".to_string(), 5));
        let n: OrderedMap<i32> = vec![("x".to_string(), 1), ("x".to_string(), 2)].into();
        assert_eq!(n.len(), 1);
        assert_eq!(n.get("x"), Some(&2));
    }

    #[test]
    fn ordered_set_igualdade_de_valor() {
        let mut s = OrderedSet::new();
        assert!(s.insert(Value::Int(1)));
        assert!(s.insert(Value::Float(1.0))); // 1 != 1.0 (variantes diferentes)
        assert!(s.insert(Value::Float(-0.0)));
        assert!(!s.insert(Value::Float(0.0))); // -0.0 == 0.0
        assert!(s.insert(Value::Float(f64::NAN)));
        assert!(s.insert(Value::Float(f64::NAN))); // NaN != NaN (como antes)
        let l = || Value::list(vec![Value::Int(1)]);
        assert!(s.insert(l()));
        assert!(!s.insert(l())); // listas por conteúdo (caminho linear)
        let t = Value::Tuple(Rc::new(vec![Value::Str(Rc::new("a".into())), Value::Int(2)]));
        assert!(s.insert(t.clone()));
        assert!(!s.insert(t.clone()));
        let p = s.position(&Value::Float(1.0)).unwrap();
        s.remove(p);
        assert!(!s.contains(&Value::Float(1.0)));
        assert!(s.contains(&t) && s.contains(&l()) && s.contains(&Value::Int(1)));
        assert_eq!(s.len(), 6);
    }
}
