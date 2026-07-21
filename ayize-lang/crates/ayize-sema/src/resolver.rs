//! Resolução de nomes com pilha de escopos + avisos de variáveis não usadas.

use crate::diag::Diagnostic;
use ayize_parser::ast::{Block, Expr, Function, Pattern, Program, SelectOp, Stmt};
use std::collections::HashMap;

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
    /// onde a gramática não admite `mut`)? Só ligações `let` podem disparar o W0017
    /// (re-atribuição sem `mut`) — as outras não têm forma de acrescentar o `mut`.
    let_binding: bool,
}

#[derive(Default)]
pub struct Resolver {
    scopes: Vec<HashMap<String, Sym>>,
    /// Profundidade de ciclos a envolver o statement atual (para validar break/continue).
    loop_depth: usize,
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
        for (name, sym) in scope {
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
                self.diags.push(Diagnostic::warn(
                    "W0009",
                    format!("variable `{name}` is declared `mut` but never reassigned (use `let`)"),
                ));
            }
            if sym.used || name.starts_with('_') {
                continue; // usado, ou intencionalmente não usado (`_`).
            }
            match sym.kind {
                SymKind::Local => self.diags.push(Diagnostic::error(
                    "E0431",
                    format!("variable `{name}` is never used (prefix with `_` if intentional)"),
                )),
                // Parâmetro não usado → apenas aviso (Go permite-o; não bloqueia).
                SymKind::Param => self.diags.push(Diagnostic::warn(
                    "W0001",
                    format!("parameter `{name}` is never used (prefix with `_` if intentional)"),
                )),
                // Globais (builtins, funções, imports, variantes) não são reportados aqui.
                SymKind::Global => {}
            }
        }
    }

    /// Declara um nome no escopo actual com uma categoria explícita.
    fn declare_kind(&mut self, name: &str, kind: SymKind) {
        self.scopes.last_mut().expect("sem escopo").insert(
            name.to_string(),
            Sym {
                used: false,
                kind,
                mutable: false,
                reassigned: false,
                let_binding: false,
            },
        );
    }

    /// Declara uma ligação LOCAL (`let`/`for`/`match`/…): não-uso é erro E0431.
    fn declare(&mut self, name: &str) {
        self.declare_kind(name, SymKind::Local);
    }

    /// Declara uma ligação LOCAL `let` registando se foi declarada `mut` (para o
    /// W0009). Re-`let` no mesmo escopo substitui a entrada (o shadowing é tratado
    /// pelo W0004 noutro sítio).
    fn declare_local_mut(&mut self, name: &str, mutable: bool) {
        self.scopes.last_mut().expect("sem escopo").insert(
            name.to_string(),
            Sym {
                used: false,
                kind: SymKind::Local,
                mutable,
                reassigned: false,
                let_binding: true,
            },
        );
    }

    /// Marca o nome como re-atribuído (alvo de um `x = ..`) no escopo onde está
    /// visível — informa o W0009 que o `mut` é, de facto, necessário — e emite o
    /// W0017 se a ligação nasceu de um `let` SEM `mut`: hoje é um aviso (o `mut`
    /// é advisory), em v0.5 passa a erro. Não dispara para variáveis de `for`
    /// (frescas a cada iteração), padrões de `match`/`if let`/`select`, nem
    /// parâmetros — a gramática não admite `mut` nesses sítios. Mutação ATRAVÉS
    /// da ligação (`p.x = ..`, `xs[0] = ..`) é SetField/SetIndex e não passa aqui.
    fn mark_reassigned(&mut self, name: &str) {
        let mut immutable_let = false;
        for scope in self.scopes.iter_mut().rev() {
            if let Some(sym) = scope.get_mut(name) {
                sym.reassigned = true;
                immutable_let =
                    sym.kind == SymKind::Local && sym.let_binding && !sym.mutable;
                break;
            }
        }
        if immutable_let {
            self.diags.push(Diagnostic::warn(
                "W0017",
                format!(
                    "assignment to immutable binding `{name}` — declare it with `let mut {name}` (this will become an error in v0.5)"
                ),
            ));
        }
    }

    /// Declara as ligações de um padrão (incl. as dos campos de um construtor).
    fn declare_pattern(&mut self, pat: &Pattern) {
        match pat {
            Pattern::Binding(name) => self.declare(name),
            Pattern::Ctor(_, args) => {
                for a in args {
                    self.declare_pattern(a);
                }
            }
            _ => {}
        }
    }

    fn use_name(&mut self, name: &str) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(sym) = scope.get_mut(name) {
                sym.used = true;
                return;
            }
        }
        self.diags.push(Diagnostic::error(
            "E0425",
            format!("name `{name}` is not in scope"),
        ));
    }

    /// Resolve um programa inteiro: declara os nomes das funções no escopo global
    /// (para as chamadas entre funções resolverem) e depois resolve cada corpo —
    /// incluindo os corpos dos métodos de cada `type` (com `self` em escopo).
    pub fn resolve_program(&mut self, prog: &Program) {
        self.begin(); // escopo global
        for &builtin in BUILTINS {
            self.declare_kind(builtin, SymKind::Global); // funções nativas embutidas
        }
        for (_module, binding) in &prog.imports {
            // `import log` põe `log` (ou o alias `as`) em scope. O não-uso de imports
            // é tratado no driver (E0432), não aqui — por isso é Global.
            self.declare_kind(binding, SymKind::Global);
        }
        for f in &prog.functions {
            self.declare_kind(&f.name, SymKind::Global);
        }
        // Nomes de tipos (type, enum, struct, model, graph, dataset, checkpoint) —
        // usáveis como construtores ou como valores com campos (MyType { ... }, GPT.layers).
        for t  in &prog.types       { self.declare_kind(&t.name, SymKind::Global); }
        for s  in &prog.structs     { self.declare_kind(&s.name, SymKind::Global); }
        for mdl in &prog.models     { self.declare_kind(&mdl.name, SymKind::Global); }
        for g  in &prog.graphs      { self.declare_kind(&g.name, SymKind::Global); }
        for ds in &prog.datasets    { self.declare_kind(&ds.name, SymKind::Global); }
        for ck in &prog.checkpoints { self.declare_kind(&ck.name, SymKind::Global); }
        // Builtin de reflexão exposto pela linguagem
        self.declare_kind("__reflect__", SymKind::Global);
        // Variantes de `enum` (`Circle`, `Empty`) — construtores/valores globais.
        for e in &prog.enums {
            for v in &e.variants {
                self.declare_kind(&v.name, SymKind::Global);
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
            self.declare_kind(&p.name, SymKind::Param); // params: não-uso é só aviso (Go).
        }
        for s in &f.body {
            self.resolve_stmt(&s.node);
        }
        self.end();
    }

    /// Resolve o corpo de uma função (ponto de entrada).
    pub fn resolve_block(&mut self, block: &Block) {
        self.begin();
        for stmt in block {
            self.resolve_stmt(&stmt.node);
        }
        self.end();
    }

    fn resolve_stmt(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Let {
                name,
                value,
                mutable,
                ..
            } => {
                self.resolve_expr(value); // o valor é resolvido ANTES de declarar (apanha `let y = y`)
                self.declare_local_mut(name, *mutable);
            }
            Stmt::LetTuple { names, value } => {
                self.resolve_expr(value); // resolve o valor antes de declarar os nomes
                for n in names {
                    self.declare(n);
                }
            }
            Stmt::Assign { name, value } => {
                self.resolve_expr(value);
                self.use_name(name); // atribuir a um nome conta como usá-lo (tem de existir)
                self.mark_reassigned(name); // re-atribuição → o `mut` é necessário (W0009)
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
                self.declare(name);
                for s in then_block {
                    self.resolve_stmt(&s.node);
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
                    self.declare(v);
                }
                self.loop_depth += 1;
                for s in body {
                    self.resolve_stmt(&s.node);
                }
                self.loop_depth -= 1;
                self.end();
            }
            Stmt::Match { scrutinee, arms } => {
                self.resolve_expr(scrutinee);
                for arm in arms {
                    self.begin();
                    self.declare_pattern(&arm.pattern);
                    for s in &arm.body {
                        self.resolve_stmt(&s.node);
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
                    let kw = if matches!(stmt, Stmt::Break) {
                        "break"
                    } else {
                        "continue"
                    };
                    self.diags.push(Diagnostic::error(
                        "E0451",
                        format!("`{kw}` can only be used inside a loop (`for`/`while`/`loop`)"),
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
                                self.declare(v);
                            }
                        }
                        SelectOp::Send { chan, value } => {
                            self.resolve_expr(chan);
                            self.resolve_expr(value);
                        }
                    }
                    for s in &c.body {
                        self.resolve_stmt(&s.node);
                    }
                    self.end();
                }
                if let Some(b) = default {
                    self.begin();
                    for s in b {
                        self.resolve_stmt(&s.node);
                    }
                    self.end();
                }
            }
            Stmt::Expr(e) => self.resolve_expr(e),
        }
    }

    fn resolve_expr(&mut self, e: &Expr) {
        match e {
            Expr::Ident(n) => self.use_name(n),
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
            Expr::Lambda { params, body } => {
                self.begin();
                for p in params {
                    self.declare_kind(p, SymKind::Param); // params de lambda: aviso, não erro.
                }
                for s in body {
                    self.resolve_stmt(&s.node);
                }
                self.end();
            }
            Expr::Index { base, index } => {
                self.resolve_expr(base);
                self.resolve_expr(index);
            }
            Expr::List(items) | Expr::Tuple(items) | Expr::SetLit(items) => {
                for it in items {
                    self.resolve_expr(it);
                }
            }
            // Comprehension: `iter` resolve-se no escopo exterior; depois um novo escopo
            // com `var` ligado, onde `cond` e `expr` se resolvem.
            Expr::ListComp { expr, var, iter, cond } => {
                self.resolve_expr(iter);
                self.begin();
                self.declare(var);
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
                    if let ayize_parser::ast::InterpPart::Expr(e) = p {
                        self.resolve_expr(e);
                    }
                }
            }
            Expr::Field { base, .. } => self.resolve_expr(base),
            Expr::Try { expr } => self.resolve_expr(expr),
            Expr::Recv(e) => self.resolve_expr(e),
            Expr::Go(e) => self.resolve_expr(e),
            Expr::Train { model, config } | Expr::Finetune { model, config } => {
                self.resolve_expr(model);
                for (_, e) in config { self.resolve_expr(e); }
            }
            Expr::Infer { model, input } | Expr::Embed { model, input } => {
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
                self.resolve_block(then_block);
                if let Some(eb) = else_block {
                    self.resolve_block(eb);
                }
            }
            Expr::Match { scrutinee, arms } => {
                self.resolve_expr(scrutinee);
                for arm in arms {
                    self.begin();
                    self.declare_pattern(&arm.pattern);
                    for s in &arm.body {
                        self.resolve_stmt(&s.node);
                    }
                    self.end();
                }
            }
            Expr::StructLit { fields, .. } => {
                // o nome do tipo não é um valor; só resolvemos os valores dos campos.
                for (_, v) in fields {
                    self.resolve_expr(v);
                }
            }
            // literais: nada a resolver
            Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Nil => {}
        }
    }
}
