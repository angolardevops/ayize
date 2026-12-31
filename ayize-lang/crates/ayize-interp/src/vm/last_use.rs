//! As últimas leituras de cada variável local (AEP-0057).
//!
//! `acc + [y]` só pode crescer a própria lista se mais ninguém a segurar, e a variável `acc` segura-a
//! enquanto existir. Quando se sabe que `acc` não volta a ser lida, o motor tira-lhe o valor em vez de o
//! copiar, e a contagem de referências diz o resto.
//!
//! A análise anda de trás para a frente e leva as variáveis que ainda vão ser lidas. Na dúvida, uma
//! leitura não é a última: o preço de falhar para esse lado é só uma cópia.

use ayize_parser::ast::{BinOp, Block, CallArg, Expr, InterpPart, SelectOp, Spanned, Stmt};
use ayize_parser::name::Name;
use std::collections::HashSet;

type Live = HashSet<Name>;

/// Um dos caminhos de um `if`, `match` ou `select`.
type Path<'a> = Box<dyn FnOnce(&mut Walk) + 'a>;

/// As expressões, pelo endereço que têm na árvore da função.
#[derive(Default)]
pub(super) struct LastUses {
    /// Nomes que se copiam no momento em que se avaliam: o valor pode sair.
    moved: HashSet<usize>,
    /// Lados esquerdos de um `+`: o valor sai quando a soma corre, depois de avaliado o lado direito.
    left: HashSet<usize>,
}

fn key(e: &Expr) -> usize {
    std::ptr::from_ref(e) as usize
}

impl LastUses {
    pub fn moves(&self, e: &Expr) -> bool {
        self.moved.contains(&key(e))
    }

    pub fn left(&self, e: &Expr) -> bool {
        self.left.contains(&key(e))
    }

    /// Analisa o corpo de uma função.
    pub fn of(body: &Block) -> LastUses {
        let mut w = Walk { out: LastUses::default(), quiet: 0, live: Live::new(), loops: Vec::new(), kept: Live::new() };
        deferred(body, &mut w.kept);
        w.block(body, true);
        w.out
    }
}

/// Os nomes que um `defer` lê: corre no fim, seja qual for o caminho.
fn deferred(b: &[Spanned<Stmt>], out: &mut Live) {
    for s in b {
        match &s.node {
            Stmt::Defer(e) => names(e, out),
            Stmt::If { then_block, else_block, .. } | Stmt::IfLet { then_block, else_block, .. } => {
                deferred(then_block, out);
                else_block.iter().for_each(|b| deferred(b, out));
            }
            Stmt::Match { arms, .. } => arms.iter().for_each(|a| deferred(&a.body, out)),
            Stmt::Select { cases, default } => {
                cases.iter().for_each(|c| deferred(&c.body, out));
                default.iter().for_each(|b| deferred(b, out));
            }
            Stmt::For { body, .. } | Stmt::While { body, .. } | Stmt::Loop { body } => deferred(body, out),
            _ => {}
        }
    }
}

/// Os nomes livres de `e`.
fn names(e: &Expr, out: &mut Live) {
    let mut w = Walk { out: LastUses::default(), quiet: 1, live: Live::new(), loops: Vec::new(), kept: Live::new() };
    w.read(e);
    out.extend(w.live);
}

struct Walk {
    out: LastUses,
    /// Acima de zero, só se quer saber o que é lido (a primeira volta de um ciclo).
    quiet: u32,
    live: Live,
    /// O que está vivo depois de um `break` e de um `continue`, por ciclo.
    loops: Vec<(Live, Live)>,
    /// Nunca se tiram.
    kept: Live,
}

impl Walk {
    /// `e` é avaliada, e se for um nome lê-se nesse momento. Regista se é a última leitura.
    fn take(&mut self, e: &Expr) {
        let Expr::Ident(n, _) = e else { return self.expr(e, true) };
        if self.live.insert(*n) && self.quiet == 0 && !self.kept.contains(n) {
            self.out.moved.insert(key(e));
        }
    }

