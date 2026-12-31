//! O bloco `train` no `ayize check` (AEP-0053, §9) e o aviso do `finetune` (W0030).
//!
//! As chaves e os literais verificam-se sempre: basta a sintaxe. A forma de `data`, o `from:`, o
//! LoRA e os campos do resultado só quando o tipo é CERTO: um nome que nunca muda, ligado a um
//! construtor da stdlib (`gpt.new(...)`) ou anotado com o tipo (`g: Gpt`). Em qualquer outro caso
//! não se diz nada, e o mesmo erro sai em execução. Pela mesma razão, `data` só se verifica quando
//! é um literal no próprio bloco: uma lista com nome pode ter mudado entretanto.

use crate::diag::Diagnostic;
use ayize_lexer::Span;
use ayize_parser::ast::{
    Block, CallArg, Expr, Function, InterpPart, MatchArm, Pattern, Program, SelectOp, Stmt, TrainKey, Type, UnOp,
};
use ayize_parser::train::{self as table, Model, Shape};
use std::collections::{HashMap, HashSet};

/// O que se sabe de um nome.
#[derive(Clone, Copy, PartialEq)]
enum Known {
    Model(Model),
    /// Um `TrainResult`.
    Result,
}

/// Um nome ausente vem de fora; `None` é um nome local de tipo desconhecido, que tapa os de fora.
type Scope = HashMap<String, Option<Known>>;

struct Checker<'a> {
    /// Nome no programa → módulo importado.
    modules: HashMap<&'a str, &'a str>,
    /// Tipos declarados no programa: um `struct Gpt` tapa o da stdlib.
    declared: HashSet<&'a str>,
    scopes: Vec<Scope>,
    /// O span do statement corrente, para o que não tem span próprio.
    stmt: Span,
    out: Vec<Diagnostic>,
}

/// Verifica todos os `train` do programa.
pub fn check_train(prog: &Program) -> Vec<Diagnostic> {
    let mut c = Checker {
        modules: prog.imports.iter().map(|i| (i.binding.as_str(), i.module.as_str())).collect(),
        declared: (prog.types.iter().map(|t| t.name.as_str()))
            .chain(prog.structs.iter().map(|s| s.name.as_str()))
            .chain(prog.enums.iter().map(|e| e.name.as_str()))
            .chain(prog.contracts.iter().map(|c| c.name.as_str()))
            .collect(),
        scopes: Vec::new(),
        stmt: 0..0,
        out: Vec::new(),
    };
    let methods = prog.types.iter().flat_map(|t| &t.methods).chain(prog.impl_blocks.iter().flat_map(|b| &b.methods));
    for f in prog.functions.iter().chain(methods) {
        c.function(f);
    }
    c.out
}

