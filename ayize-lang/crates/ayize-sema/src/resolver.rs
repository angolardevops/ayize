//! Resolução de nomes com pilha de escopos + avisos de variáveis não usadas.
//!
//! Fase 2 do plano de spans: cada símbolo guarda o span da sua DECLARAÇÃO e cada
//! uso passa o span do sítio de USO — os diagnósticos apontam ao identificador
//! exacto (E0425 no uso; E0431/E0434/W0001/W0009 na declaração). O E0425 traz
//! ainda uma sugestão "did you mean" calculada sobre os escopos visíveis.

use crate::diag::Diagnostic;
use ayize_lexer::Span;
use ayize_parser::similar::damerau_levenshtein;
use ayize_parser::ast::{Block, Expr, Function, LambdaTypes, LocalFn, Pattern, Program, SelectOp, Spanned, Stmt};
use ayize_parser::name::Name;
use std::collections::{HashMap, HashSet};

/// Funções nativas embutidas (implementadas no interpretador) — conhecidas pela
/// análise para não serem reportadas como "fora de scope".
const BUILTINS: &[&str] = &[
    "print",
    "Ok",
    "Err",
    "is_ok",
    "is_err",
    "unwrap_or",
    "assert",
    "assert_eq",
    "assert_ne",
    "assert_err",
    "assert_close",
    "len",
    "str",
    "bytes",
    "from_bytes",
    "close",
    "recv_ok",
    // Reflexão: registado em define_program_into; sema deve conhecê-lo.
    "reflect",
    "__reflect__",
];

/// Categoria de um símbolo declarado num escopo. Distingue parâmetros de funções
/// (que, à imagem do Go, PODEM ficar por usar sem erro) de ligações locais (`let`,
/// variáveis de `for`/`match`, etc.) cujo não-uso é um ERRO de compilação.
#[derive(Clone, Copy, PartialEq)]
enum SymKind {
    /// Parâmetro de função/método/lambda — não-uso é tolerado (aviso, nunca erro).
    Param,
    /// Ligação local (`let`, `for`, `match`, `if let`, comprehension, `select`) —
    /// não-uso é um erro E0431 (estilo Go).
    Local,
    /// Nome global (builtin, função, import, variante de enum) — descartado sem
    /// reportar; o não-uso de imports é tratado à parte no driver (E0432).
    Global,
}

struct Sym {
    used: bool,
    kind: SymKind,
    /// Declarado com `mut` (`let mut x = ...`)? Só relevante para `Local`.
    mutable: bool,
    /// Alguma vez foi alvo de uma re-atribuição (`x = ...`, ou compound `x += ...`
    /// que desugara para `x = x + ...`)? Usado pelo W0009 (`mut` desnecessário).
    reassigned: bool,
    /// Nasceu de um `let` (e não de `for`/`match`/`if let`/`select`/tuple-destructuring,
    /// onde a gramática não admite `mut`)? Só ligações `let` podem disparar o E0434
    /// (re-atribuição sem `mut`) — as outras não têm forma de acrescentar o `mut`.
    let_binding: bool,
    /// O E0434 desta ligação já foi emitido? (um erro por ligação, não por atribuição)
    immut_reported: bool,
    /// É uma `fn` local.
    function: bool,
    /// Span (bytes) do sítio da DECLARAÇÃO — o alvo dos diagnósticos E0431/W0001/
    /// W0009/E0434. `0..0` quando não há posição (builtins, AST sintética).
    decl_span: Span,
}

/// Os campos de cada struct (e `type` de registo), por ordem de declaração.
pub(crate) fn struct_fields(prog: &Program) -> HashMap<String, Vec<String>> {
    let names = |fs: &[ayize_parser::ast::Field]| fs.iter().map(|f| f.name.to_string()).collect();
    let structs = prog.structs.iter().map(|s| (s.name.clone(), names(&s.fields)));
    structs.chain(prog.types.iter().map(|t| (t.name.clone(), names(&t.fields)))).collect()
}

#[derive(Default)]
pub struct Resolver {
    scopes: Vec<HashMap<String, Sym>>,
    /// Profundidade de ciclos a envolver o statement atual (para validar break/continue).
    loop_depth: usize,
    /// Statements-expressão cujo valor É usado: a cauda de cada ramo de um `if`-expressão
    /// e de cada braço de um `match`-expressão (o valor do bloco é o da sua última
    /// expressão). Identidade por endereço — só para comparação, nunca desreferenciado.
    /// Todos os outros `Stmt::Expr` descartam o valor (ver [`is_effect_free`], E0433).
    value_tails: HashSet<*const Spanned<Stmt>>,
    /// Os campos de cada struct do programa, para os padrões.
    structs: HashMap<String, Vec<String>>,
    /// O nome do `let` cujo valor, um lambda, se está a resolver.
    defining: Option<String>,
    /// O statement corrente.
    at: Span,
    pub diags: Vec<Diagnostic>,
}

impl Resolver {
    pub fn new() -> Self {
        Self::default()
    }

    fn begin(&mut self) {
        self.scopes.push(HashMap::new());
    }

