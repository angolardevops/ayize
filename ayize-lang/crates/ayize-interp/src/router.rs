//! `http.router()` (AEP-0050, F2): encaminhar um pedido pelo método e pelo caminho.
//!
//! PORQUÊ a precedência por especificidade e não pela ordem de registo: dois serviços com
//! as mesmas rotas, registadas por outra ordem, têm de encaminhar igual (invariante 2). Um
//! segmento literal ganha a um `:param`, e um `:param` a um `*resto`, da esquerda para a
//! direita. Dois padrões que casariam com os mesmos caminhos no mesmo método são um erro
//! no registo (E0562), e não uma escolha silenciosa.
//!
//! PORQUÊ cada rota guarda o handler duas vezes, como valor e como nome: no `http.serve`
//! concorrente, cada ligação corre numa tarefa com o seu próprio env, e uma closure (`Rc`)
//! não atravessa tarefas. O que atravessa é a tabela com os NOMES das funções de topo
//! ([`SendTable`]), que a tarefa resolve no seu env, como o `http.serve` já faz com um
//! handler simples. O `http.dispatch` e o serve sequencial usam os valores.

use crate::codes::{err, Code};
use crate::env::Env;
use crate::value::{type_name, OrderedMap, Value};
use std::cell::RefCell;
use std::rc::Rc;

/// O tipo do objecto `.az`.
pub(crate) const TYPE: &str = "Router";

/// Os métodos HTTP que um router regista com um método próprio (`r.get`, …).
const METHODS: &[(&str, &str)] =
    &[("get", "GET"), ("post", "POST"), ("put", "PUT"), ("patch", "PATCH"), ("delete", "DELETE"), ("options", "OPTIONS")];

/// Um handler ou um middleware: o valor chamável e, se for uma função de topo do programa,
/// o nome com que uma outra tarefa o encontra.
#[derive(Clone)]
struct Handler {
    value: Value,
    name: Option<String>,
}

