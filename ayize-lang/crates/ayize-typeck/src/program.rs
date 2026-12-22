//! Verificação de tipos ao nível do PROGRAMA — gradual e sem falsos positivos.
//!
//! O interpretador é dinâmico e o sistema é gradual (`dyn`). Para apanhar erros de
//! tipo *demonstráveis* em compile time sem inundar de falsos positivos, mapeamos
//! **todos os identificadores para `Dyn`** (permissivo nos nomes) e deixamos a
//! unificação reportar só conflitos entre tipos **concretos** — ex.: `1 + "x"`,
//! `let t: int = nil`, `"a" - "b"`. Chamadas, campos e structs são `Dyn` (não se
//! inferem aqui), por isso código dinâmico legítimo passa sem ruído.

use crate::check::TypeEnv;
use crate::infer::{Infer, TypeError};
use crate::ty::{display_ty, Ty};
use ayize_lexer::Span;
use ayize_parser::ast::{Block, Expr, Function, Program, SelectOp, Stmt};
use std::collections::HashSet;

/// Um diagnóstico de tipo com código (estático), mensagem e o span (bytes) do
/// **statement** onde o mismatch foi provado. `None` = AST sintética (span `0..0`)
/// — o renderer degrada honestamente para uma mensagem sem caret.
#[derive(Debug, Clone)]
pub struct TypeDiag {
    pub code: &'static str,
    pub msg: String,
    pub span: Option<Span>,
}

/// Verifica um programa inteiro e devolve os mismatches demonstráveis.
pub fn check_program(prog: &Program) -> Vec<TypeDiag> {
    // 1) ambiente permissivo: todo o nome conhecido → Dyn (nunca "desconhecido").
    let mut names = HashSet::new();
    for f in &prog.functions {
        collect_names_fn(f, &mut names);
        names.insert(f.name.clone());
    }
    for t in &prog.types {
        names.insert(t.name.clone());
        for m in &t.methods {
            collect_names_fn(m, &mut names);
        }
    }
    // v0.3: impl blocks, models, structs, datasets
    for blk in &prog.impl_blocks {
        names.insert(blk.for_type.clone());
        for m in &blk.methods { collect_names_fn(m, &mut names); }
    }
    for mdl in &prog.models  { names.insert(mdl.name.clone()); }
    for s   in &prog.structs { names.insert(s.name.clone()); }
    for ds  in &prog.datasets { names.insert(ds.name.clone()); }
    for g   in &prog.graphs  { names.insert(g.name.clone()); }
    for ck  in &prog.checkpoints { names.insert(ck.name.clone()); }
    for b in [
        "print",
        "Ok",
        "Err",
        "is_ok",
        "is_err",
        "unwrap_or",
        "assert",
        "len",
        "close",
        "self",
        "nil",
    ] {
        names.insert(b.to_string());
    }
    let mut env = TypeEnv::new();
    for n in &names {
        env.define(n, Ty::Dyn);
    }
    // Assinaturas anotadas das funções de topo (verificação conservadora de
    // primitivos nas chamadas diretas — ver `check::prim_conflict`).
    for f in &prog.functions {
        let ps = f.params.iter().map(|p| p.ty.as_ref().map(crate::check::ty_of_annotation)).collect();
        if f.type_params.is_empty() {
            env.define_fn(&f.name, ps, ret_of(f.ret.as_ref(), &[]));
        } else {
            let generics = f.type_params.iter().map(|tp| (tp.name.clone(), !tp.bounds.is_empty())).collect();
            env.define_generic_fn(
                &f.name,
                crate::check::FnSig { params: ps, ret: f.ret.as_ref().map(crate::check::ty_of_annotation), generics },
            );
        }
    }

    // 2) percorre os corpos. Cada função vê os seus parâmetros com o TIPO ANOTADO
    //    (não Dyn) — é isto que torna o shape-check de tensores EXIGÍVEL: um
    //    `a @ b` com formas anotadas incompatíveis falha em compile time.
    let mut out = Vec::new();
    // Os parâmetros de tipo em escopo (da função e, nos métodos, do `impl Caixa<T>`)
    // ficam `Dyn` dentro do corpo: genéricos apagados.
    let names = |tps: &[ayize_parser::ast::TypeParam]| tps.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
    for f in &prog.functions {
        let tps = names(&f.type_params);
        check_block(&f.body, &fn_env(&env, &f.params, &tps), ret_of(f.ret.as_ref(), &tps).as_ref(), &mut out);
    }
    for t in &prog.types {
        for m in &t.methods {
            let tps = names(&m.type_params);
            check_block(&m.body, &fn_env(&env, &m.params, &tps), ret_of(m.ret.as_ref(), &tps).as_ref(), &mut out);
        }
    }
    // v0.3: impl block methods
    for blk in &prog.impl_blocks {
        for m in &blk.methods {
            let mut tps = names(&blk.type_params);
            tps.extend(names(&m.type_params));
            check_block(&m.body, &fn_env(&env, &m.params, &tps), ret_of(m.ret.as_ref(), &tps).as_ref(), &mut out);
        }
    }
    out
}