    fn end(&mut self) {
        let scope = self.scopes.pop().expect("escopo desbalanceado");
        // Ordena por posição de declaração (e nome como desempate) para que os
        // diagnósticos saiam por ordem de fonte — determinismo, não ordem de hash.
        let mut syms: Vec<(String, Sym)> = scope.into_iter().collect();
        syms.sort_by(|(na, sa), (nb, sb)| {
            (sa.decl_span.start, na.as_str()).cmp(&(sb.decl_span.start, nb.as_str()))
        });
        for (name, sym) in syms {
            // W0009 — `mut` desnecessário: uma ligação local declarada `mut` que
            // NUNCA foi re-atribuída. Em Ayize a mutação de contentores
            // (`lista.push(..)`) passa por `Rc<RefCell>` e NÃO exige `mut` — só a
            // re-atribuição da ligação (`x = ..`, ou compound `x += ..`) o exige.
            // Avisa mesmo que a variável esteja `used` (o `_`-prefixo silencia).
            if sym.kind == SymKind::Local
                && sym.mutable
                && !sym.reassigned
                && !name.starts_with('_')
            {
                self.diags.push(Diagnostic::warn_span(
                    "W0009",
                    format!("variable `{name}` is declared `mut` but never reassigned (use `let`)"),
                    &sym.decl_span,
                ));
            }
            if sym.used || name.starts_with('_') {
                continue; // usado, ou intencionalmente não usado (`_`).
            }
            match sym.kind {
                SymKind::Local => self.diags.push(Diagnostic::error_span(
                    "E0431",
                    format!(
                        "{} `{name}` is never used (prefix with `_` if intentional)",
                        if sym.function { "function" } else { "variable" }
                    ),
                    &sym.decl_span,
                )),
                // Parâmetro não usado → apenas aviso (Go permite-o; não bloqueia).
                SymKind::Param => self.diags.push(Diagnostic::warn_span(
                    "W0001",
                    format!("parameter `{name}` is never used (prefix with `_` if intentional)"),
                    &sym.decl_span,
                )),
                // Globais (builtins, funções, imports, variantes) não são reportados aqui.
                SymKind::Global => {}
            }
        }
    }

    /// Declara um nome no escopo actual com uma categoria explícita e o span da
    /// declaração (`0..0` quando não há posição — builtins, AST sintética).
    fn declare_kind(&mut self, name: &str, kind: SymKind, decl_span: Span) {
        self.scopes.last_mut().expect("sem escopo").insert(
            name.to_string(),
            Sym {
                used: false,
                kind,
                mutable: false,
                reassigned: false,
                let_binding: false,
                immut_reported: false,
                function: false,
                decl_span,
            },
        );
    }

    /// Declara uma ligação LOCAL (`let`/`for`/`match`/…): não-uso é erro E0431.
    fn declare(&mut self, name: &str, decl_span: Span) {
        self.declare_kind(name, SymKind::Local, decl_span);
    }

    /// Declara uma ligação LOCAL `let` registando se foi declarada `mut` (para o
    /// W0009). Re-`let` no mesmo escopo substitui a entrada (o shadowing é tratado
    /// pelo W0004 noutro sítio).
    fn declare_local_mut(&mut self, name: &str, mutable: bool, decl_span: Span) {
        self.scopes.last_mut().expect("sem escopo").insert(
            name.to_string(),
            Sym {
                used: false,
                kind: SymKind::Local,
                mutable,
                reassigned: false,
                let_binding: true,
                immut_reported: false,
                function: false,
                decl_span,
            },
        );
    }

    /// Marca o nome como re-atribuído (alvo de um `x = ..`) no escopo onde está
    /// visível — informa o W0009 que o `mut` é, de facto, necessário — e emite o
    /// ERRO E0434 se a ligação nasceu de um `let` SEM `mut` (até à v0.4 era o aviso
    /// W0017 e a atribuição corria; "enforce it or delete it"). O erro aponta ao
    /// sítio da DECLARAÇÃO (onde falta o `mut`) e sai UMA vez por ligação, mesmo com
    /// várias re-atribuições: várias cópias do mesmo caret não ajudam ninguém. Não
    /// dispara para variáveis de `for` (frescas a cada iteração), padrões de
    /// `match`/`if let`/`select`, nem parâmetros — a gramática não admite `mut`
    /// nesses sítios. Mutação ATRAVÉS da ligação (`p.x = ..`, `xs[0] = ..`) é
    /// SetField/SetIndex e não passa aqui.
    fn mark_reassigned(&mut self, name: &str) {
        let mut immutable_let: Option<(Span, bool)> = None;
        for scope in self.scopes.iter_mut().rev() {
            if let Some(sym) = scope.get_mut(name) {
                sym.reassigned = true;
                if sym.kind == SymKind::Local && sym.let_binding && !sym.mutable && !sym.immut_reported {
                    sym.immut_reported = true;
                    immutable_let = Some((sym.decl_span.clone(), sym.function));
                }
                break;
            }
        }
        if let Some((decl_span, true)) = immutable_let {
            let msg = format!("cannot assign to the function `{name}`");
            let hint = format!("use `let mut {name} = fn(...) ...` for a function that changes");
            self.diags.push(Diagnostic::error_span("E0434", msg, &decl_span).with_hint(hint));
        } else if let Some((decl_span, false)) = immutable_let {
            self.diags.push(
                Diagnostic::error_span(
                    "E0434",
                    format!("cannot assign to immutable binding `{name}`"),
                    &decl_span,
                )
                .with_hint(format!(
                    "declare it with `let mut {name}`; containers still mutate without `mut` \
                     (`xs.push(..)`, `xs[0] = ..`, `p.x = ..`)"
                )),
            );
        }
    }

    /// Declara as ligações de um padrão e verifica a forma dele. Os padrões ainda não carregam spans
    /// próprios: usa-se o do statement que os contém.
    fn declare_pattern(&mut self, pat: &Pattern, decl_span: &Span) {
        self.check_pattern(pat, decl_span);
        let mut seen = HashSet::new();
        for n in pat.names() {
            if !seen.insert(n) && !n.starts_with('_') {
                self.pattern_error("E0625", format!("name `{n}` is bound more than once in the same pattern"), decl_span);
            }
            self.declare(&n, decl_span.clone());
        }
        // Um nome que falta numa alternativa já é E0625: que o uso dele não dê também E0425.
        if let Pattern::Or(ps) = pat {
            for n in ps.iter().flat_map(Pattern::names).filter(|n| !seen.contains(n)).collect::<HashSet<_>>() {
                self.declare_kind(&n, SymKind::Global, decl_span.clone());
            }
        }
    }

