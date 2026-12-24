//! O avaliador tree-walking.

use crate::codes::Code;
use crate::env::{assign, call_scope, child, get, lookup, recycle, Env};
use crate::task_ctx;
use crate::value::{display, type_name, Closure, Value};
use ayize_parser::name::Name;
use ayize_parser::ast::{BinOp, Block, CallArg, Expr, MatchArm, Pattern, SelectOp, Spanned, Stmt, UnOp};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// Profundidade máxima de chamadas. Recursão infinita (ou patológica) passa a ser
/// um erro limpo `[E0522]` em vez de um *stack overflow* que aborta o processo
/// (hardening H2 — anti-DoS). O interpretador corre numa thread com stack grande
/// (ver `ayize-driver`) para que este limite dispare ANTES do overflow do SO.
pub const MAX_CALL_DEPTH: usize = 10_000;

/// Stack de TODAS as threads que correm o avaliador: principal (`ayize-driver`),
/// tarefas `spawn` (`sched.rs`) e workers (`parallel.rs`). Constante única para
/// garantir **paridade de recursão**: o que é legal em `main()` é legal numa tarefa,
/// e o `MAX_CALL_DEPTH` dispara sempre ANTES do overflow do SO. Os frames em debug
/// gastam ~60 KiB/nível, logo 10.000 níveis não cabem em 512 MiB. É uma RESERVA
/// virtual (commit preguiçoso): o custo real é só o que a recursão usar.
pub const EVAL_STACK: usize = 1024 * 1024 * 1024;

// A profundidade de chamadas e a pilha de frames são estado DA TAREFA: vivem no
// `TaskCtx` (AEP-0029 F1). A pilha de frames (`(função, última linha, span do último
// statement)`) é fotografada na criação de um erro para formar o **traceback**: o
// utilizador vê *onde* (linha:coluna) e *por que caminho* lá chegou.

/// Incrementa a profundidade ao entrar numa chamada; decrementa sempre ao sair
/// (mesmo em erro/return), via `Drop`.
struct DepthGuard;
impl Drop for DepthGuard {
    fn drop(&mut self) {
        task_ctx::with(|t| t.call_depth.set(t.call_depth.get().saturating_sub(1)));
    }
}

/// Empilha um frame ao entrar numa closure; desempilha sempre ao sair (mesmo em
/// erro/return), via `Drop`.
struct FrameGuard;
impl Drop for FrameGuard {
    fn drop(&mut self) {
        task_ctx::with(|t| {
            crate::profile::tick(t);
            t.frames.borrow_mut().pop();
        });
    }
}

/// Par do `push_frame` do depurador: desempilha sempre ao sair (mesmo em erro/return).
struct DebugFrameGuard;
impl Drop for DebugFrameGuard {
    fn drop(&mut self) {
        crate::debug::pop_frame();
    }
}

/// Regista a linha **e o span** do statement que o frame no topo está a executar
/// (chamado por `exec_block` antes de cada statement). Linha `0` ("desconhecida")
/// não sobrescreve. Custo no caminho quente: duas escritas de palavra num
/// thread-local já tocado — a formatação (linha:coluna) só acontece se nascer um erro.
pub(crate) fn set_current_pos(line: u32, span: &ayize_lexer::Span) {
    if line == 0 {
        return;
    }
    task_ctx::with(|t| {
        crate::profile::tick(t);
        if let Some(top) = t.frames.borrow_mut().last_mut() {
            top.1 = line;
            top.2 = span.clone();
        }
    });
}

/// A posição do statement corrente, para voltar a ela depois de correr um bloco de dentro: um erro na
/// condição da 2.ª volta de um `while` é da linha do `while`, e não da última do corpo.
fn here() -> (u32, ayize_lexer::Span) {
    task_ctx::with(|t| t.frames.borrow().last().map(|f| (f.1, f.2.clone())).unwrap_or((0, 0..0)))
}

/// O span do statement corrente no frame do topo (`0..0` se não houver frame ou
/// span). Usado por `rt()` para ancorar o caret ao ponto exacto do erro.
fn current_span() -> ayize_lexer::Span {
    task_ctx::with(|t| t.frames.borrow().last().map(|f| f.2.clone()).unwrap_or(0..0))
}

/// Fotografa a pilha de chamadas actual (do mais externo ao mais interno —
/// "most recent call last") para anexar a um erro: `(função, linha, span)`.
fn snapshot_trace() -> Vec<(String, u32, ayize_lexer::Span)> {
    task_ctx::with(|t| {
        t.frames
            .borrow()
            .iter()
            .map(|(n, l, s)| (n.to_string(), *l, s.clone()))
            .collect()
    })
}

/// Sinal de fluxo de controlo (não é um erro de verdade). Propaga-se para cima
/// através de `exec_block` até ao ciclo (Break/Continue) ou à função (Return).
pub enum Flow {
    Normal,
    Return(Value),
    Break,
    Continue,
}

/// Erro de execução. Carrega um **código** (para o IDE/tutor) e uma **mensagem que
/// aponta a causa raiz** — nunca uma falha silenciosa (pilar não-negociável da Ayize).
#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeError {
    pub code: String,
    pub msg: String,
    /// O span (bytes) do ponto EXACTO do erro — a expressão que falhou, ou, em
    /// falta, o statement corrente. `0..0` = sem posição (ex.: erro fora de fonte).
    /// O caret do CLI vem daqui; o traceback usa os spans por frame.
    pub span: ayize_lexer::Span,
    /// A pilha de chamadas no momento do erro: `(função, linha, span do statement)`,
    /// do mais externo ao mais interno. Vazia quando o erro ocorre fora de qualquer
    /// função (ex.: testes que invocam o avaliador directamente, sem fonte associada).
    pub trace: Vec<(String, u32, ayize_lexer::Span)>,
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code, self.msg)
    }
}

impl std::error::Error for RuntimeError {}

/// Sinal de erro/controlo do avaliador. Distingue um **erro de execução** real de
/// uma **propagação `?`** (um `Err` que o `?` faz subir até à função envolvente,
/// que então retorna esse `Err`). É como o `?` do Rust funciona, em runtime.
#[derive(Debug, Clone, PartialEq)]
pub enum Control {
    /// Erro de execução com código + causa (não é uma falha silenciosa).
    ///
    /// Numa `Box`: cada passo do avaliador devolve um `Result`, e o tamanho dele é o do maior caso. Com o
    /// erro por valor eram ~90 bytes copiados em cada expressão que corre bem.
    Error(Box<RuntimeError>),
    /// `?` encontrou um `Err(v)`: desenrola até à fronteira da função.
    Propagate(Value),
}

impl Control {
    /// O código do erro (para testes/IDE). `Propagate` não tem código próprio.
    pub fn code(&self) -> &str {
        match self {
            Control::Error(e) => &e.code,
            Control::Propagate(_) => Code::E0524.as_str(),
        }
    }

    /// Mensagem curta (código + causa), sem traceback — para anexar como contexto
    /// a outro erro (ex.: a falha de um `defer` durante o unwinding).
    pub fn brief(&self) -> String {
        match self {
            Control::Error(e) => format!("[{}] {}", e.code, e.msg),
            Control::Propagate(v) => format!("Err({})", crate::value::display(v)),
        }
    }

    /// Anexa uma nota de contexto ao erro SEM substituir a causa raiz — o erro
    /// primário vence sempre (espelha o Drop do Rust durante unwind).
    pub fn with_context(self, note: &str) -> Control {
        match self {
            Control::Error(mut e) => {
                e.msg.push_str("\n  note: ");
                e.msg.push_str(note);
                Control::Error(e)
            }
            // `Propagate` transporta um VALOR .az (não texto): alterá-lo mudaria a
            // semântica do programa. A nota vai para stderr para não se perder.
            p @ Control::Propagate(_) => {
                eprintln!("note: {note}");
                p
            }
        }
    }

    /// O erro como uma função nativa o devolve (`CÓDIGO: causa`), para o voltar a lançar sem perder
    /// o código nem o traceback.
    pub fn into_native(self) -> String {
        match self {
            Control::Error(ref e) => {
                let code = e.code.clone();
                let full = self.into_message();
                format!("{code}: {}", full.strip_prefix(&format!("[{code}] ")).unwrap_or(&full))
            }
            other => other.into_message(),
        }
    }

    /// Mensagem legível (para o CLI/driver). A propagação não-apanhada é um bug.
    pub fn into_message(self) -> String {
        match self {
            Control::Error(e) => {
                let mut s = format!("[{}] {}", e.code, e.msg);
                if e.trace.iter().any(|(_, l, _)| *l > 0) {
                    s.push_str("\n  traceback (most recent call last):");
                    for (name, line, _span) in &e.trace {
                        if *line > 0 {
                            s.push_str(&format!("\n    {name} (line {line})"));
                        } else {
                            s.push_str(&format!("\n    {name}"));
                        }
                    }
                }
                s
            }
            Control::Propagate(v) => {
                format!(
                    "[{}] error propagated out of the program: {}",
                    Code::E0524.as_str(),
                    crate::value::display(&v)
                )
            }
        }
    }
}

impl From<RuntimeError> for Control {
    fn from(e: RuntimeError) -> Self {
        Control::Error(Box::new(e))
    }
}

/// Erro de execução **estruturado e `Send`** — atravessa a fronteira de thread do
/// driver (`on_big_stack`) sem achatar para `String`. É o que o CLI consome para
/// desenhar o caret a partir do span REAL (em vez de reparse do texto). Tudo owned
/// (String/Vec/tuplos de bytes) → `Send`, ao contrário de `Control` (o `Propagate`
/// segura um `Value` com `Rc`).
#[derive(Debug, Clone, PartialEq)]
pub struct RunError {
    pub code: String,
    pub msg: String,
    /// `(início, fim)` em bytes do ponto do erro; `(0, 0)` = sem posição.
    pub span: (usize, usize),
    /// Traceback: `(função, linha, (span_início, span_fim))`, do mais externo ao
    /// mais interno.
    pub trace: Vec<(String, u32, (usize, usize))>,
}

impl From<String> for RunError {
    /// Para a rede de segurança do `on_big_stack` (um pânico interno vira `String`).
    fn from(m: String) -> Self {
        RunError { code: "E0500".to_string(), msg: m, span: (0, 0), trace: Vec::new() }
    }
}

impl From<Control> for RunError {
    fn from(c: Control) -> Self {
        match c {
            Control::Error(e) => RunError {
                code: e.code,
                msg: e.msg,
                span: (e.span.start, e.span.end),
                trace: e.trace.into_iter().map(|(n, l, s)| (n, l, (s.start, s.end))).collect(),
            },
            // Uma propagação `?` não-apanhada até `main` é um erro do programa.
            Control::Propagate(v) => RunError {
                code: Code::E0524.as_str().to_string(),
                msg: format!("error propagated out of the program: {}", crate::value::display(&v)),
                span: (0, 0),
                trace: Vec::new(),
            },
        }
    }
}

/// Constrói um `Control::Error` de forma concisa.
pub(crate) fn rt(code: crate::codes::Code, msg: impl Into<String>) -> Control {
    Control::Error(Box::new(RuntimeError {
        code: code.as_str().to_string(),
        msg: msg.into(),
        span: current_span(), // fallback: o span do statement corrente
        trace: snapshot_trace(),
    }))
}

/// Converte o erro (String) de uma função nativa de módulo num `Control::Error`.
/// Se a mensagem começar com um código **válido** (`E0549: ...`, reconhecido pelo
/// enum `Code`), respeita-o; senão usa o genérico `E0531`. A validação garante que
/// nenhum código fora da taxonomia escapa (um código inventado cai em E0531).
pub(crate) fn native_err(m: String) -> Control {
    if let Some((code, rest)) = m.split_once(": ") {
        if let Some(c) = crate::codes::Code::from_code(code) {
            return rt(c, rest);
        }
    }
    rt(crate::codes::Code::E0531, m)
}

/// Resultado de avaliar uma expressão/bloco.
pub type EvalResult<T> = Result<T, Control>;

pub fn eval_expr(e: &Expr, env: &Env) -> EvalResult<Value> {
    // As folhas (literais e nomes) resolvem-se aqui, com um frame pequeno; o resto vai
    // para `eval_expr_rest`. PORQUÊ: o frame de um `match` é o do seu ramo mais pesado
    // (~1,5 KiB), e pagava-se em cada nível de expressão, também para avaliar `x` em
    // `<- x` ou `f(x)`. Uma tarefa `green` parada num `recv` tocava assim 8,2 KiB de
    // stack, três páginas de 4 KiB em vez de duas (AEP-0029).
    match e {
        Expr::Int(n) => Ok(Value::Int(*n)),
        Expr::Float(f) => Ok(Value::Float(*f)),
        Expr::Bool(b) => Ok(Value::Bool(*b)),
        Expr::Nil => Ok(Value::Nil),
        // Nome não encontrado é um ERRO, não `Nil` silencioso. A análise semântica
        // (E0425) apanha isto antes; aqui é a rede de segurança em runtime.
        Expr::Ident(n, _) => match get(env, *n) {
            Some(v) => Ok(v),
            None => Err(ident_not_defined(n)),
        },
        // `<- c`: é onde uma tarefa costuma ficar parada, e o frame de quem espera fica
        // na stack durante toda a espera.
        Expr::Recv(e) => {
            let ch = eval_expr(e, env)?;
            crate::conc::recv(&ch).map_err(native_err)
        }
        _ => eval_expr_rest(e, env),
    }
}

#[cold]
#[inline(never)]
pub(crate) fn ident_not_defined(n: &str) -> Control {
    rt(Code::E0420, format!("name `{n}` is not defined at runtime"))
}

/// Os ramos de [`eval_expr`] que não são folhas.
#[inline(never)]
fn eval_expr_rest(e: &Expr, env: &Env) -> EvalResult<Value> {
    match e {
        Expr::Int(n) => Ok(Value::Int(*n)),
        Expr::Float(f) => Ok(Value::Float(*f)),
        Expr::Str(s) => Ok(Value::Str(Rc::new(s.clone()))),
        Expr::Bytes(b) => Ok(crate::bytes::value(b.clone())),
        Expr::Interp(parts) => {
            use ayize_parser::ast::InterpPart;
            let mut out = String::new();
            for part in parts {
                match part {
                    InterpPart::Text(t) => out.push_str(t),
                    InterpPart::Expr(e) => out.push_str(&display(&eval_expr(e, env)?)),
                }
            }
            Ok(Value::Str(Rc::new(out)))
        }
        Expr::Bool(b) => Ok(Value::Bool(*b)),
        Expr::Nil => Ok(Value::Nil),
        // Função anónima: vira uma `Closure` que **captura o ambiente atual** (`env`).
        Expr::Lambda { params, body } => Ok(Value::Closure(Rc::new(Closure {
            name: Rc::from("<lambda>"),
            params: params.clone(),
            body: body.clone(),
            env: env.clone(),
            sig: None,
            code: Default::default(),
        }))),
        // `start..end` / `start..=end` → lista de inteiros (vazia se start >= end). O uso
        // típico é `for i in 0..n`, mas é um valor de pleno direito (`let r = 0..3`).
        Expr::Range { start, end, inclusive } => {
            let lo = int_or(eval_expr(start, env)?, RANGE_BOUNDS)?;
            let hi = int_or(eval_expr(end, env)?, RANGE_BOUNDS)?;
            range_list(lo, hi, *inclusive)
        }
        // Nome não encontrado é um ERRO, não `Nil` silencioso. A análise semântica
        // (E0425) apanha isto antes; aqui é a rede de segurança em runtime.
        Expr::Ident(n, _) => get(env, *n)
            .ok_or_else(|| rt(Code::E0420, format!("name `{n}` is not defined at runtime"))),
        Expr::Unary { op, expr } => {
            let v = eval_expr(expr, env)?;
            apply_unop(op, v)
        }
        Expr::Binary { op, left, right } => {
            // `|>` (pipe) injeta o lado esquerdo como 1.º argumento do direito:
            // `x |> f` = `f(x)`, `x |> f(a, b)` = `f(x, a, b)`. Tratado aqui (não em
            // `apply_binop`) porque depende da FORMA da expressão direita, não do valor.
            if matches!(op, BinOp::Pipe) {
                return eval_pipe(left, right, env);
            }
            // `&&`/`||` curto-circuitam. Extraído para um helper `#[inline(never)]`
            // para NÃO engordar o frame de `eval_expr` (a recursão profunda bateria
            // no stack overflow antes do limite de profundidade E0522).
            if matches!(op, BinOp::And | BinOp::Or) {
                return eval_logical(op, left, right, env);
            }
            // `a in b` — pertença. Reproduz `b.contains(a)`; extraído para `#[inline(never)]`
            // para não engordar o frame de `eval_expr`.
            if matches!(op, BinOp::In) {
                return eval_in(left, right, env);
            }
            let l = eval_expr(left, env)?;
            let r = eval_expr(right, env)?;
            apply_binop(op, l, r)
        }
        Expr::Call { callee, args } => {
            // Chamada de método: `receptor.metodo(args)` → despacha pelo tipo do
            // receptor, com `self` ligado ao receptor.
            if let Expr::Field { base, name } = callee.as_ref() {
                let recv = eval_expr(base, env)?;
                let argv = eval_call_args(args, env)?;
                return call_method(recv, name, argv, env);
            }
            let f = eval_expr(callee, env)?;
            if let Value::Closure(c) = &f {
                if let Some(v) = call_compiled(c, args, env)? {
                    return Ok(v);
                }
                if let Some(local) = direct_scope(c, args, env)? {
                    let _guard = enter_call()?;
                    return run_closure(c, &local);
                }
            }
            let argv = eval_call_args(args, env)?;
            call(f, argv)
        }
        Expr::StructLit { name, fields } => eval_struct_lit(name, fields, env),
        Expr::List(items) => {
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                values.push(eval_expr(item, env)?);
            }
            Ok(Value::List(Rc::new(RefCell::new(values))))
        }
        // `set{e1, e2, ...}` — conjunto: elementos únicos (por igualdade), ordem de
        // inserção. `Value::Set` first-class (métodos add/contains/union/… em modules).
        Expr::SetLit(items) => {
            let mut values = crate::value::OrderedSet::new();
            for item in items {
                let v = eval_expr(item, env)?;
                values.insert(v);
            }
            Ok(Value::Set(Rc::new(RefCell::new(values))))
        }
        // `[expr for var in iter (if cond)?]` — produz uma lista nova.
        Expr::ListComp { expr, var, iter, cond } => {
            let items = comp_items(iter, env)?;
            let mut out = Vec::new();
            for item in items {
                mem_check()?; // não há statements pelo meio
                let scope = child(env);
                scope.borrow_mut().bind(*var, item);
                if let Some(c) = cond {
                    if !eval_cond(c, &scope)? {
                        continue;
                    }
                }
                out.push(eval_expr(expr, &scope)?);
            }
            Ok(Value::List(Rc::new(RefCell::new(out))))
        }
        Expr::Tuple(items) => {
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                values.push(eval_expr(item, env)?);
            }
            Ok(Value::Tuple(Rc::new(values)))
        }
        Expr::Map(pairs) => {
            let mut map = crate::value::OrderedMap::with_capacity(pairs.len());
            for (kexpr, vexpr) in pairs {
                let key = map_key(&eval_expr(kexpr, env)?)?;
                let val = eval_expr(vexpr, env)?;
                // chave repetida: a última prevalece (mantém a 1ª posição)
                map.insert(key, val);
            }
            Ok(Value::Map(Rc::new(RefCell::new(map))))
        }
        Expr::Index { base, index } => {
            let b = eval_expr(base, env)?;
            if let (Value::Bytes(bs), Expr::Range { start, end, inclusive }) = (&b, index.as_ref()) {
                return index_bytes_range(bs, start, end, *inclusive, env);
            }
            let i = eval_expr(index, env)?;
            index_value(&b, &i)
        }
        // Operador `?`: desempacota `Ok(v)` → `v`; `Err(e)` → propaga até à função.
        // Aplicado a algo que não é Result, é um erro explícito (não silencioso).
        Expr::Try { expr } => match eval_expr(expr, env)? {
            Value::Result(true, v) => Ok((*v).clone()),
            Value::Result(false, e) => Err(Control::Propagate((*e).clone())),
            other => Err(try_on(&other)),
        },
        // ── concorrência ──
        Expr::MakeChan(cap) => {
            let cap = cap.as_ref().map(|e| eval_expr(e, env)).transpose()?;
            make_chan(cap.as_ref())
        }
        Expr::Recv(e) => {
            let ch = eval_expr(e, env)?;
            crate::conc::recv(&ch).map_err(native_err)
        }
        // `spawn go <chamada>` — açúcar para `parallel.go(fn() => <chamada>)`. Factorado
        // num helper `#[inline(never)]` para não engordar o frame de `eval_expr` (a
        // recursão profunda do interpretador depende de frames pequenos — ver H2).
        Expr::Go(e) => eval_go(e, env),
        Expr::Spawn(e) => eval_spawn(e, env),
        // `if`/`match` como expressões (produzem valor).
        Expr::If { cond, then_block, else_block } => {
            eval_if_value(cond, then_block, else_block, env)
        }
        Expr::Match { scrutinee, arms } => eval_match_value(scrutinee, arms, env),
        Expr::Field { base, name } => {
            let b = eval_expr(base, env)?;
            get_field(&b, name, env)
        }

        // ── Expressões AI-nativas ─────────────────────────────────────────────
        // Extraídas para funções separadas para manter o stack frame de `eval_expr`
        // pequeno — essencial para suportar 10 000 frames de recursão dentro dos
        // `EVAL_STACK` do thread interpretador (hardening H2).
        Expr::Train { model, config } => eval_ai_train(model, config, "train", env),
        Expr::Finetune { model, config } => eval_ai_train(model, config, "finetune", env),
        Expr::Infer { model, input }    => eval_ai_infer(model, input, env),
        Expr::Embed { model, input }    => eval_ai_embed(model, input, env),
    }
}