/// Ambiente de uma função: o global (tudo `Dyn`) + os parâmetros com o seu tipo
/// anotado por cima. Params sem anotação ficam `Dyn` (gradual).
fn fn_env(global: &TypeEnv, params: &[ayize_parser::ast::Param], tps: &[String]) -> TypeEnv {
    let mut env = global.clone();
    for p in params {
        env.shadow_fn(&p.name);
        if let Some(t) = &p.ty {
            env.define(&p.name, crate::check::erase_generics(&crate::check::ty_of_annotation(t), tps));
        }
    }
    env
}

/// O tipo de retorno anotado (se houver), no tipo interno.
fn ret_of(t: Option<&ayize_parser::ast::Type>, tps: &[String]) -> Option<Ty> {
    t.map(|t| crate::check::erase_generics(&crate::check::ty_of_annotation(t), tps))
}

/// `return e` numa função com retorno primitivo anotado: um `e` de primitivo
/// CONHECIDO diferente (ou `nil`) é um erro demonstrável — o runtime falharia (E0555).
fn check_return(e: Option<&Expr>, ret: Option<&Ty>, env: &TypeEnv) -> Result<Ty, TypeError> {
    let mut inf = Infer::new();
    let found = match e {
        Some(e) => {
            let t = inf.check_expr(e, env)?;
            inf.resolve(&t)
        }
        None => Ty::Optional(Box::new(Ty::Dyn)), // `return` sem valor devolve nil
    };
    match ret {
        Some(expected) if crate::check::prim_conflict(expected, &found) => Err(TypeError::Annotated {
            msg: format!(
                "return type mismatch: the function is declared to return {}, but this returns {}",
                display_ty(expected),
                if e.is_none() { "nothing (nil)".to_string() } else { display_ty(&found) }
            ),
        }),
        _ => Ok(found),
    }
}

fn collect_names_fn(f: &Function, names: &mut HashSet<String>) {
    for p in &f.params {
        names.insert(p.name.clone());
    }
    collect_names_block(&f.body, names);
}

