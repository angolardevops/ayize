//! A side-table de tipos que o typeck entrega ao compilador (AEP-0039 F4).
//!
//! Os diagnósticos podem usar tipos que o runtime não garante (o `T` de um `?`, um
//! parâmetro `float` que recebe um `int`), porque um aviso a mais não parte nada. O
//! compilador não pode: um tipo errado na MIR é código nativo errado. Por isso esta
//! tabela só guarda **factos certos**, tipos que o runtime garante em qualquer execução
//! que chegue lá:
//!
//! - literais, e a aritmética/comparação sobre eles com as regras do `apply_binop`
//!   (`int ⊗ float → float`, `int / int → int`);
//! - parâmetros e retornos anotados `int`, `bool` ou `string`, que o runtime verifica
//!   (E0554). **Não** `float`: o runtime aceita um `int` num parâmetro `float` e deixa-o
//!   `int` (`fn a(w: float) { return w }` com `a(2)` devolve `2`);
//! - um `let` cujo valor é certo e cujo nome nunca é reatribuído na função;
//! - o retorno de uma função sem anotação quando todos os seus `return` são certos e do
//!   mesmo tipo (sem `?` no corpo). As funções recursivas resolvem-se por ponto fixo: supõe-se
//!   o tipo e retira-se a suposição se algum `return` não a confirmar.
//!
//! O que não é certo fica de fora (o compilador continua com a sua análise).

use crate::program::{collect_assigns, Assigns};
use crate::ty::Ty;
use ayize_parser::ast::{BinOp, Block, Expr, Function, Program, Stmt, Type, UnOp};
use std::collections::HashMap;

/// Os nomes locais em escopo: `Some(t)` com tipo certo, `None` ligados mas incertos (um
/// local incerto também sombreia uma função de topo homónima).
type Env = HashMap<String, Option<Ty>>;

/// Os factos de tipo certos de um programa.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct TypeTable {
    /// O retorno inferido de cada função de topo **sem** anotação de retorno.
    pub fn_ret: HashMap<String, Ty>,
    /// O tipo de cada `let x = e`, pela posição (bytes) do statement na fonte.
    pub lets: HashMap<(usize, usize), Ty>,
}

/// Constrói a tabela de um programa. Nunca falha: o que não se sabe fica de fora.
pub fn type_table(prog: &Program) -> TypeTable {
    // 1) os retornos anotados com um primitivo que o runtime verifica.
    let mut rets: HashMap<String, Ty> = HashMap::new();
    for f in &prog.functions {
        if f.type_params.is_empty() {
            if let Some(t) = f.ret.as_ref().and_then(checked_prim) {
                rets.insert(f.name.clone(), t);
            }
        }
    }

    // 2) os candidatos a retorno inferido: sem anotação, sem genéricos, sem `?`.
    let mut guess: HashMap<String, Ty> = HashMap::new();
    for f in &prog.functions {
        if f.ret.is_some() || !f.type_params.is_empty() || rets.contains_key(&f.name) {
            continue;
        }
        let mut acc = Assigns::default();
        collect_assigns(&f.body, &mut acc);
        if acc.has_try {
            continue;
        }
        // A suposição inicial: o tipo do primeiro `return` certo só com os retornos anotados.
        let mut found = Vec::new();
        returns(&f.body, &fn_env(f, &acc), &acc, &rets, &mut found);
        if let Some(Some(t)) = found.into_iter().find(Option::is_some) {
            guess.insert(f.name.clone(), t);
        }
    }
    // Ponto fixo: retira cada suposição que um `return` desminta, até estabilizar.
    loop {
        let mut all = rets.clone();
        all.extend(guess.iter().map(|(k, v)| (k.clone(), v.clone())));
        let mut drop = Vec::new();
        for f in prog
            .functions
            .iter()
            .filter(|f| guess.contains_key(&f.name))
        {
            let mut acc = Assigns::default();
            collect_assigns(&f.body, &mut acc);
            let mut found = Vec::new();
            returns(&f.body, &fn_env(f, &acc), &acc, &all, &mut found);
            let want = &guess[&f.name];
            if found.is_empty() || found.iter().any(|t| t.as_ref() != Some(want)) {
                drop.push(f.name.clone());
            }
        }
        if drop.is_empty() {
            break;
        }
        for n in drop {
            guess.remove(&n);
        }
    }
    rets.extend(guess.iter().map(|(k, v)| (k.clone(), v.clone())));

    // 3) os `let` de todos os corpos (funções, métodos inline e de `impl`).
    let mut out = TypeTable {
        fn_ret: guess,
        lets: HashMap::new(),
    };
    let bodies = prog
        .functions
        .iter()
        .chain(prog.types.iter().flat_map(|t| t.methods.iter()))
        .chain(prog.impl_blocks.iter().flat_map(|b| b.methods.iter()));
    for f in bodies {
        let mut acc = Assigns::default();
        collect_assigns(&f.body, &mut acc);
        lets(&f.body, fn_env(f, &acc), &acc, &rets, &mut out.lets);
    }
    out
}