    fn pattern_error(&mut self, code: &'static str, msg: String, span: &Span) {
        self.diags.push(Diagnostic::error_span(code, msg, span));
    }

    /// As alternativas de `|` ligam os mesmos nomes (E0625); um struct tem os campos que o padrão pede, e
    /// os que ele não menciona só se omitem com `..` (E0541).
    fn check_pattern(&mut self, pat: &Pattern, span: &Span) {
        match pat {
            Pattern::Ctor(_, ps) | Pattern::Tuple(ps) => ps.iter().for_each(|p| self.check_pattern(p, span)),
            Pattern::List { before, after, .. } => before.iter().chain(after).for_each(|p| self.check_pattern(p, span)),
            Pattern::Or(ps) => {
                let sorted = |p: &Pattern| {
                    let mut ns = p.names();
                    ns.sort();
                    ns
                };
                let first = ps.first().map(sorted).unwrap_or_default();
                if let Some(p) = ps.iter().find(|p| sorted(p) != first) {
                    let msg = format!("the alternatives of `{pat}` must bind the same names (`{}` and `{p}` do not)", ps[0]);
                    self.pattern_error("E0625", msg, span);
                }
                ps.iter().for_each(|p| self.check_pattern(p, span));
            }
            Pattern::Struct { name, fields, rest } => {
                fields.iter().for_each(|(_, p)| self.check_pattern(p, span));
                let mut seen = HashSet::new();
                if let Some((f, _)) = fields.iter().find(|(f, _)| !seen.insert(f)) {
                    self.pattern_error("E0625", format!("field `{f}` appears more than once in the same pattern"), span);
                }
                let Some(known) = self.structs.get(name).cloned() else { return };
                for (f, _) in fields.iter().filter(|(f, _)| !known.contains(f)) {
                    let msg = format!("struct `{name}` has no field `{f}` (fields: {})", known.join(", "));
                    self.pattern_error("E0541", msg, span);
                }
                let missing: Vec<&str> =
                    known.iter().filter(|k| !fields.iter().any(|(f, _)| f == *k)).map(String::as_str).collect();
                if !rest && !missing.is_empty() {
                    let msg = format!("this `{name}` pattern does not mention: {} (add `..` to ignore the other fields)", missing.join(", "));
                    self.pattern_error("E0541", msg, span);
                }
            }
            _ => {}
        }
    }

    /// Um padrão fora de um `match` tem de casar sempre (E0624).
    fn declare_irrefutable(&mut self, pat: &Pattern, span: &Span) {
        if !pat.irrefutable() {
            self.pattern_error("E0624", format!("the pattern `{pat}` may not match; use `match`"), span);
        }
        self.declare_pattern(pat, span);
    }

