//! Nomes de tipo nas anotações (AEP-0043): cada nome tem de existir (E0617). Sem isto,
//! `fn f(x: Foo)` corria com `Foo` inexistente, e a anotação não verificava nada.

use crate::diag::Diagnostic;
use crate::imports::{Imports, Named};
use crate::lints::walk_subexprs;
use ayize_lexer::Span;
use ayize_parser::ast::{Block, Expr, Field, Function, MatchArm, Param, Pattern, Program, Stmt, Type, TypeParam};
use ayize_parser::builtin_types::{DTYPES, PRIMITIVES, STDLIB_OBJECTS, STDLIB_STRUCTS};
use ayize_parser::similar::closest;
use std::collections::HashSet;

/// Verifica todos os nomes de tipo de `prog`: assinaturas, campos, variantes, `let`, literais e padrões. Os
/// de um módulo (`lib.P`) procuram-se em `imports`.
pub fn check_type_names(prog: &Program, imports: &Imports) -> Vec<Diagnostic> {
    let mut known: HashSet<&str> = HashSet::new();
    known.extend([PRIMITIVES, STDLIB_OBJECTS, STDLIB_STRUCTS].concat());
    known.extend(ayize_parser::model::CONTRACTS);
    known.extend(prog.types.iter().map(|t| t.name.as_str()));
    known.extend(prog.structs.iter().map(|t| t.name.as_str()));
    known.extend(prog.enums.iter().map(|t| t.name.as_str()));
    known.extend(prog.contracts.iter().map(|t| t.name.as_str()));
    known.extend(prog.models.iter().map(|t| t.name.as_str()));
    known.extend(prog.graphs.iter().map(|t| t.name.as_str()));
    known.extend(prog.datasets.iter().map(|t| t.name.as_str()));
    known.extend(prog.checkpoints.iter().map(|t| t.name.as_str()));
    let own = prog.enums.iter().flat_map(|e| &e.variants).map(|v| v.name.as_str()).collect();
    let mut c = Checker { known, imports, own, params: Vec::new(), stmt: 0..0, diags: Vec::new() };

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
    // Só um tipo deste ficheiro recebe métodos. Sem isto, os de um nome mal escrito perdiam-se.
    let own_types: Vec<&str> = (prog.types.iter().map(|t| &t.name))
        .chain(prog.structs.iter().map(|t| &t.name))
        .chain(prog.enums.iter().map(|t| &t.name))
        .chain(prog.models.iter().map(|t| &t.name))
        .chain(prog.graphs.iter().map(|t| &t.name))
        .chain(prog.datasets.iter().map(|t| &t.name))
        .chain(prog.checkpoints.iter().map(|t| &t.name))
        .map(String::as_str)
        .collect();
    for b in &prog.impl_blocks {
        if !own_types.contains(&b.for_type.as_str()) {
            let msg = format!("`impl {}`: this file does not declare a type `{}`", b.for_type, b.for_type);
            let hint = match closest(&b.for_type, own_types.iter().copied()) {
                Some(near) => format!("did you mean `{near}`?"),
                None => "only the file that declares a type can give it methods".to_string(),
            };
            c.diags.push(Diagnostic::error_span("E0617", msg, &b.span).with_hint(hint));
        }
        for m in &b.methods {
            c.function(m, &b.type_params);
        }
    }
    c.diags
}

