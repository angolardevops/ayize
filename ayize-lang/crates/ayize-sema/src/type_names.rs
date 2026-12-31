//! Nomes de tipo nas anotações (AEP-0043): cada nome tem de existir (E0617). Sem isto,
//! `fn f(x: Foo)` corria com `Foo` inexistente, e a anotação não verificava nada.

use crate::diag::Diagnostic;
use crate::lints::walk_subexprs;
use ayize_lexer::Span;
use ayize_parser::ast::{Block, Expr, Function, Param, Program, Stmt, Type, TypeParam};
use ayize_parser::builtin_types::{DTYPES, PRIMITIVES, STDLIB_OBJECTS, STDLIB_STRUCTS};
use std::collections::HashSet;

/// Verifica todas as anotações de `prog`: assinaturas, campos, variantes e `let`.
pub fn check_type_names(prog: &Program) -> Vec<Diagnostic> {
    check_type_names_with(prog, &[])
}

/// Os nomes dos módulos de que `prog` nomeia um tipo ou um contrato (`sql` em `sql.Conn`).
pub fn modules_named(prog: &Program) -> HashSet<String> {
    let bounds = |tps: &[TypeParam]| tps.iter().flat_map(|t| t.bounds.clone()).collect::<Vec<_>>();
    let fns = prog.functions.iter().chain(prog.types.iter().flat_map(|t| &t.methods));
    let fns = fns.chain(prog.impl_blocks.iter().flat_map(|b| &b.methods));
    let mut names: Vec<String> = fns.flat_map(|f| bounds(&f.type_params)).collect();
    names.extend(prog.structs.iter().flat_map(|s| bounds(&s.type_params)));
    names.extend(prog.enums.iter().flat_map(|e| bounds(&e.type_params)));
    names.extend(prog.impl_blocks.iter().filter_map(|b| b.contract.clone()));
    names.extend(prog.types.iter().flat_map(|t| t.implements.clone()));
    names.extend(walk(prog, &[]).unknown);
    names.iter().filter_map(|n| n.split_once('.')).map(|(module, _)| module.to_string()).collect()
}

/// [`check_type_names`], sem nada a dizer dos tipos dos módulos `opaque` (ou de um tipo, `modulo.Tipo`).
pub fn check_type_names_with(prog: &Program, opaque: &[String]) -> Vec<Diagnostic> {
    walk(prog, opaque).diags
}

fn walk<'a>(prog: &'a Program, opaque: &'a [String]) -> Checker<'a> {
    let mut known: HashSet<&str> = HashSet::new();
    known.extend([PRIMITIVES, STDLIB_OBJECTS, STDLIB_STRUCTS].concat());
    known.extend(prog.types.iter().map(|t| t.name.as_str()));
    known.extend(prog.structs.iter().map(|t| t.name.as_str()));
    known.extend(prog.enums.iter().map(|t| t.name.as_str()));
    known.extend(prog.contracts.iter().map(|t| t.name.as_str()));
    known.extend(prog.models.iter().map(|t| t.name.as_str()));
    known.extend(prog.graphs.iter().map(|t| t.name.as_str()));
    known.extend(prog.datasets.iter().map(|t| t.name.as_str()));
    known.extend(prog.checkpoints.iter().map(|t| t.name.as_str()));
    let imports = prog.imports.iter().map(|i| i.binding.as_str()).collect();
    let mut c = Checker { known, params: Vec::new(), diags: Vec::new(), unknown: Vec::new(), imports, opaque };

    for f in &prog.functions {
        c.function(f, &[]);
    }
    for s in &prog.structs {
        c.scoped(&s.type_params, |c| {
            for f in &s.fields {
                c.check(f.ty.as_ref(), &s.name_span);
            }
        });
    }
    for t in &prog.types {
        for f in &t.fields {
            c.check(f.ty.as_ref(), &t.name_span);
        }
        for m in &t.methods {
            c.function(m, &[]);
        }
    }
    for e in &prog.enums {
        c.scoped(&e.type_params, |c| {
            for t in e.variants.iter().flat_map(|v| &v.fields) {
                c.check(Some(t), &e.name_span);
            }
        });
    }
    for k in &prog.contracts {
        for m in &k.methods {
            c.signature(&m.params, m.ret.as_ref(), &k.name_span);
        }
    }
    for b in &prog.impl_blocks {
        for m in &b.methods {
            c.function(m, &b.type_params);
        }
    }
    c
}

struct Checker<'a> {
    known: HashSet<&'a str>,
    /// Parâmetros de tipo em escopo.
    params: Vec<&'a str>,
    diags: Vec<Diagnostic>,
    /// Os nomes que não se conhecem.
    unknown: Vec<String>,
    /// Os módulos importados, pelo nome que têm aqui.
    imports: HashSet<&'a str>,
    /// Módulos e tipos de que nada se sabe.
    opaque: &'a [String],
}