    /// Marca um USO de `name` visto em `use_span`. Um nome fora de scope emite
    /// E0425 no sítio do uso, com sugestão "did you mean" quando houver um
    /// candidato próximo nos escopos visíveis.
    fn use_name(&mut self, name: &str, use_span: &Span) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(sym) = scope.get_mut(name) {
                sym.used = true;
                return;
            }
        }
        let mut d = Diagnostic::error_span(
            "E0425",
            format!("name `{name}` is not in scope"),
            use_span,
        );
        if self.defining.as_deref() == Some(name) {
            d = d.with_hint(format!("for a function that calls itself, write `fn {name}(...)` instead of `let`"));
        } else if let Some(cand) = self.suggest_similar(name) {
            d = d.with_hint(format!("did you mean `{cand}`?"));
        }
        self.diags.push(d);
    }

    /// O candidato mais parecido com `missing` entre TODOS os escopos visíveis,
    /// por distância de Damerau-Levenshtein. Limiar: `max(1, len/3)`; a
    /// distância 1 exige candidatos com ≥ 2 caracteres (senão `x`→`y` sugeria
    /// qualquer coisa). Ignora nomes `_`-prefixados e `__reflect__`. Desempate
    /// DETERMINISTA: (distância, escopo mais interno primeiro, alfabético) —
    /// independente da ordem de iteração do HashMap.
    fn suggest_similar(&self, missing: &str) -> Option<String> {
        let threshold = std::cmp::max(1, missing.chars().count() / 3);
        let mut best: Option<(usize, usize, String)> = None;
        for (depth, scope) in self.scopes.iter().rev().enumerate() {
            for name in scope.keys() {
                if name.starts_with('_') || name == "__reflect__" || name == missing {
                    continue;
                }
                let dist = damerau_levenshtein(missing, name);
                if dist == 0 || dist > threshold {
                    continue;
                }
                if dist == 1 && name.chars().count() < 2 {
                    continue;
                }
                let cand = (dist, depth, name.clone());
                match &best {
                    Some(b) if *b <= cand => {}
                    _ => best = Some(cand),
                }
            }
        }
        best.map(|(_, _, name)| name)
    }

    /// Resolve um programa inteiro: declara os nomes das funções no escopo global
    /// (para as chamadas entre funções resolverem) e depois resolve cada corpo —
    /// incluindo os corpos dos métodos de cada `type` (com `self` em escopo).
    pub fn resolve_program(&mut self, prog: &Program) {
        self.structs = struct_fields(prog);
        self.begin(); // escopo global
        for &builtin in BUILTINS {
            self.declare_kind(builtin, SymKind::Global, 0..0); // funções nativas embutidas
        }
        for &conversion in ayize_parser::num::CONVERSIONS {
            self.declare_kind(conversion, SymKind::Global, 0..0); // `u8(x)`, `int(x)`
        }
        for imp in &prog.imports {
            // `import log` põe `log` (ou o alias `as`) em scope. O não-uso de imports
            // é tratado no driver (E0432), não aqui — por isso é Global.
            self.declare_kind(&imp.binding, SymKind::Global, imp.span.clone());
        }
        for f in &prog.functions {
            self.declare_kind(&f.name, SymKind::Global, f.name_span.clone());
        }
        // Nomes de tipos (type, enum, struct, model, graph, dataset, checkpoint) —
        // usáveis como construtores ou como valores com campos (MyType { ... }, GPT.layers).
        for t  in &prog.types       { self.declare_kind(&t.name, SymKind::Global, t.name_span.clone()); }
        for s  in &prog.structs     { self.declare_kind(&s.name, SymKind::Global, s.name_span.clone()); }
        for mdl in &prog.models     { self.declare_kind(&mdl.name, SymKind::Global, 0..0); }
        for g  in &prog.graphs      { self.declare_kind(&g.name, SymKind::Global, 0..0); }
        for ds in &prog.datasets    { self.declare_kind(&ds.name, SymKind::Global, 0..0); }
        for ck in &prog.checkpoints { self.declare_kind(&ck.name, SymKind::Global, 0..0); }
        // Builtin de reflexão exposto pela linguagem
        self.declare_kind("__reflect__", SymKind::Global, 0..0);
        // O nome de um `enum` é um valor (`json.parse(s, Forma)`), salvo se uma variante
        // ou um struct tiver o mesmo nome (esses ganham; o runtime faz o mesmo).
        let variants = prog.enums.iter().flat_map(|e| e.variants.iter().map(|v| &v.name));
        let types = prog.structs.iter().map(|s| &s.name).chain(prog.types.iter().map(|t| &t.name));
        let shadowing: HashSet<&String> = variants.chain(types).collect();
        for e in &prog.enums {
            if !shadowing.contains(&e.name) {
                self.declare_kind(&e.name, SymKind::Global, e.name_span.clone());
            }
        }
        // Variantes de `enum` (`Circle`, `Empty`) — construtores/valores globais.
        for e in &prog.enums {
            for v in &e.variants {
                self.declare_kind(&v.name, SymKind::Global, 0..0);
            }
        }
        for f in &prog.functions {
            self.resolve_fn_body(f);
        }
        // métodos de cada tipo: resolvidos com os seus parâmetros (inclui `self`).
        for t in &prog.types {
            for m in &t.methods {
                self.resolve_fn_body(m);
            }
        }
        // v0.3: métodos de impl blocks
        for blk in &prog.impl_blocks {
            for m in &blk.methods {
                self.resolve_fn_body(m);
            }
        }
        // v0.3: expressões nos campos de model/dataset/checkpoint
        for mdl in &prog.models {
            for (_, expr) in &mdl.fields { self.resolve_expr(expr); }
        }
        for ds in &prog.datasets {
            for (_, expr) in &ds.fields { self.resolve_expr(expr); }
        }
        for ckpt in &prog.checkpoints {
            for (_, expr) in &ckpt.fields { self.resolve_expr(expr); }
        }
        // O escopo global é descartado SEM avisar: nomes de funções são API
        // (entry points), não "variáveis não usadas".
        self.scopes.pop();
    }

    /// Resolve o corpo de uma função/método num novo escopo com os seus parâmetros.
    fn resolve_fn_body(&mut self, f: &Function) {
        self.begin();
        for p in &f.params {
            // params: não-uso é só aviso (Go); o W0001 aponta ao nome do parâmetro.
            self.declare_kind(&p.name, SymKind::Param, p.name_span.clone());
        }
        for s in &*f.body {
            self.resolve_stmt(s);
        }
        self.end();
    }

    /// Resolve o corpo de uma função (ponto de entrada).
    pub fn resolve_block(&mut self, block: &Block) {
        self.begin();
        for stmt in block {
            self.resolve_stmt(stmt);
        }
        self.end();
    }

    fn resolve_stmt(&mut self, stmt: &Spanned<Stmt>) {
        let span = &stmt.span;
        self.at = span.clone();
        match &stmt.node {
            // Uma `fn` local vê-se a si própria; chamar-se não conta como uso.
            Stmt::Let { name, name_span, value: Expr::Lambda { params, types, body, def: Some(def) }, .. } => {
                self.declare_local_mut(name, false, name_span.clone());
                self.function_sym(name, |s| s.function = true);
                self.resolve_lambda(params, types.as_deref(), body, Some(def));
                self.function_sym(name, |s| s.used = false);
            }
            Stmt::Let {
                name,
                name_span,
                value,
                mutable,
                ..
            } => {
                // o valor é resolvido ANTES de declarar (apanha `let y = y`)
                let outer = std::mem::take(&mut self.defining);
                self.defining = matches!(value, Expr::Lambda { .. }).then(|| name.to_string());
                self.resolve_expr(value);
                self.defining = outer;
                self.declare_local_mut(name, *mutable, name_span.clone());
            }
            Stmt::LetPat { pattern, value, .. } => {
                self.resolve_expr(value); // resolve o valor antes de declarar os nomes
                self.declare_irrefutable(pattern, span);
            }
            Stmt::Assign { name, value } => {
                self.resolve_expr(value);
                // atribuir a um nome conta como usá-lo (tem de existir); o alvo
                // não tem span próprio na AST — reporta-se no span do statement.
                self.use_name(name, span);
                self.mark_reassigned(name); // re-atribuição → o `mut` é necessário (W0009/E0434)
            }
            Stmt::SetField { object, value, .. } => {
                self.resolve_expr(object); // o campo não é um nome livre; o objecto é que tem de existir
                self.resolve_expr(value);
            }
            Stmt::SetIndex { base, index, value } => {
                self.resolve_expr(base);
                self.resolve_expr(index);
                self.resolve_expr(value);
            }
            Stmt::CompoundAssign { target, value, .. } => {
                // O alvo é lido E escrito. Um nome-alvo conta como uso + re-atribuição
                // (precisa de `mut` — W0009); um lugar composto resolve-se como expressão.
                self.resolve_expr(value);
                match target {
                    Expr::Ident(name, _) => {
                        self.use_name(name, span);
                        self.mark_reassigned(name);
                    }
                    _ => self.resolve_expr(target),
                }
            }
            Stmt::Return(Some(e)) => self.resolve_expr(e),
            Stmt::Return(None) => {}
            Stmt::If {
                cond,
                then_block,
                else_block,
            } => {
                self.resolve_expr(cond);
                self.resolve_block(then_block);
                if let Some(eb) = else_block {
                    self.resolve_block(eb);
                }
            }
            Stmt::IfLet {
                name,
                expr,
                then_block,
                else_block,
            } => {
                self.resolve_expr(expr);
                // o nome ligado pelo `if let` só existe no then-block.
                self.begin();
                self.declare(name, span.clone());
                for s in then_block {
                    self.resolve_stmt(s);
                }
                self.end();
                if let Some(eb) = else_block {
                    self.resolve_block(eb);
                }
            }
            Stmt::For { vars, iter, body } => {
                self.resolve_expr(iter);
                self.begin();
                for v in vars {
                    self.declare(v, span.clone());
                }
                self.loop_depth += 1;
                for s in body {
                    self.resolve_stmt(s);
                }
                self.loop_depth -= 1;
                self.end();
            }
            Stmt::Match { scrutinee, arms } => {
                self.resolve_expr(scrutinee);
                for arm in arms {
                    self.begin();
                    self.declare_pattern(&arm.pattern, span);
                    arm.guard.iter().for_each(|g| self.resolve_expr(g));
                    for s in &arm.body {
                        self.resolve_stmt(s);
                    }
                    self.end();
                }
            }
            Stmt::While { cond, body } => {
                self.resolve_expr(cond);
                self.loop_depth += 1;
                self.resolve_block(body);
                self.loop_depth -= 1;
            }
            Stmt::Loop { body } => {
                self.loop_depth += 1;
                self.resolve_block(body);
                self.loop_depth -= 1;
            }
            Stmt::Break | Stmt::Continue => {
                if self.loop_depth == 0 {
                    let kw = if matches!(stmt.node, Stmt::Break) {
                        "break"
                    } else {
                        "continue"
                    };
                    self.diags.push(Diagnostic::error_span(
                        "E0451",
                        format!("`{kw}` can only be used inside a loop (`for`/`while`/`loop`)"),
                        span,
                    ));
                }
            }
            Stmt::Defer(e) | Stmt::Spawn(e) => self.resolve_expr(e),
            Stmt::Send { chan, value } => {
                self.resolve_expr(chan);
                self.resolve_expr(value);
            }
            Stmt::Select { cases, default } => {
                for c in cases {
                    self.begin();
                    match &c.op {
                        SelectOp::Recv { var, chan } => {
                            self.resolve_expr(chan);
                            if let Some(v) = var {
                                self.declare(v, span.clone());
                            }
                        }
                        SelectOp::Send { chan, value } => {
                            self.resolve_expr(chan);
                            self.resolve_expr(value);
                        }
                    }
                    for s in &c.body {
                        self.resolve_stmt(s);
                    }
                    self.end();
                }
                if let Some(b) = default {
                    self.begin();
                    for s in b {
                        self.resolve_stmt(s);
                    }
                    self.end();
                }
            }
            Stmt::Expr(e) => {
                // E0433 — valor calculado e descartado (estilo Go: `x * 2 is not used`).
                // O caso que isto apanha: `fn f(x) { x * 2 }`. Sem `->`, uma função não devolve a última
                // expressão, e esta devolvia `nil` em silêncio. (Onde se espera um valor, o parser já fez dela
                // um `return`: AEP-0056.) Só expressões SEM efeitos: uma chamada, `<-`, `|>`, `&&`/`||` ou `?`
                // podem estar lá pelos efeitos e nunca disparam.
                if is_effect_free(e) && !self.value_tails.contains(&(stmt as *const _)) {
                    self.diags.push(
                        Diagnostic::error_span(
                            "E0433",
                            "expression value is computed but never used",
                            span,
                        )
                        .with_hint(
                            "write `return <expr>`, bind it with `let`, or declare the return type: \
                             a function with `-> int` returns its last expression",
                        ),
                    );
                }
                self.resolve_expr(e)
            }
        }
    }

    /// Marca a cauda de um bloco cujo valor é usado (ramo de `if`/braço de `match`
    /// em posição de expressão) — ver `value_tails`. Espelha o
    /// interpretador: um `if`/`match`-STATEMENT na cauda também produz o valor do ramo
    /// escolhido (é assim que fica um `else if`), por isso desce aos ramos dele.
    fn mark_value_tail(&mut self, block: &Block) {
        let Some(last) = block.last() else { return };
        match &last.node {
            Stmt::Expr(_) => {
                self.value_tails.insert(last as *const _);
            }
            Stmt::If { then_block, else_block, .. } | Stmt::IfLet { then_block, else_block, .. } => {
                self.mark_value_tail(then_block);
                if let Some(eb) = else_block {
                    self.mark_value_tail(eb);
                }
            }
            Stmt::Match { arms, .. } => {
                for arm in arms {
                    self.mark_value_tail(&arm.body);
                }
            }
            _ => {}
        }
    }

    /// Muda o símbolo da `fn` local acabada de declarar.
    fn function_sym(&mut self, name: &str, f: impl FnOnce(&mut Sym)) {
        if let Some(s) = self.scopes.last_mut().and_then(|s| s.get_mut(name)) {
            f(s);
        }
    }

    fn resolve_lambda(&mut self, params: &[Name], types: Option<&LambdaTypes>, body: &Block, def: Option<&LocalFn>) {
        let at = self.at.clone();
        if let Some(d) = crate::returns::check_lambda(types.and_then(|t| t.ret.as_ref()), body, def, &at) {
            self.diags.push(d);
        }
        self.begin();
        for (i, p) in params.iter().enumerate() {
            // A AST só guarda o span dos parâmetros de uma `fn` local; os de um lambda ficam sem posição.
            let span = def.and_then(|d| d.params.get(i).cloned()).unwrap_or(0..0);
            self.declare_kind(p, SymKind::Param, span);
        }
        for s in body.iter() {
            self.resolve_stmt(s);
        }
        self.end();
        self.at = at;
    }

    fn resolve_expr(&mut self, e: &Expr) {
        match e {
            Expr::Ident(n, span) => self.use_name(n, span),
            Expr::Unary { expr, .. } => self.resolve_expr(expr),
            Expr::Binary { left, right, .. } => {
                self.resolve_expr(left);
                self.resolve_expr(right);
            }
            Expr::Range { start, end, .. } => {
                self.resolve_expr(start);
                self.resolve_expr(end);
            }
            Expr::Call { callee, args } => {
                self.resolve_expr(callee);
                for a in args {
                    self.resolve_expr(a.expr());
                }
            }
            // Lambda: novo escopo com os parâmetros; o corpo vê o exterior (captura).
            Expr::Lambda { params, types, body, def } => {
                self.resolve_lambda(params, types.as_deref(), body, def.as_deref())
            }
            Expr::Index { base, index } => {
                self.resolve_expr(base);
                self.resolve_expr(index);
            }
            Expr::Slice { base, start, end, .. } => {
                self.resolve_expr(base);
                for e in [start, end].into_iter().flatten() {
                    self.resolve_expr(e);
                }
            }
            Expr::MultiIndex { base, items } => {
                self.resolve_expr(base);
                for e in items.iter().flat_map(|s| s.exprs()) {
                    self.resolve_expr(e);
                }
            }
            Expr::List(items) | Expr::Tuple(items) | Expr::SetLit(items) => {
                for it in items {
                    self.resolve_expr(it);
                }
            }
            // Comprehension: `iter` resolve-se no escopo exterior; depois um novo escopo
            // com `var` ligado, onde `cond` e `expr` se resolvem.
            Expr::ListComp { expr, pattern, iter, cond, .. } => {
                self.resolve_expr(iter);
                self.begin();
                self.declare_irrefutable(pattern, &(0..0));
                if let Some(c) = cond {
                    self.resolve_expr(c);
                }
                self.resolve_expr(expr);
                self.end();
            }
            Expr::Map(pairs) => {
                for (k, v) in pairs {
                    self.resolve_expr(k);
                    self.resolve_expr(v);
                }
            }
            Expr::Interp(parts) => {
                for p in parts {
                    if let ayize_parser::ast::InterpPart::Expr(e, _) = p {
                        self.resolve_expr(e);
                    }
                }
            }
            Expr::Field { base, .. } => self.resolve_expr(base),
            Expr::Try { expr } => self.resolve_expr(expr),
            Expr::Recv(e) => self.resolve_expr(e),
            Expr::Go(e) | Expr::Spawn(e) => self.resolve_expr(e),
            Expr::Train { model, config, .. } => {
                self.resolve_expr(model);
                for (_, e) in config { self.resolve_expr(e); }
            }
            Expr::Infer { model, input, .. } | Expr::Embed { model, input } => {
                self.resolve_expr(model);
                self.resolve_expr(input);
            }
            Expr::MakeChan(cap) => {
                if let Some(c) = cap {
                    self.resolve_expr(c);
                }
            }
            Expr::If { cond, then_block, else_block } => {
                self.resolve_expr(cond);
                self.mark_value_tail(then_block);
                self.resolve_block(then_block);
                if let Some(eb) = else_block {
                    self.mark_value_tail(eb);
                    self.resolve_block(eb);
                }
            }
            Expr::Match { scrutinee, arms } => {
                self.resolve_expr(scrutinee);
                for arm in arms {
                    self.mark_value_tail(&arm.body);
                    self.begin();
                    self.declare_pattern(&arm.pattern, &(0..0));
                    arm.guard.iter().for_each(|g| self.resolve_expr(g));
                    for s in &arm.body {
                        self.resolve_stmt(s);
                    }
                    self.end();
                }
            }
            Expr::StructLit { base, fields, .. } => {
                base.iter().for_each(|b| self.resolve_expr(b));
                // o nome do tipo não é um valor; só resolvemos os valores dos campos.
                for (_, v) in fields {
                    self.resolve_expr(v);
                }
            }
            // literais: nada a resolver
            Expr::Int(_) | Expr::Big(_) | Expr::Spelled(..) | Expr::Float(_) | Expr::Str(_) | Expr::Bytes(_) | Expr::Bool(_) | Expr::Nil => {}
        }
    }
}