// ── Operações sobre valores já avaliados: as mesmas nos dois motores (`vm`) ──

/// Quem pede um inteiro, para a mensagem de [`int_or`] (índice em [`INT_ROLES`]).
pub(crate) const RANGE_BOUNDS: u16 = 0;
pub(crate) const RANGE_START: u16 = 1;
pub(crate) const RANGE_END: u16 = 2;
pub(crate) const SLICE_BOUNDS: u16 = 3;
const INT_ROLES: [(Code, &str); 4] = [
    (Code::E0531, "range bounds must be integers"),
    (Code::E0531, "range start must be an integer, got "),
    (Code::E0531, "range end must be an integer, got "),
    (Code::E0503, "slice bounds must be integers, got "),
];

/// O inteiro que `v` tem de ser. `role` é uma das constantes acima.
#[inline]
pub(crate) fn int_or(v: Value, role: u16) -> EvalResult<i64> {
    match v {
        Value::Int(n) => Ok(n),
        v => Err(not_int(&v, role)),
    }
}

#[cold]
#[inline(never)]
fn not_int(v: &Value, role: u16) -> Control {
    let (code, text) = INT_ROLES[usize::from(role)];
    let got = if role == RANGE_BOUNDS { "" } else { type_name(v) };
    rt(code, format!("{text}{got}"))
}

/// O fim exclusivo de `lo..=hi`.
#[inline]
pub(crate) fn past_end(hi: i64) -> EvalResult<i64> {
    hi.checked_add(1).ok_or_else(range_overflow)
}

/// `lo..hi` como valor: a lista dos inteiros.
#[inline(never)]
pub(crate) fn range_list(lo: i64, hi: i64, inclusive: bool) -> EvalResult<Value> {
    let hi = if inclusive { past_end(hi)? } else { hi };
    // Materializar `0..10^10` abortava o processo (OOM / capacity overflow) —
    // um `for` sobre um range NÃO passa por aqui (é preguiçoso).
    let n = (hi as i128 - lo as i128).max(0) as u128;
    if n > MAX_RANGE_LEN as u128 {
        return Err(rt(Code::E0559, format!(
            "range {lo}..{hi} would materialize {n} elements (limit {MAX_RANGE_LEN}); \
             iterate it with `for` (lazy) or use a smaller range"
        )));
    }
    Ok(Value::List(Rc::new(RefCell::new((lo..hi).map(Value::Int).collect()))))
}

/// A chave de um literal de mapa.
pub(crate) fn map_key(k: &Value) -> EvalResult<String> {
    match k {
        Value::Str(s) => Ok((**s).clone()),
        other => Err(rt(Code::E0548, format!("map keys must be strings, got {}", type_name(other)))),
    }
}

/// `b[i]`.
#[inline(never)]
pub(crate) fn index_value(b: &Value, i: &Value) -> EvalResult<Value> {
    match (b, i) {
        (Value::List(xs), Value::Int(idx)) => {
            let len = xs.borrow().len();
            match norm_index(*idx, len) {
                // negativos contam do fim (`-1` = último).
                Some(i) => Ok(xs.borrow()[i].clone()),
                None => Err(rt(Code::E0502,
                    format!("index {idx} out of range: the list has {len} elements"),
                )),
            }
        }
        (Value::Tuple(xs), Value::Int(idx)) => match norm_index(*idx, xs.len()) {
            Some(i) => Ok(xs[i].clone()),
            None => Err(rt(Code::E0502,
                format!("index {idx} out of range: the tuple has {} elements", xs.len()),
            )),
        },
        // indexar uma string → o carácter nessa posição (string de 1 char).
        (Value::Str(s), Value::Int(idx)) => {
            let (n, at) = str_char_at(s, *idx);
            match at {
                Some(c) => Ok(Value::Str(Rc::new(c.to_string()))),
                None => Err(rt(Code::E0502,
                    format!("index {idx} out of range: the string has {n} characters"),
                )),
            }
        }
        (Value::Bytes(bs), Value::Int(idx)) => match norm_index(*idx, bs.len()) {
            Some(i) => Ok(Value::Int(bs[i] as i64)),
            None => Err(rt(Code::E0502,
                format!("index {idx} out of range: the bytes have {} elements", bs.len()),
            )),
        },
        (Value::Map(m), Value::Str(key)) => {
            let map = m.borrow();
            match map.get(key.as_str()) {
                Some(v) => Ok(v.clone()),
                // Código próprio (E0553): chave em falta num mapa é um erro
                // distinto de "nenhum braço de `match` casou" (E0547). Um código,
                // uma causa — o tutor/IDE conseguem mapear cada um ao seu fix.
                None => Err(rt(Code::E0553, format!("key `{key}` not found in map"))),
            }
        }
        (Value::Map(_), other) => Err(rt(Code::E0503,
            format!(
                "map keys must be strings, but the index is {}",
                type_name(other)
            ),
        )),
        (Value::List(_) | Value::Tuple(_) | Value::Bytes(_), other) => Err(rt(Code::E0503,
            format!("index must be an integer, but it is {}", type_name(other)),
        )),
        (other, _) => Err(rt(Code::E0503,
            format!(
                "only a list, tuple, map, string or bytes can be indexed, but this is {}",
                type_name(other)
            ),
        )),
    }
}

/// `?` sobre um valor que não é um `Result`.
#[cold]
#[inline(never)]
pub(crate) fn try_on(v: &Value) -> Control {
    rt(Code::E0523, format!("`?` applied to a non-Result value (got {})", type_name(v)))
}

/// `chan()` ou `chan(cap)`.
#[inline(never)]
pub(crate) fn make_chan(cap: Option<&Value>) -> EvalResult<Value> {
    let n = match cap {
        Some(Value::Int(n)) if *n >= 0 => *n as usize,
        Some(other) => {
            return Err(rt(Code::E0574,
                format!("channel capacity must be a non-negative integer, got {}", type_name(other)),
            ))
        }
        // Sem argumento → canal **unbuffered** (rendezvous): `c <- v` espera
        // por um recetor. É a primitiva CSP honesta; usa `chan(n)` p/ buffer.
        None => 0,
    };
    crate::conc::make_chan(n).map_err(native_err)
}

/// `b.name`: um campo, uma propriedade ou um membro de módulo.
#[inline(never)]
pub(crate) fn get_field(b: &Value, name: &str, env: &Env) -> EvalResult<Value> {
    match b {
        Value::Struct {
            type_name: tn,
            fields,
        } => {
            // Caminho rápido: um campo. Só se não existir é que se procura uma
            // propriedade (`@property`), por isso structs sem propriedades não
            // pagam nada a mais.
            if let Some(v) = fields.borrow().get(name) {
                return Ok(v.clone());
            }
            match find_method(tn, &format!("@get:{name}"), env) {
                Some(getter) => call(getter, vec![b.clone()]),
                None => Err(rt(Code::E0541, format!("struct `{tn}` has no field `{name}`"))),
            }
        }
        Value::Module { name: mname, items } => items
            .get(name)
            .cloned()
            .ok_or_else(|| missing_member(mname, name)),
        other => Err(rt(Code::E0540,
            format!("cannot access field `{name}` on {}", type_name(other)),
        )),
    }
}

/// `recv.name(args)`.
#[inline(never)]
fn call_method(recv: Value, name: &str, args: Vec<Value>, env: &Env) -> EvalResult<Value> {
    match find_callee(&recv, name, &args, env)? {
        Callee::Done(v) => Ok(v),
        Callee::Member(f) => call(f, args),
        // `self` ligado ao receptor.
        Callee::Method(m) => {
            let mut argv = Vec::with_capacity(args.len() + 1);
            argv.push(recv);
            argv.extend(args);
            call(m, argv)
        }
    }
}

/// O que `recv.name(args)` quer dizer.
pub(crate) enum Callee {
    /// Era um método nativo, e já correu.
    Done(Value),
    /// Uma função de módulo: chama-se só com os argumentos (o módulo NÃO é `self`).
    Member(Value),
    /// Um método de um `struct`: chama-se com o receptor à frente.
    Method(Value),
}

pub(crate) fn find_callee(recv: &Value, name: &str, args: &[Value], env: &Env) -> EvalResult<Callee> {
    match recv {
        Value::Module { name: mname, items } => {
            return match items.get(name) {
                Some(f) => Ok(Callee::Member(f.clone())),
                None => Err(missing_member(mname, name)),
            }
        }
        // Métodos de objeto opaco da stdlib (ex.: `dt.millis()`).
        Value::Object { type_name, data } => {
            return match crate::modules::call_method(type_name, name, data, args) {
                Some(r) => r.map(Callee::Done).map_err(native_err),
                None => Err(rt(Code::E0542, format!("`{type_name}` has no method `{name}`"))),
            }
        }
        _ => {}
    }
    // Métodos built-in sobre tipos nativos (ex.: `xs.len()`).
    if let Some(r) = builtin_method(recv, name, args) {
        return r.map(Callee::Done);
    }
    // Métodos de `type` (struct): despacha por "Tipo#metodo".
    match recv {
        Value::Struct { type_name: tn, .. } => match find_method(tn, name, env) {
            Some(m) => Ok(Callee::Method(m)),
            None if find_method(tn, &format!("@get:{name}"), env).is_some() => Err(rt(
                Code::E0612,
                format!("`{tn}.{name}` is a property, not a method — read it without parentheses: `x.{name}`"),
            )),
            None => Err(rt(Code::E0542, format!("type `{tn}` has no method `{name}`"))),
        },
        other => Err(rt(Code::E0543,
            format!("cannot call method `{name}` on {}", type_name(other)),
        )),
    }
}

/// `obj.field = v`.
#[inline(never)]
pub(crate) fn set_field(obj: &Value, field: &str, v: Value, env: &Env) -> EvalResult<()> {
    match obj {
        Value::Struct {
            type_name: tn,
            fields,
        } => {
            if !fields.borrow().contains_key(field) {
                // Não é um campo: pode ser uma propriedade com `@setter`.
                if find_method(tn, &format!("@get:{field}"), env).is_some() {
                    let setter = property_setter(tn, field, env)?;
                    call_setter(setter, tn, field, obj.clone(), v)?;
                    return Ok(());
                }
                return Err(rt(Code::E0541, format!("struct `{tn}` has no field `{field}`")));
            }
            check_field_assign(tn, field, &v)?;
            let track = crate::gc::tracks_in(fields, &v);
            fields.borrow_mut().insert(field.to_string(), v);
            if track {
                crate::gc::note_container(obj);
            }
            Ok(())
        }
        other => Err(rt(Code::E0540,
            format!("cannot set field `{field}` on {}", type_name(other)),
        )),
    }
}

/// `b[i] = v`.
#[inline(never)]
pub(crate) fn set_index(b: Value, i: Value, v: Value) -> EvalResult<()> {
    let track = match &b {
        Value::List(r) => crate::gc::tracks_in(r, &v),
        Value::Map(r) => crate::gc::tracks_in(r, &v),
        _ => false,
    };
    match (b, i) {
        (Value::List(xs), Value::Int(idx)) => {
            let len = xs.borrow().len();
            match norm_index(idx, len) {
                Some(i) => {
                    xs.borrow_mut()[i] = v;
                    if track {
                        crate::gc::note_container(&Value::List(xs));
                    }
                    Ok(())
                }
                None => Err(rt(Code::E0502,
                    format!("index {idx} out of range: the list has {len} elements"),
                )),
            }
        }
        (Value::Map(m), Value::Str(key)) => {
            m.borrow_mut().insert((*key).clone(), v);
            if track {
                crate::gc::note_container(&Value::Map(m));
            }
            Ok(())
        }
        (b, i) => Err(rt(Code::E0540,
            format!("cannot index-assign `{}[{}]`", type_name(&b), type_name(&i)),
        )),
    }
}

/// A leitura de `obj.field op= …`: o valor actual e, se for uma propriedade, o setter dela (lê-se pelo
/// getter, escreve-se pelo setter).
#[inline(never)]
pub(crate) fn read_place(obj: &Value, field: &str, env: &Env) -> EvalResult<(Value, Option<Value>)> {
    let Value::Struct { type_name: tn, fields } = obj else {
        return Err(rt(Code::E0540, format!("cannot set field `{field}` on {}", type_name(obj))));
    };
    if let Some(v) = fields.borrow().get(field) {
        return Ok((v.clone(), None));
    }
    let getter = find_method(tn, &format!("@get:{field}"), env)
        .ok_or_else(|| rt(Code::E0541, format!("struct `{tn}` has no field `{field}`")))?;
    let setter = property_setter(tn, field, env)?;
    Ok((call(getter, vec![obj.clone()])?, Some(setter)))
}

/// A escrita que completa um [`read_place`].
#[inline(never)]
pub(crate) fn write_place(obj: &Value, field: &str, setter: Option<Value>, new: Value) -> EvalResult<()> {
    let Value::Struct { type_name: tn, fields } = obj else {
        return Err(rt(Code::E0540, format!("cannot set field `{field}` on {}", type_name(obj))));
    };
    if let Some(setter) = setter {
        return call_setter(setter, tn, field, obj.clone(), new);
    }
    check_field_assign(tn, field, &new)?;
    let track = crate::gc::tracks_in(fields, &new);
    let old = fields.borrow_mut().insert(field.to_string(), new);
    drop(old);
    if track {
        crate::gc::note_container(obj);
    }
    Ok(())
}

/// A leitura de `b[i] op= …`: o valor actual e, numa lista, a posição já normalizada.
#[inline(never)]
pub(crate) fn read_slot(b: &Value, i: &Value) -> EvalResult<(Value, usize)> {
    match (b, i) {
        (Value::List(xs), Value::Int(idx)) => {
            let xs = xs.borrow();
            let pos = norm_index(*idx, xs.len()).ok_or_else(|| {
                rt(Code::E0502, format!("index {idx} out of range: the list has {} elements", xs.len()))
            })?;
            Ok((xs[pos].clone(), pos))
        }
        (Value::Map(m), Value::Str(key)) => match m.borrow().get(key.as_str()) {
            Some(v) => Ok((v.clone(), 0)),
            None => Err(rt(Code::E0553, format!("key `{key}` not found"))),
        },
        (b, i) => Err(rt(Code::E0540, format!("cannot index-assign `{}[{}]`", type_name(b), type_name(i)))),
    }
}

