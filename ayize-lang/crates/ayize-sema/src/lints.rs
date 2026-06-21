//! Lints estilo `go vet` — construções suspeitas mas legais, reportadas como
//! AVISOS (W-codes). São ADVISORY: nunca bloqueiam `ayize run`; aparecem em
//! `ayize lint` e `ayize check`. Complementam os erros duros (E0431/E0432).
//!
//! Lints implementados:
//! - W0004: variável que faz *shadow* de uma ligação anterior.
//! - W0005: auto-atribuição (`x = x`, `a.f = a.f`, `a[i] = a[i]`) sem efeito.
//! - W0006: comparação redundante de um valor consigo próprio (`e == e`).
//! - W0007: braço de `match` inalcançável (após um curinga, ou literal duplicado).
//! - W0008: resultado `Result` ignorado (analogia ao errcheck do Go).
//!
//! Todos são puramente sobre a AST (sem inferência de tipos completa), para
//! serem fiáveis e sem ruído.

use crate::diag::Diagnostic;
use ayize_parser::ast::{BinOp, Block, Expr, Function, Pattern, Program, SelectOp, Stmt};
use std::collections::HashSet;

/// Corre todos os lints sobre um programa e devolve os avisos encontrados.
pub fn run_lints(prog: &Program) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    // Funções de topo do utilizador que devolvem `Result` (para o W0008).
    let result_fns: HashSet<&str> = prog
        .functions
        .iter()
        .filter(|f| returns_result(f))
        .map(|f| f.name.as_str())
        .collect();

    for f in &prog.functions {
        lint_function(f, &result_fns, &mut out);
    }
    for t in &prog.types {
        for m in &t.methods {
            lint_function(m, &result_fns, &mut out);
        }
    }
    out
}

/// Uma função devolve `Result` se a sua anotação de retorno é `Result<...>`.
fn returns_result(f: &Function) -> bool {
    matches!(&f.ret, Some(ayize_parser::ast::Type::Named(n)) if n == "Result")
}

fn lint_function(f: &Function, result_fns: &HashSet<&str>, out: &mut Vec<Diagnostic>) {
    // W0004 precisa do contexto de escopos: começamos com os parâmetros visíveis.
    let mut scopes: Vec<HashSet<String>> = vec![f.params.iter().map(|p| p.name.clone()).collect()];
    lint_block(&f.body, &mut scopes, result_fns, out);
}

/// Percorre um bloco num novo escopo, aplicando todos os lints.
fn lint_block(
    block: &Block,
    scopes: &mut Vec<HashSet<String>>,
    result_fns: &HashSet<&str>,
    out: &mut Vec<Diagnostic>,
) {
    scopes.push(HashSet::new());
    for s in block {
        lint_stmt(&s.node, scopes, result_fns, out);
    }
    scopes.pop();
}