    /// `e` é avaliada, e o valor pode ser lido outra vez no fim da expressão de que faz parte.
    fn read(&mut self, e: &Expr) {
        match e {
            Expr::Ident(n, _) => {
                self.live.insert(*n);
            }
            e => self.expr(e, false),
        }
    }

    /// Se `e` é um nome, fica vivo: o registo dele ainda vai ser lido.
    fn name(&mut self, e: &Expr) {
        if let Expr::Ident(n, _) = e {
            self.live.insert(*n);
        }
    }

    /// Operandos que ficam nos registos das variáveis até a operação correr.
    fn all<'a>(&mut self, es: impl IntoIterator<Item = &'a Expr>) {
        let es: Vec<&Expr> = es.into_iter().collect();
        es.iter().for_each(|e| self.name(e));
        es.into_iter().rev().for_each(|e| self.read(e));
    }

    /// Valores copiados um a um, pela ordem em que estão.
    fn in_order<'a>(&mut self, es: impl DoubleEndedIterator<Item = &'a Expr>) {
        es.rev().for_each(|e| self.take(e));
    }

    /// Corre `f` num sítio onde `names` são outras variáveis.
    fn scoped(&mut self, names: &[Name], f: impl FnOnce(&mut Self)) {
        let outer: Vec<Name> = names.iter().filter(|n| self.live.remove(*n)).copied().collect();
        f(self);
        names.iter().for_each(|n| {
            self.live.remove(n);
        });
        self.live.extend(outer);
    }

    /// Corre cada ramo a partir do que está vivo agora, e junta-os.
    fn branches<'a>(&mut self, fs: impl IntoIterator<Item = Path<'a>>) {
        let after = self.live.clone();
        let mut all = Live::new();
        for f in fs {
            self.live.clone_from(&after);
            f(self);
            all.extend(self.live.drain());
        }
        self.live = all;
    }

    /// Um corpo que se repete: o que uma volta lê ainda está vivo no fim da anterior.
    fn repeat(&mut self, f: impl Fn(&mut Self)) {
        let after = self.live.clone();
        let mut around = after.clone();
        self.loops.push((after.clone(), around.clone()));
        self.quiet += 1;
        f(self);
        self.quiet -= 1;
        self.loops.pop();
        around.extend(self.live.iter().copied());
        if self.quiet == 0 {
            self.live.clone_from(&around);
            self.loops.push((after, around.clone()));
            f(self);
            self.loops.pop();
        }
        // Pode não dar volta nenhuma.
        self.live.extend(around);
    }

    /// `value`: o valor da última expressão é usado.
    fn block(&mut self, b: &[Spanned<Stmt>], value: bool) {
        let mut own = Vec::new();
        for s in b {
            match &s.node {
                Stmt::Let { name, .. } => own.push(*name),
                Stmt::LetPat { pattern, .. } => own.extend(pattern.names()),
                _ => {}
            }
        }
        // Antes do `let x` deste bloco, `x` pode ser a de fora.
        let outer: Vec<Name> = own.iter().filter(|n| self.live.remove(*n)).copied().collect();
        for (i, s) in b.iter().enumerate().rev() {
            self.stmt(&s.node, value && i + 1 == b.len(), &outer);
        }
        self.live.extend(outer);
    }

    fn stmt(&mut self, s: &Stmt, value: bool, outer: &[Name]) {
        match s {
            Stmt::Let { name, value, .. } => {
                if !outer.contains(name) {
                    self.live.remove(name);
                }
                self.take(value);
            }
            Stmt::LetPat { pattern, value, .. } => {
                for n in pattern.names().iter().filter(|n| !outer.contains(n)) {
                    self.live.remove(n);
                }
                self.take(value);
            }
            Stmt::Assign { name, value } => {
                self.live.remove(name);
                self.take(value);
            }
            Stmt::CompoundAssign { target: target @ Expr::Ident(n, _), op, value } => {
                self.live.remove(n);
                self.sum(target, op, value);
            }
            Stmt::CompoundAssign { target, value, .. } => self.all([target, value]),
            Stmt::SetField { object, value, .. } => self.all([object, value]),
            Stmt::SetIndex { base, index, value } => self.all([base, index, value]),
            Stmt::Send { chan, value } => self.all([chan, value]),
            Stmt::Return(e) => {
                self.live.clear();
                e.iter().for_each(|e| self.take(e));
            }
            Stmt::Break => {
                if let Some((after, _)) = self.loops.last() {
                    self.live.clone_from(after);
                }
            }
            Stmt::Continue => {
                if let Some((_, next)) = self.loops.last() {
                    self.live.clone_from(next);
                }
            }
            Stmt::If { cond, then_block, else_block } => self.if_(cond, then_block, else_block.as_ref(), value),
            Stmt::IfLet { name, expr, then_block, else_block } => {
                self.branches([
                    Box::new(|w: &mut Self| w.scoped(&[*name], |w| w.block(then_block, value))) as Path,
                    Box::new(|w: &mut Self| else_block.iter().for_each(|b| w.block(b, value))),
                ]);
                self.take(expr);
            }
            Stmt::Match { scrutinee, arms } => self.match_(scrutinee, arms, value),
            Stmt::For { vars, iter, body } => {
                self.name(iter);
                self.repeat(|w| w.scoped(vars, |w| w.block(body, false)));
                self.read(iter);
            }
            Stmt::While { cond, body } => self.repeat(|w| {
                w.block(body, false);
                w.read(cond);
            }),
            Stmt::Loop { body } => self.repeat(|w| w.block(body, false)),
            Stmt::Select { cases, default } => {
                let case = |c: &'_ ayize_parser::ast::SelectCase, w: &mut Self| {
                    let var: Vec<Name> = match &c.op {
                        SelectOp::Recv { var, .. } => var.iter().copied().collect(),
                        SelectOp::Send { .. } => Vec::new(),
                    };
                    w.scoped(&var, |w| w.block(&c.body, false));
                };
                let mut fs: Vec<Path> = Vec::new();
                for c in cases {
                    fs.push(Box::new(move |w| case(c, w)));
                }
                fs.push(Box::new(|w| default.iter().for_each(|b| w.block(b, false))));
                self.branches(fs);
                let ops: Vec<&Expr> = cases
                    .iter()
                    .flat_map(|c| match &c.op {
                        SelectOp::Recv { chan, .. } => vec![chan],
                        SelectOp::Send { chan, value } => vec![chan, value],
                    })
                    .collect();
                self.all(ops);
            }
            Stmt::Expr(e) if value => self.take(e),
            Stmt::Expr(e) | Stmt::Defer(e) | Stmt::Spawn(e) => self.read(e),
        }
    }

    fn if_(&mut self, cond: &Expr, then: &Block, other: Option<&Block>, value: bool) {
        self.branches([
            Box::new(|w: &mut Self| w.block(then, value)) as Path,
            Box::new(|w: &mut Self| other.iter().for_each(|b| w.block(b, value))),
        ]);
        self.read(cond);
    }

    /// O valor do `match` é copiado para um registo só dele antes dos braços.
    fn match_(&mut self, scrutinee: &Expr, arms: &[ayize_parser::ast::MatchArm], value: bool) {
        let after = self.live.clone();
        // Um braço recusado pela guarda passa ao seguinte: de trás para a frente, o que os seguintes
        // lêem está vivo na guarda deste.
        let mut next = Live::new();
        for a in arms.iter().rev() {
            self.live.clone_from(&after);
            self.scoped(&a.pattern.names(), |w| {
                w.block(&a.body, value);
                if let Some(g) = &a.guard {
                    w.live.extend(next.iter().copied());
                    w.read(g);
                }
            });
            next.extend(self.live.iter().copied());
        }
        // Se nenhum casar é erro: não há outro caminho.
        self.live = next;
        self.take(scrutinee);
    }

    /// `left op right`. O esquerdo fica no registo dele até à operação correr.
    fn sum(&mut self, left: &Expr, op: &BinOp, right: &Expr) {
        self.name(right);
        if let Expr::Ident(n, _) = left {
            if self.live.insert(*n) && *op == BinOp::Add && self.quiet == 0 && !self.kept.contains(n) {
                self.out.left.insert(key(left));
            }
        }
        self.read(right);
        self.read(left);
    }

    /// `value`: ver [`Self::block`].
    fn expr(&mut self, e: &Expr, value: bool) {
        match e {
            Expr::Ident(..) => self.read(e),
            Expr::Int(_) | Expr::Big(_) | Expr::Float(_) | Expr::Str(_) | Expr::Bytes(_) | Expr::Bool(_) => {}
            Expr::Nil | Expr::Spelled(..) | Expr::MakeChan(None) => {}
            Expr::Unary { expr, .. } | Expr::Try { expr } | Expr::Field { base: expr, .. } => self.read(expr),
            Expr::Recv(e) | Expr::Spawn(e) | Expr::MakeChan(Some(e)) => self.read(e),
            Expr::Binary { op: BinOp::Pipe, left, right } => {
                match right.as_ref() {
                    Expr::Call { callee, args } => {
                        self.read(callee);
                        self.in_order(args.iter().map(CallArg::expr));
                    }
                    f => self.read(f),
                }
                self.take(left);
            }
            Expr::Binary { op, left, right } => self.sum(left, op, right),
            Expr::Call { callee, args } => {
                let args = args.iter().map(CallArg::expr);
                match callee.as_ref() {
                    // O receptor é copiado antes dos argumentos. Só sai da variável se o método ganhar com isso.
                    Expr::Field { base, name } => {
                        self.in_order(args);
                        if matches!(name.as_str(), "with" | "without" | "with_all") {
                            self.take(base);
                        } else {
                            self.read(base);
                        }
                    }
                    f => {
                        self.name(f);
                        self.in_order(args);
                        self.read(f);
                    }
                }
            }
            Expr::List(xs) | Expr::SetLit(xs) | Expr::Tuple(xs) => self.in_order(xs.iter()),
            Expr::StructLit { base, fields, .. } => {
                self.in_order(base.iter().map(|b| &**b).chain(fields.iter().map(|(_, e)| e)));
            }
            Expr::Map(kvs) => self.all(kvs.iter().flat_map(|(k, v)| [k, v])),
            Expr::Range { start, end, .. } => self.all([&**start, &**end]),
            Expr::Index { base, index } => self.all([&**base, &**index]),
            Expr::Slice { base, start, end, .. } => {
                self.all(std::iter::once(&**base).chain([start, end].into_iter().flatten().map(|e| &**e)));
            }
            Expr::MultiIndex { base, items } => {
                self.all(std::iter::once(&**base).chain(items.iter().flat_map(|i| i.exprs())));
            }
            Expr::Interp(ps) => self.all(ps.iter().filter_map(|p| match p {
                InterpPart::Expr(e, _) => Some(e),
                InterpPart::Text(_) => None,
            })),
            Expr::Train { model, config, .. } => {
                self.all(std::iter::once(&**model).chain(config.iter().map(|(_, e)| e)));
            }
            Expr::Infer { model, input, .. } | Expr::Embed { model, input } => self.all([&**model, &**input]),
            // Corre depois, quantas vezes quiser: o que usa fica vivo.
            Expr::Lambda { params, body, def, .. } => {
                let mut free = Live::new();
                std::mem::swap(&mut free, &mut self.live);
                let loops = std::mem::take(&mut self.loops);
                self.quiet += 1;
                self.block(body, true);
                self.quiet -= 1;
                self.loops = loops;
                params.iter().chain(def.iter().map(|d| &d.name)).for_each(|n| {
                    self.live.remove(n);
                });
                self.live.extend(free);
            }
            Expr::Go(e) => names(e, &mut self.live),
            Expr::If { cond, then_block, else_block } => self.if_(cond, then_block, else_block.as_ref(), value),
            Expr::Match { scrutinee, arms } => self.match_(scrutinee, arms, value),
            Expr::ListComp { expr, pattern, iter, cond, .. } => {
                self.name(iter);
                self.repeat(|w| {
                    w.scoped(&pattern.names(), |w| {
                        w.read(expr);
                        cond.iter().for_each(|c| w.read(c));
                    });
                });
                self.read(iter);
            }
        }
    }
}
