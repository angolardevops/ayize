//! Sistema de tipos da Ayeze — inferência por unificação + diagnósticos (Parte 6).

pub mod ty;
pub mod infer;
pub mod check;
pub mod diag;

pub use check::TypeEnv;
pub use diag::{Diagnostic, Label};
pub use infer::{Infer, TypeError};
pub use ty::Ty;

#[cfg(test)]
mod tests {
    use super::*;
    use ayeze_parser::Parser;

    fn check(s: &str) -> Result<Ty, TypeError> {
        let toks = ayeze_lexer::tokenize(s).unwrap();
        let expr = Parser::new(toks).parse_expr(0).unwrap();
        Infer::new().check_expr(&expr, &TypeEnv::new())
    }

    #[test]
    fn soma_de_ints() {
        assert_eq!(check("1 + 2").unwrap(), Ty::Int);
    }

    #[test]
    fn soma_de_floats() {
        assert_eq!(check("3.0 + 1.5").unwrap(), Ty::Float);
    }

    #[test]
    fn comparacao_da_bool() {
        assert_eq!(check("1 < 2").unwrap(), Ty::Bool);
    }

    #[test]
    fn logico_da_bool() {
        assert_eq!(check("true && false").unwrap(), Ty::Bool);
    }

    #[test]
    fn mismatch_soma_int_str() {
        assert!(matches!(
            check("1 + \"a\""),
            Err(TypeError::Mismatch { .. })
        ));
    }

    #[test]
    fn nome_desconhecido() {
        assert!(matches!(check("x + 1"), Err(TypeError::Unknown(_))));
    }

    // Verifica um `let nome [: tipo] = valor` (usa o parser de statements).
    fn check_let(s: &str) -> Result<Ty, TypeError> {
        let toks = ayeze_lexer::tokenize(s).unwrap();
        let stmt = Parser::new(toks).parse_stmt().unwrap();
        match stmt {
            ayeze_parser::ast::Stmt::Let { ty, value, .. } => {
                Infer::new().check_let(ty.as_ref(), &value, &TypeEnv::new())
            }
            other => panic!("expected a let, got {other:?}"),
        }
    }

    #[test]
    fn nil_tem_tipo_opcional() {
        // `nil` sozinho é `?T` (Optional de uma variável fresca).
        assert!(matches!(check("nil"), Ok(Ty::Optional(_))));
    }

    #[test]
    fn nil_num_tipo_concreto_e_rejeitado() {
        // O "erro de mil milhões" apanhado em compile time: um int nunca é nil.
        assert!(matches!(
            check_let("let t: int = nil"),
            Err(TypeError::Mismatch { .. })
        ));
    }

    #[test]
    fn nil_num_opcional_e_aceite() {
        // `let t: ?int = nil` unifica (Optional vs Optional).
        assert!(check_let("let t: ?int = nil").is_ok());
    }

    #[test]
    fn dyn_unifica_com_tudo() {
        let mut inf = Infer::new();
        assert!(inf.unify(&Ty::Dyn, &Ty::Int).is_ok());
        assert!(inf.unify(&Ty::Str, &Ty::Dyn).is_ok());
    }

    #[test]
    fn variavel_de_tipo_resolve() {
        let mut inf = Infer::new();
        let v = inf.fresh();
        inf.unify(&v, &Ty::Int).unwrap();
        assert_eq!(inf.resolve(&v), Ty::Int);
    }

    #[test]
    fn matmul_exige_tensores() {
        let toks = ayeze_lexer::tokenize("a @ b").unwrap();
        let expr = Parser::new(toks).parse_expr(0).unwrap();
        let mut env = TypeEnv::new();
        env.define("a", Ty::Tensor(Box::new(Ty::Float)));
        env.define("b", Ty::Tensor(Box::new(Ty::Float)));
        let t = Infer::new().check_expr(&expr, &env).unwrap();
        assert_eq!(t, Ty::Tensor(Box::new(Ty::Float)));
    }

    #[test]
    fn diagnostico_renderiza_com_posicao() {
        let d = Diagnostic::error("E0308", "mismatched types", 9..14)
            .with_label("expected `int`, found `string`")
            .with_help("convert with int.parse(...)");
        let out = d.render("let x: int = \"olá\"");
        assert!(out.contains("E0308"));
        assert!(out.contains("help"));
        assert!(out.contains("--> 1:")); // tem posição
    }
}
