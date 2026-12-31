//! O contrato de modelo (AEP-0069): os contratos builtin, o `TrainConfig`, o que `train`, `infer` e
//! `embed` exigem de um tipo, e o texto dos erros.
//!
//! Vive aqui porque o parser, a análise, o verificador de tipos e a execução têm de concordar: o
//! `ayize check` recusa um modelo pela mesma regra, e com o mesmo texto, que o programa a correr.

use crate::ast::*;
use crate::name::Name;
use crate::stdlib::{stdlib, Sig};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

/// Os contratos que existem sem `import`. Não se conseguia escrever num parâmetro o de um módulo.
const SOURCE: &str = "
contract Trainable { fn train(self, data: dyn, config: TrainConfig) -> TrainResult }
contract Predictor { fn predict(self, input: dyn) -> dyn }
contract Generator { fn generate(self, prompt: list<int>, max_tokens: int, temperature: float, seed: int) -> list<int> }
contract Embedder { fn embed(self, input: dyn) -> list<float> }
contract Persistent {
    fn save(self, path: string) -> Result<(), string>
    fn load(self, path: string) -> Result<(), string>
    fn config(self) -> map<string, dyn>
}
";

/// A anotação de uma função que descreve um caso do `ayize test --model`.
pub const CASE: &str = "model";

/// Os nomes dos contratos builtin, para as listas de tipos conhecidos.
pub const CONTRACTS: &[&str] = &[
    "Trainable",
    "Predictor",
    "Generator",
    "Embedder",
    "Persistent",
];

/// Os contratos builtin.
pub fn contracts() -> &'static [Contract] {
    static ALL: OnceLock<Vec<Contract>> = OnceLock::new();
    ALL.get_or_init(|| {
        let toks = ayize_lexer::tokenize(SOURCE).unwrap_or_default();
        crate::Parser::new(toks)
            .parse_program()
            .map(|p| p.contracts)
            .unwrap_or_default()
    })
}

/// `true` se o programa declara um tipo com este nome, que tapa o builtin.
fn declares(prog: &Program, name: &str) -> bool {
    prog.structs.iter().any(|x| x.name == name)
        || prog.types.iter().any(|x| x.name == name)
        || prog.enums.iter().any(|x| x.name == name)
}

/// O contrato `name` visto do programa: o que ele declara ou, se não tiver nada com esse nome, o builtin.
pub fn find_contract<'a>(prog: &'a Program, name: &str) -> Option<&'a Contract> {
    if let Some(c) = prog.contracts.iter().find(|c| c.name == name) {
        return Some(c);
    }
    if declares(prog, name) {
        return None;
    }
    contracts().iter().find(|c| c.name == name)
}

/// Todos os contratos visíveis no programa.
pub fn visible_contracts(prog: &Program) -> impl Iterator<Item = &Contract> {
    let own = move |n: &str| prog.contracts.iter().any(|c| c.name == n) || declares(prog, n);
    prog.contracts
        .iter()
        .chain(contracts().iter().filter(move |c| !own(&c.name)))
}

/// O que `train`, `infer` e `embed` chamam num modelo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Train,
    Predict,
    Generate,
    Embed,
}

impl Verb {
    pub fn method(self) -> &'static str {
        match self {
            Verb::Train => "train",
            Verb::Predict => "predict",
            Verb::Generate => "generate",
            Verb::Embed => "embed",
        }
    }

    /// O número de argumentos do método, sem o `self`.
    pub fn args(self) -> usize {
        match self {
            Verb::Train => 2,
            Verb::Predict | Verb::Embed => 1,
            Verb::Generate => 4,
        }
    }

    /// Como se escreve o método nas mensagens.
    fn call(self) -> &'static str {
        match self {
            Verb::Train => "`train(data, config)`",
            Verb::Predict => "`predict(input)`",
            Verb::Generate => "`generate(prompt, max_tokens, temperature, seed)`",
            Verb::Embed => "`embed(input)`",
        }
    }
}

