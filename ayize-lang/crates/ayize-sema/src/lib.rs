//! Análise semântica da Ayize — resolução de nomes, retornos, código morto (Parte 7).

pub mod contracts;
pub mod deadcode;
pub mod diag;
pub mod edition;
pub mod imports;
pub mod lints;
pub mod resolver;
pub mod returns;
pub mod signatures;
pub mod train;
pub mod type_names;

pub use contracts::{check_contracts, check_generics, methods_of, missing_methods, satisfies, type_satisfies};
pub use diag::{Diagnostic, Severity};
pub use imports::Imports;
pub use lints::{lint_loose_stmts, run_lints, run_source_lints};
pub use resolver::Resolver;
pub use type_names::check_type_names;
pub use returns::{always_returns, check_function};
pub use deadcode::check_dead_code;
pub use signatures::check_signatures;
pub use train::check_train;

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
    fn variavel_local_nao_usada_da_erro() {
        // Estilo Go: uma ligação LOCAL não usada é um ERRO de compilação (E0431).
        let d = resolve("fn f() { let tmp = 1 return 0 }");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].code, "E0431");
        assert_eq!(d[0].severity, Severity::Error);
    }

    #[test]
    fn underscore_silencia_variavel_nao_usada() {
        let d = resolve("fn f() { let _tmp = 1 return 0 }");
        assert!(d.is_empty());
    }

    #[test]
    fn parametro_nao_usado_nao_e_erro() {
        // Estilo Go: um PARÂMETRO não usado é tolerado — aviso W0001, nunca erro.
        let f = func("fn f(a, b) { return a }");
        let mut r = Resolver::new();
        r.resolve_program(&ayize_parser::ast::Program {
            functions: vec![f],
            ..Default::default()
        });
        assert_eq!(r.diags.len(), 1);
        assert_eq!(r.diags[0].code, "W0001");
        assert_eq!(r.diags[0].severity, Severity::Warning);
        assert!(!r.diags[0].is_error());
    }

    #[test]
    fn variavel_de_for_nao_usada_da_erro() {
        let d = resolve("fn f() { let mut s = 0  for i in [1, 2, 3] { s = 1 }  return s }");
        assert_eq!(d.len(), 1, "veio {d:?}");
        assert_eq!(d[0].code, "E0431");
        assert!(d[0].is_error());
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

    // --- W0009 `mut` desnecessário ----------------------------------------
    #[test]
    fn w0009_mut_nunca_reatribuido() {
        // `let mut x` que nunca é re-atribuído (só lido) → W0009.
        let d = resolve("fn f() { let mut x = 1  return x }");
        assert!(
            d.iter().any(|x| x.code == "W0009"),
            "esperava W0009, veio {d:?}"
        );
    }

    #[test]
    fn w0009_reatribuido_nao_dispara() {
        // re-atribuído (`x = x + 1`) → o `mut` é necessário, sem W0009.
        let d = resolve("fn f() { let mut x = 1  x = x + 1  return x }");
        assert!(
            !d.iter().any(|x| x.code == "W0009"),
            "re-atribuído não deve disparar: {d:?}"
        );
    }

    #[test]
    fn w0009_compound_assign_conta_como_reatribuicao() {
        // `x += 1` desugara para `x = x + 1` → re-atribuição, sem W0009.
        let d = resolve("fn f() { let mut x = 1  x += 1  return x }");
        assert!(
            !d.iter().any(|x| x.code == "W0009"),
            "compound assign é re-atribuição: {d:?}"
        );
    }

    #[test]
    fn w0009_let_nao_mut_nao_dispara() {
        let d = resolve("fn f() { let x = 1  return x }");
        assert!(
            !d.iter().any(|x| x.code == "W0009"),
            "`let` (sem mut) nunca dispara: {d:?}"
        );
    }

    #[test]
    fn w0009_underscore_silencia() {
        // `_`-prefixo silencia o W0009 (tal como o E0431).
        let d = resolve("fn f() { let mut _x = 1  return 0 }");
        assert!(
            !d.iter().any(|x| x.code == "W0009"),
            "`_`-prefixo silencia W0009: {d:?}"
        );
    }

    // --- E0434 re-atribuição de ligação sem `mut` (era o aviso W0017) -------
    #[test]
    fn e0434_reatribuir_sem_mut_e_erro() {
        // `let x = ..; x = ..` — o caso exacto do panel (Pike): era aviso, agora erro.
        let d = resolve("fn f() { let total = 0  total = total + 1  return total }");
        let w: Vec<_> = d.iter().filter(|x| x.code == "E0434").collect();
        assert_eq!(w.len(), 1, "esperava exactamente 1 E0434, veio {d:?}");
        assert_eq!(w[0].severity, Severity::Error);
        assert!(w[0].is_error(), "E0434 bloqueia `ayize run`");
        assert!(w[0].msg.contains("`total`"));
        assert!(w[0].hint.as_deref().unwrap_or("").contains("let mut total"), "{:?}", w[0]);
        assert!(!d.iter().any(|x| x.code == "W0017"), "o W0017 deixou de existir: {d:?}");
    }

    #[test]
    fn e0434_closure_que_reatribui_captura_sem_mut() {
        // A closure re-atribui a ligação de FORA: é a mesma ligação, precisa de `mut`.
        let d = resolve("fn f() { let n = 0  let inc = fn() { n = n + 1 }  inc()  return n }");
        assert!(d.iter().any(|x| x.code == "E0434" && x.msg.contains("`n`")), "{d:?}");
        let ok = resolve("fn f() { let mut n = 0  let inc = fn() { n = n + 1 }  inc()  return n }");
        assert!(!ok.iter().any(|x| x.code == "E0434"), "{ok:?}");
    }

    #[test]
    fn e0434_reatribuir_com_mut_nao_dispara() {
        let d = resolve("fn f() { let mut total = 0  total = total + 1  return total }");
        assert!(
            !d.iter().any(|x| x.code == "E0434"),
            "com `mut` não dispara: {d:?}"
        );
    }

    #[test]
    fn e0434_compound_assign_conta() {
        // `x += 1` desugara para `x = x + 1` → também dispara.
        let d = resolve("fn f() { let x = 1  x += 1  return x }");
        assert!(
            d.iter().any(|x| x.code == "E0434"),
            "compound assign é re-atribuição: {d:?}"
        );
    }

    #[test]
    fn e0434_um_erro_por_ligacao() {
        // Várias re-atribuições da MESMA ligação → um só erro (o caret é o mesmo: a
        // declaração). Ligações diferentes → um erro cada.
        let d = resolve("fn f() { let x = 1  x = 2  x = 3  return x }");
        assert_eq!(d.iter().filter(|x| x.code == "E0434").count(), 1, "{d:?}");
        let d = resolve("fn f() { let x = 1  let y = 1  x = 2  y = 2  return x + y }");
        assert_eq!(d.iter().filter(|x| x.code == "E0434").count(), 2, "{d:?}");
    }

    #[test]
    fn e0434_mutacao_de_campo_nao_dispara() {
        // `p.x = ..` muta ATRAVÉS da ligação (SetField), não a ligação → sem E0434.
        let d = resolve("fn f() { let p = 1  p.x = 2  return p }");
        assert!(
            !d.iter().any(|x| x.code == "E0434"),
            "mutação de campo não é re-atribuição da ligação: {d:?}"
        );
    }

    #[test]
    fn e0434_mutacao_de_indice_nao_dispara() {
        // `xs[0] = ..` muta o contentor (SetIndex), não a ligação → sem E0434.
        let d = resolve("fn f() { let xs = [1]  xs[0] = 2  return xs }");
        assert!(
            !d.iter().any(|x| x.code == "E0434"),
            "mutação de índice não é re-atribuição da ligação: {d:?}"
        );
    }

    #[test]
    fn e0434_shadowing_nao_dispara() {
        // `let x = 1  let x = 2` é uma NOVA ligação (shadowing), não re-atribuição.
        let d = resolve("fn f() { let x = 1  let x = 2  return x }");
        assert!(
            !d.iter().any(|x| x.code == "E0434"),
            "re-`let` é shadowing, não re-atribuição: {d:?}"
        );
    }

    #[test]
    fn e0434_variavel_de_for_nao_dispara() {
        // variáveis de `for` são frescas a cada iteração e a gramática não admite
        // `mut` aí — re-atribuí-las não dispara E0434.
        let d = resolve("fn f() { for i in [1, 2] { i = i + 1  print(i) } return 0 }");
        assert!(
            !d.iter().any(|x| x.code == "E0434"),
            "variável de `for` não dispara: {d:?}"
        );
    }

    #[test]
    fn e0434_parametro_nao_dispara() {
        // parâmetros não admitem `mut` na gramática → re-atribuí-los não dispara
        // E0434 (o erro mandaria o utilizador escrever algo impossível).
        let f = func("fn f(a) { a = a + 1  return a }");
        let mut r = Resolver::new();
        r.resolve_program(&ayize_parser::ast::Program {
            functions: vec![f],
            ..Default::default()
        });
        assert!(
            !r.diags.iter().any(|x| x.code == "E0434"),
            "parâmetro não dispara: {:?}",
            r.diags
        );
    }

    #[test]
    fn w0009_mutacao_de_contentor_nao_e_reatribuicao() {
        // Em Ayize, `lista.push(..)` muta via Rc<RefCell> e NÃO re-atribui a ligação:
        // um `let mut` cuja única "mutação" é via método de contentor AINDA dispara W0009.
        let d = resolve("fn f() { let mut xs = [1]  xs.push(2)  return xs }");
        assert!(
            d.iter().any(|x| x.code == "W0009"),
            "mutação de contentor não é re-atribuição → W0009: {d:?}"
        );
    }
}
