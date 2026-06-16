//! Resolução de nomes com pilha de escopos + avisos de variáveis não usadas.

use crate::diag::Diagnostic;
use ayeze_parser::ast::{Block, Expr, Function, Stmt};
use std::collections::HashMap;

/// Funções nativas embutidas (implementadas no interpretador) — conhecidas pela
/// análise para não serem reportadas como "fora de scope".
const BUILTINS: &[&str] = &["print"];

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
    /// (para as chamadas entre funções resolverem) e depois resolve cada corpo.
    pub fn resolve_program(&mut self, fns: &[Function]) {
        self.begin(); // escopo global
        for &builtin in BUILTINS {
            self.declare(builtin); // funções nativas embutidas (ver ayeze-interp)
        }
        for f in fns {
            self.declare(&f.name);
        }
        for f in fns {
            self.begin(); // escopo da função (parâmetros)
            for p in &f.params {
                self.declare(&p.name);
            }
            for s in &f.body {
                self.resolve_stmt(s);
            }
            self.end();
        }
        // O escopo global é descartado SEM avisar: nomes de funções são API
        // (entry points), não "variáveis não usadas".
        self.scopes.pop();
    }

    /// Resolve o corpo de uma função (ponto de entrada).
    pub fn resolve_block(&mut self, block: &Block) {
        self.begin();
        for stmt in block {
            self.resolve_stmt(stmt);
        }
        self.end();
    }

    fn resolve_stmt(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Let { name, value, .. } => {
                self.resolve_expr(value); // o valor é resolvido ANTES de declarar (apanha `let y = y`)
                self.declare(name);
            }
            Stmt::Assign { name, value } => {
                self.resolve_expr(value);
                self.use_name(name); // atribuir a um nome conta como usá-lo (tem de existir)
            }
            Stmt::Return(Some(e)) => self.resolve_expr(e),
            Stmt::Return(None) => {}
            Stmt::If { cond, then_block, else_block } => {
                self.resolve_expr(cond);
                self.resolve_block(then_block);
                if let Some(eb) = else_block {
                    self.resolve_block(eb);
                }
            }
            Stmt::IfLet { name, expr, then_block, else_block } => {
                self.resolve_expr(expr);
                // o nome ligado pelo `if let` só existe no then-block.
                self.begin();
                self.declare(name);
                for s in then_block {
                    self.resolve_stmt(s);
                }
                self.end();
                if let Some(eb) = else_block {
                    self.resolve_block(eb);
                }
            }
            Stmt::For { var, iter, body } => {
                self.resolve_expr(iter);
                self.begin();
                self.declare(var);
                self.loop_depth += 1;
                for s in body {
                    self.resolve_stmt(s);
                }
                self.loop_depth -= 1;
                self.end();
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
                    let kw = if matches!(stmt, Stmt::Break) { "break" } else { "continue" };
                    self.diags.push(Diagnostic::error(
                        "E0451",
                        format!("`{kw}` can only be used inside a loop (`for`/`while`/`loop`)"),
                    ));
                }
            }
            Stmt::Defer(e) | Stmt::Spawn(e) => self.resolve_expr(e),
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
            Expr::Call { callee, args } => {
                self.resolve_expr(callee);
                for a in args {
                    self.resolve_expr(a);
                }
            }
            Expr::Index { base, index } => {
                self.resolve_expr(base);
                self.resolve_expr(index);
            }
            Expr::Field { base, .. } => self.resolve_expr(base),
            Expr::Try { expr } => self.resolve_expr(expr),
            // literais: nada a resolver
            Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Nil => {}
        }
    }
}