/// Um primitivo cuja anotação o runtime verifica: `int`, `bool`, `string`/`str`.
fn checked_prim(t: &Type) -> Option<Ty> {
    match t {
        Type::Named(n) if n == "int" => Some(Ty::Int),
        Type::Named(n) if n == "bool" => Some(Ty::Bool),
        Type::Named(n) if n == "string" || n == "str" => Some(Ty::Str),
        _ => None,
    }
}

/// `true` se o nome é reatribuído algures no corpo (`x = e` ou `x op= e`).
fn assigned(acc: &Assigns<'_>, n: &str) -> bool {
    acc.values.contains_key(n) || acc.compound.contains(n)
}

/// Os parâmetros com um tipo certo, que o corpo nunca reatribui.
fn fn_env(f: &Function, acc: &Assigns<'_>) -> Env {
    f.params
        .iter()
        .map(|p| {
            (
                p.name.to_string(),
                p.ty.as_ref()
                    .and_then(checked_prim)
                    .filter(|_| !assigned(acc, &p.name)),
            )
        })
        .collect()
}

/// Os nomes que um statement liga sem ser por `let` (sombreiam um nome certo no bloco).
fn shadow(env: &mut Env, names: impl IntoIterator<Item = String>) {
    for n in names {
        env.insert(n, None);
    }
}

fn pattern_names(p: &ayize_parser::ast::Pattern, out: &mut Vec<String>) {
    use ayize_parser::ast::Pattern;
    match p {
        Pattern::Binding(n) => out.push(n.to_string()),
        Pattern::Ctor(_, ps) => ps.iter().for_each(|p| pattern_names(p, out)),
        _ => {}
    }
}

/// Percorre um bloco, guardando o tipo certo de cada `let` e actualizando o ambiente.
/// Os blocos interiores vêem uma cópia (o `let` é local ao bloco, como no runtime).
fn lets(
    b: &Block,
    mut env: Env,
    acc: &Assigns<'_>,
    rets: &HashMap<String, Ty>,
    out: &mut HashMap<(usize, usize), Ty>,
) {
    for s in b {
        match &s.node {
            Stmt::Let { name, value, ty, .. } => {
                let t = sure(value, &env, rets).filter(|_| !assigned(acc, name) && !adapts(ty));
                if let Some(t) = &t {
                    if s.span.end > s.span.start {
                        out.insert((s.span.start, s.span.end), t.clone());
                    }
                }
                env.insert(name.to_string(), t);
            }
            Stmt::LetTuple { names, .. } => shadow(&mut env, names.iter().map(|n| n.to_string())),
            Stmt::If {
                then_block,
                else_block,
                ..
            } => {
                lets(then_block, env.clone(), acc, rets, out);
                if let Some(eb) = else_block {
                    lets(eb, env.clone(), acc, rets, out);
                }
            }
            Stmt::IfLet {
                name,
                then_block,
                else_block,
                ..
            } => {
                let mut inner = env.clone();
                shadow(&mut inner, [name.to_string()]);
                lets(then_block, inner, acc, rets, out);
                if let Some(eb) = else_block {
                    lets(eb, env.clone(), acc, rets, out);
                }
            }
            Stmt::For { vars, body, .. } => {
                let mut inner = env.clone();
                shadow(&mut inner, vars.iter().map(|v| v.to_string()));
                lets(body, inner, acc, rets, out);
            }
            Stmt::While { body, .. } | Stmt::Loop { body } => {
                lets(body, env.clone(), acc, rets, out)
            }
            Stmt::Match { arms, .. } => {
                for a in arms {
                    let mut inner = env.clone();
                    let mut names = Vec::new();
                    pattern_names(&a.pattern, &mut names);
                    shadow(&mut inner, names);
                    lets(&a.body, inner, acc, rets, out);
                }
            }
            // `select` liga nomes nos casos; não se desce (fica sem factos).
            _ => {}
        }
    }
}

