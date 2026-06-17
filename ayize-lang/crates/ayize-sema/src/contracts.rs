//! Verificação de contratos (interfaces estruturais, estilo Go).
//!
//! Um `type` **satisfaz** um `contract` se tiver, para cada método do contrato, um
//! método com o mesmo nome e o mesmo número de parâmetros. A satisfação é
//! *estrutural*: não é preciso declará-la (basta ter a forma certa). A anotação
//! opcional `type T : C` apenas pede ao compilador para o **verificar**.

use crate::diag::Diagnostic;
use ayize_parser::ast::{Contract, Program, TypeDecl};

/// Os métodos do `contract` que o `type` NÃO satisfaz (vazio = satisfaz tudo).
/// Estrutural: compara por nome + número de parâmetros.
pub fn missing_methods(ty: &TypeDecl, contract: &Contract) -> Vec<String> {
    contract
        .methods
        .iter()
        .filter(|sig| {
            !ty.methods
                .iter()
                .any(|m| m.name == sig.name && m.params.len() == sig.params.len())
        })
        .map(|sig| sig.name.clone())
        .collect()
}

/// O `type` satisfaz o `contract` na totalidade?
pub fn satisfies(ty: &TypeDecl, contract: &Contract) -> bool {
    missing_methods(ty, contract).is_empty()
}

/// Verifica as conformâncias **declaradas** (`type T : C`): cada contrato tem de
/// existir (E0561) e ser satisfeito (E0560, com o método em falta).
pub fn check_contracts(prog: &Program) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    for ty in &prog.types {
        for cname in &ty.implements {
            match prog.contracts.iter().find(|c| &c.name == cname) {
                None => diags.push(Diagnostic::error(
                    "E0561",
                    format!("unknown contract `{cname}` in `type {}`", ty.name),
                )),
                Some(contract) => {
                    for missing in missing_methods(ty, contract) {
                        diags.push(Diagnostic::error(
                            "E0560",
                            format!(
                                "type `{}` does not satisfy contract `{cname}`: missing method `{missing}`",
                                ty.name
                            ),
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
