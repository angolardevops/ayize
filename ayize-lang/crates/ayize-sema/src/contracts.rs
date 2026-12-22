//! Verificação de contratos (interfaces estruturais, estilo Go).
//!
//! Um `type` **satisfaz** um `contract` se tiver, para cada método do contrato, um
//! método com o mesmo nome e o mesmo número de parâmetros. A satisfação é
//! *estrutural*: não é preciso declará-la (basta ter a forma certa). A anotação
//! opcional `type T : C` apenas pede ao compilador para o **verificar**.

use crate::diag::Diagnostic;
use ayize_parser::ast::{Contract, Function, Program, TypeDecl};

/// Os métodos do `contract` que o `type` NÃO satisfaz (vazio = satisfaz tudo).
/// Estrutural: compara por nome + número de parâmetros.
pub fn missing_methods(ty: &TypeDecl, contract: &Contract) -> Vec<String> {
    let ms: Vec<&Function> = ty.methods.iter().collect();
    missing_in(&ms, contract)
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

/// Os métodos do `contract` sem correspondência (nome + aridade) em `methods`.
fn missing_in(methods: &[&Function], contract: &Contract) -> Vec<String> {
    contract
        .methods
        .iter()
        .filter(|sig| {
            !methods
                .iter()
                .any(|m| m.name == sig.name && m.params.len() == sig.params.len())
        })
        .map(|sig| sig.name.clone())
        .collect()
}

/// O tipo `name` (união type+impl) satisfaz o `contract`?
pub fn type_satisfies(prog: &Program, name: &str, contract: &Contract) -> bool {
    missing_in(&methods_of(prog, name), contract).is_empty()
}

/// Verifica as conformâncias **declaradas** — `type T : C` E `impl C for T`: cada
/// contrato tem de existir (E0561) e ser satisfeito (E0560, com o método em falta).
/// A satisfação usa a união type+impl; diagnósticos deduplicados por
/// (tipo, contrato, método) para que uma dupla declaração não reporte em dobro.
pub fn check_contracts(prog: &Program) -> Vec<Diagnostic> {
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
        match prog.contracts.iter().find(|c| c.name == cname) {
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
                for missing in missing_in(&methods_of(prog, tname), contract) {
                    if seen.insert((tname.into(), cname.into(), missing.clone())) {
                        diags.push(Diagnostic::error_span(
                            "E0560",
                            format!(
                                "type `{tname}` does not satisfy contract `{cname}`: missing method `{missing}`"
                            ),
                            &span,
                        ));
                    }
                }
            }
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
        assert!(check_contracts(&p).is_empty());
    }

    #[test]
    fn conformancia_declarada_em_falta_da_erro() {
        let p = prog(
            "contract Stringer { fn to_string(self) -> string } \
             type Bad : Stringer { x: int }",
        );
        let d = check_contracts(&p);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].code, "E0560");
        assert!(d[0].msg.contains("to_string"));
    }

    #[test]
    fn contrato_desconhecido_da_erro() {
        let p = prog("type T : Nope { x: int }");
        let d = check_contracts(&p);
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
        assert!(check_contracts(&p).is_empty());
        assert!(type_satisfies(&p, "User", &p.contracts[0]));
    }

    #[test]
    fn impl_contract_for_struct_em_falta_da_erro() {
        let p = prog(
            "contract Stringer { fn to_string(self) -> string } \
             struct Bad { x: int } \
             impl Stringer for Bad { fn other(self) { return 1 } }",
        );
        let d = check_contracts(&p);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].code, "E0560");
        assert!(d[0].msg.contains("to_string"), "{}", d[0].msg);
    }

    #[test]
    fn impl_contract_desconhecido_da_erro() {
        let p = prog("struct T { x: int } impl Nope for T { fn f(self) { return 1 } }");
        let d = check_contracts(&p);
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
        assert!(!check_contracts(&p).is_empty(), "uma propriedade não é um método");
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
        assert!(check_contracts(&p).is_empty(), "{:?}", check_contracts(&p));
    }

    #[test]
    fn dupla_declaracao_nao_duplica_diagnostico() {
        let p = prog(
            "contract S { fn f(self) } \
             struct B { x: int } \
             impl S for B { } \
             impl S for B { }",
        );
        let d = check_contracts(&p);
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
        assert!(check_contracts(&p).is_empty());
    }
}
