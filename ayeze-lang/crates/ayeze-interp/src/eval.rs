//! O avaliador tree-walking.

use crate::env::{assign, child, lookup, Env};
use crate::value::{type_name, Value};
use ayeze_parser::ast::{BinOp, Block, Expr, Stmt, UnOp};
use std::rc::Rc;

/// Sinal de fluxo de controlo (não é um erro de verdade). Propaga-se para cima
/// através de `exec_block` até ao ciclo (Break/Continue) ou à função (Return).
pub enum Flow {
    Normal,
    Return(Value),
    Break,
    Continue,
}

/// Erro de execução. Carrega um **código** (para o IDE/tutor) e uma **mensagem que
/// aponta a causa raiz** — nunca uma falha silenciosa (pilar não-negociável da Ayeze).
#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeError {
    pub code: &'static str,
    pub msg: String,
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code, self.msg)
    }
}

impl std::error::Error for RuntimeError {}

/// Constrói um `RuntimeError` de forma concisa.
fn rt(code: &'static str, msg: impl Into<String>) -> RuntimeError {
    RuntimeError { code, msg: msg.into() }
}

/// Resultado de avaliar uma expressão/bloco.
pub type EvalResult<T> = Result<T, RuntimeError>;

pub fn eval_expr(e: &Expr, env: &Env) -> EvalResult<Value> {
    match e {
        Expr::Int(n) => Ok(Value::Int(*n)),
        Expr::Float(f) => Ok(Value::Float(*f)),
        Expr::Str(s) => Ok(Value::Str(Rc::new(s.clone()))),
        Expr::Bool(b) => Ok(Value::Bool(*b)),
        // Nome não encontrado é um ERRO, não `Nil` silencioso. A análise semântica
        // (E0425) apanha isto antes; aqui é a rede de segurança em runtime.
        Expr::Ident(n) => lookup(env, n)
            .ok_or_else(|| rt("E0420", format!("nome `{n}` não está definido em runtime"))),
        Expr::Unary { op, expr } => {
            let v = eval_expr(expr, env)?;
            apply_unop(op, v)
        }
        Expr::Binary { op, left, right } => {
            let l = eval_expr(left, env)?;
            let r = eval_expr(right, env)?;
            apply_binop(op, l, r)
        }
        Expr::Call { callee, args } => {
            let f = eval_expr(callee, env)?;
            let mut argv = Vec::with_capacity(args.len());
            for a in args {
                argv.push(eval_expr(a, env)?);
            }
            call(f, argv)
        }
        Expr::Index { base, index } => {
            let b = eval_expr(base, env)?;
            let i = eval_expr(index, env)?;
            match (&b, &i) {
                (Value::List(xs), Value::Int(idx)) => {
                    let len = xs.borrow().len();
                    if *idx < 0 || *idx as usize >= len {
                        // Causa raiz: o índice exato e o tamanho real da lista.
                        return Err(rt(
                            "E0502",
                            format!("índice {idx} fora de alcance: a lista tem {len} elementos (índices válidos: 0..{len})"),
                        ));
                    }
                    Ok(xs.borrow()[*idx as usize].clone())
                }
                (Value::List(_), other) => Err(rt(
                    "E0503",
                    format!("índice tem de ser um inteiro, mas é {}", type_name(other)),
                )),
                (other, _) => Err(rt(
                    "E0503",
                    format!("só se pode indexar uma lista, mas isto é {}", type_name(other)),
                )),
            }
        }
        Expr::Await { expr } => eval_expr(expr, env), // no modo síncrono, await é transparente
        Expr::Try { expr } => eval_expr(expr, env),   // simplificado nesta fase
        Expr::Field { .. } => Err(rt(
            "E0540",
            "acesso a campo/método ainda não é suportado pelo interpretador (ver Parte 8)".to_string(),
        )),
    }
}

/// Chama uma closure ou função nativa.
pub fn call(f: Value, args: Vec<Value>) -> EvalResult<Value> {
    match f {
        Value::Closure { params, body, env } => {
            let local = child(&env);
            for (p, a) in params.iter().zip(args) {
                local.borrow_mut().define(p, a);
            }
            match exec_block(&body, &local)? {
                Flow::Return(v) => Ok(v),
                // Normal/Break/Continue no topo de uma função produzem `nil`.
                // (`break`/`continue` fora de ciclo são apanhados pela sema, E0451.)
                _ => Ok(Value::Nil),
            }
        }
        Value::Native(nf) => Ok(nf(&args)),
        other => Err(rt(
            "E0530",
            format!("não é possível chamar um valor do tipo {}", type_name(&other)),
        )),
    }
}

