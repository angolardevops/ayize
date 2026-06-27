//! Os valores de runtime do interpretador.

use crate::env::Env;
use ayize_parser::ast::Block;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

#[derive(Clone)]
pub enum Value {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(Rc<String>),
    Nil,
    List(Rc<RefCell<Vec<Value>>>),
    /// Conjunto de elementos únicos (por igualdade), ordem de inserção preservada.
    /// Literal `set{...}`; partilhado e mutável (interior mutability).
    Set(Rc<RefCell<Vec<Value>>>),
    /// Tuplo imutável de tamanho fixo: `(a, b, ...)`. Heterogéneo.
    Tuple(Rc<Vec<Value>>),
    /// Mapa de chaves string → valores, com ordem de inserção preservada (como os
    /// objetos JSON). Partilhado e mutável.
    Map(Rc<RefCell<Vec<(String, Value)>>>),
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
    Closure {
        name: Rc<str>,
        params: Vec<String>,
        body: Rc<Block>,
        env: Env,
    },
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
    /// Um canal de concorrência: guarda o **id** no `Scheduler` partilhado. Criado
    /// por `chan()`, usado com `c <- v` (send) e `<- c` (recv).
    Channel(usize),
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

/// Nome legível do tipo de um valor — para mensagens de erro que apontam a causa
/// (ex.: "operação `+` inválida entre inteiro e booleano").
pub fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Int(_) => "integer",
        Value::Float(_) => "float",
        Value::Bool(_) => "boolean",
        Value::Str(_) => "string",
        Value::Nil => "nil",
        Value::List(_) => "list",
        Value::Set(_) => "set",
        Value::Tuple(_) => "tuple",
        Value::Map(_) => "map",
        Value::KwArgs(_) => "kwargs",
        Value::Struct { .. } => "struct",
        Value::Result(..) => "result",
        Value::Closure { .. } => "function",
        Value::Native(_) | Value::NativeFn(_) => "native function",
        Value::NativeClosure(_) => "function",
        Value::Module { .. } => "module",
        Value::Object { .. } => "object",
        Value::Channel(_) => "channel",
        Value::Enum { .. } => "enum",
        Value::EnumCtor { .. } => "enum constructor",
    }
}

/// Representação amigável de um valor (para `print`, ao contrário do `Debug`).
pub fn display(v: &Value) -> String {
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
        Value::Bool(b) => b.to_string(),
        Value::Str(s) => s.to_string(),
        Value::Nil => "nil".to_string(),
        Value::List(xs) => {
            let items: Vec<String> = xs.borrow().iter().map(display).collect();
            format!("[{}]", items.join(", "))
        }
        Value::Tuple(xs) => {
            let items: Vec<String> = xs.iter().map(display).collect();
            format!("({})", items.join(", "))
        }
        Value::Map(m) => {
            let items: Vec<String> = m
                .borrow()
                .iter()
                .map(|(k, v)| format!("{k}: {}", display(v)))
                .collect();
            format!("{{{}}}", items.join(", "))
        }
        Value::KwArgs(_) => "<kwargs>".into(),
        Value::Struct { type_name, fields } => {
            let f = fields.borrow();
            // ordem estável (alfabética) para uma saída determinística.
            let mut keys: Vec<&String> = f.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .iter()
                .map(|k| format!("{k}: {}", display(&f[*k])))
                .collect();
            format!("{type_name} {{ {} }}", parts.join(", "))
        }
        Value::Result(true, v) => format!("Ok({})", display(v)),
        Value::Result(false, v) => format!("Err({})", display(v)),
        Value::Closure { .. } => "<fn>".to_string(),
        Value::Native(_) | Value::NativeFn(_) => "<native>".to_string(),
        // Um callback nativo (trampolim) imprime como uma função (`<fn>`) — espelha o
        // `Display` de uma closure `.az`, que é o que ele representa do lado nativo.
        Value::NativeClosure(_) => "<fn>".to_string(),
        Value::Module { name, .. } => format!("<module {name}>"),
        Value::Set(s) => {
            let items: Vec<String> = s.borrow().iter().map(display).collect();
            format!("set{{{}}}", items.join(", "))
        }
        Value::Object { type_name, .. } => format!("<{type_name}>"),
        Value::Channel(id) => format!("<channel {id}>"),
        Value::Enum { variant, payload, .. } => {
            if payload.is_empty() {
                variant.to_string()
            } else {
                let parts: Vec<String> = payload.iter().map(display).collect();
                format!("{variant}({})", parts.join(", "))
            }
        }
        Value::EnumCtor { variant, .. } => format!("<ctor {variant}>"),
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Value) -> bool {
        use Value::*;
        match (self, other) {
            (Int(a), Int(b)) => a == b,
            (Float(a), Float(b)) => a == b,
            (Bool(a), Bool(b)) => a == b,
            (Str(a), Str(b)) => a == b,
            (Nil, Nil) => true,
            (List(a), List(b)) => *a.borrow() == *b.borrow(),
            (Tuple(a), Tuple(b)) => a == b,
            (Map(a), Map(b)) => *a.borrow() == *b.borrow(),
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
            ) => ta == tb && *fa.borrow() == *fb.borrow(),
            (Result(oa, a), Result(ob, b)) => oa == ob && a == b,
            (Channel(a), Channel(b)) => a == b,
            (
                Enum { enum_name: ea, variant: va, payload: pa },
                Enum { enum_name: eb, variant: vb, payload: pb },
            ) => ea == eb && va == vb && pa == pb,
            // Dois conjuntos são iguais se contêm os mesmos elementos (sem ordem).
            (Set(a), Set(b)) => {
                let (a, b) = (a.borrow(), b.borrow());
                a.len() == b.len() && a.iter().all(|x| b.contains(x))
            }
            _ => false, // closures e nativas nunca são iguais
        }
    }
}

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use Value::*;
        match self {
            Int(n) => write!(f, "Int({n})"),
            Float(x) => write!(f, "Float({x})"),
            Bool(b) => write!(f, "Bool({b})"),
            Str(s) => write!(f, "Str({s:?})"),
            Nil => write!(f, "Nil"),
            List(xs) => write!(f, "List({:?})", xs.borrow()),
            Set(xs) => write!(f, "Set({:?})", xs.borrow()),
            Tuple(xs) => write!(f, "Tuple({xs:?})"),
            Map(m) => write!(f, "Map({:?})", m.borrow()),
            KwArgs(k) => write!(f, "KwArgs({k:?})"),
            Struct { type_name, fields } => write!(f, "Struct({type_name}, {:?})", fields.borrow()),
            Result(true, v) => write!(f, "Ok({v:?})"),
            Result(false, v) => write!(f, "Err({v:?})"),
            Closure { .. } => write!(f, "<closure>"),
            Native(_) | NativeFn(_) => write!(f, "<native>"),
            NativeClosure(_) => write!(f, "<native-closure>"),
            Module { name, .. } => write!(f, "<module {name}>"),
            Object { type_name, .. } => write!(f, "<{type_name}>"),
            Channel(id) => write!(f, "<channel {id}>"),
            Enum { variant, payload, .. } => write!(f, "Enum({variant}, {payload:?})"),
            EnumCtor { variant, .. } => write!(f, "<ctor {variant}>"),
        }
    }
}
