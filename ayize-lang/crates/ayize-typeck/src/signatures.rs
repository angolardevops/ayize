//! As assinaturas que faltam, para o `ayize fix` as escrever (AEP-0043, F4).
//!
//! O verificador corre com um observador, que regista os tipos com que cada função é chamada e os do que ela
//! devolve. O que se descobre numa volta entra como anotação na seguinte: o retorno de `fn dobro(x) { return
//! x * 2 }` só se conhece depois do tipo de `x`. O que nenhuma volta descobre fica para o autor.

use crate::program::observed;
use crate::ty::{display_ty, Ty};
use ayize_lexer::{Span, Token};
use ayize_parser::ast::{BinOp, Block, Expr, Function, MethodKind, Param, Program, Stmt, Type};
use ayize_parser::Parser;
use ayize_sema::signatures::Gives;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

/// O que se viu de cada função (`f`, ou `Tipo.metodo`).
#[derive(Default, Debug)]
pub struct Observed {
    /// Os tipos de cada argumento, por posição.
    pub(crate) args: HashMap<String, Vec<Option<Ty>>>,
    pub(crate) rets: HashMap<String, Option<Ty>>,
    /// As que devolvem o erro de um `?`, e as que devolvem um valor de tipo desconhecido.
    propagates: HashSet<String>,
    vague: HashSet<String>,
    /// O que se faz com cada variável, por função e nome.
    locals: HashMap<(String, String), Option<Ty>>,
}

pub(crate) type Observer = std::rc::Rc<RefCell<Observed>>;

impl Observed {
    pub(crate) fn arg(&mut self, f: &str, i: usize, t: &Ty) {
        let ts = self.args.entry(f.to_string()).or_default();
        if ts.len() <= i {
            ts.resize(i + 1, None);
        }
        add(&mut ts[i], t);
    }
    pub(crate) fn local(&mut self, f: &str, name: &str, t: &Ty) {
        add(self.locals.entry((f.to_string(), name.to_string())).or_default(), t);
    }
    /// `t`, com o que falta nele preenchido pelo uso de `name`. Só um contentor vazio não diz o seu tipo todo.
    pub(crate) fn complete(&self, f: &str, name: &str, t: Ty) -> Ty {
        let empty = matches!(&t, Ty::Chan(e) | Ty::List(e) if e.is_open());
        match self.locals.get(&(f.to_string(), name.to_string())) {
            Some(Some(seen)) if empty => join(&t, seen),
            _ => t,
        }
    }
    /// `f` tem um `?` cujo erro é um `e`.
    pub(crate) fn propagated(&mut self, f: &str, e: Ty) {
        self.propagates.insert(f.to_string());
        self.ret(f, &Ty::Result(Box::new(Ty::Dyn), Box::new(e)));
    }
    /// `f` tem um `return` de um `t`.
    pub(crate) fn returned(&mut self, f: &str, t: &Ty) {
        if t.is_open() {
            self.vague.insert(f.to_string());
        }
        self.ret(f, t);
    }
    fn ret(&mut self, f: &str, t: &Ty) {
        add(self.rets.entry(f.to_string()).or_default(), t);
    }
}

/// Uma variável só fica com o tipo comum do que lhe dão. `Ty::Dyn` aqui é "não se sabe", e não conta.
fn add(slot: &mut Option<Ty>, t: &Ty) {
    let t = t.settled();
    let t = match slot.take() {
        None => t,
        Some(was) => join(&was, &t),
    };
    *slot = (t != Ty::Dyn).then_some(t);
}

/// O tipo que serve os dois. Tipos sem nada em comum dão `any`, que se escreve `dyn`.
fn join(a: &Ty, b: &Ty) -> Ty {
    let j = |a: &Ty, b: &Ty| Box::new(join(a, b));
    match (a, b) {
        (Ty::Dyn, t) | (t, Ty::Dyn) => t.clone(),
        (a, b) if a == b => a.clone(),
        (Ty::Int, Ty::Float) | (Ty::Float, Ty::Int) => Ty::Float,
        (Ty::Optional(a), Ty::Optional(b)) => Ty::Optional(j(a, b)),
        (Ty::Optional(a), t) | (t, Ty::Optional(a)) => Ty::Optional(j(a, t)),
        (Ty::List(a), Ty::List(b)) => Ty::List(j(a, b)),
        (Ty::Chan(a), Ty::Chan(b)) => Ty::Chan(j(a, b)),
        (Ty::Set(a), Ty::Set(b)) => Ty::Set(j(a, b)),
        (Ty::Dict(k, a), Ty::Dict(_, b)) => Ty::Dict(k.clone(), j(a, b)),
        (Ty::Result(a, b), Ty::Result(c, d)) => Ty::Result(j(a, c), j(b, d)),
        (Ty::Tuple(xs), Ty::Tuple(ys)) if xs.len() == ys.len() => {
            Ty::Tuple(xs.iter().zip(ys).map(|(x, y)| join(x, y)).collect())
        }
        (Ty::Func(ps, r), Ty::Func(qs, s)) if ps.len() == qs.len() => {
            Ty::Func(ps.iter().zip(qs).map(|(p, q)| join(p, q)).collect(), j(r, s))
        }
        _ => mixed(),
    }
}