/// A escrita que completa um [`read_slot`].
#[inline(never)]
pub(crate) fn write_slot(b: &Value, i: &Value, pos: usize, new: Value) -> EvalResult<()> {
    let track = match (b, i) {
        (Value::List(xs), Value::Int(idx)) => {
            let track = crate::gc::tracks_in(xs, &new);
            // O RHS pode ter encolhido a lista (`xs[0] += xs.pop()`): re-verifica o
            // índice ANTES de escrever — antes era um pânico de índice (E0500).
            let mut xs = xs.borrow_mut();
            let now = xs.len();
            match xs.get_mut(pos) {
                Some(slot) => *slot = new,
                None => {
                    return Err(rt(Code::E0502, format!(
                        "index {idx} out of range: the list shrank to {now} elements \
                         while evaluating the right-hand side of the compound assignment"
                    )))
                }
            }
            track
        }
        (Value::Map(m), Value::Str(key)) => {
            let track = crate::gc::tracks_in(m, &new);
            // O RHS pode ter removido a chave (`m["a"] += m.remove("a")`): a escrita
            // NÃO pode desaparecer em silêncio. Semântica de `m[k] = v` (e do Python):
            // re-insere a chave no fim, com o valor calculado.
            m.borrow_mut().insert((**key).clone(), new);
            track
        }
        (b, i) => return Err(rt(Code::E0540, format!("cannot index-assign `{}[{}]`", type_name(b), type_name(i)))),
    };
    if track {
        crate::gc::note_container(b);
    }
    Ok(())
}

#[cold]
#[inline(never)]
pub(crate) fn not_declared(name: &str) -> Control {
    rt(Code::E0426, format!("cannot assign to `{name}`: it was not declared (use `let {name} = …`)"))
}

#[cold]
#[inline(never)]
pub(crate) fn not_bool(v: &Value) -> Control {
    rt(Code::E0505, format!("condition must be a boolean, but it is {}", type_name(v)))
}

#[cold]
#[inline(never)]
pub(crate) fn no_arm() -> Control {
    rt(Code::E0547, "no match arm matched the value (add a `_` arm)")
}

/// Os elementos de um `for` que não é preguiçoso, copiados no início: mudar a colecção no corpo não
/// afecta as voltas. Um mapa dá a chave (1 variável) ou o par `(chave, valor)`.
#[inline(never)]
pub(crate) fn for_items(iterable: Value, vars: usize) -> EvalResult<Vec<Value>> {
    Ok(match iterable {
        // Um temporário não precisa de cópia: ninguém mais o vê.
        Value::List(xs) => match Rc::try_unwrap(xs) {
            Ok(xs) => xs.into_inner(),
            Err(xs) => xs.borrow().clone(),
        },
        Value::Map(m) => m
            .borrow()
            .iter()
            .map(|(k, v)| {
                let key = Value::Str(Rc::new(k.clone()));
                if vars == 1 {
                    key
                } else {
                    Value::Tuple(Rc::new(vec![key, v.clone()]))
                }
            })
            .collect(),
        Value::Set(s) => s.borrow().to_vec(),
        // Deque: snapshot da frente para trás (mutá-la no corpo não afecta a volta).
        Value::Object { ref type_name, ref data } if type_name.as_str() == "Deque" => {
            match data.downcast_ref::<crate::ds::DequeCell>() {
                Some(d) => crate::ds::deque_items(d),
                None => return Err(rt(Code::E0504, "bad Deque")),
            }
        }
        other => {
            return Err(rt(Code::E0504,
                format!("`for` only iterates over lists, maps, sets, bytes, deques and iterators, but this is {}", type_name(&other)),
            ))
        }
    })
}

#[cold]
#[inline(never)]
pub(crate) fn bad_arg(sig: &crate::typing::Sig, param: Name, check: &crate::typing::Check, v: &Value) -> Control {
    rt(Code::E0554, format!(
        "`{}`: parameter `{param}` expects {}, got {}",
        sig.fn_name,
        check.describe(),
        crate::typing::explain_mismatch(check, v)
    ))
}

#[cold]
#[inline(never)]
pub(crate) fn bad_let(name: &str, check: &crate::typing::Check, v: &Value) -> Control {
    rt(Code::E0566, format!(
        "`let {name}` is annotated as {}, but the value is {}",
        check.describe(),
        crate::typing::explain_mismatch(check, v)
    ))
}

#[cold]
#[inline(never)]
pub(crate) fn bad_ret(sig: &crate::typing::Sig, check: &crate::typing::Check, v: &Value) -> Control {
    rt(Code::E0555, format!(
        "`{}` is declared to return {}, but returned {}",
        sig.fn_name,
        check.describe(),
        crate::typing::explain_mismatch(check, v)
    ))
}

/// Limite de uma string construída por `repeat` (1 GiB). Acima disto o processo
/// abortaria por falta de memória em vez de devolver um erro-valor (E0559).
pub const MAX_STR_BYTES: usize = 1 << 30;

/// Limite de elementos de um range MATERIALIZADO (`let xs = 0..n`) — 2^25 ≈ 33,5M
/// inteiros (~1 GiB de `Value`s). Um `for i in 0..n` é preguiçoso e não tem limite.
pub const MAX_RANGE_LEN: usize = 1 << 25;

/// Índice de caracteres de uma string grande, em cache (ver [`str_char_at`]).
pub(crate) struct StrIndex {
    /// Mantém a string viva: o endereço do `Rc` é a chave, e assim não pode ser
    /// reutilizado por outra string enquanto a entrada existir.
    s: Rc<String>,
    /// Offsets em bytes de cada carácter (vazio se a string for ASCII).
    offsets: Vec<u32>,
    chars: usize,
}

// A cache é de UMA entrada (`TaskCtx::str_index`): o padrão quente é
// `for i in 0..n { s[i] }` sobre a mesma string. As strings são imutáveis
// (`Rc<String>` sem `RefCell`), por isso o índice nunca fica desactualizado.

/// Strings abaixo deste tamanho (bytes) são indexadas directamente — mais barato
/// que a cache.
const STR_INDEX_MIN: usize = 64;

/// `s[idx]` por CARÁCTER (code point), com negativos a contar do fim. Devolve
/// `(nº de caracteres, carácter)`. Antes era O(n) por acesso (colectava todos os
/// chars): um ciclo de 200k `s[i]` levava 13,5 s. Agora: ASCII → O(1) directo;
/// não-ASCII grande → índice de offsets construído uma vez e reutilizado.
fn str_char_at(s: &Rc<String>, idx: i64) -> (usize, Option<char>) {
    if s.len() < STR_INDEX_MIN {
        let n = s.chars().count();
        return (n, norm_index(idx, n).and_then(|i| s.chars().nth(i)));
    }
    task_ctx::with(|t| {
        let mut slot = t.str_index.borrow_mut();
        let hit = matches!(&*slot, Some(e) if Rc::ptr_eq(&e.s, s));
        if !hit {
            let (offsets, chars) = if s.is_ascii() {
                (Vec::new(), s.len())
            } else {
                let o: Vec<u32> = s.char_indices().map(|(b, _)| b as u32).collect();
                let n = o.len();
                (o, n)
            };
            *slot = Some(StrIndex { s: s.clone(), offsets, chars });
        }
        let e = slot.as_ref().expect("cache acabada de preencher");
        let n = e.chars;
        let c = norm_index(idx, n).and_then(|i| {
            let b = if e.offsets.is_empty() { i } else { e.offsets[i] as usize };
            s[b..].chars().next()
        });
        (n, c)
    })
}

/// Membro de módulo inexistente — ou PRIVADO (`_`-prefixado: não exportado, E0557).
#[cold]
#[inline(never)]
fn missing_member(mname: &str, name: &str) -> Control {
    if name.starts_with('_') {
        rt(Code::E0557, format!(
            "`{mname}.{name}` is private to module `{mname}` (names starting with `_` are not exported)"
        ))
    } else {
        rt(Code::E0544, format!("module `{mname}` has no member `{name}`"))
    }
}

/// Encontra o método `name` de um struct de tipo `tn`. Um tipo declarado resolve os
/// métodos no env do módulo que o DEFINE (identidade qualificada, ver `typing`) — o
/// `struct P` + `impl P` homónimo do chamador não pode sequestrar um `lib.P`. Tipos
/// sem registo (models, proxies antigos) mantêm o lookup no env do chamador.
#[inline(never)]
fn find_method(tn: &str, name: &str, env: &Env) -> Option<Value> {
    match crate::typing::type_info(tn) {
        Some(info) => lookup(&info.env, &format!("{}#{name}", info.bare)),
        None => lookup(env, &format!("{tn}#{name}")),
    }
}

/// Corre um setter. Uma atribuição (`x.prop = v`) não tem onde pôr um valor de retorno,
/// por isso um `Err(...)` devolvido pelo setter (ex.: validação) NÃO pode ser descartado
/// em silêncio: vira um erro de runtime que o nomeia.
fn call_setter(setter: Value, tn: &str, field: &str, obj: Value, v: Value) -> EvalResult<()> {
    match call(setter, vec![obj, v])? {
        Value::Result(false, e) => Err(rt(
            Code::E0612,
            format!(
                "the setter of `{tn}.{field}` returned Err({}) — an assignment cannot return it; \
                 use a method (e.g. `x.set_{field}(v)?`) when the caller should handle the error",
                crate::value::display(&e)
            ),
        )),
        _ => Ok(()),
    }
}

/// O setter da propriedade `tn.field`, ou E0612 se ela for só de leitura.
fn property_setter(tn: &str, field: &str, env: &Env) -> EvalResult<Value> {
    find_method(tn, &format!("@set:{field}"), env).ok_or_else(|| {
        rt(
            Code::E0612,
            format!("property `{tn}.{field}` is read-only — add `@setter fn {field}(self, value)` to assign it"),
        )
    })
}

/// `Nome { campo: valor, ... }` — valida o literal contra a declaração (campos
/// desconhecidos, em falta, ou do tipo errado → E0556) e cria a instância com a
/// identidade QUALIFICADA do tipo (`lib.P` se declarado no módulo `lib`).
#[inline(never)]
fn eval_struct_lit(name: &str, fields: &[(String, Expr)], env: &Env) -> EvalResult<Value> {
    let mut map = HashMap::with_capacity(fields.len());
    for (fname, fexpr) in fields {
        map.insert(fname.clone(), eval_expr(fexpr, env)?);
    }
    make_struct(name, fields.iter().map(|(f, _)| f.as_str()), map, env)
}

/// O [`eval_struct_lit`] com os campos já avaliados. `written` são os nomes pela ordem da fonte.
pub(crate) fn make_struct<'a>(
    name: &str,
    written: impl Iterator<Item = &'a str>,
    map: HashMap<String, Value>,
    env: &Env,
) -> EvalResult<Value> {
    // O nome do tipo resolve-se pelo proxy ligado no env do módulo (`P` → `lib.P`).
    let qual: Rc<String> = match lookup(env, name) {
        Some(Value::Struct { type_name, .. })
            if crate::typing::type_info(&type_name).is_some_and(|i| i.bare == name) =>
        {
            type_name
        }
        _ => Rc::new(name.to_string()),
    };
    if let Some(info) = crate::typing::type_info(&qual) {
        for fname in written {
            if !info.fields.iter().any(|(f, _)| f == fname) {
                let known: Vec<&str> = info.fields.iter().map(|(f, _)| f.as_str()).collect();
                return Err(rt(Code::E0556, format!(
                    "struct `{qual}` has no field `{fname}` (fields: {})", known.join(", ")
                )));
            }
        }
        let missing: Vec<&str> = info
            .fields
            .iter()
            .filter(|(f, _)| !map.contains_key(f))
            .map(|(f, _)| f.as_str())
            .collect();
        if !missing.is_empty() {
            return Err(rt(Code::E0556, format!(
                "struct `{qual}` literal is missing field(s): {}", missing.join(", ")
            )));
        }
        for (fname, check) in &info.fields {
            if let Some(v) = map.get(fname) {
                if !check.matches(v) {
                    return Err(rt(Code::E0556, format!(
                        "field `{qual}.{fname}` expects {}, got {}",
                        check.describe(),
                        crate::typing::explain_mismatch(check, v)
                    )));
                }
            }
        }
    }
    Ok(Value::Struct { type_name: qual, fields: Rc::new(RefCell::new(map)) })
}

/// Atribuição a um campo de um struct declarado: o valor tem de respeitar o tipo do
/// campo (E0556) — sem isto, `p.x = "s"` desfazia a validação do literal.
#[inline(never)]
fn check_field_assign(tn: &str, field: &str, v: &Value) -> EvalResult<()> {
    if let Some(info) = crate::typing::type_info(tn) {
        if let Some((_, check)) = info.fields.iter().find(|(f, _)| f == field) {
            if !check.matches(v) {
                return Err(rt(Code::E0556, format!(
                    "field `{tn}.{field}` expects {}, got {}",
                    check.describe(),
                    crate::typing::explain_mismatch(check, v)
                )));
            }
        }
    }
    Ok(())
}

// ── Handlers das expressões AI-nativas (fora de eval_expr para não inflar o frame) ──

#[inline(never)]
fn eval_ai_train(model: &Expr, config: &[(String, Expr)], method: &str, env: &Env) -> EvalResult<Value> {
    let recv = eval_expr(model, env)?;
    let cfg: Vec<(String, Value)> = config
        .iter()
        .map(|(k, e)| Ok((k.clone(), eval_expr(e, env)?)))
        .collect::<EvalResult<_>>()?;
    // O bloco de config de um `train`/`finetune` é um envelope de args NOMEADOS — é
    // `KwArgs` (não `Map`), para que a ponte (`extract_kwargs`) o reconheça como tal.
    let kw_map = Value::KwArgs(Rc::new(cfg));
    match &recv {
        Value::Object { type_name: tn, data } => {
            crate::modules::call_method(tn, method, data, &[kw_map])
                .ok_or_else(|| rt(Code::E0542, format!("`{tn}` has no method `{method}`")))?
                .map_err(native_err)
        }
        other => Err(rt(Code::E0543, format!("cannot `{method}` on {}", type_name(other)))),
    }
}

#[inline(never)]
fn eval_ai_infer(model: &Expr, input: &Expr, env: &Env) -> EvalResult<Value> {
    let recv = eval_expr(model, env)?;
    let inp = eval_expr(input, env)?;
    if let Value::Object { type_name: tn, data } = &recv {
        // `call_method_opt`: um tipo conhecido SEM o método devolve None (tenta o
        // candidato seguinte); um método que existe e falha devolve Some(Err) e o
        // erro propaga — sem isto o fallback predict→generate era código morto.
        if let Some(r) = crate::modules::call_method_opt(tn, "predict", data, std::slice::from_ref(&inp)) {
            return r.map_err(native_err);
        }
        // Defaults do `infer m on x` para geradores: max_tokens=64, temperature=0.0
        // (greedy/determinístico), seed=0 — documentados em doc/index.html; para
        // controlo fino usar `m.generate(...)` diretamente.
        if let Some(r) = crate::modules::call_method_opt(tn, "generate", data,
            &[inp, Value::Int(64), Value::Float(0.0), Value::Int(0)]) {
            return r.map_err(native_err);
        }
        return Err(rt(Code::E0542, format!("`{tn}` supports neither predict nor generate")));
    }
    Err(rt(Code::E0543, format!("cannot `infer` on {}", type_name(&recv))))
}

#[inline(never)]
fn eval_ai_embed(model: &Expr, input: &Expr, env: &Env) -> EvalResult<Value> {
    let recv = eval_expr(model, env)?;
    let inp = eval_expr(input, env)?;
    if let Value::Object { type_name: tn, data } = &recv {
        // Mesmo mecanismo de fallback do `infer`: embed→features (ver call_method_opt).
        if let Some(r) = crate::modules::call_method_opt(tn, "embed", data, std::slice::from_ref(&inp)) {
            return r.map_err(native_err);
        }
        if let Some(r) = crate::modules::call_method_opt(tn, "features", data, &[inp]) {
            return r.map_err(native_err);
        }
        return Err(rt(Code::E0542, format!("`{tn}` has no embed or features method")));
    }
    Err(rt(Code::E0543, format!("cannot `embed` on {}", type_name(&recv))))
}

/// Despacho PÚBLICO de um método built-in sobre um valor nativo (lista/conjunto/mapa/string/…)
/// — o MESMO `builtin_method` que `eval_expr` usa, exposto para a ponte de marshalling do backend
/// nativo (`ayize-rt-std`, AEP-0022 Fase 3). É o caminho honesto para as funções de ordem superior
/// de lista (`map`/`filter`/`reduce`/`find`/`sort_by`/`flat_map`/…): o nativo marshala o receptor e
/// o callback (este último como um `Value::NativeClosure` trampolim) e chama esta função, que corre
/// EXACTAMENTE a lógica do interpretador (`map` chama `call` por elemento, etc.) — equivalência por
/// construção. `Err(msg)` com o código `E05xx`/`E0542` se o método for desconhecido ou falhar.
pub fn dispatch_builtin_method(recv: &Value, name: &str, args: &[Value]) -> Result<Value, String> {
    match builtin_method(recv, name, args) {
        Some(r) => r.map_err(|c| c.into_message()),
        None => Err(crate::codes::err(Code::E0542,
            format!("`{}` has no method `{name}`", crate::value::type_name(recv)),
        )),
    }
}

/// Métodos built-in sobre valores nativos (listas, strings, tuplos). Devolve
/// `None` se `name` não for um método built-in do tipo de `recv` (segue para o
/// despacho de métodos de `type`). `Some(Err)` se for o método certo com aridade
/// errada.
/// Métodos O(n) (ou mais) de listas, conjuntos, strings e mapas — candidatos a correr fora do
/// token sobre dados grandes ([`crate::conc::native`]). Os restantes são O(1)/O(k) pequenos.
const LIST_HEAVY: &[&str] = &[
    "contains", "reverse", "sort", "index_of", "sum", "join", "min", "max", "mean", "unique",
    "flatten", "zip", "enumerate", "count", "sort_desc", "extend",
];
const SET_HEAVY: &[&str] = &["union", "inter", "diff", "to_list"];
const STR_HEAVY: &[&str] = &[
    "bytes", "upper", "lower", "trim", "contains", "replace", "split", "chars", "index_of",
    "reverse", "lines", "count", "rfind", "capitalize", "trim_start", "trim_end", "repeat",
];
const MAP_HEAVY: &[&str] = &["keys", "values", "entries", "merge"];