/// Porque é que uma das três palavras não serve a um modelo: o código e a mensagem.
pub type Refusal = (&'static str, String);

/// O método que `word` (`train`, `infer` ou `embed`) chama num valor do tipo `ty`.
///
/// `arity` dá o número de argumentos, sem o `self`, do método com um nome, se o tipo o tiver.
/// `declared` é o que o tipo escrito no programa diz (`m: Predictor`), e desfaz a ambiguidade.
/// Decide-se só pelos métodos: nunca se chama um para ver se resulta.
pub fn choose(
    word: &str,
    ty: &str,
    candidates: &[Verb],
    declared: Option<Verb>,
    arity: impl Fn(Verb) -> Option<usize>,
) -> Result<Verb, Refusal> {
    let only = declared.map(|v| [v]);
    let candidates = only.as_ref().map_or(candidates, |v| &v[..]);
    let has: Vec<Verb> = candidates
        .iter()
        .copied()
        .filter(|v| arity(*v) == Some(v.args()))
        .collect();
    match has[..] {
        [v] => Ok(v),
        [] => {
            let wanted = candidates
                .iter()
                .map(|v| v.call())
                .collect::<Vec<_>>()
                .join(" or ");
            let wrong = candidates.iter().find_map(|v| Some((*v, arity(*v)?)));
            let why = match wrong {
                Some((v, n)) => format!(
                    "its `{}` takes {n} argument(s), and the contract is {}",
                    v.method(),
                    v.call()
                ),
                None => format!("it has no {wanted}"),
            };
            Err(("E0543", format!("cannot `{word}` on `{ty}`: {why}")))
        }
        _ => {
            let names = has
                .iter()
                .map(|v| format!("`{}`", v.method()))
                .collect::<Vec<_>>()
                .join(" and ");
            Err((
                "E0630",
                format!(
                    "`{word}` is ambiguous on `{ty}`: it has {names}. Call the method, or declare the type: \
                     `m: Predictor` or `m: Generator`"
                ),
            ))
        }
    }
}

/// O que cada palavra pode chamar.
pub const TRAIN: &[Verb] = &[Verb::Train];
pub const INFER: &[Verb] = &[Verb::Predict, Verb::Generate];
pub const EMBED: &[Verb] = &[Verb::Embed];

// ── Os tipos nativos ──

/// `true` se uma das formas de chamar `sigs` aceita `n` argumentos por posição.
fn takes(sigs: &[Sig], n: usize) -> bool {
    sigs.iter().any(|s| {
        let by_position = || s.params.iter().filter(|p| !p.named_only);
        let required = s
            .params
            .iter()
            .filter(|p| !p.optional && !p.variadic)
            .count();
        let named_required = s.params.iter().any(|p| p.named_only && !p.optional);
        !named_required
            && required <= n
            && (n <= by_position().count() || by_position().any(|p| p.variadic))
    })
}

/// O número de argumentos do método de um tipo da biblioteca: `want` se alguma forma o aceita, senão o
/// da primeira.
pub fn native_arity(ty: &str, method: &str, want: usize) -> Option<usize> {
    let sigs = stdlib().types.get(ty)?.fns.get(method)?;
    if takes(sigs, want) {
        return Some(want);
    }
    sigs.first().map(|s| {
        s.params
            .iter()
            .filter(|p| !p.optional && !p.variadic)
            .count()
    })
}

// ── `TrainConfig` e `TrainResult` ──

/// Os campos obrigatórios e os opcionais (que valem `nil`) de um struct da biblioteca que se pode
/// escrever num programa. `None` para os outros.
pub fn literal_fields(name: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    match name {
        "TrainConfig" => Some((&[], &["steps", "epochs", "lr", "seed", "val"])),
        "TrainResult" => Some((
            &["loss", "first_loss", "final_loss", "steps", "epochs"],
            &["accuracy", "val_loss", "val_accuracy"],
        )),
        "ModelCase" => Some((&["create", "input"], &["data", "config"])),
        _ => None,
    }
}

/// E0556: um campo a mais, ou os que faltam, no literal de um struct da biblioteca.
pub fn check_literal<'a>(
    name: &str,
    written: impl Iterator<Item = &'a str>,
    from_base: bool,
) -> Result<(), String> {
    let Some((required, optional)) = literal_fields(name) else {
        return Ok(());
    };
    let written: Vec<&str> = written.collect();
    if let Some(f) = written
        .iter()
        .find(|f| !required.contains(f) && !optional.contains(f))
    {
        let known = required
            .iter()
            .chain(optional)
            .copied()
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "struct `{name}` has no field `{f}` (fields: {known})"
        ));
    }
    let missing: Vec<&str> = required
        .iter()
        .copied()
        .filter(|f| !written.contains(f))
        .collect();
    if !from_base && !missing.is_empty() {
        return Err(format!(
            "struct `{name}` literal is missing field(s): {}",
            missing.join(", ")
        ));
    }
    Ok(())
}

// ── O tipo declarado do modelo de um `infer` ──

