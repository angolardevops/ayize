//! Lints estilo `go vet` — construções suspeitas mas legais, reportadas como
//! AVISOS (W-codes). São ADVISORY: nunca bloqueiam `ayize run`; aparecem em
//! `ayize lint` e `ayize check`. Complementam os erros duros (E0431/E0432).
//!
//! Lints implementados:
//! - W0002: código inalcançável (após `return`/`break`/`continue`) — ver `deadcode.rs`.
//! - W0004: variável que faz *shadow* de uma ligação anterior.
//! - W0005: auto-atribuição (`x = x`, `a.f = a.f`, `a[i] = a[i]`) sem efeito.
//! - W0006: comparação redundante de um valor consigo próprio (`e == e`).
//! - W0007: braço de `match` inalcançável (após um curinga, ou literal duplicado).
//! - W0008: resultado `Result` ignorado (analogia ao errcheck do Go).
//! - W0010: divisão/módulo por zero literal (`a / 0`, `a % 0`). Dividir decimais por zero dá
//!   `inf`/`NaN` (IEEE 754) e não falha: `a / 0.0` e `1.5 / 0` não disparam.
//! - W0011: condição constante (`if true`/`if false`, `while false`).
//! - W0012: comparação com um literal booleano (`x == true`, `x != false`).
//! - W0013: alias de import redundante (`import x as x`) — detectado na fonte.
//! - W0014: `else` desnecessário após um ramo `if` que diverge (`return`/`break`/`continue`).
//! - W0015: operando booleano literal redundante (`x && true`, `x || false`, `!true`).
//! - W0016: chave duplicada num literal de mapa / elemento duplicado em `set{...}`.
//! - W0021: `type` de registo DEPRECADO — usa `struct` + `impl` (corrige com `ayize fix`).
//!   Substitui o antigo W0020 ("consider struct"), agora subsumido pela deprecação.
//! - W0022: keywords AI inertes DEPRECADAS — `graph`/`dataset`/`checkpoint` (removidas
//!   na v0.5). Substituições: `|>`, `data.dataset(...)`, `checkpoint.save/load(...)`.
//! - W0029: instruções fora de `fn main()` num ficheiro que a tem (nunca correm).
//!
//! O W0009 (`mut` desnecessário) e o E0434 (re-atribuição de ligação sem `mut`, ex-W0017)
//! vivem no resolver, que conhece as re-atribuições.
//!
//! Todos são puramente sobre a AST (sem inferência de tipos completa), para
//! serem fiáveis e sem ruído.

use crate::diag::Diagnostic;
use ayize_lexer::Token;
use ayize_parser::ast::{BinOp, Block, Expr, Function, Pattern, Program, SelectOp, Stmt, UnOp};
use std::collections::HashSet;

/// Corre todos os lints sobre um programa e devolve os avisos encontrados.
pub fn run_lints(prog: &Program) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    // `task.guard`, com o nome que o import lhe deu: largar o `Err` dele cala um erro de execução.
    let guards: Vec<String> =
        prog.imports.iter().filter(|i| i.module == "task").map(|i| format!("{}.guard", i.binding)).collect();
    // Funções de topo do utilizador que devolvem `Result` (para o W0008).
    let result_fns: HashSet<&str> = prog
        .functions
        .iter()
        .filter(|f| returns_result(f))
        .map(|f| f.name.as_str())
        .chain(guards.iter().map(String::as_str))
        .collect();

    for f in &prog.functions {
        lint_function(f, &result_fns, &mut out);
    }
    for t in &prog.types {
        for m in &t.methods {
            lint_function(m, &result_fns, &mut out);
        }
        // W0021: `type` de registo (com campos e/ou métodos inline) está DEPRECADO —
        // usa `struct N { campos }` + `impl N { métodos }`. O `struct`+`impl` atingiu
        // paridade total com o `type` na v0.44 (contratos, proxy estático, JIT/AOT, LSP),
        // por isso o `type` de registo torna-se um ERRO na v0.5. Corrige com `ayize fix`.
        // (Substitui o antigo W0020 "consider struct", agora subsumido por esta deprecação.)
        // NÃO avisa num `type` vazio (`type N {}`) — reservado a uma futura forma de alias.
        if !t.fields.is_empty() || !t.methods.is_empty() {
            let impl_hint = if t.methods.is_empty() {
                String::new()
            } else {
                format!(" + `impl {} {{ ... }}` for methods", t.name)
            };
            out.push(Diagnostic::warn_span(
                "W0021",
                format!(
                    "record `type {n}` is deprecated — use `struct {n} {{ ... }}`{impl_hint}; \
                     run `ayize fix` to migrate (becomes an error in v0.5)",
                    n = t.name,
                ),
                &t.name_span,
            ));
        }
    }
    // v0.3: impl blocks e model/dataset/checkpoint
    for blk in &prog.impl_blocks {
        for m in &blk.methods {
            lint_function(m, &result_fns, &mut out);
        }
    }

    // W0022: keywords AI inertes DEPRECADAS — `graph`/`dataset`/`checkpoint` avaliam
    // para structs `__kind__`-tagged sem semântica real (o `graph` até descarta os
    // args dos nós). A stdlib já cobre estes casos: `|>` compõe pipelines,
    // `data.dataset(...)` e `checkpoint.save/load(...)` existem de verdade.
    // Removidas na v0.5. O `model` NÃO é demovido aqui (caminho Raschka: ganhará
    // semântica real de `gpt.model` mais tarde). Emitido em ordem de fonte (span).
    let mut ai_warns: Vec<Diagnostic> = Vec::new();
    for g in &prog.graphs {
        ai_warns.push(Diagnostic::warn_span(
            "W0022",
            format!(
                "`graph {n}` is deprecated — compose pipelines with `|>` \
                 (the inert `graph` construct discards its node args); removed in v0.5",
                n = g.name,
            ),
            &g.name_span,
        ));
    }
    for ds in &prog.datasets {
        ai_warns.push(Diagnostic::warn_span(
            "W0022",
            format!(
                "`dataset {n}` is deprecated — use `data.dataset(...)` from the stdlib; removed in v0.5",
                n = ds.name,
            ),
            &ds.name_span,
        ));
    }
    for cp in &prog.checkpoints {
        ai_warns.push(Diagnostic::warn_span(
            "W0022",
            format!(
                "`checkpoint {n}` is deprecated — use `checkpoint.save(model, path)` / \
                 `checkpoint.load` from the stdlib; removed in v0.5",
                n = cp.name,
            ),
            &cp.name_span,
        ));
    }
    // Ordena por posição na fonte (determinismo, invariante #2): as três categorias
    // vivem em vecs separados, por isso re-ordenamos pela posição do span.
    ai_warns.sort_by_key(|d| d.span_start.unwrap_or(0));
    out.extend(ai_warns);
    out.extend(lint_loose_stmts(prog));

    out
}