fn builtin_method(recv: &Value, name: &str, args: &[Value]) -> Option<EvalResult<Value>> {
    // `.len()` — comum a listas, strings e tuplos.
    if name == "len" {
        if !args.is_empty() {
            return Some(Err(rt(Code::E0545, "`len` takes no arguments".to_string())));
        }
        return match recv {
            Value::List(xs) => Some(Ok(Value::Int(xs.borrow().len() as i64))),
            Value::Set(s) => Some(Ok(Value::Int(s.borrow().len() as i64))),
            Value::Tuple(xs) => Some(Ok(Value::Int(xs.len() as i64))),
            Value::Str(s) => Some(Ok(Value::Int(s.chars().count() as i64))),
            Value::Map(m) => Some(Ok(Value::Int(m.borrow().len() as i64))),
            Value::Bytes(b) => Some(Ok(Value::Int(b.len() as i64))),
            _ => None,
        };
    }
    if let Err(m) = crate::arity::check(recv, name, args) {
        return Some(Err(native_err(m)));
    }
    // Os métodos O(n) dos contentores e strings seguem a regra GERAL (`conc::native`): sobre
    // dados grandes e sem callbacks, correm fora do token do escalonador. Os O(1) (`push`,
    // `get`, `first`, …) ficam sempre no token — senão cada chamada num ciclo seria um ponto de
    // troca de tarefa. As formas com callback (`map(fn)`, `sort_by(fn)`, …) ficam no token
    // (`may_call_back`) e cedem a vez nas chamadas (`maybe_yield`).
    let heavy = match recv {
        Value::List(_) => LIST_HEAVY.contains(&name),
        Value::Set(_) => SET_HEAVY.contains(&name),
        Value::Str(_) => STR_HEAVY.contains(&name),
        Value::Map(_) => MAP_HEAVY.contains(&name),
        Value::Bytes(_) => crate::bytes::HEAVY.contains(&name),
        _ => false,
    };
    let run = || -> Option<EvalResult<Value>> {
        // Métodos de lista (mutam in-place, como o `Rc<RefCell>` permite).
        if let Value::List(xs) = recv {
            return Some(list_method(xs, name, args));
        }
        // Métodos de conjunto (add/contains/remove/union/inter/diff — ver modules::set_method).
        if let Value::Set(s) = recv {
            let track = name == "add" && args.first().is_some_and(|v| crate::gc::tracks_in(s, v));
            let r = crate::modules::set_method(s, name, args).map_err(native_err);
            if track {
                crate::gc::note_container(recv);
            }
            return Some(r);
        }
        // Métodos de string.
        if let Value::Str(s) = recv {
            return Some(str_method(s, name, args));
        }
        // Métodos de mapa.
        if let Value::Map(m) = recv {
            return Some(map_method(m, name, args));
        }
        if let Value::Bytes(b) = recv {
            return Some(crate::bytes::method(b, name, args).map_err(native_err));
        }
        None
    };
    if matches!(recv, Value::List(_) | Value::Set(_) | Value::Str(_) | Value::Map(_) | Value::Bytes(_)) {
        if heavy {
            let mut inputs: Vec<&Value> = vec![recv];
            inputs.extend(args.iter());
            return crate::conc::native(&inputs, run);
        }
        return run();
    }
    // Métodos de Result: a forma fluente (`r.unwrap_or(x)`, `r.is_ok()`), a ler da
    // esquerda p/ a direita como o resto da linguagem (os builtins-livres mantêm-se).
    if let Value::Result(ok, inner) = recv {
        match name {
            "unwrap_or" => {
                // O default é obrigatório (antes faltava em silêncio e virava `nil`).
                let Some(default) = args.first().cloned() else {
                    return Some(Err(rt(Code::E0533, "`unwrap_or` needs a default value: r.unwrap_or(d)")));
                };
                return Some(Ok(if *ok { (**inner).clone() } else { default }));
            }
            "is_ok" => return Some(Ok(Value::Bool(*ok))),
            "is_err" => return Some(Ok(Value::Bool(!*ok))),
            _ => {}
        }
    }
    None
}

/// Ordem total entre valores comparáveis (números entre si; strings entre si). `None` se
/// os tipos não forem comparáveis. Usada pelo `sort`.
fn cmp_values(a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => Some(x.cmp(y)),
        (Value::Float(x), Value::Float(y)) => x.partial_cmp(y),
        (Value::Int(x), Value::Float(y)) => (*x as f64).partial_cmp(y),
        (Value::Float(x), Value::Int(y)) => x.partial_cmp(&(*y as f64)),
        (Value::Str(x), Value::Str(y)) => Some(x.cmp(y)),
        (Value::Bytes(x), Value::Bytes(y)) => Some(x[..].cmp(&y[..])),
        _ => None,
    }
}

/// Ordem TOTAL para `sort`/`sort_by`/`sort_desc`: `NaN` vai SEMPRE para o fim (em
/// ambos os sentidos, como o `na_position="last"` do pandas). Antes, um `NaN` dava
/// `Equal` contra tudo — uma relação não-transitiva que deixava a lista meio-ordenada
/// conforme a posição do `NaN` (auditoria 2026-12). Pares não comparáveis (tipos
/// mistos em `sort_by`) continuam `Equal` (o sort é estável: mantêm a ordem).
fn sort_cmp(a: &Value, b: &Value, desc: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let is_nan = |v: &Value| matches!(v, Value::Float(f) if f.is_nan());
    match (is_nan(a), is_nan(b)) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => {
            let o = cmp_values(a, b).unwrap_or(Ordering::Equal);
            if desc { o.reverse() } else { o }
        }
    }
}

/// Métodos built-in de lista: `push`/`pop`/`contains`/`get`/`sort`/`reverse`/… (E0542 se
/// desconhecido).
/// Agregação numérica de uma lista (`min`/`max`/`mean`). Lista vazia → `nil`.
/// `min`/`max` preservam `int` se a lista for toda de inteiros; `mean` é sempre float.
fn list_aggregate(xs: &Rc<RefCell<Vec<Value>>>, op: &str) -> EvalResult<Value> {
    let b = xs.borrow();
    let mut all_int = true;
    let mut ints: Vec<i64> = Vec::new();
    let mut nums: Vec<f64> = Vec::with_capacity(b.len());
    for v in b.iter() {
        match v {
            Value::Int(n) => {
                ints.push(*n);
                nums.push(*n as f64);
            }
            Value::Float(f) => {
                all_int = false;
                nums.push(*f);
            }
            other => {
                return Err(rt(Code::E0546, format!("`{op}` needs numbers, found {}", type_name(other))))
            }
        }
    }
    if nums.is_empty() {
        return Ok(Value::Nil);
    }
    // Ints puros: min/max por comparação i64 EXATA — o desvio por f64 perdia precisão
    // acima de 2^53 e podia devolver um inteiro que nem sequer está na lista.
    if all_int && op != "mean" {
        let r = if op == "min" { ints.iter().copied().min() } else { ints.iter().copied().max() };
        if let Some(n) = r {
            return Ok(Value::Int(n));
        }
    }
    // `NaN` propaga (como `numpy.min`/`max`): o `f64::min` ignorava-o em silêncio e
    // `[1.0, NaN].max()` dava `1.0` — um dado inválido passava por válido.
    if op != "mean" && nums.iter().any(|f| f.is_nan()) {
        return Ok(Value::Float(f64::NAN));
    }
    let r = match op {
        "min" => nums.iter().copied().fold(f64::INFINITY, f64::min),
        "max" => nums.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        _ => nums.iter().sum::<f64>() / nums.len() as f64, // mean
    };
    Ok(Value::Float(r))
}

/// O segundo argumento de `get(onde, omissão)`, ou nil.
fn or_default(args: &[Value]) -> Value {
    args.get(1).cloned().unwrap_or(Value::Nil)
}

/// `f(x)` como resposta de sim ou não. Outro tipo é erro: contá-lo como `false` escondia o engano.
fn passes(f: &Value, x: Value, method: &str) -> EvalResult<bool> {
    match call(f.clone(), vec![x])? {
        Value::Bool(b) => Ok(b),
        other => Err(rt(Code::E0546,
            format!("`{method}` function must return a boolean, got {}", type_name(&other)),
        )),
    }
}

fn list_method(xs: &Rc<RefCell<Vec<Value>>>, name: &str, args: &[Value]) -> EvalResult<Value> {
    match name {
        "push" => {
            let v = args
                .first()
                .cloned()
                .ok_or_else(|| rt(Code::E0546, "`push` is missing an argument"))?;
            let track = crate::gc::tracks_in(xs, &v);
            xs.borrow_mut().push(v);
            if track {
                crate::gc::note_container(&Value::List(xs.clone()));
            }
            Ok(Value::Nil)
        }
        // remove e devolve o último elemento; `nil` se a lista estiver vazia.
        "pop" => Ok(xs.borrow_mut().pop().unwrap_or(Value::Nil)),
        // `first`/`last` — o 1.º/último elemento, ou `nil` se a lista estiver vazia (suave).
        "first" => Ok(xs.borrow().first().cloned().unwrap_or(Value::Nil)),
        "last" => Ok(xs.borrow().last().cloned().unwrap_or(Value::Nil)),
        "contains" => {
            let v = args.first().ok_or_else(|| rt(Code::E0546, "`contains` is missing an argument"))?;
            Ok(Value::Bool(xs.borrow().iter().any(|x| x == v)))
        }
        // Acesso SEGURO por índice: `nil` fora dos limites (vs `xs[i]`, que dá erro).
        // Regra única: `.get` = suave (nil); `[]` = estrito (erro). Negativos contam
        // do fim em AMBOS (`.get(-1)` = último, igual a `xs[-1]`). `get(i, d)`: `d` em vez de nil.
        "get" => {
            let i = match args.first() {
                Some(Value::Int(n)) => *n,
                _ => return Err(rt(Code::E0546, "`get` expects an integer index")),
            };
            let b = xs.borrow();
            Ok(norm_index(i, b.len()).map(|k| b[k].clone()).unwrap_or_else(|| or_default(args)))
        }
        // `reverse()` → nova lista invertida.
        "reverse" => {
            let mut items: Vec<Value> = xs.borrow().clone();
            items.reverse();
            Ok(Value::List(Rc::new(RefCell::new(items))))
        }
        // `sort()` → nova lista ordenada (lista toda de números, de strings ou de bytes).
        "sort" => {
            let mut items: Vec<Value> = xs.borrow().clone();
            let all_num = items.iter().all(|v| matches!(v, Value::Int(_) | Value::Float(_)));
            let all_str = items.iter().all(|v| matches!(v, Value::Str(_)));
            let all_bytes = items.iter().all(|v| matches!(v, Value::Bytes(_)));
            if !all_num && !all_str && !all_bytes {
                return Err(rt(Code::E0546, "`sort` needs a list of all-numbers, all-strings or all-bytes"));
            }
            items.sort_by(|a, b| sort_cmp(a, b, false));
            Ok(Value::List(Rc::new(RefCell::new(items))))
        }
        // `index_of(v)` → índice da 1ª ocorrência, ou -1 se não existir.
        "index_of" => {
            let v = args.first().ok_or_else(|| rt(Code::E0546, "`index_of` needs an argument"))?;
            let pos = xs.borrow().iter().position(|x| x == v).map(|i| i as i64).unwrap_or(-1);
            Ok(Value::Int(pos))
        }
        // `sum()` → soma dos números (int se todos int; senão float). A soma inteira é
        // VERIFICADA: um wraparound silencioso de i64 seria a mesma classe de bug que
        // o E0521 do `int_binop` existe para matar.
        "sum" => {
            let mut int_acc = 0i64;
            let mut float_acc = 0f64;
            let mut is_float = false;
            let mut overflowed = false;
            for v in xs.borrow().iter() {
                match v {
                    Value::Int(n) => {
                        let (s, o) = int_acc.overflowing_add(*n);
                        int_acc = s;
                        overflowed |= o;
                        float_acc += *n as f64;
                    }
                    Value::Float(f) => {
                        is_float = true;
                        float_acc += f;
                    }
                    other => {
                        return Err(rt(Code::E0546, format!("`sum` needs numbers, found {}", type_name(other))))
                    }
                }
            }
            if is_float {
                Ok(Value::Float(float_acc))
            } else if overflowed {
                Err(rt(Code::E0521, "integer overflow in `sum` (result exceeds the i64 range)"))
            } else {
                Ok(Value::Int(int_acc))
            }
        }
        // `join(sep)` — junta uma lista de strings com o separador → string (inverso do split).
        "join" => {
            let sep = match args.first() {
                Some(Value::Str(s)) => s.to_string(),
                _ => return Err(rt(Code::E0546, "`join` expects a string separator")),
            };
            let borrow = xs.borrow();
            let mut parts = Vec::with_capacity(borrow.len());
            for x in borrow.iter() {
                match x {
                    Value::Str(s) => parts.push(s.to_string()),
                    other => {
                        return Err(rt(Code::E0546,
                            format!("`join` needs a list of strings, found {}", type_name(other)),
                        ))
                    }
                }
            }
            Ok(Value::Str(Rc::new(parts.join(&sep))))
        }
        // `map(f)` — aplica `f` a cada elemento → nova lista. `f` é uma função/closure.
        "map" => {
            let f = args.first().cloned().ok_or_else(|| rt(Code::E0546, "`map` needs a function"))?;
            let items: Vec<Value> = xs.borrow().clone(); // snapshot (f não segura o borrow)
            let mut out = Vec::with_capacity(items.len());
            for x in items {
                out.push(call(f.clone(), vec![x])?);
            }
            Ok(Value::List(Rc::new(RefCell::new(out))))
        }
        // `reduce(f, init)` — a terceira perna do banco (a par de `map`/`filter`):
        // dobra a lista da esquerda p/ a direita, `acc = f(acc, x)`.
        "reduce" => {
            let f = args.first().cloned().ok_or_else(|| rt(Code::E0546, "`reduce` needs a function"))?;
            let mut acc = args.get(1).cloned().ok_or_else(|| {
                rt(Code::E0533, "`reduce` needs an initial value: reduce(f, init)")
            })?;
            let items: Vec<Value> = xs.borrow().clone();
            for x in items {
                acc = call(f.clone(), vec![acc, x])?;
            }
            Ok(acc)
        }
        // Agregações numéricas comuns (números; lista vazia → nil p/ min/max/mean).
        "min" | "max" | "mean" => list_aggregate(xs, name),
        // `any(f)`/`all(f)` — algum/todos os elementos passam em `f`; pára no primeiro que decide.
        // Sem `f`, a lista é ela própria de booleanos. O argumento nunca é ignorado: `xs.any(f)`
        // chegou a responder `false` sem chamar `f`.
        "any" | "all" => {
            let want = name == "any";
            let Some(f) = args.first() else {
                let hit = xs.borrow().iter().any(|v| matches!(v, Value::Bool(true)) == want);
                return Ok(Value::Bool(hit == want));
            };
            // Verificado antes do ciclo: numa lista vazia, `call` nunca o diria.
            if crate::fp::callable(Some(f), name).is_err() {
                return Err(rt(Code::E0546, format!("`{name}` expects a function, got {}", type_name(f))));
            }
            let snap: Vec<Value> = xs.borrow().clone(); // snapshot (ver `find`)
            for x in snap {
                if passes(f, x, name)? == want {
                    return Ok(Value::Bool(want));
                }
            }
            Ok(Value::Bool(!want))
        }
        // `filter(f)` — mantém os elementos em que `f(x)` é `true`. `f` devolve um bool.
        "filter" => {
            let f = args.first().cloned().ok_or_else(|| rt(Code::E0546, "`filter` needs a function"))?;
            let items: Vec<Value> = xs.borrow().clone();
            let mut out = Vec::new();
            for x in items {
                if passes(&f, x.clone(), name)? {
                    out.push(x);
                }
            }
            Ok(Value::List(Rc::new(RefCell::new(out))))
        }
        // `find(f)` → 1.º elemento onde `f(x)` é true, ou nil. `position(f)` → índice ou -1.
        "find" => {
            let f = args.first().cloned().ok_or_else(|| rt(Code::E0546, "`find` needs a function"))?;
            // Snapshot ANTES de chamar código do utilizador: um `for x in xs.borrow().clone()`
            // mantém o `Ref` temporário vivo durante TODO o ciclo, e um callback que mutasse
            // a lista (`xs.push(..)`) rebentava num pânico de double-borrow (E0500).
            let snap: Vec<Value> = xs.borrow().clone();
            for x in snap {
                if passes(&f, x.clone(), name)? {
                    return Ok(x);
                }
            }
            Ok(Value::Nil)
        }
        "position" => {
            let f = args.first().cloned().ok_or_else(|| rt(Code::E0546, "`position` needs a function"))?;
            let snap: Vec<Value> = xs.borrow().clone(); // snapshot (ver `find`)
            for (i, x) in snap.into_iter().enumerate() {
                if passes(&f, x, name)? {
                    return Ok(Value::Int(i as i64));
                }
            }
            Ok(Value::Int(-1))
        }
        // `count(v)` → quantas vezes `v` ocorre (por igualdade).
        "count" => {
            let v = args.first().ok_or_else(|| rt(Code::E0546, "`count` needs an argument"))?;
            Ok(Value::Int(xs.borrow().iter().filter(|x| *x == v).count() as i64))
        }
        "is_empty" => Ok(Value::Bool(xs.borrow().is_empty())),
        // `sort_by(f)` → ordena pela chave `f(x)`; `sort_desc()` → ordem decrescente.
        "sort_by" => {
            let f = args.first().cloned().ok_or_else(|| rt(Code::E0546, "`sort_by` needs a key function"))?;
            let mut keyed: Vec<(Value, Value)> = Vec::new();
            let snap: Vec<Value> = xs.borrow().clone(); // snapshot (ver `find`)
            for x in snap {
                let k = call(f.clone(), vec![x.clone()])?;
                keyed.push((k, x));
            }
            keyed.sort_by(|a, b| sort_cmp(&a.0, &b.0, false));
            Ok(Value::List(Rc::new(RefCell::new(keyed.into_iter().map(|(_, x)| x).collect()))))
        }
        "sort_desc" => {
            let mut items: Vec<Value> = xs.borrow().clone();
            items.sort_by(|a, b| sort_cmp(a, b, true));
            Ok(Value::List(Rc::new(RefCell::new(items))))
        }
        // `unique()` → remove duplicados preservando a ordem.
        "unique" => {
            let mut seen: Vec<Value> = Vec::new();
            for x in xs.borrow().iter() {
                if !seen.iter().any(|y| y == x) {
                    seen.push(x.clone());
                }
            }
            Ok(Value::List(Rc::new(RefCell::new(seen))))
        }
        // `flatten()` → achata um nível; `flat_map(f)` → map + flatten.
        "flatten" => {
            let mut out = Vec::new();
            for x in xs.borrow().iter() {
                match x {
                    Value::List(inner) => out.extend(inner.borrow().iter().cloned()),
                    other => out.push(other.clone()),
                }
            }
            Ok(Value::List(Rc::new(RefCell::new(out))))
        }
        "flat_map" => {
            let f = args.first().cloned().ok_or_else(|| rt(Code::E0546, "`flat_map` needs a function"))?;
            let mut out = Vec::new();
            let snap: Vec<Value> = xs.borrow().clone(); // snapshot (ver `find`)
            for x in snap {
                match call(f.clone(), vec![x])? {
                    Value::List(inner) => out.extend(inner.borrow().iter().cloned()),
                    other => out.push(other),
                }
            }
            Ok(Value::List(Rc::new(RefCell::new(out))))
        }
        // `zip(other)` → lista de tuplos `(a, b)` (até ao mais curto).
        "zip" => {
            let other = match args.first() {
                Some(Value::List(o)) => o.borrow().clone(),
                _ => return Err(rt(Code::E0546, "`zip` expects a list")),
            };
            let me = xs.borrow();
            let out: Vec<Value> = me
                .iter()
                .zip(other.iter())
                .map(|(a, b)| Value::Tuple(Rc::new(vec![a.clone(), b.clone()])))
                .collect();
            Ok(Value::List(Rc::new(RefCell::new(out))))
        }
        // `enumerate()` → lista de tuplos `(índice, elemento)`.
        "enumerate" => {
            let out: Vec<Value> = xs
                .borrow()
                .iter()
                .enumerate()
                .map(|(i, x)| Value::Tuple(Rc::new(vec![Value::Int(i as i64), x.clone()])))
                .collect();
            Ok(Value::List(Rc::new(RefCell::new(out))))
        }
        // `slice(a, b)` / `take(n)` / `drop(n)` → sublistas (índices saturados).
        "slice" => {
            let b = xs.borrow();
            let pick = |v: Option<&Value>| -> EvalResult<usize> {
                match v {
                    Some(Value::Int(n)) if *n >= 0 => Ok((*n as usize).min(b.len())),
                    _ => Err(rt(Code::E0546, "`slice` expects two non-negative integers")),
                }
            };
            let (a, e) = (pick(args.first())?, pick(args.get(1))?);
            if a > e {
                return Err(rt(Code::E0546, format!("`slice` start ({a}) is after end ({e})")));
            }
            Ok(Value::List(Rc::new(RefCell::new(b[a..e].to_vec()))))
        }
        "take" => {
            let n = match args.first() {
                Some(Value::Int(n)) if *n >= 0 => *n as usize,
                _ => return Err(rt(Code::E0546, "`take` expects a non-negative integer")),
            };
            let b = xs.borrow();
            Ok(Value::List(Rc::new(RefCell::new(b[..n.min(b.len())].to_vec()))))
        }
        "drop" => {
            let n = match args.first() {
                Some(Value::Int(n)) if *n >= 0 => *n as usize,
                _ => return Err(rt(Code::E0546, "`drop` expects a non-negative integer")),
            };
            let b = xs.borrow();
            Ok(Value::List(Rc::new(RefCell::new(b[n.min(b.len())..].to_vec()))))
        }
        // mutações: `insert(i, v)`, `remove_at(i)`, `extend(other)`, `clear()`.
        "insert" => {
            let i = match args.first() {
                Some(Value::Int(n)) if *n >= 0 => *n as usize,
                _ => return Err(rt(Code::E0546, "`insert` expects (index, value)")),
            };
            let v = args.get(1).cloned().ok_or_else(|| rt(Code::E0546, "`insert` expects (index, value)"))?;
            let track = crate::gc::tracks_in(xs, &v);
            {
                let mut b = xs.borrow_mut();
                if i > b.len() {
                    return Err(rt(Code::E0546, format!("`insert` index {i} out of bounds (len {})", b.len())));
                }
                b.insert(i, v);
            }
            if track {
                crate::gc::note_container(&Value::List(xs.clone()));
            }
            Ok(Value::Nil)
        }
        "remove_at" => {
            let i = match args.first() {
                Some(Value::Int(n)) if *n >= 0 => *n as usize,
                _ => return Err(rt(Code::E0546, "`remove_at` expects an index")),
            };
            let mut b = xs.borrow_mut();
            if i >= b.len() {
                return Err(rt(Code::E0546, format!("`remove_at` index {i} out of bounds (len {})", b.len())));
            }
            Ok(b.remove(i))
        }
        "extend" => {
            let other = match args.first() {
                Some(Value::List(o)) => o.borrow().clone(),
                _ => return Err(rt(Code::E0546, "`extend` expects a list")),
            };
            let track = other.iter().any(|v| crate::gc::tracks_in(xs, v));
            xs.borrow_mut().extend(other);
            if track {
                crate::gc::note_container(&Value::List(xs.clone()));
            }
            Ok(Value::Nil)
        }
        "clear" => {
            xs.borrow_mut().clear();
            Ok(Value::Nil)
        }
        _ => Err(rt(Code::E0542, format!("list has no method `{name}`"))),
    }
}

