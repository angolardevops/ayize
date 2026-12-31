//! Verificação de contratos (interfaces estruturais, estilo Go).
//!
//! Um `type` **satisfaz** um `contract` se tiver, para cada método do contrato, um
//! método com o mesmo nome e o mesmo número de parâmetros. A satisfação é
//! *estrutural*: não é preciso declará-la (basta ter a forma certa). A anotação
//! opcional `type T : C` apenas pede ao compilador para o **verificar**.

use crate::diag::Diagnostic;
use crate::imports::{Imports, Named};
use ayize_parser::ast::{Contract, Function, Program, TypeDecl};
use ayize_parser::model::find_contract;

/// Os métodos do `contract` que o `type` NÃO satisfaz (vazio = satisfaz tudo).
/// Estrutural: compara por nome + número de parâmetros.
pub fn missing_methods(ty: &TypeDecl, contract: &Contract) -> Vec<String> {
    let ms: Vec<&Function> = ty.methods.iter().collect();
    missing_in(&ms, contract, false)
}

/// O `type` satisfaz o `contract` na totalidade?
pub fn satisfies(ty: &TypeDecl, contract: &Contract) -> bool {
    missing_methods(ty, contract).is_empty()
}

/// A UNIÃO dos métodos registados para o tipo `name`: os inline de um `type`
/// homónimo + os de todos os blocos `impl` para esse tipo. É exactamente o que o
/// despacho de runtime vê (chaves `Tipo#metodo`), logo é contra esta união que a
/// satisfação estrutural se verifica — um método pode chegar por qualquer via.
pub fn methods_of<'a>(prog: &'a Program, name: &str) -> Vec<&'a Function> {
    let mut out: Vec<&Function> = Vec::new();
    if let Some(ty) = prog.types.iter().find(|t| t.name == name) {
        out.extend(ty.methods.iter());
    }
    // Só os métodos normais: um getter `@property fn area(self)` lê-se com `x.area`, não
    // se chama com `x.area()`, por isso não satisfaz um método `area` de um contrato.
    for blk in prog.impl_blocks.iter().filter(|b| b.for_type == name) {
        out.extend(blk.plain_methods());
    }
    out
}

/// Os métodos do `contract` sem correspondência (nome + aridade) em `methods`. Um método que o contrato
/// declara `@pure` só tem correspondência noutro `@pure`; em `all_pure` (`@file:pure`) são todos.
fn missing_in(methods: &[&Function], contract: &Contract, all_pure: bool) -> Vec<String> {
    contract
        .methods
        .iter()
        .filter(|sig| {
            !methods
                .iter()
                .any(|m| m.name == sig.name && m.params.len() == sig.params.len() && (m.pure || !sig.pure || all_pure))
        })
        .map(|sig| sig.name.clone())
        .collect()
}

/// O tipo `name` (união type+impl) satisfaz o `contract`?
pub fn type_satisfies(prog: &Program, name: &str, contract: &Contract) -> bool {
    missing_in(&methods_of(prog, name), contract, prog.file_pure.is_some()).is_empty()
}