fn lint_stmt(
    stmt: &Stmt,
    scopes: &mut Vec<HashSet<String>>,
    result_fns: &HashSet<&str>,
    out: &mut Vec<Diagnostic>,
) {
    match stmt {
        Stmt::Let { name, value, .. } => {
            check_self_compare(value, out);
            // W0004 — shadowing. A escotilha `_` (descarte intencional) não conta.
            if !name.starts_with('_') && is_shadowing(scopes, name) {
                out.push(Diagnostic::warn(
                    "W0004",
                    format!("variable `{name}` shadows an earlier binding"),
                ));
            }
            declare(scopes, name);
        }
        Stmt::LetTuple { names, value } => {
            check_self_compare(value, out);
            for n in names {
                if !n.starts_with('_') && is_shadowing(scopes, n) {
                    out.push(Diagnostic::warn(
                        "W0004",
                        format!("variable `{n}` shadows an earlier binding"),
                    ));
                }
                declare(scopes, n);
            }
        }
        Stmt::Assign { name, value } => {
            check_self_compare(value, out);
            // W0005 — `x = x` (auto-atribuição sem efeito).
            if matches!(value, Expr::Ident(rhs) if rhs == name) {
                out.push(Diagnostic::warn(
                    "W0005",
                    format!("self-assignment of `{name}` has no effect"),
                ));
            }
        }
        Stmt::SetField {
            object,
            field,
            value,
        } => {
            check_self_compare(object, out);
            check_self_compare(value, out);
            // W0005 — `a.f = a.f` (lado esquerdo == direito, sem efeitos colaterais).
            if let Expr::Field { base, name } = value {
                if name == field && side_effect_free(object) && exprs_equal(object, base) {
                    out.push(Diagnostic::warn(
                        "W0005",
                        format!("self-assignment of `{}` has no effect", lvalue_name(value)),
                    ));
                }
            }
        }
        Stmt::SetIndex { base, index, value } => {
            check_self_compare(base, out);
            check_self_compare(index, out);
            check_self_compare(value, out);
            // W0005 — `a[i] = a[i]` (base e índice idênticos e sem efeitos).
            if let Expr::Index {
                base: vbase,
                index: vindex,
            } = value
            {
                if side_effect_free(base)
                    && side_effect_free(index)
                    && exprs_equal(base, vbase)
                    && exprs_equal(index, vindex)
                {
                    out.push(Diagnostic::warn(
                        "W0005",
                        format!("self-assignment of `{}` has no effect", lvalue_name(value)),
                    ));
                }
            }
        }
        Stmt::Return(Some(e)) => check_self_compare(e, out),
        Stmt::Return(None) => {}
        Stmt::If {
            cond,
            then_block,
            else_block,
        } => {
            check_self_compare(cond, out);
            lint_block(then_block, scopes, result_fns, out);
            if let Some(eb) = else_block {
                lint_block(eb, scopes, result_fns, out);
            }
        }
        Stmt::IfLet {
            name,
            expr,
            then_block,
            else_block,
        } => {
            check_self_compare(expr, out);
            scopes.push(HashSet::new());
            // o nome ligado pelo `if let` é um novo escopo; não reportamos shadow
            // aqui (idiomático: `if let x = opt_x { ... }`).
            declare(scopes, name);
            for s in then_block {
                lint_stmt(&s.node, scopes, result_fns, out);
            }
            scopes.pop();
            if let Some(eb) = else_block {
                lint_block(eb, scopes, result_fns, out);
            }
        }
        Stmt::For { vars, iter, body } => {
            check_self_compare(iter, out);
            scopes.push(HashSet::new());
            for v in vars {
                declare(scopes, v); // variáveis de `for` não geram W0004 (idiomático).
            }
            for s in body {
                lint_stmt(&s.node, scopes, result_fns, out);
            }
            scopes.pop();
        }
        Stmt::While { cond, body } => {
            check_self_compare(cond, out);
            lint_block(body, scopes, result_fns, out);
        }
        Stmt::Loop { body } => lint_block(body, scopes, result_fns, out),
        Stmt::Match { scrutinee, arms } => {
            check_self_compare(scrutinee, out);
            check_unreachable_arms(arms, out);
            for arm in arms {
                scopes.push(HashSet::new());
                declare_pattern(scopes, &arm.pattern);
                for s in &arm.body {
                    lint_stmt(&s.node, scopes, result_fns, out);
                }
                scopes.pop();
            }
        }
        Stmt::Break | Stmt::Continue => {}
        Stmt::Defer(e) | Stmt::Spawn(e) => check_self_compare(e, out),
        Stmt::Send { chan, value } => {
            check_self_compare(chan, out);
            check_self_compare(value, out);
        }
        Stmt::Select { cases, default } => {
            for c in cases {
                scopes.push(HashSet::new());
                match &c.op {
                    SelectOp::Recv { var, chan } => {
                        check_self_compare(chan, out);
                        if let Some(v) = var {
                            declare(scopes, v);
                        }
                    }
                    SelectOp::Send { chan, value } => {
                        check_self_compare(chan, out);
                        check_self_compare(value, out);
                    }
                }
                for s in &c.body {
                    lint_stmt(&s.node, scopes, result_fns, out);
                }
                scopes.pop();
            }
            if let Some(b) = default {
                lint_block(b, scopes, result_fns, out);
            }
        }
        Stmt::Expr(e) => {
            check_self_compare(e, out);
            // W0008 — resultado `Result` ignorado em posição de statement.
            check_ignored_result(e, result_fns, out);
        }
    }
}