/// Métodos built-in de mapa: `keys`/`values`/`contains`/`get`. Erro (E0542) se desconhecido.
fn map_method(
    m: &Rc<RefCell<crate::value::OrderedMap<Value>>>,
    name: &str,
    args: &[Value],
) -> EvalResult<Value> {
    let key_arg = |i: usize| -> EvalResult<String> {
        match args.get(i) {
            Some(Value::Str(s)) => Ok((**s).clone()),
            Some(other) => Err(rt(Code::E0546,
                format!("`{name}` expects a string key, got {}", type_name(other)),
            )),
            None => Err(rt(Code::E0546, format!("`{name}` is missing a key argument"))),
        }
    };
    match name {
        "keys" => Ok(Value::List(Rc::new(RefCell::new(
            m.borrow()
                .iter()
                .map(|(k, _)| Value::Str(Rc::new(k.clone())))
                .collect(),
        )))),
        "values" => Ok(Value::List(Rc::new(RefCell::new(
            m.borrow().iter().map(|(_, v)| v.clone()).collect(),
        )))),
        // `contains` — pertença de uma chave (também via `k in mapa`). Uma só grafia,
        // consistente com `set.contains`.
        "contains" => {
            let k = key_arg(0)?;
            Ok(Value::Bool(m.borrow().contains_key(&k)))
        }
        // `get` devolve nil se a chave não existir (acesso seguro, vs `m[k]`); `get(k, d)` devolve `d`.
        // Uma chave que existe com o valor nil dá nil: a omissão é para a chave que falta.
        "get" => {
            let k = key_arg(0)?;
            Ok(m.borrow().get(&k).cloned().unwrap_or_else(|| or_default(args)))
        }
        // `remove(k)` → remove a chave e devolve o valor (ou nil se ausente).
        "remove" => {
            let k = key_arg(0)?;
            Ok(m.borrow_mut().remove_key(&k).unwrap_or(Value::Nil))
        }
        // `merge(other)` → copia as entradas de `other` (sobrescreve as existentes).
        "merge" => {
            let other = match args.first() {
                Some(Value::Map(o)) => o.borrow().clone(),
                _ => return Err(rt(Code::E0546, "`merge` expects a map")),
            };
            let track = other.values().any(|v| crate::gc::tracks_in(m, v));
            {
                let mut b = m.borrow_mut();
                for (k, v) in other {
                    b.insert(k, v);
                }
            }
            if track {
                crate::gc::note_container(&Value::Map(m.clone()));
            }
            Ok(Value::Nil)
        }
        // `entries()` → lista de tuplos `(chave, valor)`.
        "entries" => Ok(Value::List(Rc::new(RefCell::new(
            m.borrow()
                .iter()
                .map(|(k, v)| Value::Tuple(Rc::new(vec![Value::Str(Rc::new(k.clone())), v.clone()])))
                .collect(),
        )))),
        "is_empty" => Ok(Value::Bool(m.borrow().is_empty())),
        _ => Err(rt(Code::E0542, format!("map has no method `{name}`"))),
    }
}

/// Argumento de string posicional para um método built-in.
fn str_arg(args: &[Value], i: usize, method: &str) -> EvalResult<String> {
    match args.get(i) {
        Some(Value::Str(s)) => Ok(s.to_string()),
        Some(other) => Err(rt(Code::E0546,
            format!(
                "`{method}` expects a string argument, got {}",
                type_name(other)
            ),
        )),
        None => Err(rt(Code::E0546, format!("`{method}` is missing an argument"))),
    }
}

/// Métodos built-in de string. Erro (E0542) se o método não existir.
fn str_method(s: &str, name: &str, args: &[Value]) -> EvalResult<Value> {
    let s_val = |x: String| Ok(Value::Str(Rc::new(x)));
    match name {
        "to_bytes" => Ok(crate::bytes::value(s.as_bytes().to_vec())),
        "bytes" => Ok(Value::List(Rc::new(RefCell::new(
            s.bytes().map(|b| Value::Int(b as i64)).collect(),
        )))),
        "upper" => s_val(s.to_uppercase()),
        "lower" => s_val(s.to_lowercase()),
        "trim" => s_val(s.trim().to_string()),
        "contains" => Ok(Value::Bool(s.contains(&str_arg(args, 0, "contains")?))),
        "starts_with" => Ok(Value::Bool(s.starts_with(&str_arg(
            args,
            0,
            "starts_with",
        )?))),
        "ends_with" => Ok(Value::Bool(s.ends_with(&str_arg(args, 0, "ends_with")?))),
        "replace" => s_val(s.replace(&str_arg(args, 0, "replace")?, &str_arg(args, 1, "replace")?)),
        "split" => {
            let sep = str_arg(args, 0, "split")?;
            let parts: Vec<Value> = if sep.is_empty() {
                s.chars()
                    .map(|c| Value::Str(Rc::new(c.to_string())))
                    .collect()
            } else {
                s.split(&sep)
                    .map(|p| Value::Str(Rc::new(p.to_string())))
                    .collect()
            };
            Ok(Value::List(Rc::new(RefCell::new(parts))))
        }
        // `chars()` → lista de strings de 1 carácter.
        "chars" => Ok(Value::List(Rc::new(RefCell::new(
            s.chars().map(|c| Value::Str(Rc::new(c.to_string()))).collect(),
        )))),
        // `to_int()`/`to_float()` → Result (parse seguro; compõe com `?`). Espaços nas pontas
        // são ignorados.
        "to_int" => Ok(match s.trim().parse::<i64>() {
            Ok(n) => Value::Result(true, Rc::new(Value::Int(n))),
            Err(_) => Value::Result(false, Rc::new(Value::Str(Rc::new(format!("cannot parse `{s}` as int"))))),
        }),
        "to_float" => Ok(match s.trim().parse::<f64>() {
            Ok(x) => Value::Result(true, Rc::new(Value::Float(x))),
            Err(_) => Value::Result(false, Rc::new(Value::Str(Rc::new(format!("cannot parse `{s}` as float"))))),
        }),
        // `index_of(sub)` → índice (em caracteres) da 1ª ocorrência, ou -1.
        "index_of" => {
            let sub = str_arg(args, 0, "index_of")?;
            let pos = match s.find(&sub) {
                Some(byte) => s[..byte].chars().count() as i64,
                None => -1,
            };
            Ok(Value::Int(pos))
        }
        // `repeat(n)` → a string repetida `n` vezes.
        "repeat" => {
            let n = match args.first() {
                Some(Value::Int(k)) if *k >= 0 => *k as usize,
                _ => return Err(rt(Code::E0546, "`repeat` expects a non-negative integer")),
            };
            // `s.repeat(n)` com `len * n` acima do limite abortava (capacity overflow /
            // OOM) em vez de devolver um erro.
            match s.len().checked_mul(n) {
                Some(total) if total <= MAX_STR_BYTES => s_val(s.repeat(n)),
                _ => Err(rt(Code::E0559, format!(
                    "`repeat({n})` of a {}-byte string exceeds the string size limit ({MAX_STR_BYTES} bytes)",
                    s.len()
                ))),
            }
        }
        // `slice(start, end)` → substring por caracteres `[start, end)` (índices saturados).
        "slice" => {
            let chars: Vec<char> = s.chars().collect();
            let idx = |i: usize| -> Result<usize, Control> {
                match args.get(i) {
                    Some(Value::Int(n)) if *n >= 0 => Ok((*n as usize).min(chars.len())),
                    _ => Err(rt(Code::E0546, "`slice` expects two non-negative integer indices")),
                }
            };
            let (a, b) = (idx(0)?, idx(1)?);
            if a > b {
                return Err(rt(Code::E0546, format!("`slice` start ({a}) is after end ({b})")));
            }
            s_val(chars[a..b].iter().collect())
        }
        "trim_start" => s_val(s.trim_start().to_string()),
        "trim_end" => s_val(s.trim_end().to_string()),
        "is_empty" => Ok(Value::Bool(s.is_empty())),
        "reverse" => s_val(s.chars().rev().collect()),
        // `lines()` → lista de linhas (sem o `\n`).
        "lines" => Ok(Value::List(Rc::new(RefCell::new(
            s.lines().map(|l| Value::Str(Rc::new(l.to_string()))).collect(),
        )))),
        // `count(sub)` → número de ocorrências (não sobrepostas) de `sub`.
        "count" => {
            let sub = str_arg(args, 0, "count")?;
            Ok(Value::Int(if sub.is_empty() { 0 } else { s.matches(&sub).count() as i64 }))
        }
        // `rfind(sub)` → índice (em caracteres) da ÚLTIMA ocorrência, ou -1.
        "rfind" => {
            let sub = str_arg(args, 0, "rfind")?;
            let pos = match s.rfind(&sub) {
                Some(byte) => s[..byte].chars().count() as i64,
                None => -1,
            };
            Ok(Value::Int(pos))
        }
        // `capitalize()` → primeira letra maiúscula, resto minúsculo.
        "capitalize" => {
            let mut it = s.chars();
            let out = match it.next() {
                Some(c) => c.to_uppercase().collect::<String>() + &it.as_str().to_lowercase(),
                None => String::new(),
            };
            s_val(out)
        }
        // `pad_start(width, [ch])` / `pad_end(...)` → preenche até `width` caracteres.
        "pad_start" | "pad_end" => {
            let width = match args.first() {
                Some(Value::Int(n)) if *n >= 0 => *n as usize,
                _ => return Err(rt(Code::E0546, "`pad` expects a non-negative width")),
            };
            let ch = match args.get(1) {
                Some(Value::Str(c)) if c.chars().count() == 1 => c.chars().next().unwrap(),
                None => ' ',
                _ => return Err(rt(Code::E0546, "`pad` fill must be a single character")),
            };
            let len = s.chars().count();
            if len >= width {
                return s_val(s.to_string());
            }
            let pad: String = std::iter::repeat_n(ch, width - len).collect();
            s_val(if name == "pad_start" { pad + s } else { s.to_string() + &pad })
        }
        _ => Err(rt(Code::E0542, format!("string has no method `{name}`"))),
    }
}

/// Avalia a lista de `CallArg` de uma chamada de função.
///
/// - Args posicionais → avaliados e empurrados diretamente para `argv`.
/// - Args nomeados → recolhidos num `Value::Map` e acrescentados como último arg.
///
/// Deste modo, funções nativas que aceitam args nomeados detetam-no com
/// `extract_kwargs(args)` (em `modules.rs`); chamadas sem args nomeados ficam
/// idênticas ao comportamento anterior (compatibilidade total).
pub(crate) fn eval_call_args(args: &[CallArg], env: &Env) -> EvalResult<Vec<Value>> {
    let mut positional = Vec::with_capacity(args.len());
    let mut named: Vec<(String, Value)> = Vec::new();
    for arg in args {
        match arg {
            CallArg::Positional(e) => positional.push(eval_expr(e, env)?),
            CallArg::Named(n, e) => named.push((n.clone(), eval_expr(e, env)?)),
        }
    }
    if !named.is_empty() {
        // Usa Value::KwArgs (não Value::Map) para que extract_kwargs nunca confunda
        // um mapa passado pelo utilizador como argumento com o envelope de named args.
        positional.push(Value::KwArgs(Rc::new(named)));
    }
    Ok(positional)
}

/// O que toda a chamada faz à entrada: conta a profundidade (até o `DepthGuard` morrer) e cede a vez.
#[inline]
fn enter_call() -> EvalResult<DepthGuard> {
    // Limite de profundidade (H2): apanha recursão infinita/patológica como erro
    // limpo, em vez de deixar a stack do SO transbordar e abortar o processo.
    let depth = task_ctx::with(|t| {
        let n = t.call_depth.get() + 1;
        t.call_depth.set(n);
        if n > t.max_call_depth.get() {
            t.max_call_depth.set(n);
        }
        n
    });
    let guard = DepthGuard;
    if depth > MAX_CALL_DEPTH {
        return Err(too_deep());
    }
    // preempção cooperativa também na recursão (um `fn f() { f2() }` sem ciclos).
    crate::conc::maybe_yield().map_err(native_err)?;
    Ok(guard)
}

#[cold]
#[inline(never)]
pub(crate) fn too_deep() -> Control {
    rt(Code::E0522, format!("recursion limit exceeded ({MAX_CALL_DEPTH}); possible infinite recursion"))
}

/// `c(args)` no motor de bytecode, com os argumentos avaliados directamente para os registos. `None` se a
/// chamada ficar no avaliador.
#[inline(never)]
fn call_compiled(c: &Rc<Closure>, args: &[CallArg], env: &Env) -> EvalResult<Option<Value>> {
    if args.len() != c.params.len() || args.iter().any(|a| matches!(a, CallArg::Named(..))) || !crate::vm::ready(c) {
        return Ok(None);
    }
    let mut regs = crate::vm::Regs::new();
    for (i, a) in args.iter().enumerate() {
        regs.set(i, eval_expr(a.expr(), env)?);
    }
    let _guard = enter_call()?;
    crate::vm::run(c.clone(), regs).map(Some)
}

/// Corre uma closure cujos argumentos já estão ligados em `local`.
fn run_closure(c: &Closure, local: &Env) -> EvalResult<Value> {
    let Closure { name, body, sig, .. } = c;
    // Empilha o frame (para o traceback); desempilha sempre ao sair.
    // Anotações verificadas (tipagem gradual, ver `typing`): os argumentos são
    // verificados no ponto de chamada (antes de empilhar o frame do callee).
    if let Some(s) = sig {
        check_args(s, local)?;
    }
    let _dbg = (crate::debug::enabled() && crate::debug::push_frame(name, body)).then_some(DebugFrameGuard);
    task_ctx::with(|t| {
        crate::profile::tick(t);
        t.frames.borrow_mut().push((name.clone(), 0, 0..0));
    });
    let _frame = FrameGuard;
    let out = match exec_block(body, local) {
        Ok(Flow::Return(v)) => Ok(v),
        // Normal/Break/Continue no topo de uma função produzem `nil`.
        // (`break`/`continue` fora de ciclo são apanhados pela sema, E0451.)
        Ok(_) => Ok(Value::Nil),
        // O `?` desenrolou até aqui: a função retorna `Err(e)` (re-embrulha).
        Err(Control::Propagate(e)) => Ok(Value::Result(false, Rc::new(e))),
        Err(err) => Err(err),
    };
    match (sig, out) {
        (Some(s), Ok(v)) => {
            check_ret(s, &v)?;
            Ok(v)
        }
        (_, out) => out,
    }
}

