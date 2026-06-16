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
        let d = Diagnostic::error("E0308", "tipos incompatíveis", 9..14)
            .with_label("esperava `int`, encontrou `string`")
            .with_help("converte com int.parse(...)");
        let out = d.render("let x: int = \"olá\"");
        assert!(out.contains("E0308"));
        assert!(out.contains("ajuda"));
        assert!(out.contains("--> 1:")); // tem posição
    }
}