// --- W0004 shadowing helpers ---------------------------------------------

fn declare(scopes: &mut [HashSet<String>], name: &str) {
    if let Some(top) = scopes.last_mut() {
        top.insert(name.to_string());
    }
}

fn declare_pattern(scopes: &mut [HashSet<String>], pat: &Pattern) {
    match pat {
        Pattern::Binding(name) => declare(scopes, name),
        Pattern::Ctor(_, args) => {
            for a in args {
                declare_pattern(scopes, a);
            }
        }
        _ => {}
    }
}

/// `true` se `name` já é visível (escopo actual — re-`let` — ou um exterior).
fn is_shadowing(scopes: &[HashSet<String>], name: &str) -> bool {
    scopes.iter().any(|s| s.contains(name))
}

// --- W0006 self-comparison ------------------------------------------------

/// Procura recursivamente comparações `e <op> e` com operandos idênticos e sem
/// efeitos colaterais e emite W0006.
fn check_self_compare(e: &Expr, out: &mut Vec<Diagnostic>) {
    if let Expr::Binary { op, left, right } = e {
        if is_comparison(op) && side_effect_free(left) && exprs_equal(left, right) {
            let verdict = always_verdict(op);
            out.push(Diagnostic::warn(
                "W0006",
                format!(
                    "comparison `{} {} {}` is always {}",
                    render(left),
                    op_str(op),
                    render(right),
                    verdict
                ),
            ));
        }
    }
    // recorre às sub-expressões (em qualquer variante).
    walk_subexprs(e, &mut |sub| check_self_compare(sub, out));
    // expressões com blocos embutidos (`if`/`match`/lambda como expressão):
    // percorre os seus statements para apanhar comparações lá dentro também.
    match e {
        Expr::If {
            cond,
            then_block,
            else_block,
        } => {
            check_self_compare(cond, out);
            check_block_self_compare(then_block, out);
            if let Some(eb) = else_block {
                check_block_self_compare(eb, out);
            }
        }
        Expr::Match { scrutinee, arms } => {
            check_self_compare(scrutinee, out);
            // W0007 também em `match` na posição de expressão (`let y = match ...`).
            check_unreachable_arms(arms, out);
            for arm in arms {
                check_block_self_compare(&arm.body, out);
            }
        }
        Expr::Lambda { body, .. } => check_block_self_compare(body, out),
        _ => {}
    }
}

/// Percorre os statements de um bloco apenas para o lint W0006 (self-compare em
/// expressões dentro de blocos embutidos em expressões).
fn check_block_self_compare(block: &Block, out: &mut Vec<Diagnostic>) {
    for s in block {
        stmt_self_compare(&s.node, out);
    }
}