impl Checker<'_> {
    fn function(&mut self, f: &Function) {
        let params = f.params.iter().map(|p| (p.name.to_string(), self.annotated(p.ty.as_ref()))).collect();
        self.block_with(&f.body, params);
    }

    fn block(&mut self, b: &Block) {
        self.block_with(b, Scope::new());
    }

    fn block_with(&mut self, b: &Block, names: Scope) {
        self.scopes.push(names);
        let outer = self.stmt.clone();
        for s in b {
            self.stmt = s.span.clone();
            self.stmt(&s.node);
        }
        self.stmt = outer;
        self.scopes.pop();
    }

    fn bind(&mut self, name: &str, known: Option<Known>) {
        if let Some(s) = self.scopes.last_mut() {
            s.insert(name.to_string(), known);
        }
    }

    fn lookup(&self, name: &str) -> Option<Option<Known>> {
        self.scopes.iter().rev().find_map(|s| s.get(name).copied())
    }

    fn annotated(&self, ty: Option<&Type>) -> Option<Known> {
        match ty {
            Some(Type::Named(n)) if !self.declared.contains(n.as_str()) => match n.as_str() {
                "TrainResult" => Some(Known::Result),
                n => Model::from_name(n).map(Known::Model),
            },
            _ => None,
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Let { name, mutable, ty, value, .. } => {
                self.expr(value);
                let known = self.annotated(ty.as_ref()).or_else(|| self.kind(value));
                self.bind(name, known.filter(|_| !mutable));
            }
            Stmt::LetPat { pattern, value, .. } => {
                self.expr(value);
                pattern.names().iter().for_each(|n| self.bind(n, None));
            }
            Stmt::Assign { value, .. } => self.expr(value),
            Stmt::CompoundAssign { target, value, .. } => self.all([target, value]),
            Stmt::SetField { object, value, .. } => self.all([object, value]),
            Stmt::SetIndex { base, index, value } => self.all([base, index, value]),
            Stmt::Return(Some(e)) | Stmt::Expr(e) | Stmt::Defer(e) | Stmt::Spawn(e) => self.expr(e),
            Stmt::Return(None) | Stmt::Break | Stmt::Continue => {}
            Stmt::If { cond, then_block, else_block } => {
                self.expr(cond);
                self.block(then_block);
                else_block.iter().for_each(|b| self.block(b));
            }
            Stmt::IfLet { name, expr, then_block, else_block } => {
                self.expr(expr);
                self.block_with(then_block, unknown([name.to_string()]));
                else_block.iter().for_each(|b| self.block(b));
            }
            Stmt::For { vars, iter, body } => {
                self.expr(iter);
                self.block_with(body, unknown(vars.iter().map(|v| v.to_string())));
            }
            Stmt::While { cond, body } => {
                self.expr(cond);
                self.block(body);
            }
            Stmt::Loop { body } => self.block(body),
            Stmt::Match { scrutinee, arms } => self.match_arms(scrutinee, arms),
            Stmt::Send { chan, value } => self.all([chan, value]),
            Stmt::Select { cases, default } => {
                for c in cases {
                    let names = match &c.op {
                        SelectOp::Recv { var, chan } => {
                            self.expr(chan);
                            unknown(var.iter().map(|v| v.to_string()))
                        }
                        SelectOp::Send { chan, value } => {
                            self.all([chan, value]);
                            Scope::new()
                        }
                    };
                    self.block_with(&c.body, names);
                }
                default.iter().for_each(|b| self.block(b));
            }
        }
    }

    fn match_arms(&mut self, scrutinee: &Expr, arms: &[MatchArm]) {
        self.expr(scrutinee);
        for arm in arms {
            let names = pattern_names(&arm.pattern);
            if let Some(g) = &arm.guard {
                self.scopes.push(pattern_names(&arm.pattern));
                self.expr(g);
                self.scopes.pop();
            }
            self.block_with(&arm.body, names);
        }
    }

    fn all<'e>(&mut self, es: impl IntoIterator<Item = &'e Expr>) {
        es.into_iter().for_each(|e| self.expr(e));
    }

    fn expr(&mut self, e: &Expr) {
        match e {
            Expr::Int(_) | Expr::Big(_) | Expr::Spelled(..) | Expr::Float(_) | Expr::Str(_) | Expr::Bytes(_) => {}
            Expr::Bool(_) | Expr::Nil => {}
            Expr::Ident(..) | Expr::MakeChan(None) => {}
            Expr::Unary { expr, .. } | Expr::Try { expr } => self.expr(expr),
            Expr::Recv(e) | Expr::Go(e) | Expr::Spawn(e) | Expr::MakeChan(Some(e)) => self.expr(e),
            Expr::Binary { left, right, .. } => self.all([&**left, &**right]),
            Expr::Range { start, end, .. } => self.all([&**start, &**end]),
            Expr::Index { base, index } => self.all([&**base, &**index]),
            Expr::Slice { base, start, end, .. } => {
                self.all(std::iter::once(&**base).chain([start, end].into_iter().flatten().map(|e| &**e)))
            }
            Expr::MultiIndex { base, items } => {
                self.all(std::iter::once(&**base).chain(items.iter().flat_map(|s| s.exprs())))
            }
            Expr::Infer { model, input, .. } | Expr::Embed { model, input } => self.all([&**model, &**input]),
            Expr::List(xs) | Expr::SetLit(xs) | Expr::Tuple(xs) => self.all(xs),
            Expr::Map(pairs) => pairs.iter().for_each(|(k, v)| self.all([k, v])),
            Expr::StructLit { base, fields, .. } => {
                self.all(base.iter().map(|b| &**b).chain(fields.iter().map(|(_, v)| v)))
            }
            Expr::Interp(parts) => {
                for p in parts {
                    if let InterpPart::Expr(e, _) = p {
                        self.expr(e);
                    }
                }
            }
            Expr::Call { callee, args } => {
                // `r.f()` é um método, não um campo: só se desce à base.
                match &**callee {
                    Expr::Field { base, .. } => self.expr(base),
                    other => self.expr(other),
                }
                self.all(args.iter().map(CallArg::expr));
            }
            Expr::Field { base, name } => {
                self.expr(base);
                if self.kind(base) == Some(Known::Result) && !table::RESULT_FIELDS.contains(&name.as_str()) {
                    let at = self.stmt.clone();
                    self.error("E0541", table::unknown_result_field(name), &at);
                }
            }
            Expr::Lambda { params, body, def, .. } => {
                let names = params.iter().copied().chain(def.iter().map(|d| d.name));
                self.block_with(body, unknown(names.map(|p| p.to_string())));
            }
            Expr::ListComp { expr, pattern, iter, cond, .. } => {
                self.expr(iter);
                self.scopes.push(pattern_names(pattern));
                self.expr(expr);
                cond.iter().for_each(|c| self.expr(c));
                self.scopes.pop();
            }
            Expr::If { cond, then_block, else_block } => {
                self.expr(cond);
                self.block(then_block);
                else_block.iter().for_each(|b| self.block(b));
            }
            Expr::Match { scrutinee, arms } => self.match_arms(scrutinee, arms),
            Expr::Train { model, config, word, old_word } => {
                self.expr(model);
                self.all(config.iter().map(|(_, v)| v));
                if *old_word {
                    self.out.push(Diagnostic::warn_span(
                        "W0030",
                        "`finetune` is deprecated: use `train m { ... }` (run `ayize fix <file>`)",
                        word,
                    ));
                }
                let model = match self.kind(model) {
                    Some(Known::Model(m)) => Some(m),
                    _ => None,
                };
                self.train(model, config, word);
            }
        }
    }

    /// O tipo de uma expressão, se for certo.
    fn kind(&self, e: &Expr) -> Option<Known> {
        match e {
            Expr::Ident(n, _) => self.lookup(n)?,
            Expr::Train { .. } => Some(Known::Result),
            // `gpt.load(...)` devolve um `Result`: só o `?` dá o modelo.
            Expr::Try { expr } => match self.stdlib_call(expr)? {
                ("gpt", "load") => Some(Known::Model(Model::Gpt)),
                _ => None,
            },
            Expr::Call { callee, .. } => {
                if let Some(f) = self.stdlib_call(e) {
                    return match f {
                        ("gpt", "new" | "model") => Some(Known::Model(Model::Gpt)),
                        ("gpt", "classifier") => Some(Known::Model(Model::Classifier)),
                        ("llama", "new") => Some(Known::Model(Model::Llama)),
                        _ => None,
                    };
                }
                let Expr::Field { base, name } = &**callee else { return None };
                (name == "classifier" && self.kind(base) == Some(Known::Model(Model::Gpt)))
                    .then_some(Known::Model(Model::Classifier))
            }
            _ => None,
        }
    }

    /// `(módulo, função)` de uma chamada `modulo.funcao(...)` a um módulo importado e não tapado.
    fn stdlib_call<'e>(&self, e: &'e Expr) -> Option<(&str, &'e str)> {
        let Expr::Call { callee, .. } = e else { return None };
        let Expr::Field { base, name } = &**callee else { return None };
        let Expr::Ident(m, _) = &**base else { return None };
        let m: &str = m;
        if self.lookup(m).is_some() {
            return None;
        }
        Some((*self.modules.get(m)?, name))
    }

    fn error(&mut self, code: &'static str, msg: String, at: &Span) {
        self.out.push(Diagnostic::error_span(code, msg, at));
    }

    fn train(&mut self, model: Option<Model>, config: &[(TrainKey, Expr)], word: &Span) {
        let find = |k: &str| config.iter().find(|(key, _)| key.name == k);
        let mut all_known = true;
        for (key, value) in config {
            let bad = match key.name.as_str() {
                k if !table::KEYS.contains(&k) => {
                    all_known = false;
                    Some(("E0581", table::unknown_key(k)))
                }
                "lr" => number(value).and_then(|x| table::check_lr(x).err()).map(|m| ("E0534", m)),
                k @ ("epochs" | "steps") => {
                    integer(value).and_then(|n| table::check_count(k, n).err()).map(|m| ("E0534", m))
                }
                "seed" => integer(value).and_then(|n| table::check_seed(n).err()).map(|m| ("E0534", m)),
                "from" => self.check_from(model, value),
                "method" => match (model, self.stdlib_call(value)) {
                    (Some(Model::Llama), Some(("gpt", "lora"))) => Some(("E0534", table::NO_LORA_IN_LLAMA.into())),
                    _ => None,
                },
                k => model.and_then(|m| check_data(m, k, value)).map(|m| ("E0531", m)),
            };
            if let Some((code, msg)) = bad {
                self.error(code, format!("train: {msg}"), &key.span);
            }
        }
        if let (Some(_), Some((second, _))) = (find("epochs"), find("steps")) {
            self.error("E0581", format!("train: {}", table::BOTH_BUDGETS), &second.span);
        }
        // Com uma chave mal escrita, o que «falta» é quase sempre ela: um erro chega.
        if all_known {
            if find("data").is_none() {
                self.error("E0533", format!("train: {}", table::MISSING_DATA), word);
            }
            if find("epochs").is_none() && find("steps").is_none() {
                self.error("E0533", format!("train: {}", table::MISSING_BUDGET), word);
            }
        }
    }

    fn check_from(&self, target: Option<Model>, value: &Expr) -> Option<(&'static str, String)> {
        if matches!(value, Expr::Str(_) | Expr::Interp(_)) {
            return Some(("E0531", table::FROM_IS_A_PATH.into()));
        }
        match (target?, self.kind(value)?) {
            (t, Known::Model(m)) if m != t => Some(("E0531", table::from_other_model(t, m.name()))),
            (t, Known::Result) => Some(("E0531", table::from_other_model(t, "TrainResult"))),
            _ => None,
        }
    }
}