/// W0029: com `fn main()`, as instruções soltas não correm. PORQUÊ avisar: sem ela o mesmo código corre
/// (modo script), por isso acrescentar um `main` a um script calava-o sem dizer nada.
/// Um só aviso por ficheiro, na primeira: a causa é a mesma para todas.
pub fn lint_loose_stmts(prog: &Program) -> Option<Diagnostic> {
    let calls_main = |s: &Stmt| {
        matches!(s, Stmt::Expr(Expr::Call { callee, args, .. })
            if args.is_empty() && matches!(&**callee, Expr::Ident(name, _) if name == "main"))
    };
    // `main()` no fim do ficheiro é um hábito de Python: aqui é só redundante, e diz-se isso.
    let Some(first) = prog.loose_stmts.iter().find(|s| !calls_main(&s.node)) else {
        let call = prog.loose_stmts.first()?;
        return Some(
            Diagnostic::warn_span("W0029", "this call is ignored: `fn main()` already runs by itself", &call.span)
                .with_hint("remove the call"),
        );
    };
    let more = match prog.loose_stmts.len() - 1 {
        0 => String::new(),
        n => format!(" (and {n} more)"),
    };
    Some(
        Diagnostic::warn_span(
            "W0029",
            format!("this statement never runs{more}: the file has a `fn main()`, so only `main` runs"),
            &first.span,
        )
        .with_hint("move it into `fn main()`, or remove `fn main()` to run the file as a script"),
    )
}