fn collect_names_block(b: &Block, names: &mut HashSet<String>) {
    for s in b {
        match &s.node {
            Stmt::Let { name, value, .. } => {
                names.insert(name.clone());
                collect_names_expr(value, names);
            }
            Stmt::LetTuple { names: ns, value } => {
                for n in ns {
                    names.insert(n.clone());
                }
                collect_names_expr(value, names);
            }
            Stmt::Assign { name, value } => {
                names.insert(name.clone());
                collect_names_expr(value, names);
            }
            Stmt::SetField { object, value, .. } => {
                collect_names_expr(object, names);
                collect_names_expr(value, names);
            }
            Stmt::SetIndex { base, index, value } => {
                collect_names_expr(base, names);
                collect_names_expr(index, names);
                collect_names_expr(value, names);
            }
            Stmt::CompoundAssign { target, value, .. } => {
                if let ayize_parser::ast::Expr::Ident(n, _) = target {
                    names.insert(n.clone());
                } else {
                    collect_names_expr(target, names);
                }
                collect_names_expr(value, names);
            }
            Stmt::Return(Some(e)) | Stmt::Expr(e) | Stmt::Defer(e) | Stmt::Spawn(e) => {
                collect_names_expr(e, names)
            }
            Stmt::Send { chan, value } => {
                collect_names_expr(chan, names);
                collect_names_expr(value, names);
            }
            Stmt::Select { cases, default } => {
                for c in cases {
                    match &c.op {
                        SelectOp::Recv { var, chan } => {
                            collect_names_expr(chan, names);
                            if let Some(v) = var {
                                names.insert(v.clone());
                            }
                        }
                        SelectOp::Send { chan, value } => {
                            collect_names_expr(chan, names);
                            collect_names_expr(value, names);
                        }
                    }
                    collect_names_block(&c.body, names);
                }
                if let Some(b) = default {
                    collect_names_block(b, names);
                }
            }
            Stmt::Return(None) | Stmt::Break | Stmt::Continue => {}
            Stmt::If {
                cond,
                then_block,
                else_block,
            } => {
                collect_names_expr(cond, names);
                collect_names_block(then_block, names);
                if let Some(eb) = else_block {
                    collect_names_block(eb, names);
                }
            }
            Stmt::IfLet {
                name,
                expr,
                then_block,
                else_block,
            } => {
                names.insert(name.clone());
                collect_names_expr(expr, names);
                collect_names_block(then_block, names);
                if let Some(eb) = else_block {
                    collect_names_block(eb, names);
                }
            }
            Stmt::For { vars, iter, body } => {
                for v in vars {
                    names.insert(v.clone());
                }
                collect_names_expr(iter, names);
                collect_names_block(body, names);
            }
            Stmt::While { cond, body } => {
                collect_names_expr(cond, names);
                collect_names_block(body, names);
            }
            Stmt::Loop { body } => collect_names_block(body, names),
            Stmt::Match { scrutinee, arms } => {
                collect_names_expr(scrutinee, names);
                for arm in arms {
                    collect_pattern_names(&arm.pattern, names);
                    collect_names_block(&arm.body, names);
                }
            }
        }
    }
}

/// Recolhe as ligações de um padrão (incl. os campos de um construtor).
fn collect_pattern_names(pat: &ayize_parser::ast::Pattern, names: &mut HashSet<String>) {
    use ayize_parser::ast::Pattern;
    match pat {
        Pattern::Binding(n) => {
            names.insert(n.clone());
        }
        Pattern::Ctor(_, args) => {
            for a in args {
                collect_pattern_names(a, names);
            }
        }
        _ => {}
    }
}

fn collect_names_expr(e: &Expr, names: &mut HashSet<String>) {
    match e {
        Expr::Ident(n, _) => {
            names.insert(n.clone());
        }
        Expr::Train { model, config } | Expr::Finetune { model, config } => {
            collect_names_expr(model, names);
            for (_, e) in config { collect_names_expr(e, names); }
        }
        Expr::Infer { model, input } | Expr::Embed { model, input } => {
            collect_names_expr(model, names);
            collect_names_expr(input, names);
        }
        Expr::Unary { expr, .. } | Expr::Try { expr } | Expr::Recv(expr) | Expr::Go(expr) => {
            collect_names_expr(expr, names)
        }
        Expr::MakeChan(cap) => {
            if let Some(c) = cap {
                collect_names_expr(c, names);
            }
        }
        Expr::If { cond, then_block, else_block } => {
            collect_names_expr(cond, names);
            collect_names_block(then_block, names);
            if let Some(eb) = else_block {
                collect_names_block(eb, names);
            }
        }
        Expr::Match { scrutinee, arms } => {
            collect_names_expr(scrutinee, names);
            for arm in arms {
                collect_pattern_names(&arm.pattern, names);
                collect_names_block(&arm.body, names);
            }
        }
        Expr::Binary { left, right, .. } => {
            collect_names_expr(left, names);
            collect_names_expr(right, names);
        }
        Expr::Range { start, end, .. } => {
            collect_names_expr(start, names);
            collect_names_expr(end, names);
        }
        Expr::Call { callee, args } => {
            collect_names_expr(callee, names);
            for a in args {
                collect_names_expr(a.expr(), names);
            }
        }
        Expr::Lambda { params, body } => {
            for p in params {
                names.insert(p.clone());
            }
            collect_names_block(body, names);
        }
        Expr::Index { base, index } => {
            collect_names_expr(base, names);
            collect_names_expr(index, names);
        }
        Expr::List(items) | Expr::Tuple(items) | Expr::SetLit(items) => {
            for it in items {
                collect_names_expr(it, names);
            }
        }
        Expr::ListComp { expr, var, iter, cond } => {
            names.insert(var.clone());
            collect_names_expr(iter, names);
            if let Some(c) = cond {
                collect_names_expr(c, names);
            }
            collect_names_expr(expr, names);
        }
        Expr::Map(pairs) => {
            for (k, v) in pairs {
                collect_names_expr(k, names);
                collect_names_expr(v, names);
            }
        }
        Expr::Interp(parts) => {
            for p in parts {
                if let ayize_parser::ast::InterpPart::Expr(e) = p {
                    collect_names_expr(e, names);
                }
            }
        }
        Expr::Field { base, .. } => collect_names_expr(base, names),
        Expr::StructLit { name, fields } => {
            names.insert(name.clone());
            for (_, v) in fields {
                collect_names_expr(v, names);
            }
        }
        Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Nil => {}
    }
}