/// Verifica as conformâncias **declaradas** — `type T : C` E `impl C for T`: cada
/// contrato tem de existir (E0561) e ser satisfeito (E0560, com o método em falta).
/// A satisfação usa a união type+impl; diagnósticos deduplicados por
/// (tipo, contrato, método) para que uma dupla declaração não reporte em dobro.
/// O contrato pode ser de um módulo importado (`lib.C`).
pub fn check_contracts(prog: &Program, imports: &Imports) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    let mut seen: std::collections::HashSet<(String, String, String)> = std::collections::HashSet::new();
    // (nome do tipo, contrato declarado, texto do local, span da declaração).
    // O span de um `type T : C` é o do nome do tipo (name_span); os blocos
    // `impl C for T` ainda não carregam span na AST — `0..0` (sem caret) até
    // a fase de spans lhes chegar.
    let declared = prog
        .types
        .iter()
        .flat_map(|ty| ty.implements.iter().map(move |c| {
            (ty.name.as_str(), c.as_str(), format!("`type {}`", ty.name), ty.name_span.clone())
        }))
        .chain(prog.impl_blocks.iter().filter_map(|blk| {
            blk.contract
                .as_deref()
                .map(|c| (blk.for_type.as_str(), c, format!("`impl {c} for {}`", blk.for_type), 0..0))
        }));
    for (tname, cname, where_, span) in declared {
        let found = if cname.contains('.') {
            match imports.find(cname, &span) {
                Ok(Some(Named::Contract(c))) => Some(c),
                Ok(None) => continue, // o módulo não foi lido
                Ok(Some(_)) => None,
                Err(d) => {
                    if seen.insert((tname.into(), cname.into(), String::new())) {
                        diags.push(d);
                    }
                    continue;
                }
            }
        } else {
            find_contract(prog, cname)
        };
        match found {
            None => {
                if seen.insert((tname.into(), cname.into(), String::new())) {
                    diags.push(Diagnostic::error_span(
                        "E0561",
                        format!("unknown contract `{cname}` in {where_}"),
                        &span,
                    ));
                }
            }
            Some(contract) => {
                let strict = imports.all_pure(cname).then(|| all_pure(contract));
                let contract = strict.as_ref().unwrap_or(contract);
                for missing in missing_in(&methods_of(prog, tname), contract, prog.file_pure.is_some()) {
                    if seen.insert((tname.into(), cname.into(), missing.clone())) {
                        let args = |n: usize| n.saturating_sub(1);
                        let want = contract.methods.iter().find(|m| m.name == missing).map(|m| args(m.params.len()));
                        let found = methods_of(prog, tname).into_iter().find(|m| m.name == missing);
                        let why = match (found.map(|m| args(m.params.len())), want) {
                            (Some(n), Some(want)) if n != want => {
                                format!("method `{missing}` takes {n} argument(s), and the contract has {want}")
                            }
                            (Some(_), _) => format!("method `{missing}` must be `@pure`, as the contract declares it"),
                            (None, _) => format!("missing method `{missing}`"),
                        };
                        diags.push(Diagnostic::error_span(
                            "E0560",
                            format!("type `{tname}` does not satisfy contract `{cname}`: {why}"),
                            &span,
                        ));
                    }
                }
            }
        }
    }
    diags
}

/// `c` com todos os métodos `@pure`: o que o `@file:pure` do ficheiro dele quer dizer.
fn all_pure(c: &Contract) -> Contract {
    let mut c = c.clone();
    c.methods.iter_mut().for_each(|m| m.pure = true);
    c
}

/// Nomes de tipo embutidos que um parâmetro de tipo não pode sombrear (`fn f<int>`
/// tornaria `x: int` num genérico — ilegível, e quase sempre um engano).
const BUILTIN_TYPES: &[&str] = &[
    "int", "float", "string", "str", "bytes", "char", "bool", "nil", "list", "map", "dict", "set", "tuple", "fn",
    "function", "Result", "tensor", "chan", "i8", "i16", "i32", "u8", "u16", "u32", "u64", "f32",
];