/// Os tipos (certos ou não) de cada `return <valor>` do bloco, sem entrar em closures.
fn returns(
    b: &Block,
    env: &Env,
    acc: &Assigns<'_>,
    rets: &HashMap<String, Ty>,
    out: &mut Vec<Option<Ty>>,
) {
    let mut env = env.clone();
    for s in b {
        match &s.node {
            Stmt::Return(Some(e)) => out.push(sure(e, &env, rets)),
            // `return` sem valor devolve `nil`: nunca é um primitivo.
            Stmt::Return(None) => out.push(None),
            Stmt::Let { name, value, ty, .. } => {
                let t = sure(value, &env, rets).filter(|_| !assigned(acc, name) && !adapts(ty));
                env.insert(name.to_string(), t);
            }
            Stmt::LetTuple { names, .. } => shadow(&mut env, names.iter().map(|n| n.to_string())),
            Stmt::If {
                then_block,
                else_block,
                ..
            } => {
                returns(then_block, &env, acc, rets, out);
                if let Some(eb) = else_block {
                    returns(eb, &env, acc, rets, out);
                }
            }
            Stmt::IfLet {
                name,
                then_block,
                else_block,
                ..
            } => {
                let mut inner = env.clone();
                shadow(&mut inner, [name.to_string()]);
                returns(then_block, &inner, acc, rets, out);
                if let Some(eb) = else_block {
                    returns(eb, &env, acc, rets, out);
                }
            }
            Stmt::For { vars, body, .. } => {
                let mut inner = env.clone();
                shadow(&mut inner, vars.iter().map(|v| v.to_string()));
                returns(body, &inner, acc, rets, out);
            }
            Stmt::While { body, .. } | Stmt::Loop { body } => returns(body, &env, acc, rets, out),
            Stmt::Match { arms, .. } => {
                for a in arms {
                    let mut inner = env.clone();
                    let mut names = Vec::new();
                    pattern_names(&a.pattern, &mut names);
                    shadow(&mut inner, names);
                    returns(&a.body, &inner, acc, rets, out);
                }
            }
            // Um `return` dentro de um `select` não se tipa: conta como incerto.
            Stmt::Select { .. } => out.push(None),
            _ => {}
        }
    }
}

/// `let x: u8 = 5`: o literal não fica `int`.
fn adapts(ty: &Option<Type>) -> bool {
    ty.as_ref().is_some_and(ayize_parser::num::in_type)
}