fn unknown(names: impl IntoIterator<Item = String>) -> Scope {
    names.into_iter().map(|n| (n, None)).collect()
}

fn pattern_names(p: &Pattern) -> Scope {
    unknown(p.names().iter().map(|n| n.to_string()))
}

/// O valor de um literal inteiro, com sinal.
fn integer(e: &Expr) -> Option<i64> {
    match e {
        Expr::Int(n) => Some(*n),
        Expr::Unary { op: UnOp::Neg, expr } => integer(expr)?.checked_neg(),
        _ => None,
    }
}

/// O valor de um literal numérico, com sinal.
fn number(e: &Expr) -> Option<f64> {
    match e {
        Expr::Float(x) => Some(x.value),
        Expr::Unary { op: UnOp::Neg, expr } => number(expr).map(|x| -x),
        _ => integer(e).map(|n| n as f64),
    }
}

/// A forma de um elemento escrito como literal.
fn literal_shape(e: &Expr) -> Option<Shape> {
    match e {
        Expr::Str(_) | Expr::Interp(_) => Some(Shape::Text),
        Expr::Tuple(t) if t.len() == 2 => match (&t[0], &t[1]) {
            (Expr::Str(_) | Expr::Interp(_), _) | (_, Expr::Str(_) | Expr::Interp(_)) => Some(Shape::Text),
            (_, Expr::List(_)) => Some(Shape::Pair),
            (_, second) => integer(second).map(|_| Shape::Label),
        },
        _ => integer(e).map(|_| Shape::Token),
    }
}