/// Aplica o W0006 às expressões de um statement (sem reabrir escopos: usado só
/// para blocos embutidos em expressões, onde os outros lints não recorrem).
fn stmt_self_compare(stmt: &Stmt, out: &mut Vec<Diagnostic>) {
    match stmt {
        Stmt::Let { value, .. } | Stmt::LetTuple { value, .. } | Stmt::Assign { value, .. } => {
            check_self_compare(value, out)
        }
        Stmt::SetField { object, value, .. } => {
            check_self_compare(object, out);
            check_self_compare(value, out);
        }
        Stmt::SetIndex { base, index, value } => {
            check_self_compare(base, out);
            check_self_compare(index, out);
            check_self_compare(value, out);
        }
        Stmt::Return(Some(e)) | Stmt::Expr(e) | Stmt::Defer(e) | Stmt::Spawn(e) => {
            check_self_compare(e, out)
        }
        Stmt::Return(None) | Stmt::Break | Stmt::Continue => {}
        Stmt::If {
            cond,
            then_block,
            else_block,
        } => {
            check_self_compare(cond, out);
            check_block_self_compare(then_block, out);
            if let Some(eb) = else_block {
                check_block_self_compare(eb, out);
            }
        }
        Stmt::IfLet {
            expr,
            then_block,
            else_block,
            ..
        } => {
            check_self_compare(expr, out);
            check_block_self_compare(then_block, out);
            if let Some(eb) = else_block {
                check_block_self_compare(eb, out);
            }
        }
        Stmt::For { iter, body, .. } => {
            check_self_compare(iter, out);
            check_block_self_compare(body, out);
        }
        Stmt::While { cond, body } => {
            check_self_compare(cond, out);
            check_block_self_compare(body, out);
        }
        Stmt::Loop { body } => check_block_self_compare(body, out),
        Stmt::Match { scrutinee, arms } => {
            check_self_compare(scrutinee, out);
            for arm in arms {
                check_block_self_compare(&arm.body, out);
            }
        }
        Stmt::Send { chan, value } => {
            check_self_compare(chan, out);
            check_self_compare(value, out);
        }
        Stmt::Select { cases, default } => {
            for c in cases {
                match &c.op {
                    SelectOp::Recv { chan, .. } => check_self_compare(chan, out),
                    SelectOp::Send { chan, value } => {
                        check_self_compare(chan, out);
                        check_self_compare(value, out);
                    }
                }
                check_block_self_compare(&c.body, out);
            }
            if let Some(b) = default {
                check_block_self_compare(b, out);
            }
        }
    }
}

fn is_comparison(op: &BinOp) -> bool {
    matches!(
        op,
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge
    )
}

/// O veredicto constante de `e <op> e` (operandos iguais). NaN-agnóstico: para
/// floats `x == x` pode ser falso se `x` for NaN, mas é um erro de programação
/// idêntico ao do Go — reportamos o caso comum.
fn always_verdict(op: &BinOp) -> &'static str {
    match op {
        BinOp::Eq | BinOp::Le | BinOp::Ge => "true",
        BinOp::Ne | BinOp::Lt | BinOp::Gt => "false",
        _ => "true",
    }
}

fn op_str(op: &BinOp) -> &'static str {
    match op {
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
        BinOp::Lt => "<",
        BinOp::Gt => ">",
        BinOp::Le => "<=",
        BinOp::Ge => ">=",
        _ => "?",
    }
}

// --- W0007 unreachable match arm -----------------------------------------

fn check_unreachable_arms(arms: &[ayize_parser::ast::MatchArm], out: &mut Vec<Diagnostic>) {
    let mut seen_catchall = false;
    let mut seen_ints: HashSet<i64> = HashSet::new();
    let mut seen_strs: HashSet<&str> = HashSet::new();
    let mut seen_bools: HashSet<bool> = HashSet::new();
    let mut reported = false;
    for arm in arms {
        let unreachable = seen_catchall
            || match &arm.pattern {
                Pattern::Int(i) => !seen_ints.insert(*i),
                Pattern::Str(s) => !seen_strs.insert(s.as_str()),
                Pattern::Bool(b) => !seen_bools.insert(*b),
                _ => false,
            };
        if unreachable && !reported {
            out.push(Diagnostic::warn(
                "W0007",
                "unreachable match arm (a previous arm always matches)",
            ));
            reported = true; // um aviso por `match` basta (evita ruído).
        }
        // um curinga ou uma ligação simples casa sempre tudo a partir daqui.
        if matches!(arm.pattern, Pattern::Wildcard | Pattern::Binding(_)) {
            seen_catchall = true;
        }
    }
}

// --- W0008 ignored Result -------------------------------------------------

