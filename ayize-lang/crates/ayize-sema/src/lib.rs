//! Análise semântica da Ayize — resolução de nomes, retornos, código morto (Parte 7).

pub mod contracts;
pub mod deadcode;
pub mod diag;
pub mod resolver;
pub mod returns;

pub use contracts::{check_contracts, missing_methods, satisfies};
pub use diag::{Diagnostic, Severity};
pub use resolver::Resolver;
pub use returns::{always_returns, check_function};
pub use deadcode::check_dead_code;

#[cfg(test)]
mod tests {
    use super::*;
    use ayize_parser::Parser;

    fn func(s: &str) -> ayize_parser::ast::Function {
        let toks = ayize_lexer::tokenize(s).unwrap();
        Parser::new(toks).parse_function().unwrap()
    }

    fn resolve(s: &str) -> Vec<Diagnostic> {
        let f = func(s);
        let mut r = Resolver::new();
        r.resolve_block(&f.body);
        r.diags
    }

    #[test]
    fn programa_correcto_sem_diagnosticos() {
        let d = resolve("fn f() { let x = 1 return x }");
        assert!(d.is_empty(), "esperava 0 diagnósticos, veio {:?}", d);
    }

    #[test]
    fn variavel_nao_usada_da_aviso() {
        let d = resolve("fn f() { let tmp = 1 return 0 }");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].code, "W0001");
        assert_eq!(d[0].severity, Severity::Warning);
    }

    #[test]
    fn underscore_silencia_aviso() {
        let d = resolve("fn f() { let _tmp = 1 return 0 }");
        assert!(d.is_empty());
    }

    #[test]
    fn nome_desconhecido_da_erro() {
        let d = resolve("fn f() { return y }");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].code, "E0425");
        assert!(d[0].is_error());
    }

    #[test]
    fn break_fora_de_ciclo_da_erro() {
        let d = resolve("fn f() { break }");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].code, "E0451");
        assert!(d[0].is_error());
    }

    #[test]
    fn break_dentro_de_ciclo_e_valido() {
        let d = resolve("fn f() { while true { break } }");
        assert!(d.is_empty(), "esperava 0 diagnósticos, veio {:?}", d);
    }

    #[test]
    fn loop_sem_break_conta_como_retorno() {
        // função com tipo de retorno mas cujo corpo é um loop divergente: sem E0317.
        assert!(check_function(&func("fn f() -> int { loop { return 1 } }")).is_none());
    }

    #[test]
    fn shadowing_em_blocos() {
        // o x interno é usado; o externo também → sem avisos
        let d = resolve("fn f() { let x = 1 if true { let x = 2 return x } return x }");
        assert!(d.is_empty(), "veio {:?}", d);
    }

    #[test]
    fn retorno_garantido_ok() {
        let f = func("fn f() -> int { return 1 }");
        assert!(check_function(&f).is_none());
    }

    #[test]
    fn if_sem_else_nao_garante_retorno() {
        let f = func("fn f() -> int { if true { return 1 } }");
        let d = check_function(&f).unwrap();
        assert_eq!(d.code, "E0317");
    }

    #[test]
    fn if_com_else_garante_retorno() {
        let f = func("fn f() -> int { if true { return 1 } else { return 2 } }");
        assert!(check_function(&f).is_none());
    }

    #[test]
    fn codigo_morto_apos_return() {
        // `print(2)` está depois do `return 1` → inalcançável.
        let f = func("fn f() { return 1 print(2) }");
        let mut out = Vec::new();
        check_dead_code(&f.body, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].code, "W0002");
    }
}