/// O tipo **certo** de uma expressão, ou `None`.
fn sure(e: &Expr, env: &Env, rets: &HashMap<String, Ty>) -> Option<Ty> {
    use Ty::{Bool, Float, Int, Str};
    match e {
        Expr::Int(_) => Some(Int),
        Expr::Float(_) => Some(Float),
        Expr::Bool(_) => Some(Bool),
        Expr::Str(_) => Some(Str),
        // Uma interpolação dá sempre texto (ou um erro, e então não se chega cá).
        Expr::Interp(_) => Some(Str),
        Expr::Ident(n, _) => env.get(n.as_str()).cloned().flatten(),
        Expr::Unary { op, expr } => match (op, sure(expr, env, rets)?) {
            (UnOp::Neg, Int) => Some(Int),
            (UnOp::Neg, Float) => Some(Float),
            (UnOp::Not, Bool) => Some(Bool),
            _ => None,
        },
        Expr::Binary { op, left, right } => {
            let (l, r) = (sure(left, env, rets)?, sure(right, env, rets)?);
            let num = |l: &Ty, r: &Ty| matches!(l, Int | Float) && matches!(r, Int | Float);
            match op {
                BinOp::Add if l == Str && r == Str => Some(Str),
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div if num(&l, &r) => {
                    Some(if l == Int && r == Int { Int } else { Float })
                }
                BinOp::Mod | BinOp::Pow if l == Int && r == Int => Some(Int),
                BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge
                    if num(&l, &r) || (l == Str && r == Str) =>
                {
                    Some(Bool)
                }
                BinOp::Eq | BinOp::Ne => Some(Bool),
                BinOp::And | BinOp::Or if l == Bool && r == Bool => Some(Bool),
                _ => None,
            }
        }
        // Chamada directa a uma função de topo com retorno certo. Um local homónimo
        // (closure) sombreia a função: nesse caso não se sabe.
        Expr::Call { callee, .. } => match callee.as_ref() {
            Expr::Ident(f, _) if !env.contains_key(f.as_str()) => rets.get(f.as_str()).cloned(),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(src: &str) -> TypeTable {
        let toks = ayize_lexer::tokenize(src).unwrap();
        type_table(
            &ayize_parser::Parser::new(toks)
                .with_src(src)
                .parse_program()
                .unwrap(),
        )
    }

    fn ret(src: &str, f: &str) -> Option<Ty> {
        table(src).fn_ret.get(f).cloned()
    }

    fn let_types(src: &str) -> Vec<Ty> {
        let mut v: Vec<_> = table(src).lets.into_iter().collect();
        v.sort_by_key(|(k, _)| *k);
        v.into_iter().map(|(_, t)| t).collect()
    }

    #[test]
    fn retorno_inferido_de_primitivos() {
        assert_eq!(ret("fn f(x: int) { return x * 2 }", "f"), Some(Ty::Int));
        assert_eq!(ret("fn f(x: int) { return x / 2.0 }", "f"), Some(Ty::Float));
        assert_eq!(
            ret(r#"fn f(n: string) { return "olá " + n }"#, "f"),
            Some(Ty::Str)
        );
        assert_eq!(ret("fn f(x: int) { return x > 1 }", "f"), Some(Ty::Bool));
        // `int / int` é `int` no runtime.
        assert_eq!(ret("fn f() { return 7 / 2 }", "f"), Some(Ty::Int));
    }

    #[test]
    fn float_anotado_nao_e_facto() {
        // O runtime aceita um `int` num parâmetro `float` e deixa-o `int`.
        assert_eq!(ret("fn f(w: float) { return w }", "f"), None);
        assert_eq!(ret("fn f(w: float) { return w * 1 }", "f"), None);
        assert!(let_types("fn g(w: float) { let a = w }").is_empty());
    }

    #[test]
    fn retornos_diferentes_ou_incertos_nao_inferem() {
        assert_eq!(
            ret("fn f(c: bool) { if c { return 1 } return 2.5 }", "f"),
            None
        );
        assert_eq!(ret("fn f(x) { return x }", "f"), None);
        assert_eq!(ret("fn f(c: bool) { if c { return 1 } return }", "f"), None);
        assert_eq!(ret("fn f() { print(1) }", "f"), None);
        // `?` faz a função devolver um `Err`.
        assert_eq!(
            ret(
                "fn g() -> Result<int, string> { return Ok(1) } fn f() { let a = g()? return 1 }",
                "f"
            ),
            None
        );
    }

    #[test]
    fn recursao_por_ponto_fixo() {
        let src = "fn fact(n: int) { if n <= 1 { return 1 } return n * fact(n - 1) }";
        assert_eq!(ret(src, "fact"), Some(Ty::Int));
        // A suposição cai se um `return` a desmentir.
        let src = "fn f(n: int) { if n <= 1 { return 1.5 } return f(n - 1) + 1 }";
        assert_eq!(ret(src, "f"), Some(Ty::Float));
        let src = "fn f(n: int) { if n <= 1 { return 1 } return g(n) } fn g(n) { return n }";
        assert_eq!(ret(src, "f"), None);
    }

    #[test]
    fn lets_certos_e_incertos() {
        assert_eq!(
            let_types(
                r#"fn f(n: int) { let a = n + 1 let b = a * 2.0 let c = "x${b}" let d = a == 3 }"#
            ),
            [Ty::Int, Ty::Float, Ty::Str, Ty::Bool]
        );
        // Um nome reatribuído não é certo (nem o `let`, nem o que se tira dele).
        assert!(let_types("fn f() { let mut a = 1 a = 2 let b = a }").is_empty());
        assert!(let_types("fn f() { let mut a = 1 a += 1 }").is_empty());
        // Um parâmetro sem anotação, ou reatribuído, não é certo.
        assert!(let_types("fn f(x) { let a = x + 1 }").is_empty());
    }

    #[test]
    fn um_local_sombreia_a_funcao_de_topo() {
        let src = "fn d(x: int) -> int { return x } fn f() { let d = fn(x) { return \"s\" } let a = d(1) }";
        assert!(let_types(src).is_empty(), "{:?}", table(src));
        let src = "fn d(x: int) -> int { return x } fn f() { for d in [1] { let a = d(1) } }";
        assert!(let_types(src).is_empty());
    }

    #[test]
    fn let_dentro_de_bloco_e_local() {
        // O `let a` do `if` não muda o `a` de fora.
        let src = r#"fn f(c: bool) { let a = 1 if c { let a = "s" } let b = a + 1 }"#;
        assert_eq!(let_types(src), [Ty::Int, Ty::Str, Ty::Int]);
    }
}