/// O escopo de `c(args)`, com os argumentos avaliados directamente para lá. `None` se a chamada não for a
/// simples (argumentos nomeados, ou outro número deles): segue pelo [`call`], que dá os erros.
#[inline]
fn direct_scope(c: &Closure, args: &[CallArg], env: &Env) -> EvalResult<Option<Env>> {
    if args.len() != c.params.len() || args.iter().any(|a| matches!(a, CallArg::Named(..))) {
        return Ok(None);
    }
    crate::env::call_scope_with(&c.env, &c.params, |i| eval_expr(args[i].expr(), env)).map(Some)
}

/// Chama uma closure ou função nativa.
pub fn call(f: Value, args: Vec<Value>) -> EvalResult<Value> {
    let _guard = enter_call()?;
    match f {
        Value::Closure(c) => {
            let who = if c.name.is_empty() { "<lambda>" } else { &*c.name };
            let named = matches!(args.last(), Some(Value::KwArgs(_)));
            if !named && args.len() == c.params.len() && crate::vm::ready(&c) {
                let mut regs = crate::vm::Regs::new();
                args.into_iter().enumerate().for_each(|(i, a)| regs.set(i, a));
                return crate::vm::run(c, regs);
            }
            let local = if named {
                bind_named(who, &c.params, args, &c.env)?
            } else if args.len() == c.params.len() {
                call_scope(&c.env, &c.params, args)
            } else {
                return Err(wrong_arity(who, &c.params, args.len()));
            };
            run_closure(&c, &local)
        }
        Value::Native(nf) => Ok(nf(&args)),
        // Funções de módulo e builtins falíveis: a regra GERAL (`conc::native`) — sobre dados
        // grandes, e sem nada que possa chamar código `.az`, correm fora do token do escalonador.
        // Ficam sempre no token os builtins O(1) e os de concorrência (`len`, `close`, …).
        Value::NativeFn(nf) => {
            if crate::is_token_bound_builtin(nf) {
                nf(&args).map_err(native_err)
            } else {
                let inputs: Vec<&Value> = args.iter().collect();
                crate::conc::native(&inputs, || nf(&args)).map_err(native_err)
            }
        }
        // Callback nativo (trampolim, AEP-0022 Fase 3): invoca o thunk, que marshala os args
        // para o `fn_ptr` nativo (despachando pela aridade real, 1 ou 2) e de volta. A função
        // içada nativa usa só os params que declara; uma aridade não suportada → `Err` no thunk
        // (idêntico ao erro de aridade de uma closure `.az`). `nc.arity` fica reservado (a célula
        // nativa não expõe a aridade declarada) — por isso a validação é no thunk.
        Value::NativeClosure(nc) => (nc.thunk)(&args).map_err(native_err),
        // Construtor de variante com campos: `Circle(2.0)` → Value::Enum.
        Value::EnumCtor { enum_name, variant, arity } => {
            if args.len() != arity {
                return Err(rt(Code::E0579,
                    format!(
                        "enum constructor `{variant}` expects {arity} field(s), got {}",
                        args.len()
                    ),
                ));
            }
            Ok(Value::Enum { enum_name, variant, payload: Rc::new(args) })
        }
        other => Err(rt(Code::E0530,
            format!("cannot call a value of type {}", type_name(&other)),
        )),
    }
}

/// O escopo de uma chamada com argumentos nomeados: liga os posicionais por posição e depois os outros
/// por nome. Fora do frame quente de `call` (H2).
#[inline(never)]
fn bind_named(who: &str, params: &[Name], mut args: Vec<Value>, env: &Env) -> EvalResult<Env> {
    let kw = match args.pop() {
        Some(Value::KwArgs(kw)) => kw,
        other => {
            args.extend(other);
            Rc::new(Vec::new())
        }
    };
    let given = args.len();
    let mut bound = std::collections::HashSet::new();
    let local = child(env);
    for (p, a) in params.iter().zip(args) {
        local.borrow_mut().bind(*p, a);
        bound.insert(*p);
    }
    for (k, v) in kw.iter() {
        match params.iter().find(|p| *p == k) {
            Some(p) => {
                local.borrow_mut().bind(*p, v.clone());
                bound.insert(*p);
            }
            // Um named arg sem parâmetro correspondente é um ERRO — um typo (`verbos:` por `verbose:`)
            // que desaparecesse em silêncio é exatamente a classe de falha que o pilar #1 proíbe.
            None => return Err(unknown_kwarg(who, k, params)),
        }
    }
    let missing: Vec<&str> = params.iter().filter(|p| !bound.contains(*p)).map(|p| p.as_str()).collect();
    if missing.is_empty() {
        return Ok(local);
    }
    Err(missing_args(who, params, given + kw.len(), &missing))
}

/// Uma chamada só com posicionais tem de trazer um argumento por parâmetro.
#[cold]
#[inline(never)]
fn wrong_arity(who: &str, params: &[Name], given: usize) -> Control {
    if given > params.len() {
        return rt(Code::E0581, format!("`{who}` expects {} argument(s), got {given}", params.len()));
    }
    let missing: Vec<&str> = params[given..].iter().map(|p| p.as_str()).collect();
    missing_args(who, params, given, &missing)
}

#[cold]
fn missing_args(who: &str, params: &[Name], given: usize, missing: &[&str]) -> Control {
    rt(Code::E0581, format!(
        "`{who}` expects {} argument(s), got {given} (missing: {})",
        params.len(),
        missing.join(", ")
    ))
}

/// Verifica os argumentos já ligados contra as anotações da assinatura (E0554).
/// `#[inline(never)]`/`#[cold]`-ish: fora do frame quente de `call` (H2).
#[inline(never)]
fn check_args(sig: &crate::typing::Sig, local: &Env) -> EvalResult<()> {
    for (pname, check) in &sig.params {
        if let Some(v) = get(local, *pname) {
            if !check.matches(&v) {
                return Err(bad_arg(sig, *pname, check, &v));
            }
        }
    }
    Ok(())
}

/// Verifica o valor de um `let x: T = …` contra a anotação (E0566). Antes, a anotação
/// de um `let` só era verificada estaticamente (E0510, quando o typeck conseguia ver o
/// tipo); um valor vindo de código gradual (`let x: int = f()`) passava sem verificação.
#[inline(never)]
fn check_let(stmt: &Stmt, ty: &ayize_parser::ast::Type, name: &str, v: &Value) -> EvalResult<()> {
    if let Some(check) = crate::typing::let_check(stmt, ty) {
        if !check.matches(v) {
            return Err(bad_let(name, &check, v));
        }
    }
    Ok(())
}

/// Verifica o valor devolvido contra a anotação de retorno (E0555).
#[inline(never)]
fn check_ret(sig: &crate::typing::Sig, v: &Value) -> EvalResult<()> {
    if let Some(check) = &sig.ret {
        if !check.matches(v) {
            return Err(bad_ret(sig, check, v));
        }
    }
    Ok(())
}

/// Corre os defers acumulados em ordem LIFO. Correm SEMPRE ao sair do bloco —
/// inclusive quando o bloco termina com erro. Devolve o primeiro erro de um defer.
/// Erro de kwarg desconhecido — `#[cold]`: fora do frame quente de `call` (H2).
#[cold]
#[inline(never)]
fn unknown_kwarg(who: &str, k: &str, params: &[Name]) -> Control {
    rt(Code::E0581,
        format!("`{who}` has no parameter `{k}` (parameters: {})", params.join(", ")))
}

/// Erro de overflow de range inclusivo — `#[cold]`: fora dos frames quentes (H2).
#[cold]
#[inline(never)]
fn range_overflow() -> Control {
    rt(Code::E0521, "integer overflow: inclusive range ends at i64::MAX")
}

fn run_defers(deferred: Vec<Deferred>, env: &Env) -> EvalResult<()> {
    if deferred.is_empty() {
        return Ok(());
    }
    let _guard = crate::conc::defer_guard();
    let (line, span) = here();
    let mut first_err = None;
    for (at, e) in deferred.into_iter().rev() {
        set_current_pos(at.line, &at.span); // um erro aqui é da linha do `defer`
        if let Err(err) = eval_expr(e, env) {
            first_err.get_or_insert(err);
        }
    }
    set_current_pos(line, &span);
    match first_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

/// Liga um item de iteração às variáveis do `for`: 1 nome → o item inteiro; vários nomes →
/// destructuring de um tuplo/lista com a aridade exata (senão E0504).
fn bind_vars(scope: &Env, vars: &[Name], item: Value) -> EvalResult<()> {
    if vars.len() == 1 {
        scope.borrow_mut().bind(vars[0], item);
        return Ok(());
    }
    for (name, v) in vars.iter().zip(unpack(item, vars.len(), Unpack::For)?) {
        scope.borrow_mut().bind(*name, v);
    }
    Ok(())
}

/// Quem desempacota, para os erros de [`unpack`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unpack {
    /// `for a, b in …` (E0504).
    For,
    /// `let (a, b) = …` (E0551, E0552).
    Let,
}

/// Os `n` valores de um tuplo ou de uma lista com exactamente esse tamanho.
pub(crate) fn unpack(item: Value, n: usize, who: Unpack) -> EvalResult<Vec<Value>> {
    let parts: Vec<Value> = match item {
        Value::Tuple(xs) => (*xs).clone(),
        Value::List(xs) => xs.borrow().clone(),
        other => {
            let t = type_name(&other);
            return Err(match who {
                Unpack::For => rt(Code::E0504, format!("cannot destructure {t} into {n} names")),
                Unpack::Let => rt(Code::E0551, format!("cannot destructure a value of type {t} (expected a tuple or list)")),
            });
        }
    };
    if parts.len() != n {
        let got = parts.len();
        return Err(match who {
            Unpack::For => rt(Code::E0504, format!("destructuring expected {n} values, got {got}")),
            Unpack::Let => rt(Code::E0552, format!("destructuring mismatch: {n} names but the value has {got} element(s)")),
        });
    }
    Ok(parts)
}

/// Normaliza um índice (suporta negativos: `-1` = último). `None` se ficar fora dos limites.
fn norm_index(idx: i64, len: usize) -> Option<usize> {
    let i = if idx < 0 { idx + len as i64 } else { idx };
    if i < 0 || i as usize >= len {
        None
    } else {
        Some(i as usize)
    }
}

/// Casa um padrão com um valor. `Some(binding)` = casa, com `binding = Some(nome)` para um
/// padrão de ligação e `None` para os restantes; `None` (externo) = não casa.
/// Casa um padrão com um valor. Devolve `None` se não casa, ou `Some(bindings)` com
/// os pares `(nome, valor)` a ligar no corpo do braço (vários, para construtores).
pub(crate) fn pattern_match(pat: &Pattern, v: &Value) -> Option<Vec<(Name, Value)>> {
    match pat {
        Pattern::Wildcard => Some(Vec::new()),
        Pattern::Binding(name) => Some(vec![(*name, v.clone())]),
        Pattern::Int(n) => match v {
            Value::Int(m) if m == n => Some(Vec::new()),
            _ => None,
        },
        Pattern::Bool(b) => match v {
            Value::Bool(m) if m == b => Some(Vec::new()),
            _ => None,
        },
        Pattern::Str(s) => match v {
            Value::Str(m) if m.as_str() == s => Some(Vec::new()),
            _ => None,
        },
        Pattern::Ctor(name, args) => match_ctor(name, args, v),
    }
}

/// Casa um padrão de construtor: `Ok(p)`/`Err(p)` (o `Result` embutido) ou uma
/// variante de `enum` (`Variant(p, ...)` / `Variant`).
fn match_ctor(name: &str, args: &[Pattern], v: &Value) -> Option<Vec<(Name, Value)>> {
    // Result embutido.
    match (name, v) {
        ("Ok", Value::Result(true, inner)) if args.len() == 1 => {
            return pattern_match(&args[0], inner);
        }
        ("Err", Value::Result(false, inner)) if args.len() == 1 => {
            return pattern_match(&args[0], inner);
        }
        _ => {}
    }
    // Variante de enum.
    if let Value::Enum { variant, payload, .. } = v {
        if variant.as_str() == name && payload.len() == args.len() {
            let mut binds = Vec::new();
            for (p, val) in args.iter().zip(payload.iter()) {
                binds.extend(pattern_match(p, val)?);
            }
            return Some(binds);
        }
    }
    None
}

/// Executa um statement. `Ok(None)` = continua; `Ok(Some(Flow::Return))` = sai do bloco.
/// `alvo op= valor` — atribuição composta. O LUGAR é avaliado UMA só vez (a desugaring
/// antiga clonava o lugar e avaliava `a[f()]` duas vezes — bug de efeito lateral duplicado).
/// Lê o valor actual, aplica `op`, escreve de volta. `#[inline(never)]` para manter o frame
/// de `exec_stmt` pequeno (recursão profunda).
#[inline(never)]
fn exec_compound_assign(
    target: &Expr,
    op: &BinOp,
    value: &Expr,
    env: &Env,
) -> EvalResult<Option<Flow>> {
    match target {
        Expr::Ident(name, _) => {
            let cur = eval_expr(target, env)?;
            let rhs = eval_expr(value, env)?;
            let new = apply_binop(op, cur, rhs)?;
            if !assign(env, *name, new) {
                return Err(not_declared(name));
            }
            Ok(None)
        }
        Expr::Field { base, name: field } => {
            let obj = eval_expr(base, env)?; // base avaliado UMA vez
            let (cur, setter) = read_place(&obj, field, env)?;
            let rhs = eval_expr(value, env)?;
            write_place(&obj, field, setter, apply_binop(op, cur, rhs)?)?;
            Ok(None)
        }
        Expr::Index { base, index } => {
            let b = eval_expr(base, env)?; // base avaliado UMA vez
            let i = eval_expr(index, env)?; // índice avaliado UMA vez (fix do double-eval)
            let (cur, pos) = read_slot(&b, &i)?;
            let rhs = eval_expr(value, env)?;
            write_slot(&b, &i, pos, apply_binop(op, cur, rhs)?)?;
            Ok(None)
        }
        _ => Err(rt(Code::E0540,
            "the target of a compound assignment must be a name, a field, or an index",
        )),
    }
}

/// `b[a..c]` sobre `bytes`. `#[inline(never)]` para não engordar o frame de `eval_expr`.
#[inline(never)]
fn index_bytes_range(
    b: &crate::bytes::Bytes,
    start: &Expr,
    end: &Expr,
    inclusive: bool,
    env: &Env,
) -> EvalResult<Value> {
    let a = int_or(eval_expr(start, env)?, SLICE_BOUNDS)?;
    let z = int_or(eval_expr(end, env)?, SLICE_BOUNDS)?;
    crate::bytes::index_range(b, a, z, inclusive).map_err(native_err)
}

/// `a in b` ≡ `b.contains(a)` — reproduz o despacho EXACTO de método (listas/strings/
/// mapas/sets, objectos opacos com `contains`, e métodos `contains` de `type`). Avalia
/// ambos os lados UMA vez e despacha directamente pelo tipo do contentor — sem reconstruir
/// um `Expr::Call` sintético a cada avaliação (o nó `BinOp::In` fica só para o round-trip
/// do formatter). `#[inline(never)]` para não engordar o frame de `eval_expr`.
#[inline(never)]
fn eval_in(left: &Expr, right: &Expr, env: &Env) -> EvalResult<Value> {
    // Ordem de avaliação idêntica a `right.contains(left)`: primeiro o receptor, depois o
    // argumento.
    let container = eval_expr(right, env)?;
    let needle = eval_expr(left, env)?;
    contains(&container, needle, env)
}

/// `needle in container`.
#[inline(never)]
pub(crate) fn contains(container: &Value, needle: Value, env: &Env) -> EvalResult<Value> {
    match container {
        // Objecto opaco da stdlib (ex.: `Args`): mesmo despacho que `.contains`.
        Value::Object { type_name, data } => {
            match crate::modules::call_method(type_name, "contains", data, &[needle]) {
                Some(r) => r.map_err(native_err),
                None => Err(rt(Code::E0542, format!("`{type_name}` has no method `contains`"))),
            }
        }
        // Struct do utilizador: método `Tipo#contains` com `self` ligado ao contentor.
        Value::Struct { type_name: tn, .. } => {
            match find_method(tn, "contains", env) {
                Some(m) => call(m, vec![container.clone(), needle]),
                None => Err(rt(Code::E0542, format!("type `{tn}` has no method `contains`"))),
            }
        }
        // list/set/str/map: método built-in partilhado (fonte única de verdade).
        _ => match builtin_method(container, "contains", &[needle]) {
            Some(r) => r,
            None => Err(rt(Code::E0543,
                format!("cannot call method `contains` on {}", type_name(container)),
            )),
        },
    }
}

fn exec_stmt(stmt: &Stmt, env: &Env) -> EvalResult<Option<Flow>> {
    // Os statements mais comuns (`let`, expressão, `return`) correm aqui, com um frame
    // pequeno; o resto vai para `exec_stmt_rest`, pela mesma razão do `eval_expr`: o
    // frame deste `match` inteiro tinha ~2 KiB, e ficava na stack enquanto a expressão
    // do statement corria (AEP-0029).
    match stmt {
        Stmt::Let { name, value, ty: None, .. } => {
            let v = eval_expr(value, env)?;
            bind(env, *name, v);
            Ok(None)
        }
        Stmt::Expr(e) => {
            eval_expr(e, env)?;
            Ok(None)
        }
        Stmt::Return(Some(e)) => Ok(Some(Flow::Return(eval_expr(e, env)?))),
        // Os blocos: cada um no seu `#[inline(never)]`, para que um statement dentro de
        // um `if`/`while`/`for` não pague também o frame do `exec_stmt_rest`.
        Stmt::Select { cases, default } => exec_select(cases, default, env),
        Stmt::If { cond, then_block, else_block } => exec_if(cond, then_block, else_block, env),
        Stmt::Match { scrutinee, arms } => exec_match(scrutinee, arms, env),
        Stmt::IfLet { name, expr, then_block, else_block } => exec_if_let(*name, expr, then_block, else_block, env),
        Stmt::For { vars, iter, body } => exec_for(vars, iter, body, env),
        Stmt::While { cond, body } => exec_while(cond, body, env),
        Stmt::Loop { body } => exec_loop(body, env),
        _ => exec_stmt_rest(stmt, env),
    }
}