/// Escreve em cada `infer m on x` o método que o tipo declarado de `m` manda chamar.
///
/// PORQUÊ no parser: um valor com `predict` e `generate` leva os dois para dentro de
/// `fn f(m: Predictor)`, e a execução só vê o valor. Quem sabe o que o programa escreveu é a fonte.
pub(crate) fn resolve_infer(prog: &mut Program) {
    let contracts: HashMap<String, Declared> = visible_contracts(prog)
        .map(|c| (c.name.clone(), Declared::of(c)))
        .collect();
    let mut r = Resolver {
        contracts,
        params: Vec::new(),
        names: Vec::new(),
    };
    for f in &mut prog.functions {
        r.function(f, &[]);
    }
    for f in prog.types.iter_mut().flat_map(|t| t.methods.iter_mut()) {
        r.function(f, &[]);
    }
    for b in &mut prog.impl_blocks {
        for f in &mut b.methods {
            r.function(f, &b.type_params);
        }
    }
    for s in &mut prog.loose_stmts {
        r.stmt(&mut s.node);
    }
}

/// Se um tipo declarado garante cada método do `infer`.
#[derive(Clone, Copy, Default)]
struct Declared {
    predict: bool,
    generate: bool,
}

impl Declared {
    fn of(c: &Contract) -> Declared {
        let has = |v: Verb| {
            c.methods
                .iter()
                .any(|m| m.name == v.method() && m.params.len() == v.args() + 1)
        };
        Declared {
            predict: has(Verb::Predict),
            generate: has(Verb::Generate),
        }
    }

    fn verb(self) -> Option<Verb> {
        match (self.predict, self.generate) {
            (true, false) => Some(Verb::Predict),
            (false, true) => Some(Verb::Generate),
            _ => None,
        }
    }
}

struct Resolver {
    contracts: HashMap<String, Declared>,
    /// Os parâmetros de tipo em escopo, com o que os seus contratos garantem.
    params: Vec<(String, Declared)>,
    /// Os nomes locais, do mais antigo para o mais recente.
    names: Vec<(Name, Option<Verb>)>,
}

impl Resolver {
    fn declared(&self, t: Option<&Type>) -> Option<Verb> {
        let Type::Named(n) = t? else { return None };
        let param = self
            .params
            .iter()
            .rev()
            .find(|(p, _)| p == n)
            .map(|(_, d)| d);
        param.or_else(|| self.contracts.get(n))?.verb()
    }

    fn function(&mut self, f: &mut Function, outer: &[TypeParam]) {
        let (n, tps) = (self.names.len(), self.params.len());
        for tp in outer.iter().chain(&f.type_params) {
            let all = tp.bounds.iter().filter_map(|b| self.contracts.get(b));
            let d = all.fold(Declared::default(), |a, b| Declared {
                predict: a.predict || b.predict,
                generate: a.generate || b.generate,
            });
            self.params.push((tp.name.clone(), d));
        }
        for p in &f.params {
            let v = self.declared(p.ty.as_ref());
            self.names.push((p.name, v));
        }
        self.block(Arc::make_mut(&mut f.body));
        self.names.truncate(n);
        self.params.truncate(tps);
    }

    fn hide(&mut self, names: impl IntoIterator<Item = Name>) {
        self.names.extend(names.into_iter().map(|n| (n, None)));
    }

    fn block(&mut self, b: &mut Block) {
        self.block_with(b, Vec::new());
    }

    fn block_with(&mut self, b: &mut Block, names: Vec<Name>) {
        let n = self.names.len();
        self.hide(names);
        for s in &mut b.stmts {
            self.stmt(&mut s.node);
        }
        self.names.truncate(n);
    }

    fn arms(&mut self, arms: &mut [MatchArm]) {
        for a in arms {
            let n = self.names.len();
            self.hide(a.pattern.names());
            a.guard.iter_mut().for_each(|g| self.expr(g));
            self.block(&mut a.body);
            self.names.truncate(n);
        }
    }