impl Handler {
    fn from_value(v: &Value, what: &str) -> Result<Handler, String> {
        match v {
            Value::Closure(c) => {
                let name = crate::conc::is_top_level_fn(&c.name, &c.body).then(|| c.name.to_string());
                Ok(Handler { value: v.clone(), name })
            }
            Value::NativeClosure(_) | Value::NativeFn(_) | Value::Native(_) => Ok(Handler { value: v.clone(), name: None }),
            other => Err(err(Code::E0531, format!("{what} must be a function, got {}", type_name(other)))),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Seg {
    Lit(String),
    Param(String),
    Rest(String),
}

impl Seg {
    /// A especificidade: menor ganha.
    fn rank(&self) -> u8 {
        match self {
            Seg::Lit(_) => 0,
            Seg::Param(_) => 1,
            Seg::Rest(_) => 2,
        }
    }
}

#[derive(Clone)]
struct Pattern {
    text: String,
    segs: Vec<Seg>,
}

/// `"/users/:id"` → segmentos. Um padrão começa por `/`; `:nome` e `*nome` precisam de um
/// nome; `*nome` só no fim; um nome de parâmetro não se repete.
fn parse_pattern(text: &str) -> Result<Pattern, String> {
    let bad = |why: &str| err(Code::E0562, format!("route pattern `{text}`: {why}"));
    let rest = text.strip_prefix('/').ok_or_else(|| bad("it must start with `/`"))?;
    let mut segs = Vec::new();
    let parts: Vec<&str> = rest.split('/').collect();
    for (i, p) in parts.iter().enumerate() {
        let seg = if let Some(n) = p.strip_prefix(':') {
            Seg::Param(n.to_string())
        } else if let Some(n) = p.strip_prefix('*') {
            if i + 1 != parts.len() {
                return Err(bad(&format!("`*{n}` takes the rest of the path, so it must be the last segment")));
            }
            Seg::Rest(n.to_string())
        } else {
            Seg::Lit(p.to_string())
        };
        if let Seg::Param(n) | Seg::Rest(n) = &seg {
            let ident = n.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_')
                && n.chars().all(|c| c.is_alphanumeric() || c == '_');
            if !ident {
                return Err(bad(&format!("`{p}` needs a name, like `:id` or `*path`")));
            }
            if segs.iter().any(|s| matches!(s, Seg::Param(m) | Seg::Rest(m) if m == n)) {
                return Err(bad(&format!("the parameter `{n}` appears twice")));
            }
        }
        segs.push(seg);
    }
    Ok(Pattern { text: text.to_string(), segs })
}

/// Se dois padrões casam exactamente com os mesmos caminhos: a mesma sequência de tipos de
/// segmento, com os mesmos literais. Só os nomes dos parâmetros podem diferir.
fn same_paths(a: &Pattern, b: &Pattern) -> bool {
    a.segs.len() == b.segs.len()
        && a.segs.iter().zip(&b.segs).all(|(x, y)| match (x, y) {
            (Seg::Lit(p), Seg::Lit(q)) => p == q,
            _ => x.rank() == y.rank(),
        })
}

/// Junta um prefixo de `mount` (`/api`) a um padrão (`/users/:id`). O padrão `/` dá o prefixo.
fn join(prefix: &str, p: &Pattern) -> Result<Pattern, String> {
    if p.text == "/" {
        return parse_pattern(prefix);
    }
    parse_pattern(&format!("{prefix}{}", p.text))
}

struct Route {
    method: String,
    pattern: Pattern,
    handler: Handler,
}

/// O estado de um `Router` `.az` (mutável: `r.get(...)` acrescenta).
#[derive(Default)]
pub(crate) struct RouterState {
    routes: Vec<Route>,
    middleware: Vec<Handler>,
    /// `(prefixo, router montado)`: o valor do router, para os registos que ele receber
    /// depois do `mount` também contarem.
    mounts: Vec<(String, Value)>,
    not_found: Option<Handler>,
}

pub(crate) type RouterCell = RefCell<RouterState>;

/// Um `http.router()` novo.
pub(crate) fn new_router(_args: &[Value]) -> Result<Value, String> {
    Ok(Value::Object { type_name: Rc::new(TYPE.to_string()), data: Rc::new(RouterCell::default()) })
}

fn as_router(v: &Value) -> Option<&RouterCell> {
    match v {
        Value::Object { type_name, data } if type_name.as_str() == TYPE => data.downcast_ref::<RouterCell>(),
        _ => None,
    }
}

/// Se `v` é um `Router`.
pub(crate) fn is_router(v: &Value) -> bool {
    matches!(v, Value::Object { type_name, .. } if type_name.as_str() == TYPE)
}

/// Os métodos de um `Router`.
pub(crate) fn method(self_value: &Value, cell: &RouterCell, method: &str, args: &[Value]) -> Result<Value, String> {
    let str_arg = |i: usize, what: &str| -> Result<String, String> {
        match args.get(i) {
            Some(Value::Str(s)) => Ok(s.to_string()),
            Some(other) => Err(err(Code::E0531, format!("router.{method}: {what} must be a string, got {}", type_name(other)))),
            None => Err(err(Code::E0533, format!("router.{method}: missing {what}"))),
        }
    };
    let fn_arg = |i: usize, what: &str| -> Result<Handler, String> {
        let v = args.get(i).ok_or_else(|| err(Code::E0533, format!("router.{method}: missing {what}")))?;
        Handler::from_value(v, &format!("router.{method}: {what}"))
    };
    let arity = |n: usize| -> Result<(), String> {
        if args.len() == n {
            Ok(())
        } else {
            Err(err(Code::E0533, format!("router.{method} takes {n} argument(s), got {}", args.len())))
        }
    };
    if let Some((_, verb)) = METHODS.iter().find(|(m, _)| *m == method) {
        arity(2)?;
        add_route(self_value, cell, verb, &str_arg(0, "the pattern")?, fn_arg(1, "the handler")?)?;
        return Ok(Value::Nil);
    }
    match method {
        "handle" => {
            arity(3)?;
            let verb = str_arg(0, "the method")?;
            let ok = !verb.is_empty() && verb.chars().all(|c| c.is_ascii_uppercase());
            if !ok {
                return Err(err(Code::E0562, format!("router.handle: the method must be upper case, like \"GET\"; got \"{verb}\"")));
            }
            add_route(self_value, cell, &verb, &str_arg(1, "the pattern")?, fn_arg(2, "the handler")?)?;
            Ok(Value::Nil)
        }
        "use" => {
            arity(1)?;
            let mw = fn_arg(0, "the middleware")?;
            cell.borrow_mut().middleware.push(mw);
            Ok(Value::Nil)
        }
        "mount" => {
            arity(2)?;
            let prefix = str_arg(0, "the prefix")?;
            let p = parse_pattern(&prefix)?;
            if prefix == "/" || prefix.ends_with('/') || p.segs.iter().any(|s| matches!(s, Seg::Rest(_))) {
                return Err(err(
                    Code::E0562,
                    format!("router.mount: the prefix must look like `/api` (no `/` at the end, no `*rest`); got `{prefix}`"),
                ));
            }
            let sub = args[1].clone();
            if as_router(&sub).is_none() {
                return Err(err(Code::E0531, format!("router.mount: the second argument must be a Router, got {}", type_name(&sub))));
            }
            cell.borrow_mut().mounts.push((prefix, sub));
            // O registo é onde se vê um conflito: com as rotas deste router ou de outro montado.
            if let Err(e) = table(self_value) {
                cell.borrow_mut().mounts.pop();
                return Err(e);
            }
            Ok(Value::Nil)
        }
        "not_found" => {
            arity(1)?;
            let h = fn_arg(0, "the handler")?;
            cell.borrow_mut().not_found = Some(h);
            Ok(Value::Nil)
        }
        "routes" => {
            // As rotas, já com os prefixos dos montados, pela ordem em que se escolhem.
            let t = table(self_value)?;
            let items = t
                .routes
                .iter()
                .map(|r| Value::Str(Rc::new(format!("{} {}", r.method, r.pattern.text))))
                .collect();
            Ok(Value::List(Rc::new(RefCell::new(items))))
        }
        other => Err(err(
            Code::E0542,
            format!("Router has no method `{other}` (try get/post/put/patch/delete/options/handle/use/mount/not_found/routes)"),
        )),
    }
}

fn add_route(self_value: &Value, cell: &RouterCell, verb: &str, pattern: &str, handler: Handler) -> Result<(), String> {
    let pattern = parse_pattern(pattern)?;
    cell.borrow_mut().routes.push(Route { method: verb.to_string(), pattern, handler });
    if let Err(e) = table(self_value) {
        cell.borrow_mut().routes.pop();
        return Err(e);
    }
    Ok(())
}

/// Uma rota da tabela final: o padrão completo e os middleware de fora para dentro.
#[derive(Clone)]
struct FlatRoute {
    method: String,
    pattern: Pattern,
    middleware: Vec<Handler>,
    handler: Handler,
}

/// O router achatado: as rotas dele e as dos montados, ordenadas por especificidade.
#[derive(Clone)]
struct Table {
    routes: Vec<FlatRoute>,
    /// Os middleware do router de topo: correm também num 404/405.
    middleware: Vec<Handler>,
    not_found: Option<Handler>,
}

fn table(router: &Value) -> Result<Table, String> {
    let mut routes = Vec::new();
    let mut stack = Vec::new();
    flatten(router, "", &[], &mut routes, &mut stack)?;
    // Conflitos: o mesmo método e os mesmos caminhos.
    for (i, a) in routes.iter().enumerate() {
        if let Some(b) = routes[..i].iter().find(|b| b.method == a.method && same_paths(&a.pattern, &b.pattern)) {
            return Err(err(
                Code::E0562,
                format!(
                    "routes `{} {}` and `{} {}` match the same paths: keep one, or make one of them more specific",
                    b.method, b.pattern.text, a.method, a.pattern.text
                ),
            ));
        }
    }
    // A ordem de registo não conta: ordena-se pela especificidade, segmento a segmento.
    routes.sort_by(|a, b| specificity(&a.pattern).cmp(&specificity(&b.pattern)).then_with(|| a.method.cmp(&b.method)));
    let cell = as_router(router).ok_or_else(|| err(Code::E0531, "not a Router"))?;
    let st = cell.borrow();
    Ok(Table { routes, middleware: st.middleware.clone(), not_found: st.not_found.clone() })
}

/// A chave de ordenação: os rankings dos segmentos (o literal primeiro), e depois os
/// literais, para a ordem não depender do registo nem mesmo entre rotas disjuntas.
fn specificity(p: &Pattern) -> (Vec<u8>, Vec<String>) {
    let ranks = p.segs.iter().map(Seg::rank).collect();
    let lits = p
        .segs
        .iter()
        .map(|s| match s {
            Seg::Lit(l) => l.clone(),
            _ => String::new(),
        })
        .collect();
    (ranks, lits)
}

fn flatten(
    router: &Value,
    prefix: &str,
    outer: &[Handler],
    out: &mut Vec<FlatRoute>,
    stack: &mut Vec<*const ()>,
) -> Result<(), String> {
    let cell = as_router(router).ok_or_else(|| err(Code::E0531, "not a Router"))?;
    let id = cell as *const RouterCell as *const ();
    if stack.contains(&id) {
        return Err(err(Code::E0562, "router.mount: a router cannot be mounted inside itself"));
    }
    stack.push(id);
    let st = cell.borrow();
    let mut mws = outer.to_vec();
    // O router de topo guarda os seus middleware em `Table.middleware`; os de um montado
    // juntam-se aos de quem o montou.
    if !prefix.is_empty() {
        mws.extend(st.middleware.iter().cloned());
    }
    for r in &st.routes {
        let pattern = if prefix.is_empty() { r.pattern.clone() } else { join(prefix, &r.pattern)? };
        out.push(FlatRoute { method: r.method.clone(), pattern, middleware: mws.clone(), handler: r.handler.clone() });
    }
    for (p, sub) in &st.mounts {
        flatten(sub, &format!("{prefix}{p}"), &mws, out, stack)?;
    }
    stack.pop();
    Ok(())
}

/// O caminho de um pedido → segmentos descodificados (`%20` → espaço; `+` fica `+`).
/// `None` para um `%` inválido ou bytes que não são UTF-8.
fn path_segments(path: &str) -> Option<Vec<String>> {
    let rest = path.strip_prefix('/')?;
    rest.split('/').map(percent_decode).collect()
}

fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(h, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Os parâmetros de `p` num caminho, se casar.
fn match_path(p: &Pattern, segs: &[String]) -> Option<Vec<(String, String)>> {
    let mut params = Vec::new();
    for (i, s) in p.segs.iter().enumerate() {
        match s {
            Seg::Lit(l) => {
                if segs.get(i)? != l {
                    return None;
                }
            }
            Seg::Param(n) => {
                let v = segs.get(i)?;
                if v.is_empty() {
                    return None;
                }
                params.push((n.clone(), v.clone()));
            }
            Seg::Rest(n) => {
                let tail = segs.get(i..)?;
                if tail.is_empty() || tail.iter().all(String::is_empty) {
                    return None;
                }
                params.push((n.clone(), tail.join("/")));
                return Some(params);
            }
        }
    }
    (p.segs.len() == segs.len()).then_some(params)
}

fn map_value(pairs: Vec<(String, Value)>) -> Value {
    Value::Map(Rc::new(RefCell::new(pairs.into_iter().collect::<OrderedMap<Value>>())))
}

fn s(v: &str) -> Value {
    Value::Str(Rc::new(v.to_string()))
}

/// Uma resposta fixa, como handler (o 404 e o 405 quando o programa não dá o seu).
/// A resposta é nova em cada chamada: um middleware pode mexer-lhe.
fn fixed(status: i64, headers: Vec<(String, String)>, body: &'static str) -> Value {
    native(move |_| {
        Ok(map_value(vec![
            ("status".into(), Value::Int(status)),
            ("headers".into(), map_value(headers.iter().map(|(k, v)| (k.clone(), s(v))).collect())),
            ("body".into(), s(body)),
        ]))
    })
}

fn native(f: impl Fn(&[Value]) -> Result<Value, String> + 'static) -> Value {
    Value::NativeClosure(Rc::new(crate::value::NativeClosure {
        thunk: Box::new(f),
        fn_ptr: 0,
        captures: Vec::new(),
        arity: 1,
        held: None,
    }))
}

/// Corre os middleware `chain[i..]` e depois `terminal`: `mw(req, next)`, com `next(req)`
/// a seguir para o resto. Um middleware pode responder sem chamar `next`.
///
/// Um erro dentro de `next` atravessa o middleware como o erro de uma função nativa. Para
/// não chegar a quem chama embrulhado uma vez por middleware, `next` guarda o erro original
/// em `failed`, e é esse que sai, com o seu código e o seu traceback.
fn run_chain(chain: Rc<Vec<Value>>, terminal: Value, req: Value) -> Result<Value, String> {
    let failed: Rc<RefCell<Option<crate::eval::Control>>> = Rc::new(RefCell::new(None));
    step(&chain, 0, &terminal, req, &failed).map_err(|c| c.into_native())
}

fn step(
    chain: &Rc<Vec<Value>>,
    i: usize,
    terminal: &Value,
    req: Value,
    failed: &Rc<RefCell<Option<crate::eval::Control>>>,
) -> Result<Value, crate::eval::Control> {
    let Some(mw) = chain.get(i) else {
        return crate::eval::call(terminal.clone(), vec![req]);
    };
    let (c, t, f) = (chain.clone(), terminal.clone(), failed.clone());
    let next = native(move |args: &[Value]| {
        let req = args.first().cloned().ok_or_else(|| err(Code::E0533, "next(req) needs the request"))?;
        step(&c, i + 1, &t, req, &f).map_err(|e| {
            let short = match &e {
                crate::eval::Control::Error(x) => format!("{}: {}", x.code, x.msg),
                other => other.brief(),
            };
            *f.borrow_mut() = Some(e);
            short
        })
    });
    match crate::eval::call(mw.clone(), vec![req, next]) {
        Ok(v) => Ok(v),
        // Só se o erro que sai do middleware é o que o `next` lançou: um middleware que o
        // apanhou e lançou outro devolve o seu.
        Err(e) => match failed.borrow_mut().take() {
            Some(orig) if orig.brief() == e.brief() => Err(orig),
            _ => Err(e),
        },
    }
}

/// Uma cópia do pedido com as chaves do router.
fn with_route(req: &OrderedMap<Value>, route: Value, params: Vec<(String, String)>) -> Value {
    let mut m: Vec<(String, Value)> = req.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    m.retain(|(k, _)| k != "path_params" && k != "route");
    m.push(("path_params".into(), map_value(params.into_iter().map(|(k, v)| (k, s(&v))).collect())));
    m.push(("route".into(), route));
    map_value(m)
}

/// Encaminha `req` (o mapa do pedido) por `t`.
fn dispatch(t: &Table, req: &Value) -> Result<Value, String> {
    let Value::Map(m) = req else {
        return Err(err(Code::E0531, format!("the request must be a map with `method` and `path`, got {}", type_name(req))));
    };
    let m = m.borrow();
    let field = |k: &str| match m.get(k) {
        Some(Value::Str(v)) => Ok(v.to_string()),
        _ => Err(err(Code::E0531, format!("the request needs a string `{k}`"))),
    };
    let (verb, path) = (field("method")?, field("path")?);
    let top: Rc<Vec<Value>> = Rc::new(t.middleware.iter().map(|h| h.value.clone()).collect());
    let Some(segs) = path_segments(&path) else {
        let bad = fixed(400, Vec::new(), "bad request: the path is not valid percent-encoded UTF-8");
        return run_chain(top, bad, with_route(&m, Value::Nil, Vec::new()));
    };
    let matching: Vec<(&FlatRoute, Vec<(String, String)>)> =
        t.routes.iter().filter_map(|r| match_path(&r.pattern, &segs).map(|p| (r, p))).collect();
    // A rota mais específica do método; `HEAD` usa a de `GET` se não tiver a sua.
    let pick = |v: &str| matching.iter().find(|(r, _)| r.method == v);
    let chosen = pick(&verb).or_else(|| if verb == "HEAD" { pick("GET") } else { None });
    if let Some((r, params)) = chosen {
        let chain: Rc<Vec<Value>> =
            Rc::new(t.middleware.iter().chain(&r.middleware).map(|h| h.value.clone()).collect());
        let req = with_route(&m, s(&r.pattern.text), params.clone());
        return run_chain(chain, r.handler.value.clone(), req);
    }
    let req = with_route(&m, Value::Nil, Vec::new());
    if matching.is_empty() {
        let h = t.not_found.as_ref().map(|h| h.value.clone()).unwrap_or_else(|| fixed(404, Vec::new(), "not found"));
        return run_chain(top, h, req);
    }
    // O caminho existe noutro método: 405, com os métodos que o aceitam.
    let mut allow: Vec<String> = matching.iter().map(|(r, _)| r.method.clone()).collect();
    if allow.iter().any(|v| v == "GET") {
        allow.push("HEAD".into());
    }
    allow.sort();
    allow.dedup();
    let h = fixed(405, vec![("Allow".into(), allow.join(", "))], "method not allowed");
    run_chain(top, h, req)
}

/// Chama `handler` com `args`: um `Router` (o de `http.router()` ou um já achatado por
/// [`freeze`]) encaminha o pedido; outro valor é chamado.
pub(crate) fn call(handler: &Value, args: Vec<Value>) -> Result<Value, String> {
    if let Value::Object { type_name, data } = handler {
        if type_name.as_str() == TYPE {
            let req = args.into_iter().next().ok_or_else(|| err(Code::E0533, "a Router needs the request"))?;
            if let Some(t) = data.downcast_ref::<Table>() {
                return dispatch(t, &req);
            }
            return dispatch(&table(handler)?, &req);
        }
    }
    crate::eval::call(handler.clone(), args).map_err(|c| c.into_message())
}

/// O router achatado uma vez, para servir: as rotas registadas depois não contam.
pub(crate) fn freeze(router: &Value) -> Result<Value, String> {
    Ok(Value::Object { type_name: Rc::new(TYPE.to_string()), data: Rc::new(table(router)?) })
}

/// A tabela de um router com os nomes das funções, que atravessa para outra tarefa.
#[derive(Clone)]
pub(crate) struct SendTable {
    routes: Vec<(String, String, Vec<String>, String)>,
    middleware: Vec<String>,
    not_found: Option<String>,
}

/// O nome de cada handler e middleware de `router`, para o `http.serve` concorrente. Uma
/// closure que não é uma função de topo não tem nome com que outra tarefa a encontre.
pub(crate) fn send_table(router: &Value) -> Result<SendTable, String> {
    let t = table(router)?;
    let name = |h: &Handler, what: &str| -> Result<String, String> {
        h.name.clone().ok_or_else(|| {
            err(
                Code::E0531,
                format!(
                    "http.serve: every {what} of a Router must be a top-level `fn` of the main program \
                     (each connection runs in its own task, which looks them up by name)"
                ),
            )
        })
    };
    let mut routes = Vec::new();
    for r in &t.routes {
        let mws = r.middleware.iter().map(|h| name(h, "middleware")).collect::<Result<_, _>>()?;
        routes.push((r.method.clone(), r.pattern.text.clone(), mws, name(&r.handler, "handler")?));
    }
    Ok(SendTable {
        routes,
        middleware: t.middleware.iter().map(|h| name(h, "middleware")).collect::<Result<_, _>>()?,
        not_found: t.not_found.as_ref().map(|h| name(h, "not_found handler")).transpose()?,
    })
}

/// O router de uma [`SendTable`], com as funções resolvidas no env da tarefa.
pub(crate) fn from_send_table(t: &SendTable, env: &Env) -> Result<Value, String> {
    let get = |n: &str| -> Result<Handler, String> {
        let value = crate::lookup(env, n).ok_or_else(|| format!("http.serve: `{n}` not found in the connection's task"))?;
        Ok(Handler { value, name: Some(n.to_string()) })
    };
    let mut routes = Vec::new();
    for (verb, pattern, mws, h) in &t.routes {
        routes.push(FlatRoute {
            method: verb.clone(),
            pattern: parse_pattern(pattern)?,
            middleware: mws.iter().map(|n| get(n)).collect::<Result<_, _>>()?,
            handler: get(h)?,
        });
    }
    let table = Table {
        routes,
        middleware: t.middleware.iter().map(|n| get(n)).collect::<Result<_, _>>()?,
        not_found: t.not_found.as_deref().map(get).transpose()?,
    };
    Ok(Value::Object { type_name: Rc::new(TYPE.to_string()), data: Rc::new(table) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pat(p: &str) -> Pattern {
        parse_pattern(p).unwrap()
    }

    fn segs(p: &str) -> Vec<String> {
        path_segments(p).unwrap()
    }

    #[test]
    fn padroes_e_parametros() {
        assert_eq!(match_path(&pat("/users/:id"), &segs("/users/42")), Some(vec![("id".into(), "42".into())]));
        assert_eq!(match_path(&pat("/users/:id"), &segs("/users/")), None);
        assert_eq!(match_path(&pat("/users"), &segs("/users/")), None, "o `/` final é outro caminho");
        assert_eq!(
            match_path(&pat("/files/*p"), &segs("/files/a/b%20c")),
            Some(vec![("p".into(), "a/b c".into())])
        );
        assert_eq!(match_path(&pat("/files/*p"), &segs("/files")), None);
        assert_eq!(match_path(&pat("/"), &segs("/")), Some(vec![]));
        assert_eq!(segs("/a+b"), vec!["a+b".to_string()], "`+` não é espaço num caminho");
        assert!(path_segments("/a%zz").is_none());
        assert!(path_segments("/a%ff").is_none(), "bytes que não são UTF-8");
    }

    #[test]
    fn padroes_invalidos() {
        for p in ["users", "/a/*r/b", "/a/:", "/a/*", "/a/:x/:x"] {
            assert!(parse_pattern(p).is_err(), "{p}");
        }
    }

    #[test]
    fn os_mesmos_caminhos() {
        assert!(same_paths(&pat("/a/:x"), &pat("/a/:y")));
        assert!(same_paths(&pat("/a/*x"), &pat("/a/*y")));
        assert!(!same_paths(&pat("/a/:x"), &pat("/b/:x")));
        assert!(!same_paths(&pat("/a/:x"), &pat("/a/b")));
        assert!(!same_paths(&pat("/a/:x"), &pat("/a/*x")));
    }
}
