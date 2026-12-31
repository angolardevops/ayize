//! Sistema de tipos da Ayize — inferência por unificação + diagnósticos (Parte 6).

pub mod ty;
pub mod infer;
pub mod check;
mod native;
pub mod patterns;
pub mod program;
mod purity;
pub mod shape;
pub mod signatures;
pub mod table;

pub use program::{check_program, check_program_with_receivers, str_bytes_receivers, TypeDiag};
pub use purity::{check_purity, PurityDiag, Source};
pub use table::{type_table, TypeTable};

pub use check::TypeEnv;
pub use infer::{Infer, TypeError};
pub use ty::Ty;

#[cfg(test)]
mod tests {
    use super::*;
    use ayize_parser::Parser;

    fn check(s: &str) -> Result<Ty, TypeError> {
        let toks = ayize_lexer::tokenize(s).unwrap();
        let expr = Parser::new(toks).parse_expr(0).unwrap();
        Infer::new().check_expr(&expr, &TypeEnv::new())
    }

    fn parse_ok(s: &str) -> ayize_parser::ast::Program {
        let toks = ayize_lexer::tokenize(s).unwrap();
        Parser::new(toks).parse_program().unwrap()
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

    /// `==` entre tipos diferentes é `false` em runtime, e por isso não é um erro.
    #[test]
    fn igualdade_entre_tipos_diferentes_da_bool() {
        for src in ["\"a\" == 1", "1 != nil", "[1] == [\"a\"]", "(1, 2) == 3"] {
            assert_eq!(check(src).unwrap(), Ty::Bool, "{src}");
        }
    }

    #[test]
    fn mismatch_soma_int_str() {
        let e = format!("{:?}", check("1 + \"a\"").unwrap_err());
        assert!(e.contains("invalid operation `+` between int and string"), "veio: {e}");
    }

    #[test]
    fn nome_desconhecido() {
        assert!(matches!(check("x + 1"), Err(TypeError::Unknown(_))));
    }

    // ─── R3: soundness ───

    #[test]
    fn negar_nao_numerico_e_erro() {
        // `-true` / `-"s"` deixam de passar (antes devolviam o próprio tipo).
        assert!(matches!(check("-true"), Err(TypeError::Mismatch { .. })));
        assert!(matches!(check("-\"s\""), Err(TypeError::Mismatch { .. })));
        // numéricos continuam ok.
        assert_eq!(check("-5").unwrap(), Ty::Int);
        assert_eq!(check("-3.0").unwrap(), Ty::Float);
    }

    #[test]
    fn aritmetica_em_nao_numerico_e_erro() {
        assert!(matches!(check("true + false"), Err(TypeError::Mismatch { .. })));
        assert!(matches!(check("\"a\" - \"b\""), Err(TypeError::Mismatch { .. })));
        // `+` em strings é concatenação válida — NÃO é falso positivo.
        assert_eq!(check("\"a\" + \"b\"").unwrap(), Ty::Str);
    }

    #[test]
    fn occurs_check_apanha_tipo_infinito() {
        // unify(T, List<T>) criaria um tipo infinito → erro, não stack overflow.
        let mut inf = Infer::new();
        let v = inf.fresh();
        let list_of_v = Ty::List(Box::new(v.clone()));
        assert!(matches!(
            inf.unify(&v, &list_of_v),
            Err(TypeError::Infinite { .. })
        ));
    }

    #[test]
    fn tipo_flui_entre_statements() {
        // `let t: int = 5  let s: string = t` — o tipo de `t` flui para a 2ª linha,
        // que passa a ser apanhada (E0510), em vez de cada statement esquecer o anterior.
        let src = "fn main() { let t: int = 5  let s: string = t }";
        let toks = ayize_lexer::tokenize(src).unwrap();
        let prog = Parser::new(toks).parse_program().unwrap();
        let diags = check_program(&prog);
        assert!(
            diags.iter().any(|d| d.code == "E0510"),
            "esperava E0510 (mismatch entre linhas), veio: {diags:?}"
        );
    }

    // Verifica um `let nome [: tipo] = valor` (usa o parser de statements).
    fn check_let(s: &str) -> Result<Ty, TypeError> {
        let toks = ayize_lexer::tokenize(s).unwrap();
        let stmt = Parser::new(toks).parse_stmt().unwrap();
        match stmt {
            ayize_parser::ast::Stmt::Let { ty, value, .. } => {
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
        let toks = ayize_lexer::tokenize("a @ b").unwrap();
        let expr = Parser::new(toks).parse_expr(0).unwrap();
        let mut env = TypeEnv::new();
        env.define("a", Ty::Tensor(Box::new(Ty::Float), vec![]));
        env.define("b", Ty::Tensor(Box::new(Ty::Float), vec![]));
        let t = Infer::new().check_expr(&expr, &env).unwrap();
        assert_eq!(t, Ty::Tensor(Box::new(Ty::Float), vec![]));
    }

    // ─── Formas de tensor no tipo (o diferencial LLM) ───

    use ayize_parser::ast::Dim;

    fn t_f32(shape: Vec<Dim>) -> Ty {
        Ty::Tensor(Box::new(Ty::Float), shape)
    }

    fn check_matmul(a: Ty, b: Ty) -> Result<Ty, TypeError> {
        let toks = ayize_lexer::tokenize("a @ b").unwrap();
        let expr = Parser::new(toks).parse_expr(0).unwrap();
        let mut env = TypeEnv::new();
        env.define("a", a);
        env.define("b", b);
        Infer::new().check_expr(&expr, &env)
    }

    #[test]
    fn matmul_com_shape_calcula_resultado() {
        // [s, d] @ [d, k] -> [s, k]
        let s = || Dim::Named("s".into());
        let d = || Dim::Named("d".into());
        let k = || Dim::Named("k".into());
        let r = check_matmul(t_f32(vec![s(), d()]), t_f32(vec![d(), k()])).unwrap();
        assert_eq!(r, t_f32(vec![s(), k()]));
    }

    #[test]
    fn matmul_shape_mismatch_e_apanhado() {
        // [2, 3] @ [4, 5] — dimensões internas 3 e 4 não batem.
        let err = check_matmul(
            t_f32(vec![Dim::Lit(2), Dim::Lit(3)]),
            t_f32(vec![Dim::Lit(4), Dim::Lit(5)]),
        )
        .unwrap_err();
        assert!(matches!(err, TypeError::ShapeMismatch { .. }), "veio: {err:?}");
    }

    #[test]
    fn matmul_sem_shape_e_gradual() {
        // sem forma → sem verificação, devolve tensor sem forma (não é erro).
        let r = check_matmul(t_f32(vec![]), t_f32(vec![])).unwrap();
        assert_eq!(r, t_f32(vec![]));
    }

    // ─── Broadcasting estático nos operadores elemento-a-elemento (PR-B) ───

    // Verifica `a <op> b` com `a` e `b` de tipos dados.
    fn check_bin(src: &str, a: Ty, b: Ty) -> Result<Ty, TypeError> {
        let toks = ayize_lexer::tokenize(src).unwrap();
        let expr = Parser::new(toks).parse_expr(0).unwrap();
        let mut env = TypeEnv::new();
        env.define("a", a);
        env.define("b", b);
        Infer::new().check_expr(&expr, &env)
    }

    #[test]
    fn ewise_broadcast_linha_sobre_matriz() {
        // [n, d] + [d] -> [n, d] (regra NumPy: alinha à direita).
        let n = || Dim::Named("n".into());
        let d = || Dim::Named("d".into());
        let r = check_bin("a + b", t_f32(vec![n(), d()]), t_f32(vec![d()])).unwrap();
        assert_eq!(r, t_f32(vec![n(), d()]));
    }

    #[test]
    fn ewise_broadcast_bidireccional() {
        // [2, 1] + [1, 3] -> [2, 3] (o 1 difunde nos dois sentidos).
        let r = check_bin(
            "a + b",
            t_f32(vec![Dim::Lit(2), Dim::Lit(1)]),
            t_f32(vec![Dim::Lit(1), Dim::Lit(3)]),
        )
        .unwrap();
        assert_eq!(r, t_f32(vec![Dim::Lit(2), Dim::Lit(3)]));
    }

    #[test]
    fn ewise_eixo_incompativel_e_apanhado() {
        // [2, 3] + [2, 4] — eixo 1: 3 vs 4, ambos ≠ 1 → erro demonstrável.
        let err = check_bin(
            "a + b",
            t_f32(vec![Dim::Lit(2), Dim::Lit(3)]),
            t_f32(vec![Dim::Lit(2), Dim::Lit(4)]),
        )
        .unwrap_err();
        assert!(matches!(err, TypeError::ShapeMismatch { .. }), "veio: {err:?}");
    }

    #[test]
    fn promocao_escalar_devolve_o_tensor() {
        // escalar ⊗ tensor e tensor ⊗ escalar (ambas as ordens, como o runtime).
        let shape = vec![Dim::Lit(2), Dim::Lit(3)];
        let r = check_bin("a * b", Ty::Int, t_f32(shape.clone())).unwrap();
        assert_eq!(r, t_f32(shape.clone()));
        let r = check_bin("a - b", t_f32(shape.clone()), Ty::Float).unwrap();
        assert_eq!(r, t_f32(shape));
    }

    #[test]
    fn mod_e_pow_sobre_tensor_sao_rejeitados() {
        // O runtime não tem kernel de `%`/`**` para tensores — rejeição estática,
        // não accept-but-crash.
        let t = || t_f32(vec![Dim::Lit(2)]);
        assert!(matches!(check_bin("a % b", t(), t()), Err(TypeError::Mismatch { .. })));
        assert!(matches!(check_bin("a ** b", t(), t()), Err(TypeError::Mismatch { .. })));
        // escalares continuam ok.
        assert_eq!(check_bin("a % b", Ty::Int, Ty::Int).unwrap(), Ty::Int);
    }

    #[test]
    fn matmul_batch_difunde_o_lote() {
        // [2, 2, 3] @ [3, 2] -> [2, 2, 2] (bmm: o lote difunde, como no runtime).
        let r = check_matmul(
            t_f32(vec![Dim::Lit(2), Dim::Lit(2), Dim::Lit(3)]),
            t_f32(vec![Dim::Lit(3), Dim::Lit(2)]),
        )
        .unwrap();
        assert_eq!(r, t_f32(vec![Dim::Lit(2), Dim::Lit(2), Dim::Lit(2)]));
    }

    #[test]
    fn matmul_inner_mismatch_concreto_e_apanhado() {
        // [2, 3] @ [5, 4] — 3 vs 5 concretos → erro.
        let err = check_matmul(
            t_f32(vec![Dim::Lit(2), Dim::Lit(3)]),
            t_f32(vec![Dim::Lit(5), Dim::Lit(4)]),
        )
        .unwrap_err();
        assert!(matches!(err, TypeError::ShapeMismatch { .. }), "veio: {err:?}");
    }

    #[test]
    fn matmul_rank1_conhecido_e_rejeitado() {
        // O matmul do runtime exige rank >= 2 — rank-1 anotado falha já aqui.
        let err = check_matmul(
            t_f32(vec![Dim::Lit(3)]),
            t_f32(vec![Dim::Lit(3), Dim::Lit(2)]),
        )
        .unwrap_err();
        assert!(matches!(err, TypeError::ShapeMismatch { .. }), "veio: {err:?}");
    }

    #[test]
    fn parse_tensor_com_shape() {
        let toks = ayize_lexer::tokenize("fn f(x: tensor<f32>[s, 512]) { return x }").unwrap();
        let f = Parser::new(toks).parse_function().unwrap();
        match &f.params[0].ty {
            Some(ayize_parser::ast::Type::Tensor(_, shape)) => {
                assert_eq!(shape, &vec![Dim::Named("s".into()), Dim::Lit(512)]);
            }
            other => panic!("expected a shaped tensor, got {other:?}"),
        }
    }

    #[test]
    fn unificacao_continua_exacta_apos_broadcast_nos_operadores() {
        // A regressão mais provável: alguém "generaliza" o unify. `let` anotado
        // com forma diferente TEM de continuar a falhar, mesmo com operadores a
        // difundir. (Hugunin, 3ª ronda.)
        let diags = check_program(&parse_ok(
            "fn f(a: tensor<f32>[3]) { let t: tensor<f32>[2, 3] = a }",
        ));
        assert!(!diags.is_empty(), "unify tem de continuar EXACTO");
    }

    #[test]
    fn matmul_rank1_no_lado_direito_rejeitado() {
        let diags = check_program(&parse_ok(
            "fn f(a: tensor<f32>[3, 2], b: tensor<f32>[3]) { let c = a @ b }",
        ));
        assert!(!diags.is_empty(), "rank-1 à direita tem de falhar como no runtime");
    }

    #[test]
    fn mod_com_tensor_num_so_lado_rejeitado() {
        let diags = check_program(&parse_ok(
            "fn f(a: tensor<f32>[2]) { let c = a % 3 }",
        ));
        assert!(!diags.is_empty(), "tensor % escalar não tem kernel");
    }

    #[test]
    fn ordenacao_de_tensores_rejeitada_estaticamente() {
        // `<` sobre tensores passava no typeck e morria com E0510 em runtime
        // (accept-but-crash falsificado na 3ª ronda) — agora rejeita-se aqui.
        let diags = check_program(&parse_ok(
            "fn f(a: tensor<f32>[2], b: tensor<f32>[2]) -> bool { return a < b }",
        ));
        assert!(!diags.is_empty(), "ordenação de tensores sem kernel → erro estático");
    }

    #[test]
    fn igualdade_de_tensores_com_shapes_diferentes_aceite() {
        // `==` estrutural corre para QUALQUER par em runtime (devolve false) —
        // um shape mismatch aqui era reject-but-works.
        let diags = check_program(&parse_ok(
            "fn f(a: tensor<f32>[2, 3], b: tensor<f32>[3]) -> bool { return a == b }",
        ));
        assert!(diags.is_empty(), "== entre shapes diferentes corre em runtime: {diags:?}");
    }

    #[test]
    fn named_dims_diferentes_no_broadcast_ficam_gradual() {
        // [n] + [m] pode ser [n], [m] ou erro consoante os valores — comprometermo-nos
        // com um nome sobre-rejeitava `let c: tensor<f32>[m] = a + b` (que corre com n=1).
        let diags = check_program(&parse_ok(
            "fn f(a: tensor<f32>[n], b: tensor<f32>[m]) { let c: tensor<f32>[m] = a + b }",
        ));
        assert!(diags.is_empty(), "Named⊗Named tem de ficar gradual: {diags:?}");
    }

    // ── auditoria 2026-12 (#4): anotações de função verificadas no `check` ──

    fn msgs(src: &str) -> Vec<String> {
        check_program(&parse_ok(src)).into_iter().map(|d| d.msg).collect()
    }

    #[test]
    fn argumento_literal_contra_parametro_anotado() {
        let m = msgs(r#"fn add(a: int, b: int) -> int { return a + b } fn main() { print(add("x", 2)) }"#);
        assert!(m.iter().any(|d| d.contains("argument 1 of `add` expects int, found string")), "{m:?}");
        // Um int não serve onde se pede float; o que não tem tipo conhecido passa.
        assert_eq!(msgs("fn f(x: float) { return x } fn main() { f(1) f(1.0) }").len(), 1);
        assert!(msgs(r#"fn g(x) { return x } fn main() { g("s") }"#).is_empty());
        assert!(msgs("fn f(x: int) { return x } fn main(y) { f(y) }").is_empty());
        // um parâmetro local homónimo sombreia a função de topo.
        assert!(msgs(r#"fn f(x: int) { return x } fn main(f) { f("s") }"#).is_empty());
    }

    #[test]
    fn retorno_literal_contra_retorno_anotado() {
        let m = msgs(r#"fn f() -> int { return "s" }"#);
        assert!(m.iter().any(|d| d.contains("declared to return int")), "{m:?}");
        assert!(!msgs("fn f() -> int { return nil }").is_empty());
        assert!(msgs("fn f() -> ?int { return nil }").is_empty());
        assert!(!msgs("fn f() -> float { return 1 }").is_empty());
        assert!(msgs("fn f(x) -> int { return x }").is_empty());
        // retornos aninhados em if/for também contam.
        assert!(!msgs(r#"fn f(c: bool) -> bool { if c { return "s" } return true }"#).is_empty());
    }

    #[test]
    fn genericos_ligam_t_por_chamada() {
        let g = "fn par<T>(a: T, b: T) -> [T] { return [a, b] } fn id<T>(x: T) -> T { return x } ";
        // O mesmo `T` com primitivos diferentes é demonstrável…
        let m = msgs(&format!("{g} fn main() {{ par(1, \"x\") }}"));
        assert!(m.iter().any(|e| e.contains("type parameter `T` is int from an earlier argument, found string")), "{m:?}");
        assert!(!msgs(&format!("{g} fn main() {{ par(1, 2.5) }}")).is_empty());
        // …e cada chamada liga de novo (sem fuga entre chamadas).
        assert!(msgs(&format!("{g} fn main() {{ par(1.0, 2.5) par(\"a\", \"b\") }}")).is_empty());
        // O retorno é instanciado: `id(3)` é int.
        assert!(!msgs(&format!("{g} fn main() {{ let s: string = id(3) print(s) }}")).is_empty());
        assert!(msgs(&format!("{g} fn main() {{ let n: int = id(3) print(n) }}")).is_empty());
        // Dentro do corpo, `T` é gradual (não confunde `return 1` com `-> T`).
        assert!(msgs("fn f<T>(x: T) -> T { return 1 }").is_empty());
        // Um primitivo nunca satisfaz um bound de contrato.
        let m = msgs("contract S { fn s(self) } fn f<T: S>(x: T) { print(x) } fn main() { f(3) }");
        assert!(m.iter().any(|e| e.contains("does not satisfy the bounds of type parameter `T`")), "{m:?}");
    }
}