impl<'a> Checker<'a> {
    fn scoped(&mut self, tps: &'a [TypeParam], f: impl FnOnce(&mut Self)) {
        let n = self.params.len();
        self.params.extend(tps.iter().map(|t| t.name.as_str()));
        f(self);
        self.params.truncate(n);
    }

    fn function(&mut self, f: &'a Function, outer: &'a [TypeParam]) {
        self.scoped(outer, |c| {
            c.scoped(&f.type_params, |c| {
                c.signature(&f.params, f.ret.as_ref(), &f.name_span);
                c.block(&f.body);
            })
        });
    }

    fn signature(&mut self, params: &[Param], ret: Option<&Type>, at: &Span) {
        for p in params {
            self.check(p.ty.as_ref(), &p.name_span);
        }
        self.check(ret, at);
    }

    fn check(&mut self, t: Option<&Type>, at: &Span) {
        match t {
            None | Some(Type::Dyn) => {}
            Some(Type::Named(n)) => self.name(n, at),
            Some(Type::Applied(n, args)) => {
                self.name(n, at);
                for a in args {
                    self.check(Some(a), at);
                }
                if matches!(n.as_str(), "map" | "dict") {
                    self.map_args(n, args, at);
                }
            }
            // Dentro de um tensor o nome é um dtype.
            Some(Type::Tensor(t, _)) => match t.as_ref() {
                Type::Named(n) if DTYPES.contains(&n.as_str()) => {}
                t => self.check(Some(t), at),
            },
            Some(Type::Chan(t) | Type::List(t) | Type::Set(t) | Type::Optional(t)) => self.check(Some(t), at),
            Some(Type::Tuple(ts)) => ts.iter().for_each(|t| self.check(Some(t), at)),
            Some(Type::Func(ps, r)) => {
                ps.iter().for_each(|t| self.check(Some(t), at));
                self.check(r.as_deref(), at);
            }
        }
    }

    fn name(&mut self, n: &str, at: &Span) {
        if self.known.contains(n) || self.params.contains(&n) {
            return;
        }
        let module = n.split_once('.').map(|(m, _)| m);
        if self.opaque.iter().any(|o| o == n || Some(o.as_str()) == module) {
            return;
        }
        self.unknown.push(n.to_string());
        let d = Diagnostic::error_span("E0617", format!("unknown type `{n}`"), at);
        self.diags.push(d.with_hint(self.hint(n)));
    }

    fn hint(&self, n: &str) -> String {
        let Some((module, name)) = n.split_once('.') else { return hint(n) };
        if !self.imports.contains(module) {
            return format!("`{module}` is not an imported module: add `import {module}`");
        }
        if self.known.contains(name) && [PRIMITIVES, STDLIB_OBJECTS, STDLIB_STRUCTS].iter().any(|k| k.contains(&name)) {
            return format!("the types of the library have no prefix: write `{name}`");
        }
        format!("the module `{module}` declares no public type `{name}`")
    }

    /// `map<K, V>`: as chaves de um mapa são sempre strings (E0548 em runtime), por isso
    /// outra chave seria uma promessa que nenhum valor cumpre.
    fn map_args(&mut self, n: &str, args: &[Type], at: &Span) {
        let msg = match args {
            [k, _] => {
                let ok = match k {
                    Type::Dyn => true,
                    Type::Named(k) => {
                        matches!(k.as_str(), "string" | "str" | "any") || self.params.contains(&k.as_str())
                    }
                    _ => false,
                };
                if ok {
                    return;
                }
                format!("the keys of a `{n}` are strings: write `{n}<string, V>`")
            }
            _ => format!("`{n}` takes two type arguments: `{n}<string, V>`"),
        };
        self.diags.push(Diagnostic::error_span("E0617", msg, at));
    }

    fn block(&mut self, b: &Block) {
        for s in b {
            match &s.node {
                Stmt::Let { name_span, ty, value, .. } => {
                    self.check(ty.as_ref(), name_span);
                    self.expr(value);
                }
                Stmt::LetTuple { value: e, .. }
                | Stmt::Assign { value: e, .. }
                | Stmt::Return(Some(e))
                | Stmt::Expr(e)
                | Stmt::Defer(e)
                | Stmt::Spawn(e) => self.expr(e),
                Stmt::SetField { object: a, value: b, .. }
                | Stmt::CompoundAssign { target: a, value: b, .. }
                | Stmt::Send { chan: a, value: b } => {
                    self.expr(a);
                    self.expr(b);
                }
                Stmt::SetIndex { base, index, value } => {
                    self.expr(base);
                    self.expr(index);
                    self.expr(value);
                }
                Stmt::Select { cases, default } => {
                    cases.iter().for_each(|c| self.block(&c.body));
                    default.iter().for_each(|b| self.block(b));
                }
                Stmt::If { cond: e, then_block, else_block }
                | Stmt::IfLet { expr: e, then_block, else_block, .. } => {
                    self.expr(e);
                    self.block(then_block);
                    else_block.iter().for_each(|b| self.block(b));
                }
                Stmt::For { iter: e, body, .. } | Stmt::While { cond: e, body } => {
                    self.expr(e);
                    self.block(body);
                }
                Stmt::Loop { body } => self.block(body),
                Stmt::Match { scrutinee, arms } => {
                    self.expr(scrutinee);
                    arms.iter().for_each(|a| self.block(&a.body));
                }
                Stmt::Return(None) | Stmt::Break | Stmt::Continue => {}
            }
        }
    }