/// Em posição de statement, uma chamada directa a uma função do utilizador que
/// devolve `Result` cujo valor é descartado → W0008. Conservador: só funções
/// vistas como `-> Result` pela anotação (nunca stdlib, sem anotação).
fn check_ignored_result(e: &Expr, result_fns: &HashSet<&str>, out: &mut Vec<Diagnostic>) {
    if let Expr::Call { callee, .. } = e {
        if let Expr::Ident(name) = callee.as_ref() {
            if result_fns.contains(name.as_str()) {
                out.push(Diagnostic::warn(
                    "W0008",
                    format!(
                        "result of `{name}` is ignored — handle it, bind it, or use `?` (prefix `_` to discard intentionally)"
                    ),
                ));
            }
        }
    }
}

// --- igualdade estrutural & efeitos colaterais ----------------------------

/// `true` se a expressão NÃO tem efeitos colaterais observáveis: literais,
/// identificadores, campos, indexação e operadores sobre os mesmos. Qualquer
/// chamada, recv de canal, `spawn`, etc. torna-a "com efeitos" (conservador).
fn side_effect_free(e: &Expr) -> bool {
    match e {
        Expr::Int(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Bool(_)
        | Expr::Nil
        | Expr::Ident(_) => true,
        Expr::Unary { expr, .. } => side_effect_free(expr),
        Expr::Binary { left, right, .. } => side_effect_free(left) && side_effect_free(right),
        Expr::Field { base, .. } => side_effect_free(base),
        Expr::Index { base, index } => side_effect_free(base) && side_effect_free(index),
        // tudo o resto (Call, Try, Recv, Go, MakeChan, Lambda, comprehensions,
        // literais compostos, etc.) é tratado como potencialmente com efeitos.
        _ => false,
    }
}

/// Igualdade sintáctica de duas expressões (derivada de `PartialEq` da AST).
fn exprs_equal(a: &Expr, b: &Expr) -> bool {
    a == b
}

/// Nome legível de um lvalue (`a.f`, `a[i]`, `x`) para a mensagem.
fn lvalue_name(e: &Expr) -> String {
    render(e)
}

/// Renderização compacta de uma expressão para as mensagens dos avisos.
fn render(e: &Expr) -> String {
    match e {
        Expr::Ident(n) => n.clone(),
        Expr::Int(i) => i.to_string(),
        Expr::Bool(b) => b.to_string(),
        Expr::Str(s) => format!("\"{s}\""),
        Expr::Field { base, name } => format!("{}.{name}", render(base)),
        Expr::Index { base, index } => format!("{}[{}]", render(base), render(index)),
        _ => "expr".to_string(),
    }
}

/// Aplica `f` a cada sub-expressão directa de `e` (para descer a árvore).
fn walk_subexprs(e: &Expr, f: &mut dyn FnMut(&Expr)) {
    match e {
        Expr::Unary { expr, .. } => f(expr),
        Expr::Binary { left, right, .. } => {
            f(left);
            f(right);
        }
        Expr::Range { start, end, .. } => {
            f(start);
            f(end);
        }
        Expr::Call { callee, args } => {
            f(callee);
            for a in args {
                f(a);
            }
        }
        Expr::Index { base, index } => {
            f(base);
            f(index);
        }
        Expr::List(items) | Expr::Tuple(items) | Expr::SetLit(items) => {
            for it in items {
                f(it);
            }
        }
        Expr::ListComp {
            expr, iter, cond, ..
        } => {
            f(expr);
            f(iter);
            if let Some(c) = cond {
                f(c);
            }
        }
        Expr::Map(pairs) => {
            for (k, v) in pairs {
                f(k);
                f(v);
            }
        }
        Expr::Interp(parts) => {
            for p in parts {
                if let ayize_parser::ast::InterpPart::Expr(sub) = p {
                    f(sub);
                }
            }
        }
        Expr::Field { base, .. } => f(base),
        Expr::Try { expr } => f(expr),
        Expr::Recv(sub) | Expr::Go(sub) => f(sub),
        Expr::MakeChan(Some(c)) => f(c),
        Expr::StructLit { fields, .. } => {
            for (_, v) in fields {
                f(v);
            }
        }
        // Lambda/If/Match contêm blocos; os seus statements são percorridos pelo
        // caminho normal de `lint_stmt`, por isso não descemos aqui.
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ayize_parser::Parser;

    fn lint(src: &str) -> Vec<Diagnostic> {
        let toks = ayize_lexer::tokenize(src).unwrap();
        let prog = Parser::new(toks).parse_program().unwrap();
        run_lints(&prog)
    }

    fn codes(src: &str) -> Vec<&'static str> {
        lint(src).into_iter().map(|d| d.code).collect()
    }

    // --- W0004 shadowing ---------------------------------------------------
    #[test]
    fn w0004_inner_shadows_outer() {
        let d = codes("fn f() { let x = 1  if true { let x = 2  return x }  return x }");
        assert!(d.contains(&"W0004"), "esperava W0004, veio {d:?}");
    }

    #[test]
    fn w0004_relet_same_scope() {
        let d = codes("fn f() { let x = 1  let x = x + 1  return x }");
        assert!(d.contains(&"W0004"), "esperava W0004, veio {d:?}");
    }

    #[test]
    fn w0004_param_shadowed() {
        let d = codes("fn f(x) { let x = x + 1  return x }");
        assert!(d.contains(&"W0004"), "esperava W0004, veio {d:?}");
    }

    #[test]
    fn w0004_no_shadow_distinct_names() {
        let d = codes("fn f() { let x = 1  let y = 2  return x + y }");
        assert!(!d.contains(&"W0004"), "não devia disparar: {d:?}");
    }

    #[test]
    fn w0004_underscore_not_reported() {
        let d = codes("fn f() { let _ = 1  let _ = 2  return 0 }");
        assert!(!d.contains(&"W0004"), "`_` é descarte: {d:?}");
    }

    #[test]
    fn w0004_sibling_blocks_no_shadow() {
        // dois `let x` em blocos irmãos (não aninhados) não fazem shadow um do outro.
        let d = codes("fn f() { if true { let x = 1  return x }  if true { let x = 2  return x }  return 0 }");
        assert!(!d.contains(&"W0004"), "irmãos não fazem shadow: {d:?}");
    }

    // --- W0005 self-assignment --------------------------------------------
    #[test]
    fn w0005_simple_self_assign() {
        let d = codes("fn f() { let mut x = 1  x = x  return x }");
        assert!(d.contains(&"W0005"), "esperava W0005, veio {d:?}");
    }

    #[test]
    fn w0005_field_self_assign() {
        let d = codes("fn f(a) { a.f = a.f  return 0 }");
        assert!(d.contains(&"W0005"), "esperava W0005, veio {d:?}");
    }

    #[test]
    fn w0005_index_self_assign() {
        let d = codes("fn f(a) { a[0] = a[0]  return 0 }");
        assert!(d.contains(&"W0005"), "esperava W0005, veio {d:?}");
    }

    #[test]
    fn w0005_negative_distinct() {
        let d = codes("fn f() { let mut x = 1  let y = 2  x = y  return x }");
        assert!(!d.contains(&"W0005"), "x = y não é self-assign: {d:?}");
    }

    #[test]
    fn w0005_index_with_call_not_flagged() {
        // `a[g()] = a[g()]` pode ter efeitos colaterais → não disparamos.
        let d = codes("fn g() { return 0 } fn f(a) { a[g()] = a[g()]  return 0 }");
        assert!(!d.contains(&"W0005"), "índice com chamada não conta: {d:?}");
    }

    // --- W0006 self-comparison --------------------------------------------
    #[test]
    fn w0006_eq_always_true() {
        let d = lint("fn f(x) { return x == x }");
        assert!(d.iter().any(|x| x.code == "W0006" && x.msg.contains("always true")), "veio {d:?}");
    }

    #[test]
    fn w0006_ne_always_false() {
        let d = lint("fn f(x) { return x != x }");
        assert!(d.iter().any(|x| x.code == "W0006" && x.msg.contains("always false")), "veio {d:?}");
    }

    #[test]
    fn w0006_field_self_compare() {
        let d = codes("fn f(a) { if a.x == a.x { return 1 }  return 0 }");
        assert!(d.contains(&"W0006"), "esperava W0006, veio {d:?}");
    }

    #[test]
    fn w0006_distinct_operands_no_warn() {
        let d = codes("fn f(x, y) { return x == y }");
        assert!(!d.contains(&"W0006"), "operandos distintos: {d:?}");
    }

    #[test]
    fn w0006_call_operand_skipped() {
        // `g() == g()` pode ter efeitos → não disparamos.
        let d = codes("fn g() { return 1 } fn f() { return g() == g() }");
        assert!(!d.contains(&"W0006"), "chamadas têm efeitos: {d:?}");
    }

    // --- W0007 unreachable match arm --------------------------------------
    #[test]
    fn w0007_after_wildcard() {
        let d = codes("fn f(x) { match x { _ => { return 0 }  1 => { return 1 } }  return 9 }");
        assert!(d.contains(&"W0007"), "esperava W0007, veio {d:?}");
    }

    #[test]
    fn w0007_duplicate_literal() {
        let d = codes("fn f(x) { match x { 1 => { return 1 }  1 => { return 2 } }  return 9 }");
        assert!(d.contains(&"W0007"), "esperava W0007, veio {d:?}");
    }

    #[test]
    fn w0007_after_binding_catchall() {
        let d = codes("fn f(x) { match x { y => { return y }  2 => { return 2 } }  return 9 }");
        assert!(d.contains(&"W0007"), "ligação simples casa tudo: {d:?}");
    }

    #[test]
    fn w0007_expression_position_match() {
        // `match` na posição de expressão (`return match ...`) também é coberto.
        let d = codes("fn f(x) { return match x { _ => 0  1 => 1 } }");
        assert!(d.contains(&"W0007"), "match-expr deve disparar: {d:?}");
    }

    #[test]
    fn w0007_wildcard_last_ok() {
        let d = codes("fn f(x) { match x { 1 => { return 1 }  _ => { return 0 } }  return 9 }");
        assert!(!d.contains(&"W0007"), "curinga no fim é correcto: {d:?}");
    }

    // --- W0008 ignored Result ---------------------------------------------
    #[test]
    fn w0008_ignored_result() {
        let d = codes("fn save() -> Result<int, string> { return Ok(1) } fn main() { save()  return 0 }");
        assert!(d.contains(&"W0008"), "esperava W0008, veio {d:?}");
    }

    #[test]
    fn w0008_bound_result_ok() {
        let d = codes("fn save() -> Result<int, string> { return Ok(1) } fn main() { let r = save()  return r }");
        assert!(!d.contains(&"W0008"), "ligado a `let` não dispara: {d:?}");
    }

    #[test]
    fn w0008_try_result_ok() {
        let d = codes("fn save() -> Result<int, string> { return Ok(1) } fn main() -> Result<int, string> { save()?  return Ok(0) }");
        assert!(!d.contains(&"W0008"), "`?` não dispara: {d:?}");
    }

    #[test]
    fn w0008_non_result_fn_not_flagged() {
        let d = codes("fn act() -> int { return 1 } fn main() { act()  return 0 }");
        assert!(!d.contains(&"W0008"), "função não-Result não conta: {d:?}");
    }

    #[test]
    fn w0008_stdlib_call_not_flagged() {
        // chamadas de stdlib (sem anotação vista) nunca disparam W0008.
        let d = codes("import io\nfn main() { io.write(\"/tmp/x\", \"y\")  return 0 }");
        assert!(!d.contains(&"W0008"), "stdlib é conservador: {d:?}");
    }
}