/// O tipo de um sítio por onde passam valores de tipos diferentes.
fn mixed() -> Ty {
    Ty::Named("dyn".into())
}

/// Um texto a inserir na fonte.
#[derive(Debug, Clone, PartialEq)]
pub struct Insert {
    pub at: usize,
    pub text: String,
}

/// As anotações que faltam em `prog` e se conseguem inferir, pela ordem da fonte.
pub fn infer_signatures(prog: &Program, toks: &[(Token, Span)]) -> Vec<Insert> {
    let values = passed_around(prog);
    let mut prog = prog.clone();
    let mut out: Vec<Insert> = Vec::new();
    // Um tipo com uma parte por conhecer (`chan<dyn>`) só se escreve quando não há mais nada a descobrir.
    let mut partial = false;
    loop {
        let seen = observed(&prog);
        let before = out.len();
        for f in prog.functions.iter_mut() {
            let key = f.name.clone();
            complete(f, &key, true, &Known { seen: &seen, values: &values, partial }, toks, &mut out);
        }
        for t in &mut prog.types {
            for m in &mut t.methods {
                let key = format!("{}.{}", t.name, m.name);
                complete(m, &key, true, &Known { seen: &seen, values: &values, partial }, toks, &mut out);
            }
        }
        for b in &mut prog.impl_blocks {
            for (m, kind) in b.methods.iter_mut().zip(&b.kinds) {
                let key = format!("{}.{}", b.for_type, m.name);
                complete(m, &key, *kind != MethodKind::Setter, &Known { seen: &seen, values: &values, partial }, toks, &mut out);
            }
        }
        match (out.len() == before, partial) {
            (true, true) => break,
            (stuck, _) => partial = stuck,
        }
    }
    out.sort_by_key(|i| i.at);
    out
}

/// O que se sabe ao completar uma assinatura.
struct Known<'a> {
    seen: &'a Observed,
    /// As funções que o programa usa como valor (`xs.map(dobro)`).
    values: &'a HashSet<String>,
    /// Aceitam-se tipos com partes por conhecer.
    partial: bool,
}

/// As funções de `prog` que aparecem fora do sítio de quem é chamado.
fn passed_around(prog: &Program) -> HashSet<String> {
    let mut uses: HashMap<&str, isize> = prog.functions.iter().map(|f| (f.name.as_str(), 0)).collect();
    let methods = prog.impl_blocks.iter().flat_map(|b| &b.methods).chain(prog.types.iter().flat_map(|t| &t.methods));
    for s in prog.functions.iter().chain(methods).flat_map(|f| f.body.iter()) {
        crate::program::visit_exprs(&s.node, &mut |e| {
            let (name, n) = match e {
                Expr::Ident(name, _) => (name, 1),
                Expr::Call { callee, .. } => match callee.as_ref() {
                    Expr::Ident(name, _) => (name, -1),
                    _ => return,
                },
                _ => return,
            };
            if let Some(uses) = uses.get_mut(name.as_str()) {
                *uses += n;
            }
        });
    }
    uses.into_iter().filter(|(_, n)| *n > 0).map(|(f, _)| f.to_string()).collect()
}