/// Declara `name` em `env`.
#[inline]
pub(crate) fn bind(env: &Env, name: Name, v: Value) {
    let track = crate::gc::tracks_env(env, &v); // `let f = fn…` liga o escopo à closure
    env.borrow_mut().bind(name, v);
    if track {
        crate::gc::note_env(env);
    }
}

/// Os ramos de [`exec_stmt`] que não estão no caminho rápido.
#[inline(never)]
fn exec_stmt_rest(stmt: &Stmt, env: &Env) -> EvalResult<Option<Flow>> {
    match stmt {
        // Despachados no `exec_stmt`; só chegam aqui se alguém chamar o `rest` directamente.
        Stmt::If { .. } | Stmt::IfLet { .. } | Stmt::Match { .. } | Stmt::For { .. }
        | Stmt::While { .. } | Stmt::Loop { .. } | Stmt::Select { .. } => exec_stmt(stmt, env),
        Stmt::Let { name, value, ty, .. } => {
            let v = eval_expr(value, env)?;
            if let Some(t) = ty {
                check_let(stmt, t, name, &v)?;
            }
            bind(env, *name, v);
            Ok(None)
        }
        Stmt::LetTuple { names, value } => {
            let v = eval_expr(value, env)?;
            let items = unpack(v, names.len(), Unpack::Let)?;
            let mut track = false;
            for (n, item) in names.iter().zip(items) {
                track |= crate::gc::tracks_env(env, &item);
                env.borrow_mut().bind(*n, item);
            }
            if track {
                crate::gc::note_env(env);
            }
            Ok(None)
        }
        Stmt::Assign { name, value } => {
            let v = eval_expr(value, env)?;
            // Atribuir a um nome não declarado é um ERRO (não um no-op silencioso).
            if !assign(env, *name, v) {
                return Err(not_declared(name));
            }
            Ok(None)
        }
        Stmt::SetField {
            object,
            field,
            value,
        } => {
            let obj = eval_expr(object, env)?;
            let v = eval_expr(value, env)?;
            set_field(&obj, field, v, env)?;
            Ok(None)
        }
        // `base[indice] = valor` — atribui a um elemento de lista (índice válido) ou a uma
        // chave de mapa (insere se nova). Tuplos são imutáveis (erro).
        Stmt::SetIndex { base, index, value } => {
            let b = eval_expr(base, env)?;
            let i = eval_expr(index, env)?;
            let v = eval_expr(value, env)?;
            set_index(b, i, v)?;
            Ok(None)
        }
        // `alvo op= valor` — atribuição composta. Extraído para um helper `#[inline(never)]`
        // para NÃO engordar o frame de `exec_stmt` (a recursão profunda bateria no stack
        // overflow antes do limite E0522 — a mesma razão de `eval_logical`).
        Stmt::CompoundAssign { target, op, value } => exec_compound_assign(target, op, value, env),
        Stmt::Expr(e) => {
            eval_expr(e, env)?;
            Ok(None)
        }
        Stmt::Spawn(e) => {
            // `spawn f(args)` — corre a função de topo `f` numa tarefa concorrente.
            let (name, argv) = spawn_target(e, env)?;
            crate::conc::spawn(&name, &argv).map_err(native_err)?;
            Ok(None)
        }
        Stmt::Send { chan, value } => {
            let c = eval_expr(chan, env)?;
            let v = eval_expr(value, env)?;
            crate::conc::send(&c, &v).map_err(native_err)?;
            Ok(None)
        }
        Stmt::Return(opt) => {
            let v = match opt {
                Some(e) => eval_expr(e, env)?,
                None => Value::Nil,
            };
            Ok(Some(Flow::Return(v)))
        }
        // `match`: avalia o scrutinee e corre o 1º braço cujo padrão casa (num scope filho,
        // com a ligação se for um padrão de nome). Nenhum braço a casar é ERRO — nada de
        // falha silenciosa (pilar). Um padrão `_` ou de nome garante exaustividade.
        // `break`/`continue` sobem até ao ciclo mais interno (ver For/While/Loop).
        Stmt::Break => Ok(Some(Flow::Break)),
        Stmt::Continue => Ok(Some(Flow::Continue)),
        // `defer` é tratado no `exec_block` (precisa de empilhar para LIFO).
        Stmt::Defer(_) => Ok(None),
    }
}

/// `Select` de [`exec_stmt`], fora do `match` para não engordar o frame dele (ver `exec_stmt`).
#[inline(never)]
fn exec_select(cases: &[ayize_parser::ast::SelectCase], default: &Option<Block>, env: &Env) -> EvalResult<Option<Flow>> {
    {
    // Avalia canais + valores de envio UMA vez, em ordem de fonte (como em Go).
    let mut inputs = Vec::with_capacity(cases.len());
    for case in cases {
        match &case.op {
            SelectOp::Recv { chan, .. } => {
                let c = eval_expr(chan, env)?;
                inputs.push(crate::conc::SelCaseInput { is_send: false, chan: c, value: None });
            }
            SelectOp::Send { chan, value } => {
                let c = eval_expr(chan, env)?;
                let v = eval_expr(value, env)?;
                inputs.push(crate::conc::SelCaseInput {
                    is_send: true,
                    chan: c,
                    value: Some(v),
                });
            }
        }
    }
    let (pick, binding) =
        crate::conc::select(&inputs, default.is_some()).map_err(native_err)?;
    let (body, recv_var) = match pick {
        Some(i) => {
            let case = &cases[i];
            let var = match &case.op {
                SelectOp::Recv { var, .. } => var.as_ref(),
                SelectOp::Send { .. } => None,
            };
            (&case.body, var)
        }
        None => match default {
            Some(b) => (b, None),
            None => return Ok(None),
        },
    };
    let scope = child(env);
    if let Some(name) = recv_var {
        scope.borrow_mut().bind(*name, binding.unwrap_or(Value::Nil));
    }
    match exec_block(body, &scope)? {
        Flow::Normal => Ok(None),
        flow => Ok(Some(flow)),
    }
}
}

/// `If` de [`exec_stmt`], fora do `match` para não engordar o frame dele (ver `exec_stmt`).
#[inline(never)]
fn exec_if(cond: &Expr, then_block: &Block, else_block: &Option<Block>, env: &Env) -> EvalResult<Option<Flow>> {
    {
    let take = eval_cond(cond, env)?;
    let branch = if take {
        Some(then_block)
    } else {
        else_block.as_ref()
    };
    match branch {
        Some(b) => {
            match exec_scoped(b, env)? {
                Flow::Normal => Ok(None),
                // Return/Break/Continue sobem (o `if` é transparente ao fluxo).
                flow => Ok(Some(flow)),
            }
        }
        None => Ok(None),
    }
}
}

/// `Match` de [`exec_stmt`], fora do `match` para não engordar o frame dele (ver `exec_stmt`).
#[inline(never)]
fn exec_match(scrutinee: &Expr, arms: &[MatchArm], env: &Env) -> EvalResult<Option<Flow>> {
    {
    let v = eval_expr(scrutinee, env)?;
    for arm in arms {
        if let Some(binds) = pattern_match(&arm.pattern, &v) {
            let scope = child(env);
            for (name, val) in binds {
                scope.borrow_mut().bind(name, val);
            }
            return match exec_block(&arm.body, &scope)? {
                Flow::Normal => Ok(None),
                flow => Ok(Some(flow)),
            };
        }
    }
    Err(no_arm())
}
}

/// `IfLet` de [`exec_stmt`], fora do `match` para não engordar o frame dele (ver `exec_stmt`).
#[inline(never)]
fn exec_if_let(name: Name, expr: &Expr, then_block: &Block, else_block: &Option<Block>, env: &Env) -> EvalResult<Option<Flow>> {
    {
    // Desempacota um opcional: corre o then-block com `name` ligado ao valor
    // só quando não é `nil`. Caso contrário, corre o else (se existir).
    match eval_expr(expr, env)? {
        Value::Nil => match else_block {
            Some(eb) => {
                match exec_scoped(eb, env)? {
                    Flow::Normal => Ok(None),
                    flow => Ok(Some(flow)),
                }
            }
            None => Ok(None),
        },
        v => {
            let scope = child(env);
            scope.borrow_mut().bind(name, v); // `name` só existe no then-block
            match exec_block(then_block, &scope)? {
                Flow::Normal => Ok(None),
                flow => Ok(Some(flow)),
            }
        }
    }
}
}

/// `For` de [`exec_stmt`], fora do `match` para não engordar o frame dele (ver `exec_stmt`).
#[inline(never)]
fn exec_for(vars: &[Name], iter: &Expr, body: &Block, env: &Env) -> EvalResult<Option<Flow>> {
    {
    // As variáveis do `for` são da volta: o escopo é reutilizado se ninguém ficou com ele (ver `recycle`).
    let mut scope = child(env);
    // Caso 1 — intervalo literal `for i in a..b`: contador PREGUIÇOSO (não
    // materializa a lista; permite `for i in 0..1000000` sem alocar).
    if let Expr::Range { start, end, inclusive } = iter {
        let lo = int_or(eval_expr(start, env)?, RANGE_START)?;
        let mut hi = int_or(eval_expr(end, env)?, RANGE_END)?;
        if *inclusive {
            hi = past_end(hi)?;
        }
        let mut i = lo;
        while i < hi {
            // preempção cooperativa: um ciclo longo cede o token periodicamente.
            crate::conc::maybe_yield().map_err(native_err)?;
            bind_vars(&scope, vars, Value::Int(i))?;
            match exec_block(body, &scope)? {
                Flow::Return(v) => return Ok(Some(Flow::Return(v))),
                Flow::Break => break,
                Flow::Continue | Flow::Normal => {}
            }
            recycle(&mut scope, env);
            i += 1;
        }
        return Ok(None);
    }
    // Caso 2 — canal OU fila (`queue`) como STREAM: recebe até fechar. Ambos
    // partilham o operador de stream `for v in c` (a fila é o backend M:N).
    let iterable = eval_expr(iter, env)?;
    let (line, span) = here();
    let is_stream = matches!(&iterable, Value::Channel(_))
        || matches!(&iterable, Value::Object { type_name, .. } if type_name.as_str() == "Queue");
    // Caso 2b — `Iter` preguiçoso: puxa UM elemento por volta (pode ser infinito;
    // o `break` pára de puxar).
    if let Value::Object { type_name: tn, data } = &iterable {
        if tn.as_str() == "Iter" {
            while let Some(v) = crate::fp::for_next(data).map_err(native_err)? {
                crate::conc::maybe_yield().map_err(native_err)?;
                bind_vars(&scope, vars, v)?;
                match exec_block(body, &scope)? {
                    Flow::Return(rv) => return Ok(Some(Flow::Return(rv))),
                    Flow::Break => break,
                    Flow::Continue | Flow::Normal => {}
                }
                recycle(&mut scope, env);
        set_current_pos(line, &span);
            }
            return Ok(None);
        }
    }
    if is_stream {
        while let Some(v) = crate::conc::recv_opt(&iterable).map_err(native_err)? {
            bind_vars(&scope, vars, v)?;
            match exec_block(body, &scope)? {
                Flow::Return(rv) => return Ok(Some(Flow::Return(rv))),
                Flow::Break => break,
                Flow::Continue | Flow::Normal => {}
            }
            recycle(&mut scope, env);
        set_current_pos(line, &span);
        }
        return Ok(None);
    }
    // Caso 2c — `bytes`: um inteiro por volta, sem materializar a lista.
    if let Value::Bytes(b) = &iterable {
        for x in b.iter() {
            crate::conc::maybe_yield().map_err(native_err)?;
            bind_vars(&scope, vars, Value::Int(*x as i64))?;
            match exec_block(body, &scope)? {
                Flow::Return(rv) => return Ok(Some(Flow::Return(rv))),
                Flow::Break => break,
                Flow::Continue | Flow::Normal => {}
            }
            recycle(&mut scope, env);
        set_current_pos(line, &span);
        }
        return Ok(None);
    }
    // Caso 3 — lista → elementos; mapa → a chave (1 var) ou o par `(chave, valor)`.
    let items = for_items(iterable, vars.len())?;
    for item in items {
        crate::conc::maybe_yield().map_err(native_err)?;
        bind_vars(&scope, vars, item)?;
        match exec_block(body, &scope)? {
            Flow::Return(v) => return Ok(Some(Flow::Return(v))),
            Flow::Break => break,
            Flow::Continue | Flow::Normal => {}
        }
        recycle(&mut scope, env);
        set_current_pos(line, &span);
    }
    Ok(None)
}
}

/// `While` de [`exec_stmt`], fora do `match` para não engordar o frame dele (ver `exec_stmt`).
#[inline(never)]
fn exec_while(cond: &Expr, body: &Block, env: &Env) -> EvalResult<Option<Flow>> {
    {
    // O `while` re-avalia a condição a cada volta; tem de ser booleana.
    let mut scope = declares(body).then(|| child(env));
    let (line, span) = here();
    while eval_cond(cond, env)? {
        crate::conc::maybe_yield().map_err(native_err)?;
        match exec_block(body, scope.as_ref().unwrap_or(env))? {
            Flow::Return(v) => return Ok(Some(Flow::Return(v))),
            Flow::Break => break,
            Flow::Continue | Flow::Normal => {}
        }
        if let Some(s) = &mut scope {
            recycle(s, env);
        }
        set_current_pos(line, &span);
    }
    Ok(None)
}
}

/// `Loop` de [`exec_stmt`], fora do `match` para não engordar o frame dele (ver `exec_stmt`).
#[inline(never)]
fn exec_loop(body: &Block, env: &Env) -> EvalResult<Option<Flow>> {
    {
    // Ciclo infinito: só sai com `break` (ou `return` a propagar).
    let mut scope = declares(body).then(|| child(env));
    loop {
        crate::conc::maybe_yield().map_err(native_err)?;
        match exec_block(body, scope.as_ref().unwrap_or(env))? {
            Flow::Return(v) => return Ok(Some(Flow::Return(v))),
            Flow::Break => break,
            Flow::Continue | Flow::Normal => {}
        }
        if let Some(s) = &mut scope {
            recycle(s, env);
        }
    }
    Ok(None)
}
}

/// Avalia uma condição garantindo que é booleana — senão, erro com causa raiz.
fn eval_cond(cond: &Expr, env: &Env) -> EvalResult<bool> {
    match eval_expr(cond, env)? {
        Value::Bool(b) => Ok(b),
        other => Err(not_bool(&other)),
    }
}

/// O `AYIZE_MEMLIMIT` como erro do avaliador. Fora do frame de `eval_expr` (H2).
#[inline(never)]
fn mem_check() -> EvalResult<()> {
    crate::mem::check().map_err(|m| rt(Code::E0585, m))
}

/// Se o bloco declara variáveis suas (`let`). Um bloco que não declara nada corre no escopo de fora: um
/// escopo vazio não muda o que se vê, e criá-lo custava uma alocação por `if` e por volta (LE-016). Os
/// blocos de dentro têm o seu escopo, por isso só contam os statements deste.
#[inline]
fn declares(block: &[Spanned<Stmt>]) -> bool {
    block.iter().any(|s| matches!(s.node, Stmt::Let { .. } | Stmt::LetTuple { .. }))
}

/// Corre um bloco no seu escopo (o de fora, se ele não declarar nada: ver [`declares`]).
fn exec_scoped(block: &[Spanned<Stmt>], env: &Env) -> EvalResult<Flow> {
    if declares(block) {
        exec_block(block, &child(env))
    } else {
        exec_block(block, env)
    }
}

/// Executa um bloco, respeitando `return`, `if`, `for` e `defer`.
pub fn exec_block(block: &[Spanned<Stmt>], env: &Env) -> EvalResult<Flow> {
    let mut deferred: Vec<Deferred> = Vec::new();
    let mut result = Flow::Normal;

    for sp in block {
        set_current_pos(sp.line, &sp.span); // linha+span no frame actual (traceback)
        if let Err(m) = crate::mem::check() {
            return Err(defer_unwind(deferred, env, rt(Code::E0585, m)));
        }
        if crate::debug::enabled() {
            crate::debug::on_stmt(sp.line, env); // breakpoints/steps (`ayize debug`)
        }
        let stmt = &sp.node;
        if let Stmt::Defer(e) = stmt {
            deferred.push((sp, e)); // empilha (LIFO); corre no fim
            continue;
        }
        match exec_stmt(stmt, env) {
            Ok(None) => {}
            Ok(Some(flow)) => {
                result = flow;
                break; // sai, mas os defers ainda correm
            }
            Err(err) => {
                // Erro no meio do bloco: corre os defers e propaga o erro ORIGINAL
                // (helper #[cold] — fora do frame quente da recursão, ver H2).
                return Err(defer_unwind(deferred, env, err));
            }
        }
    }

    run_defers(deferred, env)?;
    Ok(result)
}

/// O que antecede a falha de um `defer`, anexada a um erro que já vinha a subir.
pub(crate) const DEFER_FAILED: &str = "additionally, a `defer` failed while unwinding";

/// Um `defer` à espera do fim do bloco: o statement e a expressão dele.
type Deferred<'a> = (&'a Spanned<Stmt>, &'a Expr);

/// Caminho de erro do `exec_block`: corre os defers e propaga o erro ORIGINAL. Se um
/// defer também falhar, a falha do cleanup é anexada como contexto — nunca substitui
/// a causa raiz (espelha o Drop do Rust durante unwind: o erro primário vence).
/// `#[cold]`+`#[inline(never)]`: a maquinaria de formatação fica FORA do frame de
/// `exec_block`, que se empilha até MAX_CALL_DEPTH (hardening H2).
#[cold]
#[inline(never)]
fn defer_unwind(deferred: Vec<Deferred>, env: &Env, err: Control) -> Control {
    match run_defers(deferred, env) {
        Ok(()) => err,
        Err(derr) => defer_failed(err, &derr),
    }
}

/// `err`, com a nota de que um `defer` também falhou.
pub(crate) fn defer_failed(err: Control, defer: &Control) -> Control {
    err.with_context(&format!("{DEFER_FAILED}: {}", defer.brief()))
}