/// Corre os defers acumulados em ordem LIFO. Correm SEMPRE ao sair do bloco —
/// inclusive quando o bloco termina com erro. Devolve o primeiro erro de um defer.
fn run_defers(deferred: Vec<&Expr>, env: &Env) -> EvalResult<()> {
    let mut first_err = None;
    for e in deferred.into_iter().rev() {
        if let Err(err) = eval_expr(e, env) {
            first_err.get_or_insert(err);
        }
    }
    match first_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

/// Executa um statement. `Ok(None)` = continua; `Ok(Some(Flow::Return))` = sai do bloco.
fn exec_stmt(stmt: &Stmt, env: &Env) -> EvalResult<Option<Flow>> {
    match stmt {
        Stmt::Let { name, value, .. } => {
            let v = eval_expr(value, env)?;
            env.borrow_mut().define(name, v);
            Ok(None)
        }
        Stmt::Assign { name, value } => {
            let v = eval_expr(value, env)?;
            // Atribuir a um nome não declarado é um ERRO (não um no-op silencioso).
            if !assign(env, name, v) {
                return Err(rt(
                    "E0426",
                    format!("não se pode atribuir a `{name}`: não foi declarado (usa `let {name} = …`)"),
                ));
            }
            Ok(None)
        }
        Stmt::Expr(e) => {
            eval_expr(e, env)?;
            Ok(None)
        }
        Stmt::Spawn(e) => {
            eval_expr(e, env)?; // no modo síncrono, corre imediatamente
            Ok(None)
        }
        Stmt::Return(opt) => {
            let v = match opt {
                Some(e) => eval_expr(e, env)?,
                None => Value::Nil,
            };
            Ok(Some(Flow::Return(v)))
        }
        Stmt::If { cond, then_block, else_block } => {
            let take = matches!(eval_expr(cond, env)?, Value::Bool(true));
            let branch = if take { Some(then_block) } else { else_block.as_ref() };
            match branch {
                Some(b) => {
                    let scope = child(env);
                    match exec_block(b, &scope)? {
                        Flow::Normal => Ok(None),
                        // Return/Break/Continue sobem (o `if` é transparente ao fluxo).
                        flow => Ok(Some(flow)),
                    }
                }
                None => Ok(None),
            }
        }
        Stmt::For { var, iter, body } => match eval_expr(iter, env)? {
            Value::List(items) => {
                let snapshot: Vec<Value> = items.borrow().clone();
                for item in snapshot {
                    let scope = child(env);
                    scope.borrow_mut().define(var, item);
                    match exec_block(body, &scope)? {
                        Flow::Return(v) => return Ok(Some(Flow::Return(v))),
                        Flow::Break => break,                  // sai do `for`
                        Flow::Continue | Flow::Normal => {}    // próxima iteração
                    }
                }
                Ok(None)
            }
            other => Err(rt(
                "E0504",
                format!("`for` só itera listas, mas isto é {}", type_name(&other)),
            )),
        },
        Stmt::While { cond, body } => {
            // O `while` re-avalia a condição a cada volta; tem de ser booleana.
            while eval_cond(cond, env)? {
                let scope = child(env);
                match exec_block(body, &scope)? {
                    Flow::Return(v) => return Ok(Some(Flow::Return(v))),
                    Flow::Break => break,
                    Flow::Continue | Flow::Normal => {}
                }
            }
            Ok(None)
        }
        Stmt::Loop { body } => {
            // Ciclo infinito: só sai com `break` (ou `return` a propagar).
            loop {
                let scope = child(env);
                match exec_block(body, &scope)? {
                    Flow::Return(v) => return Ok(Some(Flow::Return(v))),
                    Flow::Break => break,
                    Flow::Continue | Flow::Normal => {}
                }
            }
            Ok(None)
        }
        // `break`/`continue` sobem até ao ciclo mais interno (ver For/While/Loop).
        Stmt::Break => Ok(Some(Flow::Break)),
        Stmt::Continue => Ok(Some(Flow::Continue)),
        // `defer` é tratado no `exec_block` (precisa de empilhar para LIFO).
        Stmt::Defer(_) => Ok(None),
    }
}

/// Avalia uma condição garantindo que é booleana — senão, erro com causa raiz.
fn eval_cond(cond: &Expr, env: &Env) -> EvalResult<bool> {
    match eval_expr(cond, env)? {
        Value::Bool(b) => Ok(b),
        other => Err(rt(
            "E0505",
            format!("a condição tem de ser booleana, mas é {}", type_name(&other)),
        )),
    }
}

/// Executa um bloco, respeitando `return`, `if`, `for` e `defer`.
pub fn exec_block(block: &Block, env: &Env) -> EvalResult<Flow> {
    let mut deferred: Vec<&Expr> = Vec::new();
    let mut result = Flow::Normal;

    for stmt in block {
        if let Stmt::Defer(e) = stmt {
            deferred.push(e); // empilha (LIFO); corre no fim
            continue;
        }
        match exec_stmt(stmt, env) {
            Ok(None) => {}
            Ok(Some(flow)) => {
                result = flow;
                break; // sai, mas os defers ainda correm
            }
            Err(err) => {
                // erro no meio do bloco: corre os defers e propaga.
                run_defers(deferred, env)?;
                return Err(err);
            }
        }
    }

    run_defers(deferred, env)?;
    Ok(result)
}

fn apply_unop(op: &UnOp, v: Value) -> EvalResult<Value> {
    match (op, &v) {
        (UnOp::Neg, Value::Int(n)) => Ok(Value::Int(-n)),
        (UnOp::Neg, Value::Float(f)) => Ok(Value::Float(-f)),
        (UnOp::Not, Value::Bool(b)) => Ok(Value::Bool(!b)),
        (UnOp::Neg, other) => Err(rt(
            "E0511",
            format!("não se pode negar (`-`) um valor do tipo {}", type_name(other)),
        )),
        (UnOp::Not, other) => Err(rt(
            "E0511",
            format!("`!` espera um booleano, mas recebeu {}", type_name(other)),
        )),
    }
}

fn apply_binop(op: &BinOp, l: Value, r: Value) -> EvalResult<Value> {
    use Value::*;
    match (&l, &r) {
        (Int(a), Int(b)) => int_binop(op, *a, *b),
        (Float(a), Float(b)) => float_binop(op, *a, *b),
        // Coerção numérica Int↔Float (em vez de devolver `Nil` em silêncio).
        (Int(a), Float(b)) => float_binop(op, *a as f64, *b),
        (Float(a), Int(b)) => float_binop(op, *a, *b as f64),
        (Bool(a), Bool(b)) => bool_binop(op, *a, *b),
        (Str(a), Str(b)) => str_binop(op, a, b),
        _ => Err(rt(
            "E0510",
            format!(
                "operação `{}` inválida entre {} e {}",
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
    Ok(match op {
        Add => Int(a + b),
        Sub => Int(a - b),
        Mul => Int(a * b),
        // Falha silenciosa anterior: `a / 0 == 0`. Agora aponta a causa raiz.
        Div => {
            if b == 0 {
                return Err(rt("E0501", format!("divisão por zero: {a} / 0")));
            }
            Int(a / b)
        }
        Mod => {
            if b == 0 {
                return Err(rt("E0501", format!("resto por zero: {a} % 0")));
            }
            Int(a % b)
        }
        // Expoente negativo em inteiros dava `0` em silêncio; agora é explícito.
        Pow => {
            if b < 0 {
                return Err(rt(
                    "E0512",
                    format!("expoente negativo ({b}) numa potência inteira: usa floats (ex.: {a}.0 ** {b}.0)"),
                ));
            }
            Int(a.pow(b as u32))
        }
        Eq => Bool(a == b),
        Ne => Bool(a != b),
        Lt => Bool(a < b),
        Gt => Bool(a > b),
        Le => Bool(a <= b),
        Ge => Bool(a >= b),
        _ => return Err(rt("E0510", format!("operação `{}` inválida entre inteiros", op_sym(op)))),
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
        _ => return Err(rt("E0510", format!("operação `{}` inválida entre floats", op_sym(op)))),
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
        _ => return Err(rt("E0510", format!("operação `{}` inválida entre booleanos", op_sym(op)))),
    })
}

fn str_binop(op: &BinOp, a: &str, b: &str) -> EvalResult<Value> {
    use BinOp::*;
    use Value::*;
    Ok(match op {
        Add => Str(Rc::new(format!("{a}{b}"))),
        Eq => Bool(a == b),
        Ne => Bool(a != b),
        _ => return Err(rt("E0510", format!("operação `{}` inválida entre strings", op_sym(op)))),
    })
}

/// Símbolo textual de um operador binário (para mensagens de erro legíveis).
fn op_sym(op: &BinOp) -> &'static str {
    use BinOp::*;
    match op {
        Add => "+", Sub => "-", Mul => "*", Div => "/", Mod => "%",
        MatMul => "@", Pow => "**", Eq => "==", Ne => "!=", Lt => "<",
        Gt => ">", Le => "<=", Ge => ">=", And => "&&", Or => "||", Pipe => "|>",
    }
}