/// `data` ou `val` escritos como literal no bloco: a forma tem de servir ao modelo.
fn check_data(model: Model, key: &str, value: &Expr) -> Option<String> {
    let items = match value {
        Expr::Str(_) | Expr::Interp(_) => return model.accepts(key, Shape::Text).err(),
        Expr::List(items) => items,
        _ => return None,
    };
    let first = literal_shape(items.first()?)?;
    if let Err(e) = model.accepts(key, first) {
        return Some(e);
    }
    let mut found = items.iter().enumerate().filter_map(|(i, it)| Some((i, literal_shape(it)?)));
    found.find(|(_, s)| *s != first).map(|(i, s)| table::mixed_shapes(key, i, first, s))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(código, texto debaixo do caret, mensagem)` de cada diagnóstico.
    fn check(src: &str) -> Vec<(&'static str, String, String)> {
        let toks = ayize_lexer::tokenize(src).unwrap();
        let prog = ayize_parser::Parser::new(toks).parse_script().unwrap();
        let at = |d: &Diagnostic| src[d.span_start.unwrap()..d.span_end.unwrap()].to_string();
        check_train(&prog).into_iter().map(|d| (d.code, at(&d), d.msg)).collect()
    }
    fn codes(src: &str) -> Vec<(&'static str, String)> {
        check(src).into_iter().map(|(c, at, _)| (c, at)).collect()
    }
    fn one(code: &'static str, at: &str) -> Vec<(&'static str, String)> {
        vec![(code, at.to_string())]
    }

    #[test]
    fn chaves_e_literais_verificam_se_sem_saber_o_modelo() {
        let t = |body: &str| codes(&format!("fn f(m, d, b) {{ train m {{ {body} }} }}"));
        assert_eq!(t("data: d, epochs: 2, lr: 0.1, seed: 0, val: d, from: b"), vec![]);
        assert_eq!(t("data: d, steps: b"), vec![]);
        assert_eq!(t("data: d, epohcs: 2"), one("E0581", "epohcs"));
        assert_eq!(t("data: d, epochs: 2, steps: 3"), one("E0581", "steps"));
        assert_eq!(t("epochs: 2"), one("E0533", "train"));
        assert_eq!(t("data: d"), one("E0533", "train"));
        assert_eq!(t("data: d, epochs: 0"), one("E0534", "epochs"));
        assert_eq!(t("data: d, steps: -1"), one("E0534", "steps"));
        assert_eq!(t("data: d, epochs: 2, lr: -0.1"), one("E0534", "lr"));
        assert_eq!(t("data: d, epochs: 2, seed: -1"), one("E0534", "seed"));
        assert_eq!(t("data: d, epochs: 2, from: \"a.st\""), one("E0531", "from"));
        let m = check("fn f(m, d) { train m { data: d, epohcs: 2 } }");
        assert!(m[0].2.contains("did you mean `epochs`?"), "{m:?}");
    }

    #[test]
    fn com_o_modelo_conhecido_verifica_dados_metodo_e_resultado() {
        let t = |body: &str| {
            codes(&format!(
                "import gpt\nimport llama\nfn f(c: Classifier) {{\nlet g = gpt.new(8, 8, 8, 16, 2, 7)\n\
                 let l = llama.new(8, 8, 8, 16, 2, 1, 1, 7)\nlet b = gpt.load(\"x\")?\n{body}\n}}"
            ))
        };
        assert_eq!(t("train g { data: [1, 2], steps: 1, from: b }"), vec![]);
        assert_eq!(t("train g { data: [([1], [2])], steps: 1 }"), vec![]);
        assert_eq!(t("train g { data: [([1], 0)], steps: 1 }"), one("E0531", "data"));
        assert_eq!(t("train c { data: [([1], [2])], steps: 1 }"), one("E0531", "data"));
        assert_eq!(t("train g.classifier(2) { data: [1, 2], steps: 1 }"), one("E0531", "data"));
        assert_eq!(t("train g { data: [1, 2], val: \"abc\", steps: 1 }"), one("E0531", "val"));
        assert_eq!(t("train g { data: [1, ([1], [2])], steps: 1 }"), one("E0531", "data"));
        assert_eq!(t("train l { data: [1, 2], steps: 1, method: gpt.lora(rank: 2) }"), one("E0534", "method"));
        assert_eq!(t("train l { data: [1, 2], steps: 1, from: g }"), one("E0531", "from"));
        assert_eq!(t("let r = train g { data: [1, 2], steps: 1 }\nprint(r.val_loss)"), vec![]);
        assert_eq!(t("let r = train g { data: [1, 2], steps: 1 }\nprint(r.acuracy)"), one("E0541", "print(r.acuracy)"));
    }

    #[test]
    fn nunca_adivinha() {
        // um nome que muda, tapado, de uma closure ou de um módulo que não é o da stdlib
        for src in [
            "import gpt\nfn f(h) { let mut g = gpt.new(1)\ng = h\ntrain g { data: [([1], 0)], steps: 1 } }",
            "import gpt\nfn f(xs) { let g = gpt.new(1)\nfor g in xs { train g { data: [([1], 0)], steps: 1 } } }",
            "import gpt\nfn f() { let g = gpt.new(1)\nlet h = fn(g) => train g { data: [([1], 0)], steps: 1 } }",
            "fn f(gpt) { let g = gpt.new(1)\ntrain g { data: [([1], 0)], steps: 1 } }",
            "struct Gpt { x: int }\nfn f(g: Gpt) { train g { data: [([1], 0)], steps: 1 } }",
            "import gpt\nfn f(d) { let g = gpt.new(1)\ntrain g { data: d, steps: 1 } }",
        ] {
            assert_eq!(codes(src), vec![], "{src}");
        }
    }

    #[test]
    fn finetune_avisa_e_verifica_o_mesmo() {
        let d = codes("fn f(m, d) { let h = fn() => finetune m { data: d, epochs: 0 }\nreturn h }");
        assert_eq!(d, vec![("W0030", "finetune".to_string()), ("E0534", "epochs".to_string())]);
    }
}