/// Verifica os parâmetros de tipo das declarações genéricas (`fn f<T: C>`,
/// `struct S<T>`, `enum E<T>`, `impl S<T>`):
/// - cada bound é um contrato declarado no módulo (E0561);
/// - um parâmetro não sombreia um tipo embutido (E0613);
/// - `impl S<T, U>` repete os nomes de `struct S<T, U>`, pela mesma ordem (E0613).
pub fn check_generics(prog: &Program, imports: &Imports) -> Vec<Diagnostic> {
    use ayize_parser::ast::TypeParam;
    let mut diags = Vec::new();
    let check_list = |tps: &[TypeParam], owner: &str, diags: &mut Vec<Diagnostic>| {
        for tp in tps {
            if BUILTIN_TYPES.contains(&tp.name.as_str()) {
                diags.push(
                    Diagnostic::error_span(
                        "E0613",
                        format!("type parameter `{}` of {owner} shadows the built-in type `{}`", tp.name, tp.name),
                        &tp.span,
                    )
                    .with_hint("name type parameters with a capital letter: `T`, `K`, `V`"),
                );
            }
            for b in &tp.bounds {
                let known = match b.contains('.') {
                    false => find_contract(prog, b).is_some(),
                    true => match imports.find(b, &tp.span) {
                        Ok(found) => matches!(found, None | Some(Named::Contract(_))),
                        Err(d) => {
                            diags.push(d);
                            continue;
                        }
                    },
                };
                if !known {
                    diags.push(
                        Diagnostic::error_span(
                            "E0561",
                            format!("unknown contract `{b}` in the bound of type parameter `{}` of {owner}", tp.name),
                            &tp.span,
                        )
                        .with_hint(
                            "a bound must be a `contract` declared in this module, `lib.C` from an imported one, or a \
                             built-in one such as `Predictor`",
                        ),
                    );
                }
            }
        }
    };
    for f in &prog.functions {
        check_list(&f.type_params, &format!("`{}`", f.name), &mut diags);
    }
    for s in &prog.structs {
        check_list(&s.type_params, &format!("struct `{}`", s.name), &mut diags);
    }
    for e in &prog.enums {
        check_list(&e.type_params, &format!("enum `{}`", e.name), &mut diags);
    }
    for t in &prog.types {
        for m in &t.methods {
            check_list(&m.type_params, &format!("`{}.{}`", t.name, m.name), &mut diags);
        }
    }
    for blk in &prog.impl_blocks {
        check_list(&blk.type_params, &format!("`impl {}`", blk.for_type), &mut diags);
        for m in &blk.methods {
            check_list(&m.type_params, &format!("`{}.{}`", blk.for_type, m.name), &mut diags);
        }
        let Some(decl) = prog.structs.iter().find(|s| s.name == blk.for_type) else { continue };
        let want: Vec<&str> = decl.type_params.iter().map(|t| t.name.as_str()).collect();
        let got: Vec<&str> = blk.type_params.iter().map(|t| t.name.as_str()).collect();
        if !got.is_empty() && got != want {
            let span = blk.type_params.first().map(|t| t.span.clone()).unwrap_or(0..0);
            let decl_txt = if want.is_empty() {
                format!("`struct {}` is not generic", decl.name)
            } else {
                format!("`struct {}<{}>` declares them", decl.name, want.join(", "))
            };
            diags.push(
                Diagnostic::error_span(
                    "E0613",
                    format!("`impl {}<{}>` does not match its struct: {decl_txt}", blk.for_type, got.join(", ")),
                    &span,
                )
                .with_hint("repeat the struct's type parameters, by the same names and order"),
            );
        }
    }
    diags
}

#[cfg(test)]
mod tests {
    use super::*;
    use ayize_parser::Parser;

    fn prog(src: &str) -> Program {
        let toks = ayize_lexer::tokenize(src).unwrap();
        Parser::new(toks).parse_program().unwrap()
    }

    #[test]
    fn satisfaz_estruturalmente() {
        let p = prog(
            "contract Stringer { fn to_string(self) -> string } \
             type User { name: string  fn to_string(self) -> string { return self.name } }",
        );
        assert!(satisfies(&p.types[0], &p.contracts[0]));
        assert!(check_contracts(&p, &Imports::default()).is_empty());
    }