    fn stmt(&mut self, s: &mut Stmt) {
        match s {
            Stmt::Let {
                name, ty, value, ..
            } => {
                self.expr(value);
                let v = self.declared(ty.as_ref());
                self.names.push((*name, v));
            }
            Stmt::LetPat { pattern, value, .. } => {
                self.expr(value);
                self.hide(pattern.names());
            }
            Stmt::Assign { value, .. } => self.expr(value),
            Stmt::CompoundAssign { target, value, .. } => self.all([target, value]),
            Stmt::SetField { object, value, .. } => self.all([object, value]),
            Stmt::SetIndex { base, index, value } => self.all([base, index, value]),
            Stmt::Return(e) => self.all(e),
            Stmt::Defer(e) | Stmt::Spawn(e) | Stmt::Expr(e) => self.expr(e),
            Stmt::Break | Stmt::Continue => {}
            Stmt::If {
                cond,
                then_block,
                else_block,
            } => {
                self.expr(cond);
                self.block(then_block);
                else_block.iter_mut().for_each(|b| self.block(b));
            }
            Stmt::IfLet {
                name,
                expr,
                then_block,
                else_block,
            } => {
                self.expr(expr);
                self.block_with(then_block, vec![*name]);
                else_block.iter_mut().for_each(|b| self.block(b));
            }
            Stmt::For { vars, iter, body } => {
                self.expr(iter);
                self.block_with(body, vars.to_vec());
            }
            Stmt::While { cond, body } => {
                self.expr(cond);
                self.block(body);
            }
            Stmt::Loop { body } => self.block(body),
            Stmt::Match { scrutinee, arms } => {
                self.expr(scrutinee);
                self.arms(arms);
            }
            Stmt::Send { chan, value } => self.all([chan, value]),
            Stmt::Select { cases, default } => {
                for c in cases {
                    let names = match &mut c.op {
                        SelectOp::Recv { var, chan } => {
                            self.expr(chan);
                            var.iter().copied().collect()
                        }
                        SelectOp::Send { chan, value } => {
                            self.all([chan, value]);
                            Vec::new()
                        }
                    };
                    self.block_with(&mut c.body, names);
                }
                default.iter_mut().for_each(|b| self.block(b));
            }
        }
    }