    /// Só interessam os blocos dentro de `e` (closures, `if`/`match` em expressão).
    fn expr(&mut self, e: &Expr) {
        match e {
            Expr::Lambda { body, .. } => self.block(body),
            Expr::If { cond, then_block, else_block } => {
                self.expr(cond);
                self.block(then_block);
                else_block.iter().for_each(|b| self.block(b));
            }
            Expr::Match { scrutinee, arms } => {
                self.expr(scrutinee);
                arms.iter().for_each(|a| self.block(&a.body));
            }
            _ => walk_subexprs(e, &mut |s| self.expr(s)),
        }
    }
}

/// O que escrever em vez de `n`.
fn hint(n: &str) -> String {
    let same = match n {
        "Int" | "Integer" | "integer" | "int64" => Some("int"),
        "Float" | "float64" | "double" => Some("float"),
        "float32" => Some("f32"),
        "int8" => Some("i8"),
        "int16" => Some("i16"),
        "int32" => Some("i32"),
        "uint8" => Some("u8"),
        "uint16" => Some("u16"),
        "uint32" => Some("u32"),
        "uint64" => Some("u64"),
        "String" => Some("string"),
        "Bool" | "boolean" => Some("bool"),
        "Map" | "HashMap" => Some("map"),
        "object" | "Any" => Some("dyn"),
        _ => None,
    };
    if let Some(t) = same {
        return format!("did you mean `{t}`?");
    }
    if matches!(n, "i128" | "u128") {
        return "the widest integers are `int` and `u64` (64 bits)".into();
    }
    if DTYPES.contains(&n) {
        return format!("`{n}` exists only as the element type of a tensor (`tensor<{n}>`): use `f32` or `float`");
    }
    "declare it (`struct`, `enum` or `contract`), or write `module.Type` for a type of an imported module".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ayize_parser::Parser;

    fn msgs(src: &str) -> Vec<String> {
        let prog = Parser::new(ayize_lexer::tokenize(src).unwrap()).parse_program().unwrap();
        check_type_names(&prog).into_iter().map(|d| format!("{} {}", d.code, d.msg)).collect()
    }

    #[test]
    fn nome_inexistente_em_cada_sitio_onde_ha_anotacoes() {
        for src in [
            "fn f(x: Foo) { return x }",
            "fn f() -> Foo { return 1 }",
            "fn f() { let x: [Foo] = [] return x }",
            "fn f() { return fn() { let x: ?Foo = nil return x } }",
            "struct S { x: (int, Foo) }",
            "enum E { V(Foo) }",
            "contract C { fn m(self, x: Foo) }",
            "struct S { x: int } impl S { fn m(self) -> fn(Foo) -> int { return 1 } }",
        ] {
            assert_eq!(msgs(src), ["E0617 unknown type `Foo`"], "{src}");
        }
    }

    #[test]
    fn nomes_conhecidos_passam() {
        let src = "struct Caixa<T> { v: T } enum Talvez<T> { Algum(T), Nada } contract Show { fn s(self) } \
                   impl Caixa<T> { fn get(self) -> T { return self.v } } \
                   fn f<U: Show>(a: Caixa<int>, b: U, c: tensor<f32>[2, d], d: Tensor, e: map<string, [int]>, \
                   g: fn(int, U) -> (), h: Talvez<U>, i: Show, j: any, k: dyn, l: Deque) { return 1 }";
        assert_eq!(msgs(src), Vec::<String>::new());
    }

    #[test]
    fn um_parametro_de_tipo_so_existe_na_sua_declaracao() {
        assert_eq!(msgs("fn f<T>(x: T) { return x } fn g(x: T) { return x }"), ["E0617 unknown type `T`"]);
    }

    #[test]
    fn chaves_de_mapa_sao_strings() {
        assert!(msgs("fn f(m: map<int, int>) { return m }")[0].contains("keys of a `map` are strings"));
        assert!(msgs("fn f(m: map<int>) { return m }")[0].contains("takes two type arguments"));
    }
}