    #[test]
    fn conformancia_declarada_em_falta_da_erro() {
        let p = prog(
            "contract Stringer { fn to_string(self) -> string } \
             type Bad : Stringer { x: int }",
        );
        let d = check_contracts(&p, &Imports::default());
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].code, "E0560");
        assert!(d[0].msg.contains("to_string"));
    }

    #[test]
    fn contrato_desconhecido_da_erro() {
        let p = prog("type T : Nope { x: int }");
        let d = check_contracts(&p, &Imports::default());
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].code, "E0561");
    }

    #[test]
    fn impl_contract_for_struct_satisfeito() {
        // A forma v0.3: struct + impl Contract for T — antes deste check, a
        // conformância declarada via `impl` era parseada e NUNCA verificada.
        let p = prog(
            "contract Stringer { fn to_string(self) -> string } \
             struct User { name: string } \
             impl Stringer for User { fn to_string(self) -> string { return self.name } }",
        );
        assert!(check_contracts(&p, &Imports::default()).is_empty());
        assert!(type_satisfies(&p, "User", &p.contracts[0]));
    }

    #[test]
    fn impl_contract_for_struct_em_falta_da_erro() {
        let p = prog(
            "contract Stringer { fn to_string(self) -> string } \
             struct Bad { x: int } \
             impl Stringer for Bad { fn other(self) { return 1 } }",
        );
        let d = check_contracts(&p, &Imports::default());
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].code, "E0560");
        assert!(d[0].msg.contains("to_string"), "{}", d[0].msg);
    }

    #[test]
    fn impl_contract_desconhecido_da_erro() {
        let p = prog("struct T { x: int } impl Nope for T { fn f(self) { return 1 } }");
        let d = check_contracts(&p, &Imports::default());
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].code, "E0561");
        assert!(d[0].msg.contains("impl Nope for T"), "{}", d[0].msg);
    }

    #[test]
    fn propriedade_nao_satisfaz_metodo_de_contrato() {
        // `@property fn name(self)` lê-se com `u.name`: não é o método `u.name()`.
        let p = prog(
            "contract Named { fn name(self) -> string } \
             struct U { n: string } \
             impl Named for U { } \
             impl U { @property fn name(self) -> string { return self.n } }",
        );
        assert!(!check_contracts(&p, &Imports::default()).is_empty(), "uma propriedade não é um método");
    }

    #[test]
    fn satisfacao_por_uniao_de_impl_blocks() {
        // O método exigido chega por um SEGUNDO bloco impl — a união é o que o
        // runtime despacha, logo satisfaz.
        let p = prog(
            "contract Stringer { fn to_string(self) -> string } \
             struct U { name: string } \
             impl Stringer for U { } \
             impl U { fn to_string(self) -> string { return self.name } }",
        );
        assert!(check_contracts(&p, &Imports::default()).is_empty(), "{:?}", check_contracts(&p, &Imports::default()));
    }

    #[test]
    fn dupla_declaracao_nao_duplica_diagnostico() {
        let p = prog(
            "contract S { fn f(self) } \
             struct B { x: int } \
             impl S for B { } \
             impl S for B { }",
        );
        let d = check_contracts(&p, &Imports::default());
        assert_eq!(d.len(), 1, "{d:?}");
    }

    #[test]
    fn satisfacao_implicita_sem_anotacao() {
        // sem `: Stringer`, mas satisfaz estruturalmente → satisfies()==true,
        // e check_contracts não reporta nada (não foi pedida verificação).
        let p = prog(
            "contract Stringer { fn to_string(self) -> string } \
             type User { name: string  fn to_string(self) -> string { return self.name } }",
        );
        assert!(satisfies(&p.types[0], &p.contracts[0]));
        assert!(check_contracts(&p, &Imports::default()).is_empty());
    }

    #[test]
    fn genericos_validam_bounds_e_impl() {
        let p = prog("contract S { fn s(self) } fn f<T: S, U: Nada>(x: T, y: U) { return 1 }");
        let d = check_generics(&p, &Imports::default());
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].code, "E0561");
        assert!(d[0].msg.contains("unknown contract `Nada`") && d[0].msg.contains("`U` of `f`"), "{}", d[0].msg);
        let d = check_generics(&prog("fn f<int>(x: int) { return x }"), &Imports::default());
        assert_eq!(d[0].code, "E0613");
        let d = check_generics(&prog("struct C<T, U> { a: T } impl C<U, T> { fn g(self) { return 1 } }"), &Imports::default());
        assert_eq!(d[0].code, "E0613");
        assert!(d[0].msg.contains("`struct C<T, U>` declares them"), "{}", d[0].msg);
        assert!(check_generics(&prog("struct C<T> { a: T } impl C<T> { fn g(self) { return 1 } } impl C { fn h(self) { return 2 } }"), &Imports::default()).is_empty());
    }
}
