//! Interpretador tree-walking da Ayeze (Parte 8).

pub mod env;
pub mod eval;
pub mod value;

pub use env::{assign, child, global, lookup, Env};
pub use eval::{call, eval_expr, exec_block, Flow};
pub use value::Value;

use ayeze_parser::Parser;
use std::rc::Rc;

/// Função nativa `print(...)`: escreve os argumentos no stdout, separados por espaço.
fn ayeze_print(args: &[Value]) -> Value {
    let parts: Vec<String> = args.iter().map(value::display).collect();
    println!("{}", parts.join(" "));
    Value::Nil
}

/// Carrega as funções de um programa num environment global (com os nativos), sem
/// entrar em pânico — devolve um erro legível em caso de lexing/parsing inválido.
pub fn try_load(src: &str) -> Result<Env, String> {
    let toks = ayeze_lexer::tokenize(src).map_err(|e| {
        let (l, c) = ayeze_lexer::line_col(src, e.span.start);
        format!("erro de lexing em {l}:{c}: caractere inesperado {:?}", e.text)
    })?;
    let fns = Parser::new(toks).parse_program().map_err(|e| {
        let (l, c) = ayeze_lexer::line_col(src, e.span.start);
        format!("erro de sintaxe em {l}:{c}: {}", e.msg)
    })?;

    let g = global();
    g.borrow_mut().define("print", Value::Native(ayeze_print)); // nativo embutido
    for f in fns {
        let params = f.params.iter().map(|p| p.name.clone()).collect();
        let cl = Value::Closure {
            params,
            body: Rc::new(f.body),
            env: g.clone(),
        };
        g.borrow_mut().define(&f.name, cl);
    }
    Ok(g)
}

/// Corre um programa sem entrar em pânico: carrega-o e chama `main()`.
pub fn try_run(src: &str) -> Result<Value, String> {
    let g = try_load(src)?;
    let main = lookup(&g, "main").ok_or_else(|| "falta a função `fn main`".to_string())?;
    Ok(call(main, vec![]))
}

/// Carrega um programa (versão de conveniência que entra em pânico em erro — testes).
pub fn load(src: &str) -> Env {
    try_load(src).expect("programa Ayeze inválido")
}

/// Corre um programa (versão de conveniência que entra em pânico em erro — testes).
pub fn run(src: &str) -> Value {
    try_run(src).expect("programa Ayeze inválido")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn list(items: Vec<Value>) -> Value {
        Value::List(Rc::new(RefCell::new(items)))
    }

    // Função nativa de teste: empurra um valor para uma lista (observa o `defer`).
    fn log_push(args: &[Value]) -> Value {
        if let [Value::List(xs), v] = args {
            xs.borrow_mut().push(v.clone());
        }
        Value::Nil
    }

    #[test]
    fn aritmetica_e_precedencia() {
        assert_eq!(run("fn main() { return 2 + 3 * 4 }"), Value::Int(14));
    }

    #[test]
    fn power_associa_a_direita() {
        assert_eq!(run("fn main() { return 2 ** 3 ** 2 }"), Value::Int(512));
    }

    #[test]
    fn chamada_de_funcao() {
        assert_eq!(
            run("fn add(a, b) { return a + b } fn main() { return add(40, 2) }"),
            Value::Int(42)
        );
    }

    #[test]
    fn recursao_factorial() {
        let src = "fn fac(n) { if n < 2 { return 1 } return n * fac(n - 1) } fn main() { return fac(5) }";
        assert_eq!(run(src), Value::Int(120));
    }

    #[test]
    fn if_else() {
        assert_eq!(
            run("fn main() { if 1 < 2 { return 10 } else { return 20 } }"),
            Value::Int(10)
        );
    }

    #[test]
    fn concat_de_strings() {
        assert_eq!(run(r#"fn main() { return "a" + "b" }"#), Value::Str(Rc::new("ab".to_string())));
    }

    #[test]
    fn for_loop_com_mutacao() {
        // soma dos quadrados de [1..5] = 55 — testa for + assign + aritmética.
        let g = load(
            "fn soma_quadrados(nums) { let mut total = 0 for n in nums { total = total + n * n } return total }",
        );
        let f = lookup(&g, "soma_quadrados").unwrap();
        let nums = list(vec![
            Value::Int(1),
            Value::Int(2),
            Value::Int(3),
            Value::Int(4),
            Value::Int(5),
        ]);
        assert_eq!(call(f, vec![nums]), Value::Int(55));
    }

    #[test]
    fn defer_corre_em_lifo() {
        let g = load("fn run(log) { defer log_push(log, 1) defer log_push(log, 2) log_push(log, 3) }");
        g.borrow_mut().define("log_push", Value::Native(log_push));
        let f = lookup(&g, "run").unwrap();
        let log = list(vec![]);
        call(f, vec![log.clone()]);
        // 3 corre primeiro; os defers correm em LIFO: 2, depois 1.
        assert_eq!(log, list(vec![Value::Int(3), Value::Int(2), Value::Int(1)]));
    }

    #[test]
    fn closure_captura_o_environment() {
        // a função `dobro` usa `add`, que está no environment global capturado.
        let src = "fn add(a, b) { return a + b } fn dobro(x) { return add(x, x) } fn main() { return dobro(21) }";
        assert_eq!(run(src), Value::Int(42));
    }
}