struct Checker<'a> {
    known: HashSet<&'a str>,
    imports: &'a Imports<'a>,
    /// As variantes dos enums deste ficheiro.
    own: HashSet<&'a str>,
    /// Parâmetros de tipo em escopo.
    params: Vec<&'a str>,
    /// O statement corrente: é onde se aponta a anotação de um lambda.
    stmt: Span,
    diags: Vec<Diagnostic>,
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
        if n.contains('.') {
            match self.imports.find(n, at) {
                Ok(None | Some(Named::Struct(_) | Named::Enum | Named::Contract(_))) => {}
                Ok(Some(Named::Variant(_) | Named::Const)) => {
                    self.diags.push(Diagnostic::error_span("E0617", format!("`{n}` is a value, not a type"), at))
                }
                Err(d) => self.diags.push(d),
            }
            return;
        }
        let d = Diagnostic::error_span("E0617", format!("unknown type `{n}`"), at);
        self.diags.push(d.with_hint(hint(n)));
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

    fn block(&mut self, b: &'a Block) {
        let outer = self.stmt.clone();
        for s in b {
            self.stmt = s.span.clone();
            match &s.node {
                Stmt::Let { name_span, ty, value, .. } => {
                    self.check(ty.as_ref(), name_span);
                    self.expr(value);
                }
                Stmt::LetPat { pattern, ty, value } => {
                    self.pattern(pattern);
                    self.check(ty.as_ref(), &s.span);
                    self.expr(value);
                }
                Stmt::Assign { value: e, .. }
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
                    arms.iter().for_each(|a| self.arm(a));
                }
                Stmt::Return(None) | Stmt::Break | Stmt::Continue => {}
            }
        }
        self.stmt = outer;
    }

    fn arm(&mut self, a: &'a MatchArm) {
        self.pattern(&a.pattern);
        a.guard.iter().for_each(|g| self.expr(g));
        self.block(&a.body);
    }

    /// Os campos do struct `name`, se é de um módulo lido (`lib.P`). Um nome que não é um struct é E0617.
    fn module_struct(&mut self, name: &str, at: &Span) -> Option<&'a [Field]> {
        if !name.contains('.') {
            self.name(name, at);
            return None;
        }
        match self.imports.find(name, at) {
            Ok(Some(Named::Struct(fields))) => return Some(fields),
            Ok(None) => {}
            Ok(Some(_)) => self.diags.push(Diagnostic::error_span("E0617", format!("`{name}` is not a struct"), at)),
            Err(d) => self.diags.push(d),
        }
        None
    }

    /// Os campos `written` de um literal ou padrão de `lib.P` existem (`code`) e não são privados (E0557).
    fn fields(&mut self, name: &str, known: &[Field], written: &[&str], code: &'static str, at: &Span) {
        for f in written {
            let d = if !known.iter().any(|k| k.name == *f) {
                let public: Vec<&str> = known.iter().map(|k| k.name.as_str()).filter(|k| !k.starts_with('_')).collect();
                Diagnostic::error_span(code, format!("struct `{name}` has no field `{f}` (fields: {})", public.join(", ")), at)
            } else if f.starts_with('_') {
                let module = name.split('.').next().unwrap_or(name);
                Diagnostic::error_span("E0557", format!("the field `{name}.{f}` is private to module `{module}`"), at)
            } else {
                continue;
            };
            self.diags.push(d);
        }
    }

    /// O literal `lib.P { … }` tem os campos de `P`. Os de um struct deste ficheiro vê-os o verificador.
    fn literal(&mut self, name: &str, base: bool, fields: &[(String, Expr)]) {
        if !name.contains('.') {
            return;
        }
        let at = self.stmt.clone();
        let Some(known) = self.module_struct(name, &at) else { return };
        let written: Vec<&str> = fields.iter().map(|(f, _)| f.as_str()).collect();
        self.fields(name, known, &written, "E0556", &at);
        let missing: Vec<&str> = known.iter().map(|f| f.name.as_str()).filter(|f| !written.contains(f)).collect();
        // Com um campo que não existe, o que falta é quase sempre o mesmo engano.
        let unknown = written.iter().any(|f| !known.iter().any(|k| k.name == *f));
        if base || unknown || missing.is_empty() {
            return;
        }
        let d = if missing.iter().any(|f| f.starts_with('_')) {
            let module = name.split('.').next().unwrap_or(name);
            Diagnostic::error_span("E0557", format!("`{name}` has private fields: only the module `{module}` can build it"), &at)
                .with_hint("call a function of the module that returns one, or copy one with `{ ..value }`")
        } else {
            Diagnostic::error_span("E0556", format!("struct `{name}` literal is missing field(s): {}", missing.join(", ")), &at)
        };
        self.diags.push(d);
    }

    /// Um padrão `Tom(n)` casa com uma variante deste ficheiro, e `lib.Tom(n)` com uma de `lib` (AEP-0075, D2).
    fn variant(&mut self, name: &str, fields: usize) {
        let at = self.stmt.clone();
        if !name.contains('.') {
            if !matches!(name, "Ok" | "Err") && !self.own.contains(name) {
                let msg = format!("`{name}` is not a variant of an enum of this file, so this pattern never matches");
                let hint = match self.imports.variant(name) {
                    Some(path) => format!("write `{path}`"),
                    None => match closest(name, self.own.iter().copied().collect::<std::collections::BTreeSet<_>>()) {
                        Some(near) => format!("did you mean `{near}`?"),
                        None => "a variant of an imported module is written `lib.Name`; a name that binds the value starts with a lowercase letter".into(),
                    },
                };
                self.diags.push(Diagnostic::error_span("E0515", msg, &at).with_hint(hint));
            }
            return;
        }
        let d = match self.imports.find(name, &at) {
            Ok(None) => return,
            Ok(Some(Named::Variant(v))) if v.fields.len() == fields => return,
            Ok(Some(Named::Variant(v))) => Diagnostic::error_span(
                "E0515",
                format!("variant `{name}` has {} field(s), but the pattern has {fields}, so this pattern never matches", v.fields.len()),
                &at,
            ),
            Ok(Some(Named::Const)) => {
                Diagnostic::error_span("E0629", format!("the const `{name}` of another module is not a match pattern"), &at)
                    .with_hint(format!("use a guard: `x if x == {name}`"))
            }
            Ok(Some(_)) => Diagnostic::error_span("E0617", format!("`{name}` is a type, not a variant"), &at),
            Err(d) => d,
        };
        self.diags.push(d);
    }

    /// Os structs e as variantes que um padrão nomeia têm de existir.
    fn pattern(&mut self, p: &Pattern) {
        match p {
            Pattern::Ctor(name, ps) => {
                self.variant(name, ps.len());
                ps.iter().for_each(|p| self.pattern(p));
            }
            Pattern::Tuple(ps) | Pattern::Or(ps) => ps.iter().for_each(|p| self.pattern(p)),
            Pattern::List { before, after, .. } => before.iter().chain(after).for_each(|p| self.pattern(p)),
            Pattern::Struct { name, fields, rest } => {
                let at = self.stmt.clone();
                if let Some(known) = self.module_struct(name, &at) {
                    let written: Vec<&str> = fields.iter().map(|(f, _)| f.as_str()).collect();
                    self.fields(name, known, &written, "E0541", &at);
                    let (hidden, missing): (Vec<&str>, Vec<&str>) =
                        known.iter().map(|f| f.name.as_str()).filter(|f| !written.contains(f)).partition(|f| f.starts_with('_'));
                    if !(*rest || hidden.is_empty() && missing.is_empty()) {
                        let what = match missing.is_empty() {
                            true => "its private fields".to_string(),
                            false => missing.join(", "),
                        };
                        let msg = format!("this `{name}` pattern does not mention: {what} (add `..` to ignore the other fields)");
                        self.diags.push(Diagnostic::error_span("E0541", msg, &at));
                    }
                }
                fields.iter().for_each(|(_, p)| self.pattern(p));
            }
            _ => {}
        }
    }

    /// Só interessam os blocos dentro de `e` (closures, `if`/`match` em expressão).
    fn expr(&mut self, e: &'a Expr) {
        match e {
            Expr::Lambda { types, body, def, .. } => {
                self.scoped(def.as_ref().map_or(&[], |d| &d.type_params), |c| {
                    if let Some(t) = types {
                        let at = c.stmt.clone();
                        for (i, p) in t.params.iter().enumerate() {
                            let own = def.as_ref().and_then(|d| d.params.get(i));
                            c.check(p.as_ref(), own.unwrap_or(&at));
                        }
                        c.check(t.ret.as_ref(), &at);
                    }
                    for tp in def.iter().flat_map(|d| &d.type_params) {
                        tp.bounds.iter().for_each(|b| c.name(b, &tp.span));
                    }
                    c.block(body)
                })
            }
            Expr::If { cond, then_block, else_block } => {
                self.expr(cond);
                self.block(then_block);
                else_block.iter().for_each(|b| self.block(b));
            }
            Expr::Match { scrutinee, arms } => {
                self.expr(scrutinee);
                arms.iter().for_each(|a| self.arm(a));
            }
            Expr::ListComp { pattern, .. } => {
                self.pattern(pattern);
                walk_subexprs(e, &mut |s| self.expr(s));
            }
            Expr::StructLit { name, base, fields } => {
                self.literal(name, base.is_some(), fields);
                walk_subexprs(e, &mut |s| self.expr(s));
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
    "declare it (`struct`, `enum` or `contract`), or write `lib.Name` for a type of an imported module".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ayize_parser::Parser;

    fn msgs(src: &str) -> Vec<String> {
        let prog = Parser::new(ayize_lexer::tokenize(src).unwrap()).parse_program().unwrap();
        check_type_names(&prog, &Imports::default()).into_iter().map(|d| format!("{} {}", d.code, d.msg)).collect()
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