/// Mensagem partilhada: controlo de fluxo num ramo de `if`/`match`-expressão.
const EXPR_FLOW: &str =
    "an `if`/`match` used as an expression cannot return/break/continue from a branch";

/// Avalia um bloco como **expressão**: o valor é o da última expressão (ou `nil` se
/// vazio / não terminar numa expressão). `return`/`break`/`continue` num ramo-expressão
/// são erro (E0580) — para esses casos, usa `if`/`match` como statement.
fn eval_block_value(block: &Block, env: &Env) -> EvalResult<Value> {
    let (line, span) = here();
    let v = eval_block_value_inner(block, env)?;
    set_current_pos(line, &span);
    Ok(v)
}

fn eval_block_value_inner(block: &Block, env: &Env) -> EvalResult<Value> {
    let scope = child(env);
    let Some((last, init)) = block.split_last() else {
        return Ok(Value::Nil);
    };
    if !init.is_empty() {
        match exec_block(init, &scope)? {
            Flow::Normal => {}
            _ => return Err(rt(Code::E0580, EXPR_FLOW)),
        }
    }
    set_current_pos(last.line, &last.span);
    match &last.node {
        Stmt::Expr(e) => eval_expr(e, &scope),
        // Um `if`/`match`-statement na CAUDA do bloco produz o valor do ramo escolhido
        // (estilo Rust) — permite `if c { match ... }` como expressão.
        Stmt::If { cond, then_block, else_block } => {
            eval_if_value(cond, then_block, else_block, &scope)
        }
        Stmt::Match { scrutinee, arms } => eval_match_value(scrutinee, arms, &scope),
        // Um `spawn` na cauda é o valor do ramo: a `Task`, como em `let t = spawn f()`.
        Stmt::Spawn(e) => eval_spawn(e, &scope),
        other => match exec_stmt(other, &scope)? {
            None => Ok(Value::Nil),
            Some(_) => Err(rt(Code::E0580, EXPR_FLOW)),
        },
    }
}

/// `spawn f(args)` como valor: lança a tarefa e devolve a `Task`.
fn eval_spawn(e: &Expr, env: &Env) -> EvalResult<Value> {
    let (name, argv) = spawn_target(e, env)?;
    crate::conc::spawn_task(&name, &argv).map_err(native_err)
}

/// Avalia um `if` como expressão (valor do ramo, ou `nil` sem `else`). Partilhado
/// pelo `Expr::If` e pelo `if`-statement na cauda de um bloco-expressão.
/// `spawn go <chamada>` — desugara para `parallel.go(fn() => <chamada>)`: envolve a
/// expressão numa closure de 0 args e lança-a numa OS-thread real (M:N), isolada por
/// snapshot `Send`; devolve uma `Task` (`.wait()` / `.done()`). `#[inline(never)]` para
/// manter o frame de `eval_expr` pequeno (recursão profunda — H2).
#[inline(never)]
fn eval_go(e: &Expr, env: &Env) -> EvalResult<Value> {
    launch_go(&Value::Closure(Rc::new(Closure {
        name: Rc::from(GO_NAME),
        params: Vec::new().into(),
        body: go_body(e),
        env: env.clone(),
        sig: None,
        code: Default::default(),
    })))
}

pub(crate) const GO_NAME: &str = "<spawn go>";

/// O corpo da closure em que `spawn go e` se transforma.
pub(crate) fn go_body(e: &Expr) -> std::sync::Arc<Block> {
    std::sync::Arc::new(vec![Spanned::no_span(0, Stmt::Return(Some(e.clone())))].into())
}

/// Lança a closure de um `spawn go` e devolve a `Task`.
pub(crate) fn launch_go(f: &Value) -> EvalResult<Value> {
    let id = crate::parallel::go(f).map_err(native_err)?;
    Ok(Value::Object {
        type_name: Rc::new("Task".to_string()),
        data: Rc::new(id),
    })
}

/// A função de topo e os argumentos já avaliados de um `spawn f(args)`.
#[inline(never)]
fn spawn_target(e: &Expr, env: &Env) -> EvalResult<(String, Vec<Value>)> {
    if let Expr::Call { callee, args } = e {
        if let Expr::Ident(name, _) = callee.as_ref() {
            return Ok((name.to_string(), eval_call_args(args, env)?));
        }
        // `spawn f(x).wait()`: o `spawn` apanha a expressão toda.
        if matches!(callee.as_ref(), Expr::Field { base, .. } if matches!(base.as_ref(), Expr::Call { .. })) {
            return Err(rt(Code::E0575,
                "spawn expects a call to a top-level function; to use the task, bind it first: `let t = spawn f(x)`, then `t.wait()`",
            ));
        }
    }
    Err(rt(Code::E0575, "spawn expects a call to a top-level function, e.g. `spawn worker(c)`"))
}

fn eval_if_value(
    cond: &Expr,
    then_block: &Block,
    else_block: &Option<Block>,
    env: &Env,
) -> EvalResult<Value> {
    if eval_cond(cond, env)? {
        eval_block_value(then_block, env)
    } else if let Some(eb) = else_block {
        eval_block_value(eb, env)
    } else {
        Ok(Value::Nil)
    }
}

/// Avalia um `match` como expressão (valor do ramo que casa). Sem braço a casar →
/// E0547. Partilhado pelo `Expr::Match` e pelo `match`-statement na cauda.
fn eval_match_value(scrutinee: &Expr, arms: &[MatchArm], env: &Env) -> EvalResult<Value> {
    let v = eval_expr(scrutinee, env)?;
    for arm in arms {
        if let Some(binds) = pattern_match(&arm.pattern, &v) {
            let scope = child(env);
            for (name, val) in binds {
                scope.borrow_mut().bind(name, val);
            }
            return eval_block_value(&arm.body, &scope);
        }
    }
    Err(no_arm())
}

/// Os elementos que uma comprehension itera: um `range` literal (preguiçoso →
/// materializado), uma lista (elementos), um mapa (chaves) ou uma string (carateres).
fn comp_items(iter: &Expr, env: &Env) -> EvalResult<Vec<Value>> {
    if let Expr::Range { start, end, inclusive } = iter {
        let lo = match eval_expr(start, env)? {
            Value::Int(n) => n,
            other => return Err(rt(Code::E0531, format!("range start must be an integer, got {}", type_name(&other)))),
        };
        let mut hi = match eval_expr(end, env)? {
            Value::Int(n) => n,
            other => return Err(rt(Code::E0531, format!("range end must be an integer, got {}", type_name(&other)))),
        };
        if *inclusive {
            hi = hi.checked_add(1).ok_or_else(|| {
                rt(Code::E0521, "integer overflow: inclusive range ends at i64::MAX")
            })?;
        }
        return Ok((lo..hi).map(Value::Int).collect());
    }
    comp_values(&eval_expr(iter, env)?)
}

/// Os elementos que uma comprehension tira de `it`, copiados antes da primeira volta.
pub(crate) fn comp_values(it: &Value) -> EvalResult<Vec<Value>> {
    match it {
        Value::List(xs) => Ok(xs.borrow().clone()),
        Value::Map(m) => Ok(m.borrow().iter().map(|(k, _)| Value::Str(Rc::new(k.clone()))).collect()),
        Value::Str(s) => Ok(s.chars().map(|c| Value::Str(Rc::new(c.to_string()))).collect()),
        Value::Set(s) => Ok(s.borrow().to_vec()),
        Value::Bytes(b) => Ok(b.iter().map(|x| Value::Int(*x as i64)).collect()),
        other => Err(rt(
            Code::E0504,
            format!("comprehension iterates lists, maps, strings, bytes, sets or ranges, not {}", type_name(other)),
        )),
    }
}

/// Avalia `left |> right` (pipe-first): o valor da esquerda é o 1.º argumento.
/// `x |> f` → `f(x)`; `x |> f(a, b)` → `f(x, a, b)` (incl. `x |> mod.fn(a)` se
/// `mod.fn` resolver para um chamável). Erra (E0530) se a direita não for chamável.
/// `&&`/`||` com curto-circuito. Avalia `left`; só avalia `right` quando o resultado
/// ainda não está decidido (`false && _` ⇒ `false`; `true || _` ⇒ `true`, sem tocar
/// no `right`). Isto evita o footgun de `x != 0 && 10 / x > 1` rebentar (E0501) quando
/// `x == 0`. `#[inline(never)]` para manter o frame de `eval_expr` pequeno (ver a
/// recursão profunda + limite E0522).
#[inline(never)]
fn eval_logical(op: &BinOp, left: &Expr, right: &Expr, env: &Env) -> EvalResult<Value> {
    let l = eval_expr(left, env)?;
    // `left` tem de ser bool para decidir. Se não for, avalia também o `right` e cai
    // no `apply_binop` para reproduzir o erro E0510 exato de hoje.
    if let Value::Bool(lb) = l {
        let short = matches!(op, BinOp::Or);
        if lb == short {
            return Ok(Value::Bool(short));
        }
        // O resultado é o `right`, mas as regras de tipo são as de hoje: `right`
        // também tem de ser bool (E0510 caso contrário).
        let r = eval_expr(right, env)?;
        return apply_binop(op, l, r);
    }
    let r = eval_expr(right, env)?;
    apply_binop(op, l, r)
}

fn eval_pipe(left: &Expr, right: &Expr, env: &Env) -> EvalResult<Value> {
    let lv = eval_expr(left, env)?;
    match right {
        Expr::Call { callee, args } => {
            let mut argv = Vec::with_capacity(args.len() + 1);
            argv.push(lv);
            argv.extend(eval_call_args(args, env)?);
            let f = eval_expr(callee, env)?;
            call(f, argv)
        }
        other => {
            let f = eval_expr(other, env)?;
            call(f, vec![lv])
        }
    }
}

pub(crate) fn apply_unop(op: &UnOp, v: Value) -> EvalResult<Value> {
    match (op, &v) {
        // `-i64::MIN` transborda → erro explícito (não panic).
        (UnOp::Neg, Value::Int(n)) => n
            .checked_neg()
            .map(Value::Int)
            .ok_or_else(|| rt(Code::E0521, format!("integer overflow: -({n})"))),
        (UnOp::Neg, Value::Float(f)) => Ok(Value::Float(-f)),
        (UnOp::Not, Value::Bool(b)) => Ok(Value::Bool(!b)),
        // `-t` num tensor/Var: elemento-a-elemento (Var: scale(-1), diferenciável).
        // Antes passava no typeck e caía aqui em E0511 — seam accept-but-crash.
        (UnOp::Neg, Value::Object { type_name, .. })
            if type_name.as_str() == "Tensor" || type_name.as_str() == "Var" =>
        {
            crate::modules::tensor_neg(&v).map_err(|m| rt(Code::E0511, m))
        }
        (UnOp::Neg, other) => Err(rt(Code::E0511,
            format!("cannot negate (`-`) a value of type {}", type_name(other)),
        )),
        (UnOp::Not, other) => Err(rt(Code::E0511,
            format!("`!` expects a boolean, but received {}", type_name(other)),
        )),
    }
}

/// O `apply_binop` para a ponte do backend nativo: um operador sobre valores que o runtime nativo só
/// conhece como objectos opacos (`bytes`, tensores) é o MESMO do interpretador.
pub fn dispatch_binop(op: &BinOp, l: Value, r: Value) -> Result<Value, String> {
    apply_binop(op, l, r).map_err(|c| c.into_message())
}

pub(crate) fn apply_binop(op: &BinOp, l: Value, r: Value) -> EvalResult<Value> {
    use Value::*;
    match (&l, &r) {
        (Int(a), Int(b)) => int_binop(op, *a, *b),
        (Float(a), Float(b)) => float_binop(op, *a, *b),
        // Coerção numérica Int↔Float (em vez de devolver `Nil` em silêncio).
        (Int(a), Float(b)) => float_binop(op, *a as f64, *b),
        (Float(a), Int(b)) => float_binop(op, *a, *b as f64),
        (Bool(a), Bool(b)) => bool_binop(op, *a, *b),
        (Str(a), Str(b)) => str_binop(op, a, b),
        (Bytes(a), Bytes(b)) if matches!(op, BinOp::Add | BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge) => {
            Ok(match op {
                BinOp::Add => crate::bytes::value([&a[..], &b[..]].concat()),
                BinOp::Lt => Bool(a[..] < b[..]),
                BinOp::Gt => Bool(a[..] > b[..]),
                BinOp::Le => Bool(a[..] <= b[..]),
                _ => Bool(a[..] >= b[..]),
            })
        }
        // Tensores e Vars: `@` (matmul) e `+`/`-`/`*`/`/` (elemento-a-elemento com
        // broadcasting) despacham para tensor_binop. Var → autograd (diferenciável);
        // Tensor → linalg. Antes só @ e + existiam (accept-but-crash no resto).
        (Object { type_name, .. }, Object { .. })
            if (type_name.as_str() == "Tensor" || type_name.as_str() == "Var")
                && matches!(op, BinOp::MatMul | BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div) =>
        {
            crate::modules::tensor_binop(op, &l, &r).map_err(|m| rt(Code::E0510, m))
        }
        // Promoção escalar ⊗ tensor (ambas as ordens — importa para `-` e `/`):
        // o escalar difunde como tensor rank-0 pelas regras NumPy.
        (Int(_) | Float(_), Object { type_name, .. }) | (Object { type_name, .. }, Int(_) | Float(_))
            if (type_name.as_str() == "Tensor" || type_name.as_str() == "Var")
                && matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div) =>
        {
            crate::modules::tensor_scalar_binop(op, &l, &r).map_err(|m| rt(Code::E0510, m))
        }
        // `==`/`!=` estruturais para QUALQUER par (listas, tuplos, mapas, nil, tipos
        // mistos) — usa a igualdade do `Value`. Tipos diferentes ⇒ `!=` (não erro).
        _ if matches!(op, BinOp::Eq | BinOp::Ne) => {
            let eq = l == r;
            Ok(Value::Bool(if matches!(op, BinOp::Eq) { eq } else { !eq }))
        }
        _ => Err(rt(Code::E0510,
            format!(
                "invalid operation `{}` between {} and {}",
                op_sym(op),
                type_name(&l),
                type_name(&r)
            ),
        )),
    }
}

fn int_binop(op: &BinOp, a: i64, b: i64) -> EvalResult<Value> {
    use BinOp::*;
    use Value::*;
    // Overflow de inteiros é um ERRO explícito (não um panic do Rust nem um
    // wrap silencioso) — a classe de bug "Ariane 5" apanhada com causa raiz.
    let overflow = |sym: &str| rt(Code::E0521, format!("integer overflow: {a} {sym} {b}"));
    Ok(match op {
        Add => Int(a.checked_add(b).ok_or_else(|| overflow("+"))?),
        Sub => Int(a.checked_sub(b).ok_or_else(|| overflow("-"))?),
        Mul => Int(a.checked_mul(b).ok_or_else(|| overflow("*"))?),
        // Falha silenciosa anterior: `a / 0 == 0`. Agora aponta a causa raiz.
        // `checked_div` também apanha o overflow de `i64::MIN / -1`.
        Div => {
            if b == 0 {
                return Err(rt(Code::E0501, format!("division by zero: {a} / 0")));
            }
            Int(a.checked_div(b).ok_or_else(|| overflow("/"))?)
        }
        Mod => {
            if b == 0 {
                return Err(rt(Code::E0501, format!("modulo by zero: {a} % 0")));
            }
            Int(a.checked_rem(b).ok_or_else(|| overflow("%"))?)
        }
        // Expoente negativo em inteiros dava `0` em silêncio; agora é explícito.
        Pow => {
            if b < 0 {
                return Err(rt(Code::E0512,
                    format!("negative exponent ({b}) in an integer power: use floats (e.g. {a}.0 ** {b}.0)"),
                ));
            }
            let exp = u32::try_from(b).map_err(|_| overflow("**"))?;
            Int(a.checked_pow(exp).ok_or_else(|| overflow("**"))?)
        }
        Eq => Bool(a == b),
        Ne => Bool(a != b),
        Lt => Bool(a < b),
        Gt => Bool(a > b),
        Le => Bool(a <= b),
        Ge => Bool(a >= b),
        _ => {
            return Err(rt(Code::E0510,
                format!("invalid operation `{}` between integers", op_sym(op)),
            ))
        }
    })
}

fn float_binop(op: &BinOp, a: f64, b: f64) -> EvalResult<Value> {
    use BinOp::*;
    use Value::*;
    // Nota: a divisão de floats por 0.0 segue a norma IEEE-754 (±inf/NaN), que é
    // um valor bem-definido — ao contrário da divisão inteira, que é um erro.
    Ok(match op {
        Add => Float(a + b),
        Sub => Float(a - b),
        Mul => Float(a * b),
        Div => Float(a / b),
        Pow => Float(a.powf(b)),
        Eq => Bool(a == b),
        Ne => Bool(a != b),
        Lt => Bool(a < b),
        Gt => Bool(a > b),
        Le => Bool(a <= b),
        Ge => Bool(a >= b),
        _ => {
            return Err(rt(Code::E0510,
                format!("invalid operation `{}` between floats", op_sym(op)),
            ))
        }
    })
}

fn bool_binop(op: &BinOp, a: bool, b: bool) -> EvalResult<Value> {
    use BinOp::*;
    use Value::*;
    Ok(match op {
        And => Bool(a && b),
        Or => Bool(a || b),
        Eq => Bool(a == b),
        Ne => Bool(a != b),
        _ => {
            return Err(rt(Code::E0510,
                format!("invalid operation `{}` between booleans", op_sym(op)),
            ))
        }
    })
}

fn str_binop(op: &BinOp, a: &str, b: &str) -> EvalResult<Value> {
    use BinOp::*;
    use Value::*;
    Ok(match op {
        Add => Str(Rc::new(format!("{a}{b}"))),
        Eq => Bool(a == b),
        Ne => Bool(a != b),
        _ => {
            return Err(rt(Code::E0510,
                format!("invalid operation `{}` between strings", op_sym(op)),
            ))
        }
    })
}

/// Símbolo textual de um operador binário (para mensagens de erro legíveis).
fn op_sym(op: &BinOp) -> &'static str {
    use BinOp::*;
    match op {
        Add => "+",
        Sub => "-",
        Mul => "*",
        Div => "/",
        Mod => "%",
        MatMul => "@",
        Pow => "**",
        Eq => "==",
        Ne => "!=",
        Lt => "<",
        Gt => ">",
        Le => "<=",
        Ge => ">=",
        And => "&&",
        Or => "||",
        Pipe => "|>",
        In => "in",
    }
}