    fn all<'e>(&mut self, es: impl IntoIterator<Item = &'e mut Expr>) {
        es.into_iter().for_each(|e| self.expr(e));
    }

    fn expr(&mut self, e: &mut Expr) {
        match e {
            Expr::Infer { model, input, by } => {
                if let Expr::Ident(n, _) = &**model {
                    *by = self
                        .names
                        .iter()
                        .rev()
                        .find(|(m, _)| m == n)
                        .and_then(|(_, v)| *v);
                }
                self.all([&mut **model, &mut **input]);
            }
            Expr::Embed { model, input } => self.all([&mut **model, &mut **input]),
            Expr::Train { model, config, .. } => {
                self.expr(model);
                self.all(config.iter_mut().map(|(_, e)| e));
            }
            Expr::Int(_)
            | Expr::Big(_)
            | Expr::Spelled(..)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Bytes(_)
            | Expr::Bool(_)
            | Expr::Nil
            | Expr::Ident(..)
            | Expr::MakeChan(None) => {}
            Expr::Unary { expr, .. } | Expr::Try { expr } => self.expr(expr),
            Expr::MakeChan(Some(e)) | Expr::Recv(e) | Expr::Go(e) | Expr::Spawn(e) => self.expr(e),
            Expr::Field { base, .. } => self.expr(base),
            Expr::Range { start, end, .. } => self.all([&mut **start, &mut **end]),
            Expr::Binary { left, right, .. } => self.all([&mut **left, &mut **right]),
            Expr::Index { base, index } => self.all([&mut **base, &mut **index]),
            Expr::Call { callee, args } => {
                self.expr(callee);
                for a in args {
                    match a {
                        CallArg::Positional(e) | CallArg::Named(_, e) => self.expr(e),
                    }
                }
            }
            Expr::Lambda {
                params,
                types,
                body,
                def,
            } => {
                let n = self.names.len();
                self.hide(def.iter().map(|d| d.name));
                for (i, p) in params.iter().enumerate() {
                    let ty = types.as_ref().and_then(|t| t.params.get(i)?.as_ref());
                    let v = self.declared(ty);
                    self.names.push((*p, v));
                }
                self.block(Arc::make_mut(body));
                self.names.truncate(n);
            }
            Expr::Slice {
                base, start, end, ..
            } => {
                self.expr(base);
                self.all([start, end].into_iter().flatten().map(|e| &mut **e));
            }
            Expr::MultiIndex { base, items } => {
                self.expr(base);
                for it in items {
                    match it {
                        Subscript::At(e) => self.expr(e),
                        Subscript::Span { start, end, .. } => {
                            self.all([start, end].into_iter().flatten().map(|e| &mut **e))
                        }
                    }
                }
            }
            Expr::List(xs) | Expr::SetLit(xs) | Expr::Tuple(xs) => self.all(xs),
            Expr::ListComp {
                expr,
                pattern,
                iter,
                cond,
                ..
            } => {
                self.expr(iter);
                let n = self.names.len();
                self.hide(pattern.names());
                self.expr(expr);
                self.all(cond.iter_mut().map(|c| &mut **c));
                self.names.truncate(n);
            }
            Expr::Map(kvs) => kvs.iter_mut().for_each(|(k, v)| self.all([k, v])),
            Expr::Interp(parts) => {
                for p in parts {
                    if let InterpPart::Expr(e, _) = p {
                        self.expr(e);
                    }
                }
            }
            Expr::StructLit { base, fields, .. } => {
                self.all(base.iter_mut().map(|b| &mut **b));
                self.all(fields.iter_mut().map(|(_, e)| e));
            }
            Expr::If {
                cond,
                then_block,
                else_block,
            } => {
                self.expr(cond);
                self.block(then_block);
                else_block.iter_mut().for_each(|b| self.block(b));
            }
            Expr::Match { scrutinee, arms } => {
                self.expr(scrutinee);
                self.arms(arms);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_contratos_builtin_leem_se_e_a_aridade_e_a_dos_verbos() {
        let all = contracts();
        assert_eq!(
            all.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            CONTRACTS
        );
        for v in [Verb::Train, Verb::Predict, Verb::Generate, Verb::Embed] {
            let m = all
                .iter()
                .flat_map(|c| &c.methods)
                .find(|m| m.name == v.method())
                .expect("o método do verbo");
            assert_eq!(m.params.len(), v.args() + 1, "{}", m.name);
        }
    }

    /// O `by` de cada `infer`, pela ordem da fonte.
    fn verbs(src: &str) -> Vec<String> {
        let toks = ayize_lexer::tokenize(src).unwrap();
        let prog = crate::Parser::new(toks)
            .with_src(src)
            .parse_script()
            .unwrap();
        let text = format!("{prog:?}");
        text.split("by: ")
            .skip(1)
            .map(|t| t.split([',', ' ', '}']).next().unwrap_or("").to_string())
            .collect()
    }

    #[test]
    fn o_tipo_declarado_escolhe_o_metodo() {
        assert_eq!(
            verbs("fn f(m: Predictor) { return infer m on 1 }"),
            ["Some(Predict)"]
        );
        assert_eq!(
            verbs("fn f(m: Generator) { return infer m on 1 }"),
            ["Some(Generate)"]
        );
        assert_eq!(
            verbs("fn f<T: Predictor>(m: T) { return infer m on 1 }"),
            ["Some(Predict)"]
        );
        assert_eq!(
            verbs("fn f(m) { let p: Predictor = m\n return infer p on 1 }"),
            ["Some(Predict)"]
        );
        // Dentro de um lambda, o nome de fora mantém o tipo.
        assert_eq!(
            verbs("fn f(m: Predictor) { return [1].map(fn(x) => infer m on x) }"),
            ["Some(Predict)"]
        );
        // Sem tipo, ou com um contrato que promete os dois.
        assert_eq!(verbs("fn f(m) { return infer m on 1 }"), ["None"]);
        assert_eq!(
            verbs("fn f<T: Predictor + Generator>(m: T) { return infer m on 1 }"),
            ["None"]
        );
        // Um contrato do programa com um só dos métodos vale o mesmo.
        assert_eq!(verbs("contract P { fn predict(self, x: dyn) -> dyn }\nfn f(m: P) { return infer m on 1 }"), ["Some(Predict)"]);
    }

    #[test]
    fn um_nome_local_tapa_o_declarado() {
        assert_eq!(
            verbs("fn f(m: Predictor) { let m = 1\n return infer m on 1 }"),
            ["None"]
        );
        assert_eq!(
            verbs("fn f(m: Predictor) { for m in [1] { infer m on 1 }\n return infer m on 1 }"),
            ["None", "Some(Predict)"]
        );
        assert_eq!(
            verbs("struct Predictor { a: int }\nfn f(m: Predictor) { return infer m on 1 }"),
            ["None"]
        );
    }

    #[test]
    fn os_metodos_nativos_contam_se_por_posicao() {
        assert_eq!(native_arity("Classifier", "predict", 1), Some(1));
        assert_eq!(native_arity("Gpt", "generate", 4), Some(4));
        assert_eq!(native_arity("Llama", "generate", 4), Some(4));
        assert_eq!(native_arity("Classifier", "generate", 4), None);
    }
}