fn complete(f: &mut Function, key: &str, ret: bool, known: &Known<'_>, toks: &[(Token, Span)], out: &mut Vec<Insert>) {
    let Known { seen, partial, .. } = *known;
    let args = seen.args.get(key);
    let body = f.body.clone();
    for (i, p) in f.params.iter_mut().filter(|p| !p.is_self()).enumerate() {
        if p.ty.is_some() || !named_in_source(p, toks) {
            continue;
        }
        let mut t = args.and_then(|a| a.get(i)?.clone());
        // Quem chama conta mais do que o corpo, menos no que não diz (`chan()`).
        if let Some(Some(used)) = seen.locals.get(&(key.to_string(), p.name.to_string())) {
            if matches!(t, None | Some(Ty::Chan(_))) {
                add(&mut t, used);
            }
        }
        // Quem recebe a função pode chamá-la com outra coisa: aí o corpo só dava um palpite.
        let t = t.or_else(|| used_as(&p.name, &body).filter(|_| !known.values.contains(key)));
        if let Some((ty, text)) = t.and_then(|t| written(&t, partial)) {
            p.ty = Some(ty);
            out.push(Insert { at: p.name_span.end, text: format!(": {text}") });
        }
    }
    // O retorno depende dos parâmetros.
    if !ret || f.ret.is_some() || f.params.iter().any(|p| p.ty.is_none() && !p.is_self()) {
        return;
    }
    let Some((at, end)) = body_at(f, toks) else { return };
    let gives = ayize_sema::signatures::gives(&f.body);
    let mut t = match seen.rets.get(key).cloned().flatten() {
        Some(t) if gives.is_some() => t,
        _ => return,
    };
    if let Some(Gives::Try(_)) = gives {
        // Só devolve erros: `main` não precisa de o dizer, e as outras acabam com `Ok()`.
        let Ty::Result(_, e) = t else { return };
        if f.name == "main" {
            return;
        }
        t = Ty::Result(Box::new(Ty::Tuple(vec![])), e);
    }
    // `return lib?` devolve o valor de dentro, e não um `Result`: se não se sabe o que se devolve, não se
    // pode dizer que é um.
    if seen.propagates.contains(key) && seen.vague.contains(key) {
        if !partial {
            return;
        }
        t = mixed();
    }
    let Some((ty, text)) = written(&t, partial) else { return };
    f.ret = Some(ty);
    out.push(Insert { at, text: format!(" -> {text}") });
    if matches!(gives, Some(Gives::Try(_))) {
        out.push(Insert { at: end, text: "return Ok()".into() });
    }
}

/// `false` para o nome que o parser dá a um parâmetro com um padrão.
fn named_in_source(p: &Param, toks: &[(Token, Span)]) -> bool {
    toks.binary_search_by_key(&p.name_span.start, |(_, s)| s.start)
        .is_ok_and(|i| matches!(&toks[i].0, Token::Ident(n) if n == p.name.as_str()))
}

/// O fim do `)` que fecha os parâmetros de `f`, e o sítio do `}` que fecha o corpo.
fn body_at(f: &Function, toks: &[(Token, Span)]) -> Option<(usize, usize)> {
    let name = toks.binary_search_by_key(&f.name_span.start, |(_, s)| s.start).ok()?;
    let close = |from: usize, open: Token, shut: Token| {
        let mut depth = 0;
        for (i, (t, _)) in toks.iter().enumerate().skip(from) {
            if *t == open {
                depth += 1;
            } else if *t == shut {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
        }
        None
    };
    let paren = close(name, Token::LParen, Token::RParen)?;
    let brace = close(paren, Token::LBrace, Token::RBrace)?;
    Some((toks[paren].1.end, toks[brace].1.start))
}

/// `t` como se escreve numa anotação, se a linguagem o souber dizer. Um `int | float` de tipo parcialmente
/// conhecido sai com `dyn` no que falta.
fn written(t: &Ty, partial: bool) -> Option<(Type, String)> {
    // `nil` sozinho não diz de que tipo é o opcional.
    if matches!(t, Ty::Optional(t) if **t == Ty::Dyn) || !partial && unknown(t) {
        return None;
    }
    let text = display_ty(t);
    let toks = ayize_lexer::tokenize(&text).ok()?;
    let ty = Parser::new(toks).parse_type().ok()?;
    Some((ty, text))
}

/// `true` se falta conhecer uma parte de `t`.
fn unknown(t: &Ty) -> bool {
    match t {
        t if t.is_open() => true,
        t => t.parts().into_iter().any(unknown),
    }
}

/// Uma função que o ficheiro não chama: o tipo que uma operação com um literal pede ao parâmetro.
fn used_as(name: &str, b: &Block) -> Option<Ty> {
    let mut found = None;
    for s in b {
        crate::program::visit_exprs(&s.node, &mut |e| {
            let Expr::Binary { op, left, right } = e else { return };
            let other = match (left.as_ref(), right.as_ref()) {
                (Expr::Ident(n, _), o) | (o, Expr::Ident(n, _)) if n.as_str() == name => o,
                _ => return,
            };
            let t = match (op, other) {
                (BinOp::And | BinOp::Or, _) => Ty::Bool,
                (BinOp::In | BinOp::Pipe | BinOp::MatMul, _) => return,
                (_, Expr::Int(_)) => Ty::Int,
                (_, Expr::Float(_)) => Ty::Float,
                (_, Expr::Str(_) | Expr::Interp(_)) => Ty::Str,
                _ => return,
            };
            add(&mut found, &t);
        });
        // Um nome que o corpo volta a ligar já não é o parâmetro.
        if matches!(&s.node, Stmt::Let { name: n, .. } if n.as_str() == name) {
            break;
        }
    }
    found
}