/// Lints que precisam da FONTE/tokens (não dão para fazer só com a AST).
///
/// Hoje: **W0013** — alias de import redundante (`import x as x`). A AST guarda
/// `imports: Vec<(módulo, binding)>` e um `import x` simples também tem
/// `módulo == binding`, por isso é IMPOSSÍVEL distinguir `import x` de `import x as x`
/// só pela AST. Fazemo-lo por uma varredura de tokens: procuramos a sequência
/// `import <…ident…> as <ident>` e avisamos quando o último segmento do módulo é
/// igual ao alias. Nunca dispara num `import x` simples (não há token `as`).
pub fn run_source_lints(src: &str) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let toks = match ayize_lexer::tokenize(src) {
        Ok(t) => t,
        Err(_) => return out, // a fonte não lexa: nada a dizer (o erro é reportado noutro lado).
    };
    let mut i = 0;
    while i < toks.len() {
        if toks[i].0 == Token::Import {
            // O primeiro ident após `import` é o início do caminho do módulo.
            let mut j = i + 1;
            let mut last_seg: Option<&str> = None;
            // <ident> ( . <ident> )*  — segue o caminho pontuado, guardando o último segmento.
            while j < toks.len() {
                match &toks[j].0 {
                    Token::Ident(s) if s != "as" => {
                        last_seg = Some(s.as_str());
                        j += 1;
                        // consome um `.ident` se vier a seguir.
                        if j + 1 < toks.len()
                            && toks[j].0 == Token::Dot
                            && matches!(toks[j + 1].0, Token::Ident(_))
                        {
                            j += 1; // o `.`; o próximo ciclo apanha o ident.
                            continue;
                        }
                        break;
                    }
                    _ => break,
                }
            }
            // `as <alias>` — alias redundante se for igual ao último segmento do módulo.
            if j + 1 < toks.len() {
                if let (Token::Ident(as_kw), Token::Ident(alias)) = (&toks[j].0, &toks[j + 1].0) {
                    if as_kw == "as" {
                        if let Some(seg) = last_seg {
                            if seg == alias.as_str() {
                                // O caret cobre `import ... as alias` inteiro
                                // (do token `import` ao alias) — spans dos tokens.
                                out.push(Diagnostic::warn_at(
                                    "W0013",
                                    format!("redundant import alias — `import {seg} as {seg}` is the same as `import {seg}`"),
                                    toks[i].1.start,
                                    toks[j + 1].1.end,
                                ));
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }
    out
}

/// Uma função devolve `Result` se a sua anotação de retorno é `Result<...>`.
fn returns_result(f: &Function) -> bool {
    matches!(
        &f.ret,
        Some(ayize_parser::ast::Type::Named(n) | ayize_parser::ast::Type::Applied(n, _)) if n == "Result"
    )
}

fn lint_function(f: &Function, result_fns: &HashSet<&str>, out: &mut Vec<Diagnostic>) {
    // W0004 precisa do contexto de escopos: começamos com os parâmetros visíveis.
    let mut scopes: Vec<HashSet<String>> = vec![f.params.iter().map(|p| p.name.to_string()).collect()];
    lint_block(&f.body, &mut scopes, result_fns, out);
    // W0002 — código inalcançável (após `return`/`break`/`continue`).
    crate::deadcode::check_dead_code(&f.body, out);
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
        lint_stmt(s, scopes, result_fns, out);
    }
    scopes.pop();
    check_ignored_wait(block, out);
}

fn lint_stmt(
    stmt: &ayize_parser::ast::Spanned<Stmt>,
    scopes: &mut Vec<HashSet<String>>,
    result_fns: &HashSet<&str>,
    out: &mut Vec<Diagnostic>,
) {
    // Span do statement — os lints ao nível do statement (W0004/W0005/W0011/W0014)
    // apontam-lhe o caret; os lints puramente de expressão continuam sem posição
    // (as sub-expressões ainda não carregam span próprio, excepto identificadores).
    let span = &stmt.span;
    match &stmt.node {
        Stmt::Let { name, value, .. } => {
            check_self_compare(value, out);
            // W0004 — shadowing. A escotilha `_` (descarte intencional) não conta.
            if !name.starts_with('_') && is_shadowing(scopes, name) {
                out.push(Diagnostic::warn_span(
                    "W0004",
                    format!("variable `{name}` shadows an earlier binding"),
                    span,
                ));
            }
            declare(scopes, name);
        }
        Stmt::LetTuple { names, value } => {
            check_self_compare(value, out);
            for n in names {
                if !n.starts_with('_') && is_shadowing(scopes, n) {
                    out.push(Diagnostic::warn_span(
                        "W0004",
                        format!("variable `{n}` shadows an earlier binding"),
                        span,
                    ));
                }
                declare(scopes, n);
            }
        }
        Stmt::Assign { name, value } => {
            check_self_compare(value, out);
            // W0005 — `x = x` (auto-atribuição sem efeito).
            if matches!(value, Expr::Ident(rhs, _) if rhs == name) {
                out.push(Diagnostic::warn_span(
                    "W0005",
                    format!("self-assignment of `{name}` has no effect"),
                    span,
                ));
            }
        }
        Stmt::CompoundAssign { target, value, .. } => {
            // `alvo op= valor` — não há auto-atribuição a assinalar; só W0006 nas sub-exprs.
            check_self_compare(target, out);
            check_self_compare(value, out);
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
                    out.push(Diagnostic::warn_span(
                        "W0005",
                        format!("self-assignment of `{}` has no effect", lvalue_name(value)),
                        span,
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
                    out.push(Diagnostic::warn_span(
                        "W0005",
                        format!("self-assignment of `{}` has no effect", lvalue_name(value)),
                        span,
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
            check_const_if_cond_at(cond, Some(span), out); // W0011
            // W0014 — `else` desnecessário: se o ramo `then` diverge sempre
            // (`return`/`break`/`continue`), o `else` pode sair do bloco.
            if else_block.is_some() && block_diverges(then_block) {
                out.push(Diagnostic::warn_span(
                    "W0014",
                    "needless `else` after an `if` branch that always diverges (move it out of the `else`)",
                    span,
                ));
            }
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
                lint_stmt(s, scopes, result_fns, out);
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
                lint_stmt(s, scopes, result_fns, out);
            }
            scopes.pop();
        }
        Stmt::While { cond, body } => {
            check_self_compare(cond, out);
            // W0011 — `while false` é um ciclo morto. `while true` é o ciclo infinito
            // idiomático: NÃO avisamos.
            if matches!(cond, Expr::Bool(false)) {
                out.push(Diagnostic::warn_span(
                    "W0011",
                    "condition is always false",
                    span,
                ));
            }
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
                    lint_stmt(s, scopes, result_fns, out);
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
                    lint_stmt(s, scopes, result_fns, out);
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
        // W0006 — `e <op> e` (operandos idênticos e sem efeitos).
        if is_comparison(op) && side_effect_free(left) && exprs_equal(left, right) {
            let verdict = always_verdict(op);
            let cmp = format!("comparison `{} {} {}`", render(left), op_str(op), render(right));
            // NaN é diferente de si próprio: só `<` e `>` (sempre falsos) ou um literal dão certeza.
            let certain = matches!(op, BinOp::Lt | BinOp::Gt) || is_plain_literal(left);
            let msg = if certain {
                format!("{cmp} is always {verdict}")
            } else {
                format!("{cmp} is {verdict} unless NaN is involved (to test for NaN use `math.is_nan`)")
            };
            out.push(Diagnostic::warn("W0006", msg));
        }
        // W0010 — divisão/módulo por zero literal (`a / 0`, `a % 0`).
        if let Some(msg) = zero_divisor_lint(op, left, right) {
            out.push(Diagnostic::warn("W0010", msg));
        }
        // W0012 — comparação com um literal booleano (`x == true`, `x != false`).
        if matches!(op, BinOp::Eq | BinOp::Ne) {
            if let Some(d) = bool_compare_lint(op, left, right) {
                out.push(d);
            }
        }
        // W0015 — operando booleano literal redundante em `&&`/`||`.
        if matches!(op, BinOp::And | BinOp::Or) {
            if let Some(d) = bool_operand_lint(op, left, right) {
                out.push(d);
            }
        }
    }
    // W0015 — `!true` / `!false` (negação de um literal booleano).
    if let Expr::Unary {
        op: UnOp::Not,
        expr,
    } = e
    {
        if let Expr::Bool(b) = expr.as_ref() {
            out.push(Diagnostic::warn(
                "W0015",
                format!("`!{b}` is always {}", !b),
            ));
        }
    }
    // W0016 — chave duplicada em literal de mapa / elemento duplicado em `set{...}`.
    match e {
        Expr::Map(pairs) => {
            let keys: Vec<&Expr> = pairs.iter().map(|(k, _)| k).collect();
            if let Some(k) = first_duplicate(&keys) {
                out.push(Diagnostic::warn(
                    "W0016",
                    format!("duplicate key `{}` in map literal (the later value wins)", render(k)),
                ));
            }
        }
        Expr::SetLit(elems) => {
            let refs: Vec<&Expr> = elems.iter().collect();
            if let Some(el) = first_duplicate(&refs) {
                out.push(Diagnostic::warn(
                    "W0016",
                    format!("duplicate element `{}` in set literal (ignored)", render(el)),
                ));
            }
        }
        _ => {}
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
            check_const_if_cond(cond, out); // W0011 também em `if` na posição de expressão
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
        Stmt::CompoundAssign { target, value, .. } => {
            check_self_compare(target, out);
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

// --- W0010 div/mod por zero ----------------------------------------------

/// A mensagem do W0010, ou `None` se a operação não falha. O lint não conhece tipos, por isso
/// só diz "sempre" quando o texto o garante:
/// - `% 0` falha sempre: com inteiros (E0501) e com decimais, que não têm `%` (E0510);
/// - `/ 0` falha se o dividendo for inteiro; se for decimal, dá `inf`/`NaN`;
/// - `/ 0.0` nunca falha.
fn zero_divisor_lint(op: &BinOp, left: &Expr, right: &Expr) -> Option<&'static str> {
    match op {
        BinOp::Mod if is_literal_zero(right) => Some("modulo by zero (always fails at runtime)"),
        BinOp::Div if matches!(right, Expr::Int(0)) => match unsigned(left) {
            Expr::Float(_) => None,
            Expr::Int(_) => Some("division by zero (always fails at runtime)"),
            _ => Some("division by zero (fails at runtime if the dividend is an integer)"),
        },
        _ => None,
    }
}

/// A expressão sem os sinais `-` à frente (`-1.0` → `1.0`).
fn unsigned(mut e: &Expr) -> &Expr {
    while let Expr::Unary { op: UnOp::Neg, expr } = e {
        e = expr;
    }
    e
}

/// `true` se é um literal simples, que nunca é NaN.
fn is_plain_literal(e: &Expr) -> bool {
    matches!(unsigned(e), Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Nil)
}

/// `true` se a expressão é o literal `0` (int) ou `0.0` (float). Só literais
/// directos contam — não tentamos avaliar constantes (conservador, sem ruído).
fn is_literal_zero(e: &Expr) -> bool {
    matches!(e, Expr::Int(0)) || matches!(e, Expr::Float(f) if *f == 0.0)
}

// --- W0011 condição constante --------------------------------------------

/// Emite W0011 se a condição de um `if` é um literal booleano (`if true`/`if false`).
/// A variante `_at` recebe o span do statement (quando o `if` é um statement);
/// em posição de expressão não há span disponível — diagnóstico sem posição.
fn check_const_if_cond(cond: &Expr, out: &mut Vec<Diagnostic>) {
    check_const_if_cond_at(cond, None, out);
}

fn check_const_if_cond_at(cond: &Expr, span: Option<&ayize_lexer::Span>, out: &mut Vec<Diagnostic>) {
    if let Expr::Bool(b) = cond {
        let msg = format!("condition is always {b}");
        out.push(match span {
            Some(sp) => Diagnostic::warn_span("W0011", msg, sp),
            None => Diagnostic::warn("W0011", msg),
        });
    }
}

// --- W0012 comparação com literal booleano -------------------------------

/// Para `x == true`/`x != false`/etc. (um dos lados é um literal booleano),
/// produz o aviso W0012 com uma sugestão simples. Não dispara para `true == false`
/// (ambos literais) — isso é uma condição constante, do âmbito do W0011/W0006.
fn bool_compare_lint(op: &BinOp, left: &Expr, right: &Expr) -> Option<Diagnostic> {
    let (other, is_eq) = match (left, right) {
        (Expr::Bool(_), Expr::Bool(_)) => return None, // ambos literais: não é este lint
        (Expr::Bool(b), _) => (render(right), bool_compare_keeps(*b, op)),
        (_, Expr::Bool(b)) => (render(left), bool_compare_keeps(*b, op)),
        _ => return None,
    };
    let suggestion = if is_eq {
        format!("`{other}`")
    } else {
        format!("`!{other}`")
    };
    Some(Diagnostic::warn(
        "W0012",
        format!("comparison with a bool literal — simplify to {suggestion}"),
    ))
}

/// Dado o literal booleano `lit` e o operador, indica se a comparação é
/// equivalente ao próprio operando (`true` ⇒ sugere `x`) ou à sua negação
/// (`false` ⇒ sugere `!x`). `x == true`/`x != false` ⇒ `x`; `x == false`/`x != true` ⇒ `!x`.
fn bool_compare_keeps(lit: bool, op: &BinOp) -> bool {
    match op {
        BinOp::Eq => lit,
        BinOp::Ne => !lit,
        _ => true,
    }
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
/// vistas como `-> Result` pela anotação. Da stdlib, só o `task.guard`, que existe para dar o erro.
fn check_ignored_result(e: &Expr, result_fns: &HashSet<&str>, out: &mut Vec<Diagnostic>) {
    if let Expr::Call { callee, .. } = e {
        if let Expr::Field { base, name } = callee.as_ref() {
            if let (Expr::Ident(module, span), "guard") = (base.as_ref(), name.as_str()) {
                if result_fns.contains(format!("{module}.guard").as_str()) {
                    out.push(Diagnostic::warn_span(
                        "W0008",
                        format!("result of `{module}.guard()` is ignored — a contained error would go unnoticed; use `?` or `match` it"),
                        span,
                    ));
                }
            }
        }
        if let Expr::Ident(name, _) = callee.as_ref() {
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

/// `t.wait()` como instrução, com `let t = spawn f()` no mesmo bloco: o `wait` devolve um `Result`,
/// e largá-lo cala o erro da tarefa (sem o `wait`, ele aparecia em stderr). O `spawn go` fica de fora:
/// o `wait` dele propaga o erro. Conservador: só vê o handle ligado no próprio bloco.
fn check_ignored_wait(block: &Block, out: &mut Vec<Diagnostic>) {
    let mut handles: HashSet<&str> = HashSet::new();
    for s in block {
        match &s.node {
            Stmt::Let { name, value: Expr::Spawn(_), .. } => {
                handles.insert(name);
            }
            Stmt::Assign { name, value: Expr::Spawn(_) } => {
                handles.insert(name);
            }
            Stmt::Let { name, .. } | Stmt::Assign { name, .. } => {
                handles.remove(name.as_str());
            }
            Stmt::Expr(Expr::Call { callee, .. }) => {
                let Expr::Field { base, name: method } = callee.as_ref() else { continue };
                let Expr::Ident(task, _) = base.as_ref() else { continue };
                if method == "wait" && handles.contains(task.as_str()) {
                    out.push(Diagnostic::warn_span(
                        "W0008",
                        format!("result of `{task}.wait()` is ignored — a failure of the task would go unnoticed; use `{task}.wait()?` or `match` it"),
                        &s.span,
                    ));
                }
            }
            _ => {}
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
        | Expr::Big(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Bytes(_)
        | Expr::Bool(_)
        | Expr::Nil
        | Expr::Ident(..) => true,
        Expr::Unary { expr, .. } => side_effect_free(expr),
        Expr::Binary { left, right, .. } => side_effect_free(left) && side_effect_free(right),
        Expr::Field { base, .. } => side_effect_free(base),
        Expr::Index { base, index } => side_effect_free(base) && side_effect_free(index),
        // tudo o resto (Call, Try, Recv, Go, MakeChan, Lambda, comprehensions,
        // literais compostos, etc.) é tratado como potencialmente com efeitos.
        _ => false,
    }
}

/// Igualdade **sintáctica** de duas expressões, ignorando os spans de origem
/// (a posição na fonte não faz parte da identidade estrutural: em `x == x`,
/// cada `x` vive em bytes diferentes mas é a mesma expressão). As formas com
/// sub-expressões cobertas aqui são exactamente as que `side_effect_free`
/// deixa passar; o fallback `==` só decide literais (sem spans).
fn exprs_equal(a: &Expr, b: &Expr) -> bool {
    match (a, b) {
        (Expr::Ident(x, _), Expr::Ident(y, _)) => x == y,
        (Expr::Unary { op: oa, expr: ea }, Expr::Unary { op: ob, expr: eb }) => {
            oa == ob && exprs_equal(ea, eb)
        }
        (
            Expr::Binary { op: oa, left: la, right: ra },
            Expr::Binary { op: ob, left: lb, right: rb },
        ) => oa == ob && exprs_equal(la, lb) && exprs_equal(ra, rb),
        (Expr::Field { base: ba, name: na }, Expr::Field { base: bb, name: nb }) => {
            na == nb && exprs_equal(ba, bb)
        }
        (Expr::Index { base: ba, index: ia }, Expr::Index { base: bb, index: ib }) => {
            exprs_equal(ba, bb) && exprs_equal(ia, ib)
        }
        _ => a == b,
    }
}

/// Nome legível de um lvalue (`a.f`, `a[i]`, `x`) para a mensagem.
fn lvalue_name(e: &Expr) -> String {
    render(e)
}

/// Renderização compacta de uma expressão para as mensagens dos avisos.
/// W0014 — um bloco "diverge" se o seu último statement transfere o controlo para
/// fora (`return`/`break`/`continue`), tornando um `else` que se segue desnecessário.
fn block_diverges(block: &Block) -> bool {
    matches!(
        block.last().map(|s| &s.node),
        Some(Stmt::Return(_) | Stmt::Break | Stmt::Continue)
    )
}

/// W0015 — um operando booleano literal num `&&`/`||` é redundante ou força o
/// resultado. Devolve o diagnóstico apropriado se algum lado for `true`/`false`.
fn bool_operand_lint(op: &BinOp, left: &Expr, right: &Expr) -> Option<Diagnostic> {
    let lit = |e: &Expr| if let Expr::Bool(b) = e { Some(*b) } else { None };
    let b = lit(left).or_else(|| lit(right))?;
    let msg = match (op, b) {
        (BinOp::And, true) => "`&& true` is redundant (drop it)",
        (BinOp::And, false) => "`&& false` is always false",
        (BinOp::Or, false) => "`|| false` is redundant (drop it)",
        (BinOp::Or, true) => "`|| true` is always true",
        _ => return None,
    };
    Some(Diagnostic::warn("W0015", msg))
}

/// W0016 — devolve o primeiro elemento que aparece duplicado (por igualdade
/// estrutural, e só se for sem efeitos colaterais — chaves/elementos literais).
fn first_duplicate<'a>(items: &[&'a Expr]) -> Option<&'a Expr> {
    for (i, a) in items.iter().enumerate() {
        if !side_effect_free(a) {
            continue;
        }
        for b in &items[i + 1..] {
            if exprs_equal(a, b) {
                return Some(a);
            }
        }
    }
    None
}

fn render(e: &Expr) -> String {
    match e {
        Expr::Ident(n, _) => n.to_string(),
        Expr::Int(i) => i.to_string(),
        Expr::Big(i) => i.to_string(),
        Expr::Bool(b) => b.to_string(),
        Expr::Str(s) => format!("\"{s}\""),
        Expr::Bytes(b) => format!("b\"{}\"", ayize_parser::ast::escape_bytes(b)),
        Expr::Field { base, name } => format!("{}.{name}", render(base)),
        Expr::Index { base, index } => format!("{}[{}]", render(base), render(index)),
        _ => "expr".to_string(),
    }
}

/// Aplica `f` a cada sub-expressão directa de `e` (para descer a árvore).
pub(crate) fn walk_subexprs(e: &Expr, f: &mut dyn FnMut(&Expr)) {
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
                f(a.expr());
            }
        }
        Expr::Index { base, index } => {
            f(base);
            f(index);
        }
        Expr::Slice { base, start, end, .. } => {
            f(base);
            for e in [start, end].into_iter().flatten() {
                f(e);
            }
        }
        Expr::MultiIndex { base, items } => {
            f(base);
            for e in items.iter().flat_map(|s| s.exprs()) {
                f(e);
            }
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
                if let ayize_parser::ast::InterpPart::Expr(sub, _) = p {
                    f(sub);
                }
            }
        }
        Expr::Field { base, .. } => f(base),
        Expr::Try { expr } => f(expr),
        Expr::Recv(sub) | Expr::Go(sub) | Expr::Spawn(sub) => f(sub),
        Expr::Train { model, config, .. } => {
            f(model);
            for (_, e) in config { f(e); }
        }
        Expr::Infer { model, input } | Expr::Embed { model, input } => {
            f(model);
            f(input);
        }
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

    // --- W0029 instruções fora de `fn main()` ------------------------------
    #[test]
    fn w0029_statements_fora_de_main() {
        let w = |src: &str| -> Vec<(String, usize)> {
            let toks = ayize_lexer::tokenize(src).unwrap();
            run_lints(&Parser::new(toks).parse_script().unwrap())
                .into_iter()
                .filter(|d| d.code == "W0029")
                .map(|d| (d.msg, d.span_start.unwrap()))
                .collect()
        };
        let um = w("print(1)\nfn main() { print(2) }");
        assert!(um.len() == 1 && um[0].1 == 0 && um[0].0.starts_with("this statement never runs:"), "{um:?}");
        // Um só aviso, na primeira instrução; `main()` conta mas não é a que se aponta.
        let varios = w("fn main() {}\nmain()\nlet a = 1\nprint(a)");
        assert!(varios.len() == 1 && varios[0].1 == 20 && varios[0].0.contains("(and 2 more)"), "{varios:?}");
        let chamada = w("fn main() {}\nmain()");
        assert!(chamada.len() == 1 && chamada[0].0.contains("already runs by itself"), "{chamada:?}");
        // Um script e um ficheiro só com declarações não avisam.
        assert!(w("fn f() {}\nprint(1)\nf()").is_empty());
        assert!(w("import math\nfn main() { print(math.pi) }").is_empty());
    }

    // --- W0014 needless else after diverging branch ------------------------
    #[test]
    fn w0014_else_after_return() {
        let d = codes("fn f(x) { if x { return 1 } else { return 2 } }");
        assert!(d.contains(&"W0014"), "esperava W0014, veio {d:?}");
    }
    #[test]
    fn w0014_no_warn_when_branch_does_not_diverge() {
        let d = codes("fn f(x) { if x { let y = 1 } else { return 2 } }");
        assert!(!d.contains(&"W0014"), "não devia avisar, veio {d:?}");
    }
    #[test]
    fn w0014_no_warn_without_else() {
        let d = codes("fn f(x) { if x { return 1 }  return 2 }");
        assert!(!d.contains(&"W0014"), "não devia avisar, veio {d:?}");
    }

    // --- W0015 redundant boolean operand -----------------------------------
    #[test]
    fn w0015_and_true() {
        let d = codes("fn f(x) { return x && true }");
        assert!(d.contains(&"W0015"), "esperava W0015, veio {d:?}");
    }
    #[test]
    fn w0015_or_false_and_not_literal() {
        assert!(codes("fn f(x) { return x || false }").contains(&"W0015"));
        assert!(codes("fn f() { return !true }").contains(&"W0015"));
    }
    #[test]
    fn w0015_no_warn_on_real_operands() {
        let d = codes("fn f(a, b) { return a && b }");
        assert!(!d.contains(&"W0015"), "não devia avisar, veio {d:?}");
    }

    // --- W0016 duplicate key / element -------------------------------------
    #[test]
    fn w0016_dup_map_key() {
        let d = codes("fn f() { let m = {\"a\": 1, \"a\": 2}  return m }");
        assert!(d.contains(&"W0016"), "esperava W0016, veio {d:?}");
    }
    #[test]
    fn w0016_dup_set_elem() {
        let d = codes("fn f() { let s = set{1, 2, 1}  return s }");
        assert!(d.contains(&"W0016"), "esperava W0016, veio {d:?}");
    }
    #[test]
    fn w0016_no_warn_distinct() {
        let d = codes("fn f() { let m = {\"a\": 1, \"b\": 2}  return m }");
        assert!(!d.contains(&"W0016"), "não devia avisar, veio {d:?}");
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
    fn w0006_so_diz_sempre_quando_e_certo() {
        let msg = |src: &str| {
            let d = lint(src);
            d.iter().find(|x| x.code == "W0006").unwrap_or_else(|| panic!("sem W0006: {src}")).msg.clone()
        };
        // Com NaN, `==`, `<=` e `>=` dão falso e `!=` dá verdadeiro.
        for (op, v) in [("==", "true"), ("<=", "true"), (">=", "true"), ("!=", "false")] {
            let m = msg(&format!("fn f(x) {{ return x {op} x }}"));
            assert!(m.contains(&format!("is {v} unless NaN")) && !m.contains("always"), "veio {m}");
        }
        for op in ["<", ">"] {
            let m = msg(&format!("fn f(x) {{ return x {op} x }}"));
            assert!(m.contains("always false"), "veio {m}");
        }
        for lit in ["1", "-1", "2.5", "\"a\""] {
            let m = msg(&format!("fn f() {{ return {lit} == {lit} }}"));
            assert!(m.contains("always true"), "veio {m}");
        }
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

    #[test]
    fn w0008_task_guard_ignorado() {
        let n = |src: &str| codes(src).iter().filter(|c| **c == "W0008").count();
        assert_eq!(n("import task\nfn main() { task.guard(fn() => 1) }"), 1);
        assert_eq!(n("import task as t\nfn main() { while true { t.guard(fn() => 1) } }"), 1);
        assert_eq!(n("import task\nfn main() { let r = task.guard(fn() => 1)  print(r)  task.guard(fn() => 1)? }"), 0);
        // Outro `guard` qualquer não conta.
        assert_eq!(n("fn main() { let task = {}  task.guard(1) }"), 0);
    }

    #[test]
    fn w0008_num_wait_segue_a_ultima_atribuicao() {
        let run = |second: &str| {
            codes(&format!("fn f() {{ return 1 }}\nfn main() {{\n let mut t = {second}\n print(t.wait())\n t = spawn go f()\n t.wait()\n t = spawn f()\n t.wait()\n}}\n"))
        };
        // só o último: o `spawn go` propaga o erro da tarefa no `wait`.
        assert_eq!(run("spawn f()").iter().filter(|c| **c == "W0008").count(), 1);
    }

    // --- W0002 código morto após break/continue ---------------------------
    #[test]
    fn w0002_after_break() {
        let d = codes("fn f() { while true { break  print(1) }  return 0 }");
        assert!(d.contains(&"W0002"), "esperava W0002 após break, veio {d:?}");
    }

    #[test]
    fn w0002_after_continue() {
        let d = codes("fn f() { for i in [1] { continue  print(i) }  return 0 }");
        assert!(d.contains(&"W0002"), "esperava W0002 após continue, veio {d:?}");
    }

    #[test]
    fn w0002_after_return() {
        let d = codes("fn f() { return 1  print(2) }");
        assert!(d.contains(&"W0002"), "esperava W0002 após return, veio {d:?}");
    }

    #[test]
    fn w0002_break_inside_if_does_not_flag_siblings() {
        // um `break` dentro de um `if` no fim do bloco NÃO torna inalcançável o que
        // vem depois do `if` (o `if` pode não ser tomado).
        let d = codes("fn f() { while true { if true { break }  print(1) }  return 0 }");
        assert!(!d.contains(&"W0002"), "break dentro de if não marca irmãos: {d:?}");
    }

    // --- W0010 divisão/módulo por zero ------------------------------------
    #[test]
    fn w0010_div_by_zero() {
        let d = codes("fn f(a) { return a / 0 }");
        assert!(d.contains(&"W0010"), "esperava W0010, veio {d:?}");
    }

    #[test]
    fn w0010_mod_by_zero() {
        let d = codes("fn f(a) { return a % 0 }");
        assert!(d.contains(&"W0010"), "esperava W0010, veio {d:?}");
    }

    #[test]
    fn w0010_divisao_decimal_nao_falha() {
        for e in ["a / 0.0", "1 / 0.0", "1.0 / 0.0", "1.0 / 0", "-1.0 / 0"] {
            let d = codes(&format!("fn f(a) {{ return {e} + a }}"));
            assert!(!d.contains(&"W0010"), "`{e}` dá inf, não falha: {d:?}");
        }
    }

    #[test]
    fn w0010_so_diz_sempre_quando_e_certo() {
        for (e, sempre) in [("1 / 0", true), ("-1 / 0", true), ("a % 0", true), ("a % 0.0", true), ("a / 0", false)] {
            let d = lint(&format!("fn f(a) {{ return a + {e} }}"));
            let m = &d.iter().find(|x| x.code == "W0010").unwrap_or_else(|| panic!("sem W0010: {e}")).msg;
            assert_eq!(m.contains("always"), sempre, "`{e}` → {m}");
        }
    }

    #[test]
    fn w0010_nonzero_not_flagged() {
        let d = codes("fn f(a) { return a / 2 }");
        assert!(!d.contains(&"W0010"), "divisor != 0 não dispara: {d:?}");
    }

    #[test]
    fn w0010_var_divisor_not_flagged() {
        // só o literal 0 conta — `a / b` (b variável) não é estaticamente zero.
        let d = codes("fn f(a, b) { return a / b }");
        assert!(!d.contains(&"W0010"), "divisor variável não dispara: {d:?}");
    }

    // --- W0011 condição constante -----------------------------------------
    #[test]
    fn w0011_if_true() {
        let d = codes("fn f() { if true { return 1 }  return 0 }");
        assert!(d.contains(&"W0011"), "esperava W0011 em `if true`, veio {d:?}");
    }

    #[test]
    fn w0011_if_false() {
        let d = codes("fn f() { if false { return 1 }  return 0 }");
        assert!(d.contains(&"W0011"), "esperava W0011 em `if false`, veio {d:?}");
    }

    #[test]
    fn w0011_while_false() {
        let d = codes("fn f() { while false { return 1 }  return 0 }");
        assert!(d.contains(&"W0011"), "esperava W0011 em `while false`, veio {d:?}");
    }

    #[test]
    fn w0011_while_true_not_flagged() {
        // `while true` é o ciclo infinito idiomático — NÃO avisamos.
        let d = codes("fn f() { while true { break }  return 0 }");
        assert!(!d.contains(&"W0011"), "`while true` é idiomático: {d:?}");
    }

    #[test]
    fn w0011_dynamic_cond_not_flagged() {
        let d = codes("fn f(x) { if x { return 1 }  return 0 }");
        assert!(!d.contains(&"W0011"), "condição dinâmica não dispara: {d:?}");
    }

    // --- W0012 comparação com literal booleano ----------------------------
    #[test]
    fn w0012_eq_true() {
        let d = codes("fn f(x) { if x == true { return 1 }  return 0 }");
        assert!(d.contains(&"W0012"), "esperava W0012, veio {d:?}");
    }

    #[test]
    fn w0012_ne_false() {
        let d = codes("fn f(x) { if x != false { return 1 }  return 0 }");
        assert!(d.contains(&"W0012"), "esperava W0012, veio {d:?}");
    }

    #[test]
    fn w0012_literal_on_left() {
        let d = codes("fn f(x) { if true == x { return 1 }  return 0 }");
        assert!(d.contains(&"W0012"), "literal à esquerda também conta: {d:?}");
    }

    #[test]
    fn w0012_eq_false_suggests_negation() {
        let d = lint("fn f(x) { if x == false { return 1 }  return 0 }");
        assert!(
            d.iter().any(|x| x.code == "W0012" && x.msg.contains("!x")),
            "deve sugerir `!x`, veio {d:?}"
        );
    }

    #[test]
    fn w0012_distinct_operands_not_flagged() {
        let d = codes("fn f(x, y) { if x == y { return 1 }  return 0 }");
        assert!(!d.contains(&"W0012"), "x == y não envolve literal bool: {d:?}");
    }

    #[test]
    fn w0012_both_literals_not_flagged_as_w0012() {
        // `true == false` é uma condição constante (W0006), não W0012.
        let d = codes("fn f() { if true == false { return 1 }  return 0 }");
        assert!(!d.contains(&"W0012"), "ambos literais não é W0012: {d:?}");
    }

    // --- W0013 alias de import redundante (varredura de tokens) ------------
    #[test]
    fn w0013_redundant_alias() {
        let d = run_source_lints("import math as math\nfn main() { return math.sqrt(4.0) }");
        assert!(
            d.iter().any(|x| x.code == "W0013"),
            "esperava W0013 em `import math as math`, veio {d:?}"
        );
    }

    #[test]
    fn w0013_plain_import_not_flagged() {
        let d = run_source_lints("import math\nfn main() { return math.sqrt(4.0) }");
        assert!(
            !d.iter().any(|x| x.code == "W0013"),
            "`import math` (sem `as`) NÃO deve disparar: {d:?}"
        );
    }

    #[test]
    fn w0013_distinct_alias_not_flagged() {
        let d = run_source_lints("import math as m\nfn main() { return m.sqrt(4.0) }");
        assert!(
            !d.iter().any(|x| x.code == "W0013"),
            "alias distinto não dispara: {d:?}"
        );
    }

    // --- W0021 deprecação do `type` de registo -----------------------------
    #[test]
    fn w0021_record_type_com_metodos() {
        let d = codes("type Conta { saldo: int  fn dep(self) -> int { return self.saldo } }");
        assert!(d.contains(&"W0021"), "esperava W0021, veio {d:?}");
    }

    #[test]
    fn w0021_record_type_so_campos() {
        let d = codes("type Ponto { x: int  y: int }");
        assert!(d.contains(&"W0021"), "esperava W0021 (só campos), veio {d:?}");
    }

    #[test]
    fn w0021_e_aviso_nao_erro() {
        let d = lint("type Ponto { x: int }");
        let w: Vec<_> = d.iter().filter(|x| x.code == "W0021").collect();
        assert_eq!(w.len(), 1, "exactamente 1 W0021, veio {d:?}");
        assert!(!w[0].is_error(), "W0021 é aviso, não erro (até v0.5)");
    }

    #[test]
    fn w0021_struct_nao_dispara() {
        let d = codes("struct Ponto { x: int }");
        assert!(!d.contains(&"W0021"), "`struct` é a forma canónica, não avisa: {d:?}");
    }

    #[test]
    fn w0021_type_vazio_nao_dispara() {
        // `type N {}` sem campos nem métodos — reservado a uma futura forma de alias.
        let d = codes("type Vazio { }");
        assert!(!d.contains(&"W0021"), "`type` vazio não dispara: {d:?}");
    }

    // --- W0022 demoção das keywords AI inertes ------------------------------
    #[test]
    fn w0022_graph_dispara() {
        let d = codes("graph G { a -> b -> c }");
        assert!(d.contains(&"W0022"), "esperava W0022 em `graph`, veio {d:?}");
    }

    #[test]
    fn w0022_dataset_dispara() {
        let d = codes("dataset D { source: \"x.csv\", split: 0.8 }");
        assert!(d.contains(&"W0022"), "esperava W0022 em `dataset`, veio {d:?}");
    }

    #[test]
    fn w0022_checkpoint_dispara() {
        let d = codes("checkpoint C { path: \"ckpt\", every: 1000 }");
        assert!(d.contains(&"W0022"), "esperava W0022 em `checkpoint`, veio {d:?}");
    }

    #[test]
    fn w0022_e_aviso_nao_erro() {
        let d = lint("dataset D { source: \"x.csv\" }");
        let w: Vec<_> = d.iter().filter(|x| x.code == "W0022").collect();
        assert_eq!(w.len(), 1, "exactamente 1 W0022, veio {d:?}");
        assert!(!w[0].is_error(), "W0022 é aviso, não erro (até v0.5)");
    }

    #[test]
    fn w0022_model_nao_e_demovido() {
        // `model` NÃO é demovido nesta fase (caminho Raschka: gpt.model real depois).
        let d = codes("model M { vocab_size: 100, hidden_size: 32 }");
        assert!(!d.contains(&"W0022"), "`model` não é demovido aqui: {d:?}");
    }

    #[test]
    fn w0022_data_dataset_call_nao_dispara() {
        // `data.dataset(...)` é uma CHAMADA de método da stdlib, não uma declaração —
        // nunca dispara (o aviso é sobre a AST de declarações, não sobre chamadas).
        let d = codes("fn main() { let x = data.dataset(\"x.csv\")  return x }");
        assert!(!d.contains(&"W0022"), "chamada `data.dataset` não dispara: {d:?}");
    }

    #[test]
    fn w0022_ordem_de_fonte() {
        // Duas declarações — os avisos saem por ordem de posição na fonte.
        let ds = lint("dataset A { source: \"a\" }\ngraph B { x -> y }");
        let ws: Vec<usize> = ds
            .iter()
            .filter(|d| d.code == "W0022")
            .map(|d| d.span_start.unwrap_or(0))
            .collect();
        assert_eq!(ws.len(), 2);
        assert!(ws[0] < ws[1], "avisos por ordem de fonte, veio {ws:?}");
    }
}