fn check_block(b: &Block, env: &TypeEnv, ret: Option<&Ty>, out: &mut Vec<TypeDiag>) {
    // Escopo próprio do bloco: os `let` deste bloco ficam visíveis aos statements
    // SEGUINTES (o tipo flui entre linhas), sem vazar para o bloco exterior.
    let mut scope = env.clone();
    for s in b {
        // O span do STATEMENT corrente (precisão de statement, fase 3 dos spans):
        // todo o diagnóstico provado dentro deste `s` ancora aqui.
        let sp = &s.span;
        match &s.node {
            // `let nome [: tipo] = valor` — usa check_let (apanha `let t: int = nil`).
            Stmt::Let { name, ty, value, .. } => {
                scope.shadow_fn(name);
                let mut inf = Infer::new();
                record(inf.check_let(ty.as_ref(), value, &scope), sp, out);
                // Propaga o tipo para os statements seguintes. Conservador (sem falsos
                // positivos no modo gradual): só anotações EXPLÍCITas — `let s: string = t`
                // depois de `let t: int = 5` passa a ser apanhado (E0510).
                if let Some(a) = ty {
                    scope.define(name, crate::check::ty_of_annotation(a));
                }
            }
            // O valor de um destructuring é dinâmico (tuplo/lista) — sem anotação, só
            // se verifica a expressão (a aridade é validada em runtime).
            Stmt::LetTuple { names, value } => {
                for n in names {
                    scope.shadow_fn(n);
                }
                check_one(value, sp, &scope, out)
            }
            Stmt::Assign { value, .. } => check_one(value, sp, &scope, out),
            Stmt::SetField { object, value, .. } => {
                check_one(object, sp, &scope, out);
                check_one(value, sp, &scope, out);
            }
            Stmt::SetIndex { base, index, value } => {
                check_one(base, sp, &scope, out);
                check_one(index, sp, &scope, out);
                check_one(value, sp, &scope, out);
            }
            Stmt::CompoundAssign { target, value, .. } => {
                check_one(target, sp, &scope, out);
                check_one(value, sp, &scope, out);
            }
            Stmt::Return(e) => record(check_return(e.as_ref(), ret, &scope), sp, out),
            Stmt::Expr(e) | Stmt::Defer(e) | Stmt::Spawn(e) => check_one(e, sp, &scope, out),
            Stmt::Send { chan, value } => {
                check_one(chan, sp, &scope, out);
                check_one(value, sp, &scope, out);
            }
            Stmt::Select { cases, default } => {
                for c in cases {
                    match &c.op {
                        SelectOp::Recv { chan, .. } => check_one(chan, sp, &scope, out),
                        SelectOp::Send { chan, value } => {
                            check_one(chan, sp, &scope, out);
                            check_one(value, sp, &scope, out);
                        }
                    }
                    check_block(&c.body, &scope, ret, out);
                }
                if let Some(b) = default {
                    check_block(b, &scope, ret, out);
                }
            }
            Stmt::Break | Stmt::Continue => {}
            Stmt::If {
                cond,
                then_block,
                else_block,
            } => {
                check_one(cond, sp, &scope, out);
                check_block(then_block, &scope, ret, out);
                if let Some(eb) = else_block {
                    check_block(eb, &scope, ret, out);
                }
            }
            Stmt::IfLet {
                expr,
                then_block,
                else_block,
                ..
            } => {
                check_one(expr, sp, &scope, out);
                check_block(then_block, &scope, ret, out);
                if let Some(eb) = else_block {
                    check_block(eb, &scope, ret, out);
                }
            }
            Stmt::For { iter, body, .. } => {
                check_one(iter, sp, &scope, out);
                check_block(body, &scope, ret, out);
            }
            Stmt::While { cond, body } => {
                check_one(cond, sp, &scope, out);
                check_block(body, &scope, ret, out);
            }
            Stmt::Loop { body } => check_block(body, &scope, ret, out),
            Stmt::Match { scrutinee, arms } => {
                check_one(scrutinee, sp, &scope, out);
                for arm in arms {
                    check_block(&arm.body, &scope, ret, out);
                }
            }
        }
    }
}

