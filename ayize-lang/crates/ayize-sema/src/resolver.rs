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
];

struct Sym {
    used: bool,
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
            if !sym.used && !name.starts_with('_') {
                self.diags.push(Diagnostic::warn(
                    "W0001",
                    format!("variable `{name}` is never used (prefix with `_` if intentional)"),
                ));
            }
        }
    }

    fn declare(&mut self, name: &str) {
        self.scopes
            .last_mut()
            .expect("sem escopo")
            .insert(name.to_string(), Sym { used: false });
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
            self.declare(builtin); // funções nativas embutidas (ver ayize-interp)
        }
        for (_module, binding) in &prog.imports {
            self.declare(binding); // `import log` põe `log` (ou o alias `as`) em scope
        }
        for f in &prog.functions {
            self.declare(&f.name);
        }
        // Variantes de `enum` (`Circle`, `Empty`) — construtores/valores globais.
        for e in &prog.enums {
            for v in &e.variants {
                self.declare(&v.name);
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
        // O escopo global é descartado SEM avisar: nomes de funções são API
        // (entry points), não "variáveis não usadas".
        self.scopes.pop();
    }

    /// Resolve o corpo de uma função/método num novo escopo com os seus parâmetros.
    fn resolve_fn_body(&mut self, f: &Function) {
        self.begin();
        for p in &f.params {
            self.declare(&p.name);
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
            Stmt::Let { name, value, .. } => {
                self.resolve_expr(value); // o valor é resolvido ANTES de declarar (apanha `let y = y`)
                self.declare(name);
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
                    self.resolve_expr(a);
                }
            }
            // Lambda: novo escopo com os parâmetros; o corpo vê o exterior (captura).
            Expr::Lambda { params, body } => {
                self.begin();
                for p in params {
                    self.declare(p);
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