/// Uma expressão cujo ÚNICO propósito é o seu valor — descartá-la é sempre um engano
/// (E0433). Conservador de propósito: só os nós de topo que não podem ter efeitos
/// observáveis pelos quais alguém os escreveria como statement. Ficam de FORA as
/// chamadas, `<- c`, `spawn go`, `train`/`infer`/…, o `|>` (chama funções), o `&&`/`||`
/// (idioma `ok || falha()`), o `?` (propaga) e a comprehension (o corpo pode chamar).
fn is_effect_free(e: &Expr) -> bool {
    use ayize_parser::ast::BinOp;
    match e {
        Expr::Int(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Bytes(_)
        | Expr::Bool(_)
        | Expr::Nil
        | Expr::Ident(..)
        | Expr::Unary { .. }
        | Expr::Range { .. }
        | Expr::Lambda { .. }
        | Expr::Index { .. }
        | Expr::Slice { .. }
        | Expr::MultiIndex { .. }
        | Expr::Field { .. }
        | Expr::List(_)
        | Expr::SetLit(_)
        | Expr::Tuple(_)
        | Expr::Map(_)
        | Expr::Interp(_)
        | Expr::StructLit { .. } => true,
        Expr::Binary { op, .. } => !matches!(op, BinOp::Pipe | BinOp::And | BinOp::Or),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ayize_parser::Parser;

    /// Resolve `src` e devolve os diagnósticos.
    fn diags(src: &str) -> Vec<Diagnostic> {
        let toks = ayize_lexer::tokenize(src).expect("lex");
        let prog = Parser::new(toks).parse_script().expect("parse");
        let mut r = Resolver::new();
        r.resolve_program(&prog);
        r.diags
    }

    /// O primeiro diagnóstico com o código dado.
    fn first<'a>(ds: &'a [Diagnostic], code: &str) -> &'a Diagnostic {
        ds.iter()
            .find(|d| d.code == code)
            .unwrap_or_else(|| panic!("esperava {code}, veio {ds:?}"))
    }

    /// O texto do fonte sob o span do diagnóstico.
    fn span_text<'a>(src: &'a str, d: &Diagnostic) -> &'a str {
        let (s, e) = (
            d.span_start.expect("diagnóstico sem span_start"),
            d.span_end.expect("diagnóstico sem span_end"),
        );
        &src[s..e]
    }

    // ── spans reais nos diagnósticos ─────────────────────────────────────

    #[test]
    fn e0425_span_no_sitio_de_uso() {
        let src = "fn main() { let contagem = 1  print(contagem)  return contagm }";
        let ds = diags(src);
        let d = first(&ds, "E0425");
        assert_eq!(span_text(src, d), "contagm");
        // o span é o do USO (após o return), não o de qualquer declaração.
        assert_eq!(d.span_start.unwrap(), src.rfind("contagm").unwrap());
    }

    #[test]
    fn e0431_span_no_sitio_da_declaracao() {
        let src = "fn main() { let naousada = 1  return 0 }";
        let ds = diags(src);
        let d = first(&ds, "E0431");
        assert_eq!(span_text(src, d), "naousada");
        assert_eq!(d.span_start.unwrap(), src.find("naousada").unwrap());
    }

    #[test]
    fn e0434_span_na_declaracao_sem_mut() {
        let src = "fn main() { let x = 1  x = 2  return x }";
        let ds = diags(src);
        let d = first(&ds, "E0434");
        // aponta ao `x` do `let` (onde falta o `mut`), não ao `x = 2`.
        assert_eq!(span_text(src, d), "x");
        assert_eq!(d.span_start.unwrap(), src.find("x").unwrap());
    }

    #[test]
    fn w0001_span_no_parametro() {
        let src = "fn f(livre) { return 0 }  fn main() { return f(1) }";
        let ds = diags(src);
        let d = first(&ds, "W0001");
        assert_eq!(span_text(src, d), "livre");
    }

    #[test]
    fn e0451_span_no_statement_break() {
        let src = "fn main() { break  return 0 }";
        let ds = diags(src);
        let d = first(&ds, "E0451");
        assert_eq!(span_text(src, d), "break");
    }

    // ── did-you-mean (E0425) ─────────────────────────────────────────────

    fn hint_of(src: &str) -> Option<String> {
        let ds = diags(src);
        first(&ds, "E0425").hint.clone()
    }

    #[test]
    fn did_you_mean_sugere_nome_proximo() {
        let h = hint_of("fn main() { let contagem = 1  print(contagem)  return contagm }");
        assert_eq!(h.as_deref(), Some("did you mean `contagem`?"));
    }

    #[test]
    fn did_you_mean_distancia_demasiada_nao_sugere() {
        // `zzz` está longe de tudo o que existe em scope — sem sugestão.
        let h = hint_of("fn main() { let contagem = 1  print(contagem)  return zzz }");
        assert_eq!(h, None);
    }

    #[test]
    fn did_you_mean_desempate_deterministico() {
        // `abcd` e `abcf` estão ambos a distância 1 de `abce`, no MESMO escopo
        // (parâmetros) → desempate alfabético: `abcd`.
        let h = hint_of("fn f(abcd, abcf) { return abce }  fn main() { return f(1, 2) }");
        assert_eq!(h.as_deref(), Some("did you mean `abcd`?"));
    }

    #[test]
    fn did_you_mean_sugere_builtin_print() {
        let h = hint_of("fn main() { prnt(1)  return 0 }");
        assert_eq!(h.as_deref(), Some("did you mean `print`?"));
    }

    #[test]
    fn did_you_mean_ignora_nomes_com_underscore() {
        // `_contagem` está em scope mas é descarte intencional — nunca sugerido.
        let h = hint_of("fn main() { let _contagem = 1  return contagm }");
        assert_eq!(h, None);
    }

    // ── Damerau-Levenshtein ──────────────────────────────────────────────

    #[test]
    fn dl_basico() {
        assert_eq!(damerau_levenshtein("abc", "abc"), 0);
        assert_eq!(damerau_levenshtein("abc", "abd"), 1); // substituição
        assert_eq!(damerau_levenshtein("abc", "abcd"), 1); // inserção
        assert_eq!(damerau_levenshtein("abcd", "abc"), 1); // remoção
        assert_eq!(damerau_levenshtein("ab", "ba"), 1); // transposição
        assert_eq!(damerau_levenshtein("contagm", "contagem"), 1);
        assert_eq!(damerau_levenshtein("prnt", "print"), 1);
        assert_eq!(damerau_levenshtein("", "xyz"), 3);
        assert_eq!(damerau_levenshtein("café", "cafe"), 1); // unicode por chars
    }

    // ── E0433: valor calculado e descartado ──────────────────────────────

    fn e0433(src: &str) -> usize {
        diags(src).iter().filter(|d| d.code == "E0433").count()
    }

    #[test]
    fn e0433_sem_tipo_de_retorno_a_ultima_expressao_perde_se() {
        // Devolvia `nil` em silêncio. Um lambda e uma função com `->` devolvem-na (AEP-0056).
        let d = diags("fn dobro(x) { x * 2 }\nfn main() { print(dobro(1)) }");
        let e = d.iter().find(|d| d.code == "E0433").expect("E0433");
        assert!(e.is_error());
        assert!(e.hint.as_deref().is_some_and(|h| h.contains("return") && h.contains("->")));
        assert_eq!(e0433("fn main() { fn f(x) { x * 2 }\nprint(f(1)) }"), 1);
        assert_eq!(e0433("fn f(x) -> int { x * 2 }\nfn main() { print(f(1), [1].map(fn(x) { x + 1 })) }"), 0);
        // Só a última: o que fica pelo meio perde-se na mesma.
        assert_eq!(e0433("fn main() { print([1].map(fn(x) { x + 1  x })) }"), 1);
    }

    #[test]
    fn e0433_if_statement_com_ramos_literais_descarta_os_dois() {
        // `if` em posição de STATEMENT: os valores dos ramos perdem-se, salvo no fim de um corpo que dá valor.
        assert_eq!(e0433("fn h(x) { if x > 0 { 1 } else { 2 } }\nfn main() { print(h(1)) }"), 2);
        assert_eq!(e0433("fn main() { let h = fn(x) { if x > 0 { 1 } else { 2 } }\nprint(h(1)) }"), 0);
    }

    #[test]
    fn e0317_num_lambda_e_numa_fn_local() {
        let n = |src: &str| diags(src).iter().filter(|d| d.code == "E0317").count();
        assert_eq!(n("fn main() { fn f(x) -> int { if x > 0 { x } }  print(f(1)) }"), 1);
        assert_eq!(n("fn main() { print(fn(x) -> int { let _y = x }) }"), 1);
        assert_eq!(n("fn main() { fn f(x) -> int { if x > 0 { x } else { 0 } }  print(f(1), fn() -> () { let _y = 1 }) }"), 0);
    }

    #[test]
    fn uma_fn_local_ve_se_a_si_propria() {
        let codes = |src: &str| diags(src).iter().map(|d| d.code).collect::<Vec<_>>();
        assert!(codes("fn main() { fn f(n) => f(n)  print(f(1)) }").is_empty());
        assert_eq!(codes("fn main() { fn f(n) => f(n) }"), ["E0431"], "chamar-se não é usar");
        assert_eq!(codes("fn main() { print(f(1))  fn f(n) => n  print(f(1)) }"), ["E0425"]);
        assert!(hint_of("fn main() { let f = fn(n) => f(n)  print(f(1)) }").is_some_and(|h| h.contains("`fn f(")));
        assert_eq!(codes("fn main() { fn f(n) => n  f = nil  print(f) }"), ["E0434"]);
    }

    #[test]
    fn e0433_formas_correctas_nao_disparam() {
        // `=>` desugara para `return`; o `return` explícito; um `let` que usa o valor.
        assert_eq!(e0433("fn main() { let f = fn(x) => x * 2\nprint(f(1)) }"), 0);
        assert_eq!(e0433("fn d(x) { return x * 2 }\nfn main() { print(d(1)) }"), 0);
    }

    #[test]
    fn e0433_caudas_de_if_e_match_expressao_sao_usadas() {
        // O valor de cada ramo de um `if`/`match`-EXPRESSÃO é a sua última expressão —
        // incluindo os ramos de uma cadeia `else if` e `if`/`match` aninhados na cauda
        // (espelha o interpretador).
        let src = "fn s(n) { return if n < 0 { \"neg\" } else if n == 0 { \"zero\" } else { \"pos\" } }\n\
                   fn g(n) { let y = match n { 1 => \"um\", _ => \"outro\" }\nreturn y }\n\
                   fn h(c, d) { let z = if c { if d { 1 } else { 2 } } else { match d { true => 3, _ => 4 } }\nreturn z }\n\
                   fn main() { print(s(1)) print(g(1)) print(h(true, false)) }";
        assert_eq!(e0433(src), 0, "{:?}", diags(src));
    }

    #[test]
    fn e0433_statements_com_efeitos_nao_disparam() {
        // Chamadas, `|>`, `&&`/`||` (idioma `ok || falha()`), `<-` e `?` podem estar lá
        // pelos efeitos — nunca são E0433.
        let src = "fn f(x) { print(x) return x }\n\
                   fn main() { f(1)\n1 |> f\ntrue && f(2) > 0\nfalse || f(3) > 0\nlet c = chan(1)\nc <- 1\n<- c }";
        assert_eq!(e0433(src), 0, "{:?}", diags(src));
    }

    #[test]
    fn e0433_valor_descartado_no_meio_do_bloco() {
        // Não é só a cauda: `x + 1` sozinho a meio de um corpo também se perde.
        assert_eq!(e0433("fn main() { let x = 1\nx + 1\nprint(x) }"), 1);
    }
}