fn check_one(e: &Expr, sp: &Span, env: &TypeEnv, out: &mut Vec<TypeDiag>) {
    let mut inf = Infer::new();
    record(inf.check_expr(e, env), sp, out);
}

/// Converte um erro de tipo num diagnóstico ancorado ao span do statement corrente
/// — ignorando `Unknown` (no modo gradual não deve acontecer, e seria um falso
/// positivo de nome). Um span vazio (`0..0`, AST sintética) degrada para `None`.
fn record(r: Result<Ty, TypeError>, sp: &Span, out: &mut Vec<TypeDiag>) {
    let span = if sp.end > sp.start { Some(sp.clone()) } else { None };
    match r {
        Ok(_) => {}
        Err(TypeError::Mismatch { expected, found }) => out.push(TypeDiag {
            code: "E0510",
            msg: format!(
                "type mismatch: expected {}, found {}",
                display_ty(&expected),
                display_ty(&found)
            ),
            span,
        }),
        Err(TypeError::ShapeMismatch { msg }) => out.push(TypeDiag { code: "E0513", msg, span }),
        Err(TypeError::Infinite { msg }) => out.push(TypeDiag { code: "E0514", msg, span }),
        Err(TypeError::Annotated { msg }) => out.push(TypeDiag { code: "E0510", msg, span }),
        Err(TypeError::NotCallable(t)) => out.push(TypeDiag {
            code: "E0530",
            msg: format!("value of type {} is not callable", display_ty(&t)),
            span,
        }),
        // Unknown: nome não está no env — no modo gradual mapeamos tudo para Dyn,
        // por isso isto não acontece; se acontecer, é ruído e ignora-se.
        Err(TypeError::Unknown(_)) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ayize_parser::Parser;

    fn diags(src: &str) -> Vec<TypeDiag> {
        let toks = ayize_lexer::tokenize(src).unwrap();
        let prog = Parser::new(toks).parse_program().unwrap();
        check_program(&prog)
    }

    #[test]
    fn soma_int_string_e_erro() {
        let d = diags(r#"fn main() { return 1 + "x" }"#);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].code, "E0510");
    }

    #[test]
    fn typediag_carrega_o_span_do_statement() {
        // Fase 3 dos spans: o diagnóstico ancora ao STATEMENT onde o mismatch foi
        // provado — linha e texto exactos, não uma posição inventada.
        let src = "fn main() {\n    let a = 1\n    let t: int = nil\n    return t + a\n}";
        let d = diags(src);
        let td = d.iter().find(|x| x.code == "E0510").expect("esperava E0510");
        let span = td.span.clone().expect("esperava span real no TypeDiag");
        let (line, _col) = ayize_lexer::line_col(src, span.start);
        assert_eq!(line, 3, "o caret deve apontar à linha do `let t: int = nil`");
        assert_eq!(&src[span], "let t: int = nil");
    }

    #[test]
    fn let_int_igual_nil_e_erro() {
        let d = diags("fn main() { let t: int = nil return t }");
        assert!(d.iter().any(|x| x.code == "E0510"), "esperava mismatch");
    }

    #[test]
    fn codigo_dinamico_legitimo_nao_da_falsos_positivos() {
        // fib: aritmética sobre parâmetros (Dyn) — sem ruído.
        let d = diags(
            "fn fib(n) { if n < 2 { return n } return fib(n - 1) + fib(n - 2) } fn main() { return fib(10) }",
        );
        assert!(d.is_empty(), "falsos positivos: {}", d.len());
    }

    #[test]
    fn chamadas_e_campos_sao_permissivos() {
        let d = diags(
            "type P { x: int  fn get(self) { return self.x } } \
             fn main() { let p = P { x: 1 } return p.get() + 5 }",
        );
        assert!(d.is_empty(), "falsos positivos: {}", d.len());
    }
}
