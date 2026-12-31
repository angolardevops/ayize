//! Baixar (lower) a AST para IR.
//!
//! Dois alvos:
//!   - `lower_expr` → a **IR aritmética** da demo (`ir.rs`), inalterada (o JIT/AEP-5
//!     ainda lhe toca).
//!   - `lower_to_mir` → a **MIR tipada** (`mir.rs`), AEP-0019 Fase 2: baixa
//!     `Program`/`Function`/`Block`/`Stmt`/`Expr` do subset compilável, com resolução
//!     de tipos por anotação + inferência local. **A coerção int×float vive aqui.**
//!
//! Valores cujo tipo estático NÃO se fixa num escalar/string/lista homogénea (ex.: elemento
//! de uma lista heterogénea) baixam para o `AyValue` dinâmico (`Ty::Dynamic`) — box/unbox +
//! `Dyn*` — e são compilados nativamente (AEP-0019 Fase 4). O que está GENUINAMENTE fora do
//! subset (closures, `?`/Result, enums, maps/sets, chamadas a não-lowráveis, struct como
//! payload dinâmico, …) baixa para `Inst::Unsupported` (tipo `Ty::Unsupported`); a presença de
//! QUALQUER `Unsupported` numa função marca-a como não-compilável — é a decisão de fallback
//! única (ver `MirFunction::has_unsupported`).

use crate::stdlib_allow::{KeyOut, KeyPart, KeyTy};
use crate::ir::{Inst, IrFunction, IrOp, ValueId};
use crate::mir::{
    BinOp as MBin, BlockId, CmpOp, FnBuilder, Inst as MInst, LocalId,
    MirEnum, MirFunction, MirProgram, MirStruct, Terminator, Ty, UnOp as MUn, ValueId as MVal,
};
use ayize_parser::ast::{
    BinOp, Block, CallArg, Expr, Function, InterpPart, Param, Pattern, Program, SelectOp, Stmt, Type,
    UnOp,
};
use std::collections::HashMap;

/// Baixa uma expressão para a IR aritmética da demo (inalterado — usado pela demo).
pub fn lower_expr(e: &Expr, f: &mut IrFunction) -> Option<ValueId> {
    match e {
        Expr::Int(n) => Some(f.push(Inst::ConstInt(*n))),
        Expr::Binary { op, left, right } => {
            let lhs = lower_expr(left, f)?;
            let rhs = lower_expr(right, f)?;
            let op = match op {
                BinOp::Add => IrOp::Add,
                BinOp::Sub => IrOp::Sub,
                BinOp::Mul => IrOp::Mul,
                BinOp::Div => IrOp::Div,
                BinOp::Mod => IrOp::Mod,
                BinOp::Pow => IrOp::Pow,
                _ => return None, // operadores não-aritméticos: fora de âmbito desta fase
            };
            Some(f.push(Inst::Bin { op, lhs, rhs }))
        }
        _ => None,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
//  MIR — AEP-0019 Fase 2
// ─────────────────────────────────────────────────────────────────────────────

/// Resolve uma anotação de tipo da AST para uma `Ty` da MIR. Tipos genuinamente fora do
/// subset → `Ty::Unsupported` (fallback). Sem anotação → `None` (o chamador infere).
fn resolve_ty(struct_idx: &HashMap<String, u32>, t: Option<&Type>) -> Option<Ty> {
    match t {
        None => None,
        // Os números de tamanho fixo só correm no interpretador, até à F5 do AEP-0043. Antes do
        // `Applied`, que só olha para o nome: `Result<u8, string>` também fala de um `u8`.
        Some(t) if ayize_parser::num::in_type(t) => Some(Ty::Unsupported),
        // `Result<int, string>` / `Caixa<int>`: como o nome sozinho (o `Result` é sempre
        // `Dynamic`; um struct genérico já tem os campos envenenados).
        Some(Type::Applied(n, _)) => resolve_ty(struct_idx, Some(&Type::Named(n.clone()))),
        Some(Type::Named(n)) if n == "float" => Some(Ty::F64),
        Some(Type::Named(n)) if n == "int" => Some(Ty::I64),
        Some(Type::Named(n)) if n == "bool" => Some(Ty::Bool),
        // Strings nativas: `string`/`str` → `Ty::Str` (refcontada no runtime).
        Some(Type::Named(n)) if n == "string" || n == "str" => Some(Ty::Str),
        // `Result` (com ou sem parâmetro de tipo) → o `AyValue` dinâmico de primeira classe
        // (tag Result no runtime). Um `Result` é sempre `Dynamic` no backend nativo.
        Some(Type::Named(n)) if n == "Result" => Some(Ty::Dynamic),
        Some(Type::Dyn) => Some(Ty::Dynamic),
        Some(Type::Named(n)) => match struct_idx.get(n) {
            Some(&i) => Some(Ty::Struct(i)),
            None if n == "bytes" => Some(Ty::Bytes),
            // tipo nomeado desconhecido (não é struct nosso) → fora do subset.
            None => Some(Ty::Unsupported),
        },
        // Listas (AEP-0019 Fase 4): `[int]`/`[float]` escalares homogéneas → `List(I64|F64)`
        // (caminho rápido, sem boxing). `[string]` ou outro elemento boxável → `List(Dynamic)`
        // (lista de `AyValue`, suportada nativamente). Só um elemento GENUINAMENTE fora do
        // subset (struct/closure/…) → `List(Unsupported)` (fallback).
        Some(Type::List(elem)) => {
            let et = resolve_ty(struct_idx, Some(elem)).unwrap_or(Ty::Unsupported);
            match et {
                Ty::I64 | Ty::F64 => Some(Ty::List(Box::new(et))),
                Ty::Str | Ty::Bytes | Ty::Bool | Ty::Dynamic => Some(Ty::List(Box::new(Ty::Dynamic))),
                _ => Some(Ty::List(Box::new(Ty::Unsupported))),
            }
        }
        _ => Some(Ty::Unsupported),
    }
}

/// O tipo de um parâmetro: anotação resolvida, ou `Dynamic` por omissão. Um parâmetro SEM
/// anotação é dinâmico no interpretador (pode receber qualquer valor — int, float, enum, …); por
/// isso o backend nativo modela-o como um `AyValue` (`Ty::Dynamic`), que as ops dinâmicas tratam
/// com a MESMA coerção/erros do interpretador. (Antes era `I64` por heurística; `Dynamic` é a
/// representação honesta e destrava funções genéricas como `fn area(s)` sobre enums.)
fn param_ty(struct_idx: &HashMap<String, u32>, enums: &[MirEnum], p: &Param) -> Ty {
    if p.ty.as_ref().is_some_and(|t| needs_proof(enums, t)) {
        return Ty::Dynamic;
    }
    resolve_ty(struct_idx, p.ty.as_ref()).unwrap_or(Ty::Dynamic)
}

/// Os tipos que circulam como `Dynamic` e que o interpretador confere à entrada e à saída da função
/// (E0554, E0555): um enum, uma função, um opcional. O nativo não os sabe conferir, por isso só compila
/// uma chamada ou um `return` quando o valor tem esse tipo de certeza (`proven`); senão, fallback.
fn needs_proof(enums: &[MirEnum], t: &Type) -> bool {
    match t {
        Type::Named(n) => enums.iter().any(|e| &e.name == n),
        Type::Func(..) | Type::Optional(_) => true,
        _ => false,
    }
}

/// O tipo que a expressão tem em qualquer execução, quando a fonte o diz: a variante de um enum, um
/// lambda, uma função com nome, a chamada a uma função com o retorno anotado, ou um nome que guarda um destes.
fn declared(ctx: &Ctx, e: &Expr) -> Option<Type> {
    let variant = |n: &str| {
        let &(type_id, _, _) = ctx.variant_idx.get(n)?;
        Some(Type::Named(ctx.prog.enums.get(type_id as usize)?.name.clone()))
    };
    match e {
        Expr::Ident(n, _) => match ctx.lookup(n) {
            Some((l, _)) => ctx.local_decl.get(&l.0).cloned(),
            // Uma função com nome, usada como valor, vale o mesmo que a lambda que a chama.
            None => variant(n).or_else(|| {
                let &idx = ctx.prog.func_idx.get(n.as_str())?;
                Some(Type::Func(vec![Type::Dyn; ctx.sigs.get(idx as usize)?.0.len()], None))
            }),
        },
        Expr::Lambda { params, .. } => Some(Type::Func(vec![Type::Dyn; params.len()], None)),
        Expr::Call { callee, .. } => match &**callee {
            Expr::Ident(n, _) if ctx.lookup(n).is_none() => {
                variant(n).or_else(|| ctx.lifted.borrow().rets.get(n.as_str()).cloned())
            }
            _ => None,
        },
        _ => None,
    }
}

/// `true` se o interpretador aceitaria de certeza este valor (de tipo `got` na MIR) onde se espera `want`.
fn proven(ctx: &Ctx, e: &Expr, got: &Ty, want: &Type) -> bool {
    // De uma função o interpretador confere o número de parâmetros.
    let same = |a: &Type, b: &Type| match (a, b) {
        (Type::Func(p, _), Type::Func(q, _)) => p.len() == q.len(),
        _ => a == b,
    };
    let found = declared(ctx, e);
    if found.as_ref().is_some_and(|f| same(f, want)) {
        return true;
    }
    let Type::Optional(inner) = want else { return false };
    match e {
        Expr::Nil => return true,
        Expr::List(xs) if xs.is_empty() => return matches!(**inner, Type::List(_)),
        _ => {}
    }
    found.is_some_and(|f| same(&f, inner))
        || match &**inner {
            Type::Dyn => true,
            // Os elementos de outra lista teriam de ser conferidos um a um.
            Type::List(t) => **t == Type::Dyn && matches!(got, Ty::List(_)),
            t => {
                matches!(got, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Str | Ty::Bytes)
                    && resolve_ty(ctx.struct_idx, Some(t)).as_ref() == Some(got)
            }
        }
}

// ─────────────────────────────────────────────────────────────────────────────
//  Análise de variáveis livres (capturas) de uma lambda — AEP-0019 Fase 4.
// ─────────────────────────────────────────────────────────────────────────────

/// Os nomes do AST como texto: o lowering também inventa nomes, que não vale a pena internar.
fn texts(names: &[ayize_parser::name::Name]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

/// Coleta as variáveis LIVRES de uma lambda `fn(params) body`: identificadores usados no corpo
/// que NÃO são parâmetros da lambda nem locais declarados dentro dela (e que não são funções de
/// topo/builtins/variantes de enum — esses resolvem-se globalmente, não capturam). A ordem do
/// resultado é determinista (1ª ocorrência), para que a indexação das capturas seja estável entre
/// a construção (`ClosureNew`) e o corpo içado (`Capture`).
fn lambda_free_vars(params: &[String], body: &Block) -> Vec<String> {
    let mut bound: Vec<String> = params.to_vec();
    let mut out: Vec<String> = Vec::new();
    free_in_block(body, &mut bound, &mut out);
    out
}

/// Acrescenta `name` a `out` se ainda não lá estiver e não estiver ligado localmente.
fn record_free(name: &str, bound: &[String], out: &mut Vec<String>) {
    if !bound.iter().any(|b| b == name) && !out.iter().any(|o| o == name) {
        out.push(name.to_string());
    }
}

fn free_in_block(block: &Block, bound: &mut Vec<String>, out: &mut Vec<String>) {
    // Um bloco abre um escopo: os `let` declarados aqui são locais; restauramos no fim.
    let mark = bound.len();
    for sp in block {
        free_in_stmt(&sp.node, bound, out);
    }
    bound.truncate(mark);
}

fn free_in_stmt(s: &Stmt, bound: &mut Vec<String>, out: &mut Vec<String>) {
    match s {
        Stmt::Let { name, value, .. } => {
            free_in_expr(value, bound, out);
            bound.push(name.to_string());
        }
        Stmt::LetPat { pattern, value, .. } => {
            free_in_expr(value, bound, out);
            pattern_bindings(pattern, bound);
        }
        Stmt::Assign { name, value } => {
            // O alvo de uma atribuição a um nome NÃO-local é uma referência livre (lê+escreve a
            // variável capturada). Mas as closures com captura MUTÁVEL caem em fallback (ver a nota
            // de semântica); aqui só precisamos de o registar como livre para a análise de captura.
            record_free(name, bound, out);
            free_in_expr(value, bound, out);
        }
        Stmt::CompoundAssign { target, value, .. } => {
            match target {
                Expr::Ident(name, _) => record_free(name, bound, out),
                _ => free_in_expr(target, bound, out),
            }
            free_in_expr(value, bound, out);
        }
        Stmt::SetField { object, value, .. } => {
            free_in_expr(object, bound, out);
            free_in_expr(value, bound, out);
        }
        Stmt::SetIndex { base, index, value } => {
            free_in_expr(base, bound, out);
            free_in_expr(index, bound, out);
            free_in_expr(value, bound, out);
        }
        Stmt::Return(Some(e)) | Stmt::Defer(e) | Stmt::Spawn(e) | Stmt::Expr(e) => {
            free_in_expr(e, bound, out);
        }
        Stmt::Return(None) | Stmt::Break | Stmt::Continue => {}
        Stmt::If { cond, then_block, else_block } => {
            free_in_expr(cond, bound, out);
            free_in_block(then_block, bound, out);
            if let Some(eb) = else_block {
                free_in_block(eb, bound, out);
            }
        }
        Stmt::IfLet { name, expr, then_block, else_block } => {
            free_in_expr(expr, bound, out);
            let mark = bound.len();
            bound.push(name.to_string());
            free_in_block(then_block, bound, out);
            bound.truncate(mark);
            if let Some(eb) = else_block {
                free_in_block(eb, bound, out);
            }
        }
        Stmt::For { vars, iter, body } => {
            free_in_expr(iter, bound, out);
            let mark = bound.len();
            for v in vars {
                bound.push(v.to_string());
            }
            free_in_block(body, bound, out);
            bound.truncate(mark);
        }
        Stmt::While { cond, body } => {
            free_in_expr(cond, bound, out);
            free_in_block(body, bound, out);
        }
        Stmt::Loop { body } => free_in_block(body, bound, out),
        Stmt::Match { scrutinee, arms } => {
            free_in_expr(scrutinee, bound, out);
            for a in arms {
                let mark = bound.len();
                pattern_bindings(&a.pattern, bound);
                a.guard.iter().for_each(|g| free_in_expr(g, bound, out));
                free_in_block(&a.body, bound, out);
                bound.truncate(mark);
            }
        }
        Stmt::Send { chan, value } => {
            free_in_expr(chan, bound, out);
            free_in_expr(value, bound, out);
        }
        Stmt::Select { cases, default } => {
            for c in cases {
                match &c.op {
                    SelectOp::Recv { var, chan } => {
                        free_in_expr(chan, bound, out);
                        let mark = bound.len();
                        if let Some(v) = var {
                            bound.push(v.to_string());
                        }
                        free_in_block(&c.body, bound, out);
                        bound.truncate(mark);
                    }
                    SelectOp::Send { chan, value } => {
                        free_in_expr(chan, bound, out);
                        free_in_expr(value, bound, out);
                        free_in_block(&c.body, bound, out);
                    }
                }
            }
            if let Some(d) = default {
                free_in_block(d, bound, out);
            }
        }
    }
}

/// Acrescenta a `bound` os nomes que um padrão liga.
fn pattern_bindings(p: &Pattern, bound: &mut Vec<String>) {
    bound.extend(p.names().iter().map(|n| n.to_string()));
}

fn free_in_expr(e: &Expr, bound: &mut Vec<String>, out: &mut Vec<String>) {
    match e {
        Expr::Ident(n, _) => record_free(n, bound, out),
        Expr::Int(_) | Expr::Big(_) | Expr::Spelled(..) | Expr::Float(_) | Expr::Str(_) | Expr::Bytes(_) | Expr::Bool(_) | Expr::Nil => {}
        Expr::Unary { expr, .. } => free_in_expr(expr, bound, out),
        Expr::Binary { left, right, .. } => {
            free_in_expr(left, bound, out);
            free_in_expr(right, bound, out);
        }
        Expr::Call { callee, args } => {
            free_in_expr(callee, bound, out);
            for a in args {
                free_in_expr(a.expr(), bound, out);
            }
        }
        Expr::Lambda { params, body, def, .. } => {
            // Lambda aninhada: os seus params são locais ao seu corpo; as suas variáveis livres
            // que não sejam locais a ESTA lambda também são livres aqui (capturas transitivas).
            let mark = bound.len();
            bound.extend(def.iter().map(|d| d.name.to_string()));
            for p in params.iter() {
                bound.push(p.to_string());
            }
            free_in_block(body, bound, out);
            bound.truncate(mark);
        }
        Expr::Index { base, index } => {
            free_in_expr(base, bound, out);
            free_in_expr(index, bound, out);
        }
        Expr::Slice { base, start, end, .. } => {
            free_in_expr(base, bound, out);
            for e in [start, end].into_iter().flatten() {
                free_in_expr(e, bound, out);
            }
        }
        Expr::MultiIndex { base, items } => {
            free_in_expr(base, bound, out);
            for e in items.iter().flat_map(|s| s.exprs()) {
                free_in_expr(e, bound, out);
            }
        }
        Expr::List(es) | Expr::SetLit(es) | Expr::Tuple(es) => {
            for e in es {
                free_in_expr(e, bound, out);
            }
        }
        Expr::ListComp { expr, pattern, iter, cond, .. } => {
            free_in_expr(iter, bound, out);
            let mark = bound.len();
            pattern_bindings(pattern, bound);
            free_in_expr(expr, bound, out);
            if let Some(c) = cond {
                free_in_expr(c, bound, out);
            }
            bound.truncate(mark);
        }
        Expr::Map(pairs) => {
            for (k, v) in pairs {
                free_in_expr(k, bound, out);
                free_in_expr(v, bound, out);
            }
        }
        Expr::Interp(parts) => {
            for p in parts {
                if let InterpPart::Expr(e, _) = p {
                    free_in_expr(e, bound, out);
                }
            }
        }
        Expr::Field { base, .. } => free_in_expr(base, bound, out),
        Expr::Try { expr } => free_in_expr(expr, bound, out),
        Expr::StructLit { base, fields, .. } => {
            base.iter().for_each(|b| free_in_expr(b, bound, out));
            for (_, v) in fields {
                free_in_expr(v, bound, out);
            }
        }
        Expr::MakeChan(c) => {
            if let Some(c) = c {
                free_in_expr(c, bound, out);
            }
        }
        Expr::Recv(e) | Expr::Go(e) | Expr::Spawn(e) => free_in_expr(e, bound, out),
        Expr::Train { model, config, .. } => {
            free_in_expr(model, bound, out);
            for (_, e) in config { free_in_expr(e, bound, out); }
        }
        Expr::Infer { model, input, .. } | Expr::Embed { model, input } => {
            free_in_expr(model, bound, out);
            free_in_expr(input, bound, out);
        }
        Expr::Range { start, end, .. } => {
            free_in_expr(start, bound, out);
            free_in_expr(end, bound, out);
        }
        Expr::If { cond, then_block, else_block } => {
            free_in_expr(cond, bound, out);
            free_in_block(then_block, bound, out);
            if let Some(eb) = else_block {
                free_in_block(eb, bound, out);
            }
        }
        Expr::Match { scrutinee, arms } => {
            free_in_expr(scrutinee, bound, out);
            for a in arms {
                let mark = bound.len();
                pattern_bindings(&a.pattern, bound);
                a.guard.iter().for_each(|g| free_in_expr(g, bound, out));
                free_in_block(&a.body, bound, out);
                bound.truncate(mark);
            }
        }
    }
}

/// Coleta os nomes que são ALVO de uma `Stmt::Assign` em qualquer ponto de um bloco (recursivo,
/// incluindo dentro de lambdas aninhadas). Uma variável capturada que esteja neste conjunto tem
/// semântica de captura VIVA/partilhada no interpretador (snapshot ≠ live) — uma closure que a
/// capture cai em FALLBACK (ver a nota de semântica no AEP). Conservador: detecta a PRESENÇA.
fn assigned_names_in_block(block: &Block, out: &mut std::collections::HashSet<String>) {
    for sp in block {
        assigned_names_in_stmt(&sp.node, out);
    }
}

/// Os nomes cujo CAMPO é mutado (`x.f = ...`) algures no bloco, recolhendo o IDENT base de cada
/// `Stmt::SetField`. Um struct de CAMINHO RÁPIDO (valor, não refcontado) capturado por uma closure
/// E mutado por campo divergiria do interpretador (que dá semântica de referência) se boxado por
/// cópia (`StructBoxDyn`) → esse caso cai em fallback. (Os structs de HEAP são refcontados — partilham
/// a célula — por isso a mutação por campo é visível, como no interpretador; não precisam disto.)
fn field_mutated_names_in_block(block: &Block, out: &mut std::collections::HashSet<String>) {
    for sp in block {
        field_mutated_names_in_stmt(&sp.node, out);
    }
}

fn field_mutated_names_in_stmt(s: &Stmt, out: &mut std::collections::HashSet<String>) {
    match s {
        Stmt::SetField { object: Expr::Ident(n, _), .. } => {
            out.insert(n.to_string());
        }
        Stmt::If { then_block, else_block, .. } | Stmt::IfLet { then_block, else_block, .. } => {
            field_mutated_names_in_block(then_block, out);
            if let Some(eb) = else_block {
                field_mutated_names_in_block(eb, out);
            }
        }
        Stmt::For { body, .. } | Stmt::While { body, .. } | Stmt::Loop { body } => {
            field_mutated_names_in_block(body, out);
        }
        Stmt::Expr(e)
        | Stmt::Let { value: e, .. }
        | Stmt::Return(Some(e))
        | Stmt::Defer(e)
        | Stmt::Spawn(e) => {
            if let Expr::Lambda { body, .. } = e {
                field_mutated_names_in_block(body, out);
            }
        }
        _ => {}
    }
}

fn assigned_names_in_stmt(s: &Stmt, out: &mut std::collections::HashSet<String>) {
    match s {
        Stmt::Assign { name, value } => {
            out.insert(name.to_string());
            assigned_names_in_expr(value, out);
        }
        Stmt::Let { value, .. }
        | Stmt::LetPat { value, .. }
        | Stmt::Return(Some(value))
        | Stmt::Defer(value)
        | Stmt::Spawn(value)
        | Stmt::Expr(value) => assigned_names_in_expr(value, out),
        Stmt::Return(None) | Stmt::Break | Stmt::Continue => {}
        Stmt::SetField { object, value, .. } => {
            assigned_names_in_expr(object, out);
            assigned_names_in_expr(value, out);
        }
        Stmt::SetIndex { base, index, value } => {
            assigned_names_in_expr(base, out);
            assigned_names_in_expr(index, out);
            assigned_names_in_expr(value, out);
        }
        Stmt::CompoundAssign { target, value, .. } => {
            match target {
                Expr::Ident(name, _) => {
                    out.insert(name.to_string());
                }
                _ => assigned_names_in_expr(target, out),
            }
            assigned_names_in_expr(value, out);
        }
        Stmt::If { cond, then_block, else_block } => {
            assigned_names_in_expr(cond, out);
            assigned_names_in_block(then_block, out);
            if let Some(eb) = else_block {
                assigned_names_in_block(eb, out);
            }
        }
        Stmt::IfLet { expr, then_block, else_block, .. } => {
            assigned_names_in_expr(expr, out);
            assigned_names_in_block(then_block, out);
            if let Some(eb) = else_block {
                assigned_names_in_block(eb, out);
            }
        }
        Stmt::For { iter, body, .. } => {
            assigned_names_in_expr(iter, out);
            assigned_names_in_block(body, out);
        }
        Stmt::While { cond, body } => {
            assigned_names_in_expr(cond, out);
            assigned_names_in_block(body, out);
        }
        Stmt::Loop { body } => assigned_names_in_block(body, out),
        Stmt::Match { scrutinee, arms } => {
            assigned_names_in_expr(scrutinee, out);
            for a in arms {
                a.guard.iter().for_each(|g| assigned_names_in_expr(g, out));
                assigned_names_in_block(&a.body, out);
            }
        }
        Stmt::Send { chan, value } => {
            assigned_names_in_expr(chan, out);
            assigned_names_in_expr(value, out);
        }
        Stmt::Select { cases, default } => {
            for c in cases {
                match &c.op {
                    SelectOp::Recv { chan, .. } => assigned_names_in_expr(chan, out),
                    SelectOp::Send { chan, value } => {
                        assigned_names_in_expr(chan, out);
                        assigned_names_in_expr(value, out);
                    }
                }
                assigned_names_in_block(&c.body, out);
            }
            if let Some(d) = default {
                assigned_names_in_block(d, out);
            }
        }
    }
}

fn assigned_names_in_expr(e: &Expr, out: &mut std::collections::HashSet<String>) {
    match e {
        Expr::Ident(..) | Expr::Int(_) | Expr::Big(_) | Expr::Spelled(..) | Expr::Float(_) | Expr::Str(_) | Expr::Bytes(_) | Expr::Bool(_)
        | Expr::Nil => {}
        Expr::Unary { expr, .. } => assigned_names_in_expr(expr, out),
        Expr::Binary { left, right, .. } => {
            assigned_names_in_expr(left, out);
            assigned_names_in_expr(right, out);
        }
        Expr::Call { callee, args } => {
            assigned_names_in_expr(callee, out);
            for a in args {
                assigned_names_in_expr(a.expr(), out);
            }
        }
        Expr::Lambda { body, .. } => assigned_names_in_block(body, out),
        Expr::Index { base, index } => {
            assigned_names_in_expr(base, out);
            assigned_names_in_expr(index, out);
        }
        Expr::Slice { base, start, end, .. } => {
            assigned_names_in_expr(base, out);
            for e in [start, end].into_iter().flatten() {
                assigned_names_in_expr(e, out);
            }
        }
        Expr::MultiIndex { base, items } => {
            assigned_names_in_expr(base, out);
            for e in items.iter().flat_map(|s| s.exprs()) {
                assigned_names_in_expr(e, out);
            }
        }
        Expr::List(es) | Expr::SetLit(es) | Expr::Tuple(es) => {
            for e in es {
                assigned_names_in_expr(e, out);
            }
        }
        Expr::ListComp { expr, iter, cond, .. } => {
            assigned_names_in_expr(expr, out);
            assigned_names_in_expr(iter, out);
            if let Some(c) = cond {
                assigned_names_in_expr(c, out);
            }
        }
        Expr::Map(pairs) => {
            for (k, v) in pairs {
                assigned_names_in_expr(k, out);
                assigned_names_in_expr(v, out);
            }
        }
        Expr::Interp(parts) => {
            for p in parts {
                if let InterpPart::Expr(e, _) = p {
                    assigned_names_in_expr(e, out);
                }
            }
        }
        Expr::Field { base, .. } => assigned_names_in_expr(base, out),
        Expr::Try { expr } => assigned_names_in_expr(expr, out),
        Expr::StructLit { base, fields, .. } => {
            base.iter().for_each(|b| assigned_names_in_expr(b, out));
            for (_, v) in fields {
                assigned_names_in_expr(v, out);
            }
        }
        Expr::MakeChan(c) => {
            if let Some(c) = c {
                assigned_names_in_expr(c, out);
            }
        }
        Expr::Recv(e) | Expr::Go(e) | Expr::Spawn(e) => assigned_names_in_expr(e, out),
        Expr::Train { model, config, .. } => {
            assigned_names_in_expr(model, out);
            for (_, e) in config { assigned_names_in_expr(e, out); }
        }
        Expr::Infer { model, input, .. } | Expr::Embed { model, input } => {
            assigned_names_in_expr(model, out);
            assigned_names_in_expr(input, out);
        }
        Expr::Range { start, end, .. } => {
            assigned_names_in_expr(start, out);
            assigned_names_in_expr(end, out);
        }
        Expr::If { cond, then_block, else_block } => {
            assigned_names_in_expr(cond, out);
            assigned_names_in_block(then_block, out);
            if let Some(eb) = else_block {
                assigned_names_in_block(eb, out);
            }
        }
        Expr::Match { scrutinee, arms } => {
            assigned_names_in_expr(scrutinee, out);
            for a in arms {
                a.guard.iter().for_each(|g| assigned_names_in_expr(g, out));
                assigned_names_in_block(&a.body, out);
            }
        }
    }
}

/// Baixa um `Program` para a `MirProgram`. Sempre devolve um programa (nunca falha):
/// o que não compila vira `Dynamic`, registado na MIR — a decisão é localizada.
pub fn lower_to_mir(prog: &Program) -> MirProgram {
    // Um `int` guardado num `dyn` sai de uma função `-> float` ainda como `int`. A função que devolva um
    // valor dinâmico nesse caso só se descobre ao baixar o corpo: repete-se, com o retorno `Dynamic`.
    let mut loose = std::collections::HashSet::new();
    let mut heap = std::collections::HashSet::new();
    loop {
        let (mut mir, found) = lower_pass(prog, &heap, &loose);
        let before = loose.len();
        loose.extend(found);
        if loose.len() > before {
            continue;
        }
        // Cada volta acrescenta pelo menos um struct: os que já lá estão não voltam a ser pedidos.
        let more = crate::tail::lower(&mut mir);
        if more.is_empty() {
            return mir;
        }
        heap.extend(more);
    }
}

/// Uma passagem do lowering. `heap` são os structs só com escalares que mesmo assim têm de ir para o heap (ver
/// `tail`); `loose`, as funções `-> float` cujo valor circula como `Dynamic`. Devolve também as `loose` que se
/// descobriram agora.
fn lower_pass(
    prog: &Program,
    heap: &std::collections::HashSet<u32>,
    loose: &std::collections::HashSet<String>,
) -> (MirProgram, std::collections::HashSet<String>) {
    let mut out = MirProgram::default();
    // Os factos de tipo certos do typeck (AEP-0039 F4): o retorno inferido das funções sem
    // anotação e o tipo de cada `let` certo. Ver `ayize_typeck::table`.
    let table = ayize_typeck::type_table(prog);

    // 0) regista os structs. Cada campo guarda o seu tipo MIR DECLARADO:
    //    - se TODOS os campos forem escalares (int/float/bool) → caminho RÁPIDO (agregado escalar
    //      numa `alloca`, sem refcount; `MirStruct::is_heap() == false`);
    //    - se ALGUM campo for não-escalar mas suportado (string/lista/…) → caminho de HEAP
    //      (`AyStruct` refcontado). Os campos guardam o tipo declarado (Str/List/I64/…); o codegen
    //      do caminho de heap BOXA cada campo num `AyValue` na construção (slot uniforme na célula)
    //      e DESBOXA-o de volta ao tipo declarado na leitura. Assim `u.age` continua a ser um
    //      `int` (não um `Dynamic`), e o resto do lowering trata-o como antes.
    //    - um campo GENUINAMENTE fora do subset (`Unsupported`, ex.: tipo nomeado desconhecido)
    //      continua a envenenar QUALQUER uso do struct (fallback).
    let mut struct_idx: HashMap<String, u32> = HashMap::new();
    // `type` e `struct` (v0.3) registam-se da mesma forma — sem isto, um programa
    // struct+impl era invisível ao JIT/AOT (só prog.types era percorrido).
    // O 3º elemento diz se o struct é GENÉRICO (`struct Caixa<T>`): os genéricos são apagados
    // só no interpretador; aqui um `T` poderia até resolver para um struct homónimo, por isso
    // todos os campos de um struct genérico ficam `Unsupported` (fallback para o interpretador).
    let record_fields: Vec<(&String, &Vec<ayize_parser::ast::Field>, bool)> = prog
        .types
        .iter()
        .map(|t| (&t.name, &t.fields, false))
        .chain(prog.structs.iter().map(|s| (&s.name, &s.fields, !s.type_params.is_empty())))
        .collect();
    for (name, flds, generic) in record_fields {
        struct_idx.insert(name.clone(), out.structs.len() as u32);
        let fields = flds
            .iter()
            .map(|fld| {
                let ty = if generic {
                    Ty::Unsupported
                } else {
                    resolve_ty(&struct_idx, fld.ty.as_ref()).unwrap_or(Ty::Unsupported)
                };
                (fld.name.clone(), ty)
            })
            .collect();
        out.structs.push(MirStruct {
            boxed: heap.contains(&(out.structs.len() as u32)),
            name: name.clone(),
            fields,
        });
    }

    // 0.5) regista os enums (tipos-soma). O índice no `out.enums` é o `type_id`; o índice de
    //      uma variante é o seu `variant_id`. Construímos também um mapa `nome-da-variante →
    //      (type_id, variant_id, aridade)` para o lowering resolver `Circle(2.0)`/`Empty`/`match`.
    //      As variantes são GLOBAIS pelo nome (como o env do interpretador, que define `Circle`/
    //      `Empty` no escopo de topo) — um nome duplicado entre enums seria ambíguo (raro; o
    //      interpretador também sobrescreveria); ficamos com o ÚLTIMO, sem envenenar.
    let mut variant_idx: HashMap<String, (u32, u32, usize)> = HashMap::new();
    let mut sized_variants: std::collections::HashSet<(u32, u32)> = std::collections::HashSet::new();
    for e in &prog.enums {
        let type_id = out.enums.len() as u32;
        let variants: Vec<(String, usize)> = e
            .variants
            .iter()
            .enumerate()
            .map(|(vi, v)| {
                if v.fields.iter().any(ayize_parser::num::in_type) {
                    sized_variants.insert((type_id, vi as u32));
                }
                variant_idx.insert(v.name.clone(), (type_id, vi as u32, v.fields.len()));
                (v.name.clone(), v.fields.len())
            })
            .collect();
        out.enums.push(MirEnum {
            name: e.name.clone(),
            variants,
        });
    }

    // 1) índice + ASSINATURA (params/ret) de cada função (topo + métodos), ANTES de
    //    baixar qualquer corpo — para que uma chamada saiba a assinatura do alvo mesmo
    //    que o seu corpo ainda não tenha sido baixado (ex.: `main` chama `fib`).
    let mut sigs: Vec<(Vec<Ty>, Ty)> = Vec::new();
    for f in &prog.functions {
        let idx = out.func_idx.len() as u32;
        out.func_idx.insert(f.name.clone(), idx);
        sigs.push(fn_signature(&struct_idx, &out.enums, f, None, table.fn_ret.get(&f.name), loose.contains(&f.name)));
    }
    // A união dos métodos: os inline de cada `type` + os de cada bloco `impl`
    // (paridade com o env do interpretador, onde os `impl` são registados DEPOIS
    // e por isso vencem um homónimo — aqui, substituem a entrada anterior para
    // manter os índices de `sigs`/`functions` alinhados com `func_idx`).
    let mut methods: Vec<(String, &ayize_parser::ast::Function, Option<u32>)> = Vec::new();
    // Métodos de um `impl Caixa<T>` genérico: envenenados depois do lowering (fallback).
    let mut generic_methods: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut method_pos: HashMap<String, usize> = HashMap::new();
    for t in &prog.types {
        let self_ty = struct_idx.get(&t.name).copied();
        for m in &t.methods {
            let name = format!("{}.{}", t.name, m.name);
            method_pos.insert(name.clone(), methods.len());
            methods.push((name, m, self_ty));
        }
    }
    for blk in &prog.impl_blocks {
        let self_ty = struct_idx.get(&blk.for_type).copied();
        for (i, m) in blk.methods.iter().enumerate() {
            // Getters/setters de propriedades (`@property`/`@setter`) ainda não têm
            // caminho nativo: o `x.prop` seria baixado como um acesso a campo. Ganham um
            // nome próprio e a assinatura envenenada abaixo → o programa inteiro cai no
            // interpretador (a verdade), em vez de compilar algo errado.
            let name = match blk.kind(i) {
                ayize_parser::ast::MethodKind::Plain => format!("{}.{}", blk.for_type, m.name),
                ayize_parser::ast::MethodKind::Getter => format!("{}.@get:{}", blk.for_type, m.name),
                ayize_parser::ast::MethodKind::Setter => format!("{}.@set:{}", blk.for_type, m.name),
            };
            if !blk.type_params.is_empty() {
                generic_methods.insert(name.clone());
            }
            match method_pos.get(&name) {
                Some(&i) => methods[i] = (name, m, self_ty), // impl vence (como no env)
                None => {
                    method_pos.insert(name.clone(), methods.len());
                    methods.push((name, m, self_ty));
                }
            }
        }
    }
    for (name, m, self_ty) in &methods {
        let idx = out.func_idx.len() as u32;
        out.func_idx.insert(name.clone(), idx);
        sigs.push(if name.contains(".@") || generic_methods.contains(name) {
            (vec![Ty::Unsupported], Ty::Unsupported)
        } else {
            fn_signature(&struct_idx, &out.enums, m, *self_ty, None, loose.contains(name))
        });
    }

    // 2) baixa os corpos (na MESMA ordem em que os índices foram atribuídos). As lambdas
    //    descobertas durante o lowering são ICADAS para funções de topo, acumuladas no `lifted`
    //    com índices `base + i` (acima de TODAS as funções/métodos), e anexadas no fim — por isso
    //    o `base` é o nº total de funções+métodos já registadas.
    let base = out.func_idx.len() as u32;
    // os nomes dos módulos importados (`import math` → `"math"`), para o lowering reconhecer
    // `math.sqrt(...)` como uma chamada à stdlib (AEP-0022). O 1º elemento de cada par é o nome.
    let imports: std::collections::HashSet<String> =
        prog.imports.iter().map(|i| i.module.clone()).collect();
    // os nomes dos parâmetros de cada função/método (com o `self`), para reordenar os
    // argumentos nomeados (`f(valor: 5, de: "Rui")`) como o interpretador os liga.
    let mut params: HashMap<String, Vec<String>> = HashMap::new();
    for f in &prog.functions {
        params.insert(f.name.clone(), f.params.iter().map(|p| p.name.to_string()).collect());
    }
    for (name, m, _) in &methods {
        params.insert(name.clone(), m.params.iter().map(|p| p.name.to_string()).collect());
    }
    let keys = prog
        .functions
        .iter()
        .chain(methods.iter().map(|(_, m, _)| *m))
        .map(|f| (f.params.iter().map(|p| key_annotation(p.ty.as_ref())).collect(), key_annotation(f.ret.as_ref())))
        .collect();
    // Os tipos que uma chamada ou um `return` têm de provar (ver `needs_proof`).
    let mut wants: HashMap<String, Vec<Option<Type>>> = HashMap::new();
    let mut rets: HashMap<String, Type> = HashMap::new();
    let named = prog.functions.iter().map(|f| (&f.name, f));
    for (name, f) in named.chain(methods.iter().map(|(name, m, _)| (name, *m))) {
        let want = |t: &Option<Type>| t.clone().filter(|t| needs_proof(&out.enums, t));
        wants.insert(name.clone(), f.params.iter().map(|p| want(&p.ty)).collect());
        if let Some(t) = want(&f.ret) {
            rets.insert(name.clone(), t);
        }
    }
    let lifted = std::cell::RefCell::new(LiftAccum {
        base,
        funcs: Vec::new(),
        imports,
        params,
        keys,
        wants,
        rets,
        loose: std::collections::HashSet::new(),
        table,
        sized_variants,
        divergences: Vec::new(),
    });
    for f in &prog.functions {
        let mf = lower_function(&out, &lifted, &sigs, &struct_idx, &variant_idx, &f.name, f);
        out.functions.push(mf);
    }
    for (name, m, _) in &methods {
        let mut mf = lower_function(&out, &lifted, &sigs, &struct_idx, &variant_idx, name, m);
        if generic_methods.contains(name) {
            mf.ret = Ty::Unsupported;
        }
        out.functions.push(mf);
    }

    // 3) anexa as funções içadas (lambda-lifted), por ordem de índice. `out.functions.len()` é
    //    agora exactamente `base`, por isso os índices `base + i` que o lowering atribuiu batem.
    debug_assert_eq!(out.functions.len() as u32, base);
    let acc = lifted.into_inner();
    for mf in acc.funcs {
        out.functions.push(mf);
    }
    out.type_divergences = acc.divergences;

    (out, acc.loose)
}

/// O tipo de um parâmetro numa assinatura. Uma chave do `crypto` é um `AyValue`: quem chama só a passa se souber que
/// é desse tipo, porque o interpretador confere-o. Não vale para as lambdas, que ninguém confere.
fn sig_ty(struct_idx: &HashMap<String, u32>, enums: &[MirEnum], p: &Param) -> Ty {
    if key_annotation(p.ty.as_ref()).is_some() {
        return Ty::Dynamic;
    }
    param_ty(struct_idx, enums, p)
}

/// A assinatura `(tipos dos params, tipo de retorno)` de uma função/método. O 1º
/// parâmetro de um método é `self` (o struct). Sem anotações → `I64` (como o `llvm.rs`).
fn fn_signature(
    struct_idx: &HashMap<String, u32>,
    enums: &[MirEnum],
    f: &Function,
    self_ty: Option<u32>,
    inferred: Option<&ayize_typeck::Ty>,
    loose: bool,
) -> (Vec<Ty>, Ty) {
    // Genéricos (`fn f<T>`): apagados só no interpretador — o backend nativo não os
    // monomorfiza, por isso a assinatura é envenenada (fallback; `build --native` recusa).
    if !f.type_params.is_empty() {
        return (vec![Ty::Unsupported], Ty::Unsupported);
    }
    let mut params: Vec<Ty> = Vec::new();
    if let Some(si) = self_ty {
        if f.params.is_empty() {
            // método sem self → assinatura "envenenada" (Unsupported) para forçar fallback.
            return (vec![Ty::Unsupported], Ty::Unsupported);
        }
        params.push(Ty::Struct(si));
        for p in &f.params[1..] {
            params.push(sig_ty(struct_idx, enums, p));
        }
    } else {
        for p in &f.params {
            params.push(sig_ty(struct_idx, enums, p));
        }
    }
    // `-> SealKey`: um `AyValue`; cada `return` confere que é mesmo essa chave.
    if key_annotation(f.ret.as_ref()).is_some() {
        return (params, Ty::Dynamic);
    }
    // Sem anotação de retorno, INFERIMOS: se o corpo não tem nenhum `return <valor>`,
    // a função devolve unidade (`Ty::Unit`) — ex.: `fn main() { print(...) }`. Se tiver
    // algum `return <valor>`, mantemos o default histórico `I64` (o type-check do
    // lowering envenena depois se o valor de retorno não for I64). Isto destrava um
    // `main` que só faz `print` (retorno unidade) sem mudar funções escalares existentes.
    let ret = match resolve_ty(struct_idx, f.ret.as_ref()) {
        _ if f.ret.as_ref().is_some_and(|t| needs_proof(enums, t)) => Ty::Dynamic,
        // `-> ()` escrito é o mesmo que não o escrever.
        _ if matches!(&f.ret, Some(Type::Tuple(ts)) if ts.is_empty()) && !body_has_value_return(&f.body) && !body_returns_result(&f.body) => Ty::Unit,
        Some(Ty::F64) if loose => Ty::Dynamic,
        Some(t) => t,
        // Uma função que devolve `Ok(..)`/`Err(..)` ou usa `?` produz um `Result` (Dynamic):
        // o interpretador re-embrulha um `?`-propagado como `Err(e)`, por isso o retorno é
        // sempre um Result. Inferimos `Dynamic` para que `Ret(Result)` tipe e o `?` possa
        // propagar. (Verificado ANTES do default I64 para não divergir.)
        None if body_returns_result(&f.body) => Ty::Dynamic,
        // O typeck provou o tipo de todos os `return` (AEP-0039 F4): um primitivo em vez do
        // `AyValue`. Se o lowering de algum `return` der outro tipo, o `Stmt::Return` envenena
        // (fallback), por isso uma tabela errada custa cobertura, nunca código errado.
        None if inferred.and_then(mir_prim).is_some() => inferred.and_then(mir_prim).unwrap_or(Ty::Dynamic),
        // Uma função SEM anotação de retorno que devolve um valor é dinâmica no interpretador
        // (devolve o que calcular — int, float, enum, …). Modelamo-la como `Dynamic` (`AyValue`):
        // o `Stmt::Return` boxa o valor tipado, e o chamador desboxa/reboxa conforme o contexto.
        // (Antes era `I64` por heurística; `Dynamic` é honesto e destrava `fn area(s) { match … }`.)
        None if body_has_value_return(&f.body) => Ty::Dynamic,
        None => Ty::Unit,
    };
    (params, ret)
}

/// `true` se o bloco contém algum `return <expr>` (recursivamente, dentro de
/// if/while/loop/for/match). Usado para inferir o retorno unidade de funções sem
/// anotação (`fn main() { ... }`).
fn body_has_value_return(block: &Block) -> bool {
    block.iter().any(|sp| stmt_has_value_return(&sp.node))
}

fn stmt_has_value_return(s: &Stmt) -> bool {
    match s {
        Stmt::Return(Some(_)) => true,
        Stmt::If {
            then_block,
            else_block,
            ..
        } => {
            body_has_value_return(then_block)
                || else_block.as_ref().is_some_and(body_has_value_return)
        }
        Stmt::While { body, .. } | Stmt::Loop { body } | Stmt::For { body, .. } => {
            body_has_value_return(body)
        }
        Stmt::Match { arms, .. } => arms.iter().any(|a| body_has_value_return(&a.body)),
        _ => false,
    }
}

/// `true` se o corpo da função produz um `Result` como valor de retorno: tem um `return
/// Ok(..)`/`return Err(..)`, OU usa o operador `?` em qualquer ponto (o `?` propaga um `Err`
/// para FORA da função, logo o retorno é um Result). Usado por `fn_signature` para inferir o
/// tipo de retorno `Dynamic` (Result) quando não há anotação. Varre statements + expressões.
fn body_returns_result(block: &Block) -> bool {
    block.iter().any(|sp| stmt_returns_result(&sp.node))
}

fn stmt_returns_result(s: &Stmt) -> bool {
    match s {
        Stmt::Return(Some(e)) => expr_is_result_ctor(e) || expr_has_try(e),
        Stmt::Return(None) => false,
        Stmt::Let { value, .. } | Stmt::Assign { value, .. } | Stmt::Expr(value) => {
            expr_has_try(value)
        }
        Stmt::LetPat { value, .. } => expr_has_try(value),
        Stmt::SetField { value, .. } | Stmt::SetIndex { value, .. } => expr_has_try(value),
        Stmt::If {
            cond,
            then_block,
            else_block,
        } => {
            expr_has_try(cond)
                || body_returns_result(then_block)
                || else_block.as_ref().is_some_and(body_returns_result)
        }
        Stmt::While { cond, body } => expr_has_try(cond) || body_returns_result(body),
        Stmt::Loop { body } => body_returns_result(body),
        Stmt::For { iter, body, .. } => expr_has_try(iter) || body_returns_result(body),
        Stmt::Match { scrutinee, arms } => {
            expr_has_try(scrutinee) || arms.iter().any(|a| body_returns_result(&a.body))
        }
        _ => false,
    }
}

/// `true` se `e` é um construtor de Result `Ok(..)`/`Err(..)` (chamada a `Ok`/`Err`).
fn expr_is_result_ctor(e: &Expr) -> bool {
    matches!(e, Expr::Call { callee, .. }
        if matches!(callee.as_ref(), Expr::Ident(n, _) if n == "Ok" || n == "Err"))
}

/// `true` se `e` contém um operador `?` (`Expr::Try`) em qualquer subexpressão. Conservador:
/// só precisa de detectar a PRESENÇA de `?` (que torna o retorno da função um Result).
fn expr_has_try(e: &Expr) -> bool {
    match e {
        Expr::Try { .. } => true,
        Expr::Binary { left, right, .. } => expr_has_try(left) || expr_has_try(right),
        Expr::Unary { expr, .. } => expr_has_try(expr),
        Expr::Call { callee, args } => {
            expr_has_try(callee) || args.iter().any(|a| expr_has_try(a.expr()))
        }
        Expr::Field { base, .. } => expr_has_try(base),
        Expr::Index { base, index } => expr_has_try(base) || expr_has_try(index),
        Expr::Slice { base, start, end, .. } => {
            expr_has_try(base) || [start, end].into_iter().flatten().any(|e| expr_has_try(e))
        }
        Expr::MultiIndex { base, items } => {
            expr_has_try(base) || items.iter().flat_map(|s| s.exprs()).any(expr_has_try)
        }
        _ => false,
    }
}

/// O acumulador PARTILHADO das funções içadas (lambda-lifted). Vive em `lower_to_mir` e é
/// referenciado por todos os `Ctx` (via `RefCell`, para mutação partilhada durante o lowering).
/// As lambdas são descobertas durante o lowering dos corpos; cada uma recebe um índice
/// `base + posição` (acima dos índices das funções de topo/métodos), e o seu `MirFunction` içado é
/// acumulado aqui para ser anexado a `MirProgram.functions` no fim, na MESMA ordem dos índices.
struct LiftAccum {
    /// Nº de funções de topo + métodos (a base dos índices das funções içadas).
    base: u32,
    /// As funções içadas, por ordem de índice (`base + i`).
    funcs: Vec<MirFunction>,
    /// Os módulos IMPORTADOS pelo programa (`import math` → `"math"`) — para o lowering decidir se
    /// `math.sqrt(...)` é uma chamada à stdlib (AEP-0022). Partilhado por todos os `Ctx` via o
    /// mesmo `RefCell` que já transporta as funções içadas (evita threadar um novo argumento por
    /// toda a cadeia de lowering). Só-lido durante o lowering dos corpos.
    imports: std::collections::HashSet<String>,
    /// Os nomes dos parâmetros de cada função de topo e de cada método `"Tipo.metodo"` (o 1º é o
    /// `self`). Só-lido; usado por `named_call_args`.
    params: HashMap<String, Vec<String>>,
    /// As chaves do `crypto` nas assinaturas, por índice de função: as dos parâmetros e a do retorno.
    keys: Vec<(Vec<Option<KeyTy>>, Option<KeyTy>)>,
    /// Por função, o tipo de cada parâmetro que a chamada tem de provar (ver `needs_proof`). Só-lido.
    wants: HashMap<String, Vec<Option<Type>>>,
    /// Por função, o tipo de retorno que cada `return` tem de provar. Só-lido.
    rets: HashMap<String, Type>,
    /// As funções `-> float` que devolvem um valor dinâmico (ver `lower_to_mir`).
    loose: std::collections::HashSet<String>,
    /// A side-table de tipos do typeck (AEP-0039 F4). Só-lida.
    table: ayize_typeck::TypeTable,
    /// As variantes `(type_id, variant_id)` com um campo de tamanho fixo (`A(u8)`): construí-las
    /// envenena, porque os campos fluem como `Dynamic` e o tipo perdia-se.
    sized_variants: std::collections::HashSet<(u32, u32)>,
    /// Os `let` em que o tipo do lowering contradiz o da tabela (ver `Stmt::Let`).
    divergences: Vec<String>,
}

/// O tipo MIR de um primitivo da side-table.
fn mir_prim(t: &ayize_typeck::Ty) -> Option<Ty> {
    match t {
        ayize_typeck::Ty::Int => Some(Ty::I64),
        ayize_typeck::Ty::Float => Some(Ty::F64),
        ayize_typeck::Ty::Bool => Some(Ty::Bool),
        ayize_typeck::Ty::Str => Some(Ty::Str),
        _ => None,
    }
}

/// O contexto de lowering de UMA função.
struct Ctx<'a> {
    prog: &'a MirProgram,
    /// O acumulador partilhado das lambdas içadas (ver `LiftAccum`).
    lifted: &'a std::cell::RefCell<LiftAccum>,
    /// assinaturas `(params, ret)` indexadas por `func_idx` — para resolver chamadas
    /// antes de os corpos-alvo terem sido baixados.
    sigs: &'a [(Vec<Ty>, Ty)],
    struct_idx: &'a HashMap<String, u32>,
    /// nome-da-variante → `(type_id, variant_id, aridade)` — para resolver a construção de uma
    /// variante (`Circle(2.0)`/`Empty`) e os padrões de `match` (variante → switch + ligação dos
    /// campos). Construído em `lower_to_mir` a partir dos `enum` decls do programa.
    variant_idx: &'a HashMap<String, (u32, u32, usize)>,
    b: FnBuilder,
    /// nome-fonte → o local que o guarda + o tipo do local.
    scope: Vec<HashMap<String, (LocalId, Ty)>>,
    /// pilha de ciclos: `(bloco de continuação/cabeça, bloco de saída)`.
    loops: Vec<(BlockId, BlockId)>,
    /// dispara assim que algo fora do subset é encontrado — a função vira fallback.
    poisoned: bool,
    /// Mapas/conjuntos circulam como `Ty::Dynamic` (um `AyValue` com tag Map/Set), por isso o
    /// sistema de tipos da MIR não os distingue. Esta tabela rastreia qual `ValueId` é um
    /// mapa/conjunto CONHECIDO em compile-time (pelo literal ou método que o produziu), para
    /// despachar `m[k]`/`.keys()`/`for k in m`/etc. — só onde a forma é inequívoca. Um
    /// `Dynamic` ausente da tabela é tratado como um valor dinâmico genérico (Result/escalar/…).
    dyn_kind: HashMap<u32, DynKind>,
    /// O `DynKind` rastreado por LOCAL (slot) — para o `Load` reconstituir o kind de um mapa/
    /// conjunto guardado num `let`. Indexado por `LocalId.0`.
    local_kind: HashMap<u32, DynKind>,
    /// Os nomes que são ALVO de uma `Stmt::Assign` neste corpo de função (recursivo). Uma lambda
    /// que capture um destes nomes cai em fallback: a captura tem semântica VIVA/partilhada no
    /// interpretador (snapshot ≠ live), que o backend nativo não modela (captura por valor).
    assigned: std::collections::HashSet<String>,
    /// Os nomes cujo CAMPO é mutado (`x.f = ...`) neste corpo de função (recursivo, inclui os corpos
    /// das lambdas). Usado para decidir se um struct de CAMINHO RÁPIDO capturado por uma closure pode
    /// ser boxado por cópia (`StructBoxDyn`): se for mutado por campo, a cópia divergiria do
    /// interpretador (semântica de referência) → fallback. (Os de heap são refcontados — partilham.)
    field_mutated: std::collections::HashSet<String>,
    /// O span (bytes) do statement a baixar: a chave da side-table de tipos.
    span: (usize, usize),
    /// O span do primeiro statement (o mais interior) em que `poisoned` passou a `true`.
    first_poison: Option<(usize, usize)>,
    /// O tipo que cada `return` de um lambda anotado tem de devolver.
    ret_check: Option<Ty>,
    /// A função declara que devolve esta chave: cada `return` tem de a dar.
    ret_key: Option<KeyTy>,
    /// O tipo de retorno que cada `return` desta função tem de provar (ver `needs_proof`).
    ret_want: Option<Type>,
    /// O tipo escrito na fonte de cada local que nunca é reatribuído (ver `declared`).
    local_decl: HashMap<u32, Type>,
    /// O tipo escrito dos elementos da lista que o `for` a baixar percorre (ver `declared`).
    elem_decl: Option<Type>,
}

/// As anotações de um lambda. O valor continua `Dynamic` (um `float` pode receber um `int`, e fica `int`):
/// o `Unbox` só confere a etiqueta, e um tipo errado acende o erro.
struct LambdaChecks {
    params: Vec<Option<Ty>>,
    ret: Option<Ty>,
}

/// O tipo que o nativo sabe conferir numa anotação. `Some(None)`: não há nada a conferir. `None`: há, e o
/// nativo não sabe (elementos de uma lista, structs, funções…); o lambda fica no interpretador.
fn checkable(ctx: &Ctx, t: Option<&ayize_parser::ast::Type>) -> Option<Option<Ty>> {
    use ayize_parser::ast::Type;
    match t {
        None | Some(Type::Dyn) => Some(None),
        Some(Type::Named(n)) if ctx.struct_idx.contains_key(n) => None,
        Some(Type::Named(n)) => match n.as_str() {
            "int" => Some(Some(Ty::I64)),
            "float" => Some(Some(Ty::F64)),
            "bool" => Some(Some(Ty::Bool)),
            "string" | "str" => Some(Some(Ty::Str)),
            "any" => Some(None),
            _ => None,
        },
        Some(_) => None,
    }
}

/// O "sabor" de um valor `Ty::Dynamic` que o lowering CONSEGUE identificar estaticamente: um
/// mapa ou um conjunto (pelo literal/método que o criou). Permite despachar as operações
/// específicas (índice de mapa, métodos de conjunto, iteração) sem um novo tipo na MIR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DynKind {
    Map,
    Set,
    /// Um handle OPACO da stdlib (Tensor/Var/Frame/Regex/Rng/Complex/Matrix/… — AEP-0022 Fase 2).
    /// Atribuído ao resultado de uma `is_object_fn` (construtor que devolve um Object) ou de um
    /// `StdMethod` que devolve um Object. Um `.metodo()` sobre um valor com este kind despacha por
    /// `StdMethod` (a ponte → `call_method`), em vez de envenenar — porque o receptor é
    /// COMPROVADAMENTE um Object, sem risco de regressão (um não-Object nunca recebe este kind).
    Object,
    /// Uma `Column` ou `LazyColumn` (AEP-0072): um `Object` com operadores, que dão outra coluna e não
    /// um `bool`. Os métodos despacham como os de `Object`.
    Column,
    /// `coluna.rolling(n)`: todos os métodos dão uma coluna.
    Rolling,
    /// Um `Result` cujo `Ok` é COMPROVADAMENTE um `Object` — o resultado de um construtor falível
    /// `fn_returns_result_object` (`sql.sqlite`/`net.listen`/`regex.new`/`sci.matrix`/…). NÃO é
    /// directamente methodável (é um Result); o `?`/`unwrap` desempacota-o e marca o payload como
    /// `Object` (ver `lower_try`), permitindo `let conn = ctor(...)?  conn.metodo(...)`.
    ResultObject,
    /// O `Result<bytes>` de `bytes.read`: o `?` dá um `Ty::Bytes` (ver `lower_try`).
    ResultBytes,
    /// Um `FfiBuffer` (AEP-0037): um `Object` cujo `bytes()` dá um `Ty::Bytes`.
    FfiBuffer,
    /// Uma chave do `crypto`, de um tipo conhecido (AEP-0063).
    Key(KeyTy),
    /// Um `Result` cujo `Ok` é uma chave.
    ResultKey(KeyTy),
    /// Um par do `crypto` (`sign_keypair`, `encapsulate`), e o `Result` dele.
    Pair(KeyPart, KeyPart),
    ResultPair(KeyPart, KeyPart),
}

impl Ctx<'_> {
    fn lookup(&self, name: &str) -> Option<(LocalId, Ty)> {
        for s in self.scope.iter().rev() {
            if let Some(v) = s.get(name) {
                return Some(v.clone());
            }
        }
        None
    }
    fn define(&mut self, name: &str, local: LocalId, ty: Ty) {
        self.scope
            .last_mut()
            .unwrap()
            .insert(name.to_string(), (local, ty));
    }
    fn push_scope(&mut self) {
        self.scope.push(HashMap::new());
    }
    fn pop_scope(&mut self) {
        self.scope.pop();
    }
    /// `true` se `name` é um módulo IMPORTADO pelo programa (`import math` → reconhece `"math"`).
    /// Usado para decidir se `math.sqrt(...)` é uma chamada à stdlib (AEP-0022). Um nome que
    /// também é um local (shadow) NÃO conta — o chamador verifica o escopo primeiro.
    fn is_imported_module(&self, name: &str) -> bool {
        self.lifted.borrow().imports.contains(name)
    }

    /// `true` se algum struct do programa tem um campo ou um método com este nome.
    fn program_has_member(&self, name: &str) -> bool {
        self.prog.structs.iter().any(|s| {
            s.fields.iter().any(|(f, _)| f == name) || self.prog.func_idx.contains_key(&format!("{}.{name}", s.name))
        })
    }

    /// Marca a função como não-compilável (fallback ao interpretador) e devolve um valor
    /// `Unsupported`.
    fn poison(&mut self) -> MVal {
        self.poisoned = true;
        self.b.emit(MInst::Unsupported, Ty::Unsupported)
    }

    /// O tipo de um `ValueId` já emitido.
    fn ty_of(&self, v: MVal) -> Ty {
        self.b.value_types[v.0 as usize].clone()
    }

    /// Embrulha `v` (de tipo `from`) num `AyValue` (`Ty::Dynamic`). Se já for `Dynamic`,
    /// devolve-o tal-e-qual. Tipos boxáveis: escalares, `Str`, `List(Dynamic)`. Caso
    /// contrário (struct/tuplo/lista escalar/…) → `poison` (não há tag de payload nesta fatia).
    /// Boxa um valor para `Dynamic` para entrar num CONTENTOR dinâmico (mapa/lista de elementos
    /// dinâmicos) ou cruzar a ponte da stdlib. Aceita o que `box_to_dynamic` aceita E AINDA as listas
    /// ESCALARES (`list<int>`/`list<float>`), convertendo-as numa lista-dinâmica *tagged* via
    /// `ScalarListToDyn` (a forma que a ponte marshala de volta a `Value::List` — provado pelos HOFs).
    /// Permite `{"a": [1,2,3]}` / `data.from_cols({...})` compilarem (antes envenenava). AEP-0023 f3.
    fn box_value_for_dyn_container(&mut self, v: MVal) -> MVal {
        let from = self.ty_of(v);
        match &from {
            Ty::List(e) if matches!(**e, Ty::I64 | Ty::F64) => {
                let elem_is_float = matches!(**e, Ty::F64);
                self.b.emit(MInst::ScalarListToDyn { list: v, elem_is_float }, Ty::Dynamic)
            }
            _ => self.box_to_dynamic(v),
        }
    }

    fn box_to_dynamic(&mut self, v: MVal) -> MVal {
        let from = self.ty_of(v);
        match from {
            Ty::Dynamic => v,
            Ty::I64 | Ty::F64 | Ty::Bool | Ty::Str | Ty::Bytes | Ty::List(_)
                if matches!(from, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Str | Ty::Bytes)
                    || matches!(&from, Ty::List(e) if e.is_dynamic()) =>
            {
                self.b.emit(MInst::Box { value: v, from_ty: from }, Ty::Dynamic)
            }
            // um struct de HEAP já é um objecto refcontado (`AyStruct`, tag Struct); boxá-lo é
            // só embrulhar o ponteiro num `AyValue` (+1).
            Ty::Struct(idx) if self.prog.structs[idx as usize].is_heap() => {
                self.b.emit(MInst::Box { value: v, from_ty: from }, Ty::Dynamic)
            }
            // um struct de CAMINHO RÁPIDO (campos escalares numa `alloca`) não é um objecto
            // refcontado → materializa-o numa célula `AyStruct` (`StructBoxDyn`) para fluir como
            // `Dynamic` (ex.: capturado por uma closure que acede aos seus campos via `DynField`).
            Ty::Struct(idx) => self
                .b
                .emit(MInst::StructBoxDyn { struct_idx: idx, base: v }, Ty::Dynamic),
            // listas escalares (`List(I64/F64)`), tuplos, etc. não têm tag de payload → fallback.
            _ => self.poison(),
        }
    }

    /// Boxa o valor de um CAMPO de um struct de heap num `AyValue` para o slot uniforme da célula.
    /// Aceita tudo o que o `box_to_dynamic` aceita E AINDA as listas escalares (`List(I64/F64)`) —
    /// o runtime (`box_list`/`unbox_list`) trata qualquer `AyList` (escalar ou dinâmica) pelo
    /// `kind` do cabeçalho. Um campo não-boxável (struct/tuplo aninhado) → fallback.
    fn box_field(&mut self, v: MVal) -> MVal {
        let from = self.ty_of(v);
        match from {
            Ty::List(_) => self.b.emit(MInst::Box { value: v, from_ty: from }, Ty::Dynamic),
            _ => self.box_to_dynamic(v),
        }
    }

    /// Desboxa um `AyValue` (`Dynamic`) de volta ao tipo `want`, se este for desboxável
    /// (escalar/`Str`/qualquer `List`). Para os outros tipos (struct aninhado) devolve o `Dynamic`
    /// tal-e-qual — fica utilizável onde um `Dynamic` o é. Usado pela leitura de um campo de um
    /// struct de heap (o slot é um `AyValue`).
    fn unbox_from_dynamic(&mut self, v: MVal, want: &Ty) -> MVal {
        match want {
            Ty::I64 | Ty::F64 | Ty::Bool | Ty::Str | Ty::Bytes | Ty::List(_) => {
                self.b.emit(MInst::Unbox { value: v, to_ty: want.clone() }, want.clone())
            }
            // já é `Dynamic`, ou um tipo sem desboxe directo → mantém o `AyValue`.
            _ => v,
        }
    }

    /// Confere o valor de um `return` contra a anotação do lambda.
    fn check_ret(&mut self, v: MVal) {
        if let Some(want) = self.ret_check.clone() {
            self.b.emit(MInst::Unbox { value: v, to_ty: want.clone() }, want);
        }
    }

    /// Marca um `ValueId` como um mapa/conjunto conhecido (para o despacho específico).
    fn mark_kind(&mut self, v: MVal, k: DynKind) -> MVal {
        self.dyn_kind.insert(v.0, k);
        v
    }

    /// O `DynKind` rastreado de um `ValueId` (se for um mapa/conjunto conhecido).
    fn kind_of(&self, v: MVal) -> Option<DynKind> {
        self.dyn_kind.get(&v.0).copied()
    }
}

#[allow(clippy::too_many_arguments)]
fn lower_function(
    prog: &MirProgram,
    lifted: &std::cell::RefCell<LiftAccum>,
    sigs: &[(Vec<Ty>, Ty)],
    struct_idx: &HashMap<String, u32>,
    variant_idx: &HashMap<String, (u32, u32, usize)>,
    name: &str,
    f: &Function,
) -> MirFunction {
    let (params, ret) = sigs[prog.func_idx[name] as usize].clone();
    let poisoned_sig = params.iter().any(Ty::is_unsupported) || ret.is_unsupported();

    // Os nomes ALVO de uma atribuição neste corpo: uma lambda que capture um deles cai em
    // fallback (captura viva ≠ snapshot). Calculado uma vez por função.
    let mut assigned: std::collections::HashSet<String> = std::collections::HashSet::new();
    assigned_names_in_block(&f.body, &mut assigned);
    let mut field_mutated: std::collections::HashSet<String> = std::collections::HashSet::new();
    field_mutated_names_in_block(&f.body, &mut field_mutated);

    let mut ctx = Ctx {
        prog,
        lifted,
        sigs,
        struct_idx,
        variant_idx,
        b: FnBuilder::new(name.to_string(), params.clone(), ret.clone()),
        scope: vec![HashMap::new()],
        loops: Vec::new(),
        poisoned: poisoned_sig,
        dyn_kind: HashMap::new(),
        local_kind: HashMap::new(),
        assigned,
        field_mutated,
        span: (0, 0),
        // Uma função `-> float` com o retorno dinâmico confere que devolve um número.
        ret_check: (ret.is_dynamic() && resolve_ty(struct_idx, f.ret.as_ref()) == Some(Ty::F64)).then_some(Ty::F64),
        ret_want: lifted.borrow().rets.get(name).cloned(),
        local_decl: HashMap::new(),
        elem_decl: None,
        first_poison: None,
        ret_key: key_annotation(f.ret.as_ref()),
    };

    // parâmetros → locais (carregados a partir do valor de entrada). Na MIR
    // modelamos cada parâmetro como um local inicializado; o codegen do llvm.rs
    // fará o store do argumento. Aqui basta declarar o local e ligá-lo ao nome.
    for (i, p) in f.params.iter().enumerate() {
        let ty = params.get(i).cloned().unwrap_or(Ty::Unsupported);
        let l = ctx.b.new_local(&p.name, ty.clone());
        // Quem chama já conferiu o tipo (`lower_call`).
        if let Some(k) = key_annotation(p.ty.as_ref()) {
            ctx.local_kind.insert(l.0, DynKind::Key(k));
        }
        if let Some(t) = p.ty.as_ref().filter(|_| !ctx.assigned.contains(p.name.as_str())) {
            ctx.local_decl.insert(l.0, t.clone());
        }
        ctx.define(&p.name, l, ty);
    }

    let terminated = lower_block(&mut ctx, &f.body);
    // se a função "cai fora" sem retornar:
    //   - retorno `Unit` → fecha com `Ret(None)` (função sem valor, ex.: só `print`);
    //   - retorno concreto (escalar/struct/…) → é um erro de programa no subset; marcamos
    //     Unsupported para cair no interpretador (a verdade).
    if !terminated && !ctx.b.is_terminated() {
        if matches!(ctx.b.ret, Ty::Unit) {
            ctx.b.terminate(Terminator::Ret(None));
        } else if ctx.b.ret.is_dynamic() && f.ret.is_none() {
            // sem anotação, o interpretador devolve `nil` (um `main` com `?` acaba quase sempre assim).
            let nil = ctx.b.emit(MInst::BoxNil, Ty::Dynamic);
            ctx.b.terminate(Terminator::Ret(Some(nil)));
        } else {
            ctx.poisoned = true;
            let d = ctx.b.emit(MInst::Unsupported, Ty::Unsupported);
            ctx.b.terminate(Terminator::Ret(Some(d)));
        }
    }

    // Se a função foi envenenada, garantimos que has_unsupported dispara: o retorno
    // passa a Unsupported. (Os nós Unsupported já marcam, mas isto torna o sinal robusto
    // mesmo que o envenenamento venha só da assinatura.)
    let mut mf = ctx.b.finish();
    if ctx.poisoned {
        mf.ret = Ty::Unsupported;
        mf.unsupported_at = Some(ctx.first_poison.unwrap_or((0, 0)));
    }
    mf
}

/// Baixa um bloco. Devolve `true` se o bloco terminou (todos os caminhos retornaram/
/// saltaram), de modo que o chamador não emite um fall-through.
fn lower_block(ctx: &mut Ctx, block: &Block) -> bool {
    ctx.push_scope();
    let mut terminated = false;
    for sp in block {
        if ctx.b.is_terminated() {
            // código após um terminador é inalcançável — ignora.
            terminated = true;
            break;
        }
        ctx.span = (sp.span.start, sp.span.end);
        let was_poisoned = ctx.poisoned;
        let ends = lower_stmt(ctx, &sp.node);
        // o primeiro statement que envenena; os aninhados (corpo de `if`/`for`) registam-se
        // antes do statement que os contém, por isso fica o mais interior.
        if ctx.poisoned && !was_poisoned && ctx.first_poison.is_none() {
            ctx.first_poison = Some((sp.span.start, sp.span.end));
        }
        if ends {
            terminated = true;
            break;
        }
    }
    ctx.pop_scope();
    terminated
}

/// Baixa um statement. Devolve `true` se terminou o fluxo do bloco (return/break/…).
fn lower_stmt(ctx: &mut Ctx, s: &Stmt) -> bool {
    match s {
        // `alvo op= valor` — no lowering reproduzimos a desugaring antiga (`alvo = alvo op
        // valor`) e baixamos ISSO, mantendo a cobertura de `+=` sobre nome/campo/índice do
        // backend compilado (antes da etapa 3 o parser já entregava `Assign`/`SetIndex`). A
        // avaliação-única do lugar é uma garantia do INTERPRETADOR; no subset compilável os
        // lugares não têm efeitos colaterais, logo o resultado é idêntico.
        Stmt::CompoundAssign { target, op, value } => {
            let bin = |place: Expr| Expr::Binary {
                op: op.clone(),
                left: Box::new(place),
                right: Box::new(value.clone()),
            };
            let desugared = match target {
                Expr::Ident(name, sp) => Stmt::Assign {
                    name: *name,
                    value: bin(Expr::Ident(*name, sp.clone())),
                },
                Expr::Field { base, name } => Stmt::SetField {
                    object: (**base).clone(),
                    field: name.clone(),
                    value: bin(Expr::Field { base: base.clone(), name: name.clone() }),
                },
                Expr::Index { base, index } => Stmt::SetIndex {
                    base: (**base).clone(),
                    index: (**index).clone(),
                    value: bin(Expr::Index { base: base.clone(), index: index.clone() }),
                },
                _ => {
                    ctx.poison();
                    return false;
                }
            };
            lower_stmt(ctx, &desugared)
        }
        Stmt::Return(Some(e)) => {
            let v = lower_expr_mir(ctx, e);
            // O interpretador NÃO coage o valor de retorno ao tipo declarado (devolve o
            // valor tal-e-qual). Exigimos tipo exacto; divergência → fallback. EXCEÇÃO: um
            // retorno `Dynamic` (função sem anotação que devolve um valor dinâmico — ex.: um
            // enum/Result) aceita um valor tipado, boxando-o para `AyValue` (como o interpretador,
            // que devolve o valor dinâmico tal-e-qual). Espelha a passagem de args para param Dynamic.
            // Uma função que declara uma chave só devolve o que se sabe ser essa chave.
            if ctx.ret_key.is_some_and(|k| ctx.kind_of(v) != Some(DynKind::Key(k))) {
                ctx.poisoned = true;
            }
            let ret = ctx.b.ret.clone();
            let vty = ctx.b.value_types[v.0 as usize].clone();
            let rv = if vty == ret {
                v
            } else if ret.is_dynamic() {
                ctx.box_to_dynamic(v)
            } else if vty.is_dynamic() && matches!(ret, Ty::I64 | Ty::Bool | Ty::Str | Ty::Bytes) {
                // O interpretador confere o retorno (E0555); aqui é o `Unbox` que confere a etiqueta.
                ctx.unbox_from_dynamic(v, &ret)
            } else {
                if vty.is_dynamic() && ret == Ty::F64 {
                    let name = ctx.b.name.clone();
                    ctx.lifted.borrow_mut().loose.insert(name);
                }
                ctx.poisoned = true;
                v
            };
            if ctx.ret_want.as_ref().is_some_and(|want| !proven(ctx, e, &vty, want)) {
                ctx.poisoned = true;
            }
            ctx.check_ret(rv);
            ctx.b.terminate(Terminator::Ret(Some(rv)));
            true
        }
        Stmt::Return(None) => {
            // `return` sem valor numa função de retorno `Unit` → `Ret(None)`; caso
            // contrário (retorno concreto) → fallback (o interpretador é a verdade).
            if matches!(ctx.b.ret, Ty::Unit) {
                ctx.b.terminate(Terminator::Ret(None));
            } else {
                let d = ctx.poison();
                ctx.b.terminate(Terminator::Ret(Some(d)));
            }
            true
        }
        Stmt::Let { name, ty, value, .. } => {
            // O tipo do local é o INFERIDO do valor, não a anotação. A excepção são os números de
            // tamanho fixo: aí a anotação muda o valor (`let b: u8 = 200` não é um `int`), e a
            // MIR ainda não os tem (F5 do AEP-0043).
            if ty.as_ref().is_some_and(ayize_parser::num::in_type) {
                ctx.poison();
            }
            let span = ctx.span;
            let v = lower_expr_mir(ctx, value);
            let vty = ctx.b.value_types[v.0 as usize].clone();
            // AEP-0039 F4: o typeck e o lowering não podem discordar sobre um tipo certo. Um
            // `Dynamic` não contradiz nada (guarda qualquer valor); um escalar/string diferente
            // do da tabela é uma divergência: a função cai no interpretador e fica registada
            // (`MirProgram::type_divergences`, que os testes exigem vazia).
            let want = ctx.lifted.borrow().table.lets.get(&span).and_then(mir_prim);
            if let Some(want) = want {
                if matches!(vty, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Str) && vty != want {
                    ctx.poisoned = true;
                    ctx.lifted
                        .borrow_mut()
                        .divergences
                        .push(format!("{}: `let {name}` at {}..{}: typeck {want:?}, lowering {vty:?}", ctx.b.name, span.0, span.1));
                }
            }
            let l = ctx.b.new_local(name, vty.clone());
            ctx.b.emit_store(l, v);
            // se o valor é um mapa/conjunto conhecido, propaga o kind ao slot (o `Load` o
            // reconstitui) — para que `let m = {...}  m["a"]`/`for k in m` despachem certo.
            if let Some(k) = ctx.kind_of(v) {
                ctx.local_kind.insert(l.0, k);
            }
            // Antes do `define`: em `let x = x`, o valor fala do `x` de fora.
            if let Some(t) = declared(ctx, value).filter(|_| !ctx.assigned.contains(name.as_str())) {
                ctx.local_decl.insert(l.0, t);
            }
            ctx.define(name, l, vty);
            false
        }
        Stmt::LetPat { pattern, ty, value } => {
            // Só `let (a, _, c) = …` baixa; as outras formas ficam no interpretador (o AOT recusa-as).
            let Some(names) = pattern.flat().filter(|n| n.len() > 1 && ty.is_none()) else {
                ctx.poison();
                return false;
            };
            let v = lower_expr_mir(ctx, value);
            let vty = ctx.b.value_types[v.0 as usize].clone();
            match vty {
                Ty::Tuple(elems) if elems.len() == names.len() => {
                    for (i, name) in names.iter().enumerate() {
                        let Some(name) = name else { continue };
                        let elem_ty = elems[i].clone();
                        let ev = ctx.b.emit(
                            MInst::TupleExtract {
                                base: v,
                                index: i,
                                elem_ty: elem_ty.clone(),
                            },
                            elem_ty.clone(),
                        );
                        let l = ctx.b.new_local(name, elem_ty.clone());
                        ctx.b.emit_store(l, ev);
                        ctx.define(name, l, elem_ty);
                    }
                }
                // Tuplo DINÂMICO (ex.: o resultado de um método/função da stdlib que devolve tuplo —
                // `let (stream, peer) = listener.accept()`). A aridade real só se conhece em runtime;
                // extraímos por POSIÇÃO via `DynTupleGet` (cada elemento fica `Dynamic`). Aridade
                // errada → `ayize_rt_tuple_get` acende o flag de erro → fallback/abort (a rede de
                // segurança), nunca resultado errado — espelha o `Stmt::LetPat` do interpretador.
                Ty::Dynamic => {
                    let parts = match ctx.kind_of(v) {
                        Some(DynKind::Pair(a, b)) => [Some(a), Some(b)],
                        _ => [None, None],
                    };
                    for (i, name) in names.iter().enumerate() {
                        let name = name.as_ref().map_or("_", |n| n.as_str());
                        let mut ev = ctx.b.emit(
                            MInst::DynTupleGet { base: v, index: i },
                            Ty::Dynamic,
                        );
                        let part = parts.get(i).copied().flatten();
                        if part == Some(KeyPart::Bytes) {
                            ev = ctx.unbox_from_dynamic(ev, &Ty::Bytes);
                        }
                        let ty = ctx.ty_of(ev);
                        let l = ctx.b.new_local(name, ty.clone());
                        ctx.b.emit_store(l, ev);
                        if let Some(KeyPart::Key(k)) = part {
                            ctx.local_kind.insert(l.0, DynKind::Key(k));
                        }
                        ctx.define(name, l, ty);
                    }
                }
                _ => {
                    // aridade errada ou não-tuplo → fallback (o interpretador é a verdade).
                    ctx.poison();
                }
            }
            false
        }
        Stmt::Assign { name, value } => {
            let Some((l, lty)) = ctx.lookup(name) else {
                ctx.poison();
                return false;
            };
            let v = lower_expr_mir(ctx, value);
            // O interpretador NÃO coage na atribuição. O tipo tem de bater com o do
            // local (que veio da inferência do valor inicial); divergência → fallback.
            if ctx.b.value_types[v.0 as usize] != lty {
                ctx.poisoned = true;
            }
            // Uma variável com uma chave só recebe outra do mesmo tipo: o despacho confia no sabor.
            let kept = ctx.local_kind.get(&l.0).copied();
            if matches!(kept, Some(DynKind::Key(_) | DynKind::ResultKey(_) | DynKind::Pair(..) | DynKind::ResultPair(..)))
                && ctx.kind_of(v) != kept
            {
                ctx.poisoned = true;
            }
            ctx.b.emit_store(l, v);
            false
        }
        Stmt::SetField {
            object,
            field,
            value,
        } => {
            // `obj.campo = v` num struct conhecido. Structs têm semântica de referência
            // (como o `Rc` do interpretador / o ponteiro do JIT), por isso baixamos para
            // `StructSet` (muta o struct partilhado in-place) — preserva a cobertura que
            // o JIT antigo (baseado na AST) tinha via `Stmt::SetField`.
            let base = lower_expr_mir(ctx, object);
            let bty = ctx.b.value_types[base.0 as usize].clone();
            // base DINÂMICO (struct a fluir como `Dynamic`): muta por NOME em runtime (`DynSetField`),
            // espelhando o `Stmt::SetField` do interpretador (semântica de referência).
            if matches!(bty, Ty::Dynamic) {
                let v = lower_expr_mir(ctx, value);
                let bv = ctx.box_to_dynamic(v);
                if ctx.poisoned {
                    return false;
                }
                ctx.b.emit_dyn_set_field(base, field.clone(), bv);
                return false;
            }
            let Ty::Struct(si) = bty else {
                ctx.poison();
                return false;
            };
            let sd = &ctx.prog.structs[si as usize];
            let Some(fidx) = sd.fields.iter().position(|(n, _)| n == field) else {
                ctx.poison();
                return false;
            };
            let fty = sd.fields[fidx].1.clone();
            let heap = sd.is_heap();
            // campo `Unsupported` (sem representação) → fallback.
            if fty.is_unsupported() {
                ctx.poison();
                return false;
            }
            let v = lower_expr_mir(ctx, value);
            if heap {
                // caminho de heap: o campo é um `AyValue`. Boxa o valor novo (um não-boxável →
                // fallback). O runtime liberta o valor ANTIGO + retém o novo (`struct_set_at`).
                let bv = ctx.box_field(v);
                if ctx.poisoned {
                    return false;
                }
                ctx.b.emit_struct_set(base, fidx as u32, Ty::Dynamic, bv);
            } else {
                // caminho rápido (campo escalar): o interpretador NÃO coage int→float ao guardar
                // num campo float (guarda o int tal-e-qual). Exigimos o tipo EXACTO.
                if ctx.b.value_types[v.0 as usize] != fty {
                    ctx.poison();
                    return false;
                }
                ctx.b.emit_struct_set(base, fidx as u32, fty, v);
            }
            false
        }
        Stmt::If {
            cond,
            then_block,
            else_block,
        } => lower_if(ctx, cond, then_block, else_block.as_ref()),
        Stmt::While { cond, body } => {
            let head = ctx.b.new_block();
            let body_bb = ctx.b.new_block();
            let exit = ctx.b.new_block();
            ctx.b.terminate(Terminator::Br(head));
            ctx.b.switch_to(head);
            let c = lower_cond(ctx, cond);
            ctx.b.terminate(Terminator::CondBr {
                cond: c,
                then_blk: body_bb,
                else_blk: exit,
            });
            ctx.b.switch_to(body_bb);
            ctx.loops.push((head, exit));
            let term = lower_block(ctx, body);
            ctx.loops.pop();
            if !term && !ctx.b.is_terminated() {
                ctx.b.terminate(Terminator::Br(head));
            }
            ctx.b.switch_to(exit);
            false
        }
        Stmt::Loop { body } => {
            let body_bb = ctx.b.new_block();
            let exit = ctx.b.new_block();
            ctx.b.terminate(Terminator::Br(body_bb));
            ctx.b.switch_to(body_bb);
            ctx.loops.push((body_bb, exit));
            let term = lower_block(ctx, body);
            ctx.loops.pop();
            if !term && !ctx.b.is_terminated() {
                ctx.b.terminate(Terminator::Br(body_bb));
            }
            ctx.b.switch_to(exit);
            false
        }
        Stmt::Break => {
            if let Some(&(_, exit)) = ctx.loops.last() {
                ctx.b.terminate(Terminator::Br(exit));
            } else {
                ctx.poison();
            }
            true
        }
        Stmt::Continue => {
            if let Some(&(head, _)) = ctx.loops.last() {
                ctx.b.terminate(Terminator::Br(head));
            } else {
                ctx.poison();
            }
            true
        }
        Stmt::For { vars, iter, body } => lower_for(ctx, &texts(vars), iter, body),
        Stmt::Match { scrutinee, arms } => lower_match(ctx, scrutinee, arms),
        Stmt::SetIndex { base, index, value } => {
            // `xs[i] = v` (AEP-0019 Fase 4): atribuição indexada numa lista escalar mutável
            // → `ListSet` (verificado por limites; negativos contam do fim, OOB = E0502 igual
            // ao interpretador). Base não-lista (map, etc.), índice não-I64 ou valor com tipo
            // diferente do elemento → fallback (o interpretador é a verdade).
            let bv = lower_expr_mir(ctx, base);
            let bty = ctx.b.value_types[bv.0 as usize].clone();
            // Mapa conhecido: `m[k] = v` → `MapInsert` (chave Str, valor boxado). Insere/atualiza
            // no lugar (como o interpretador). Chave não-Str → fallback.
            if ctx.kind_of(bv) == Some(DynKind::Map) {
                let iv = lower_expr_mir(ctx, index);
                if ctx.ty_of(iv) != Ty::Str {
                    ctx.poison();
                    return false;
                }
                let vv = lower_expr_mir(ctx, value);
                let bvv = ctx.box_to_dynamic(vv);
                if ctx.poisoned {
                    return false;
                }
                ctx.b.emit_map_insert(bv, iv, bvv);
                return false;
            }
            let Ty::List(elem) = bty else {
                ctx.poison();
                return false;
            };
            let elem_ty = (*elem).clone();
            // lista DINÂMICA: `xs[i] = v` boxa o valor e escreve um `AyValue`.
            if elem_ty.is_dynamic() {
                let iv = lower_expr_mir(ctx, index);
                if ctx.b.value_types[iv.0 as usize] != Ty::I64 {
                    ctx.poison();
                    return false;
                }
                let vv = lower_expr_mir(ctx, value);
                let bvv = ctx.box_to_dynamic(vv);
                if ctx.poisoned {
                    return false;
                }
                ctx.b.emit_dyn_list_set(bv, iv, bvv);
                return false;
            }
            if !matches!(elem_ty, Ty::I64 | Ty::F64) {
                ctx.poison();
                return false;
            }
            let iv = lower_expr_mir(ctx, index);
            if ctx.b.value_types[iv.0 as usize] != Ty::I64 {
                ctx.poison();
                return false;
            }
            let vv = lower_expr_mir(ctx, value);
            // O interpretador NÃO coage int→float ao guardar; tipo EXACTO ou fallback.
            if ctx.b.value_types[vv.0 as usize] != elem_ty {
                ctx.poison();
                return false;
            }
            ctx.b.emit_list_set(bv, iv, vv, elem_ty);
            false
        }
        Stmt::Expr(e) => {
            let _ = lower_expr_mir(ctx, e);
            false
        }
        // construtos fora do subset → fallback.
        _ => {
            ctx.poison();
            false
        }
    }
}

fn lower_if(
    ctx: &mut Ctx,
    cond: &Expr,
    then_block: &Block,
    else_block: Option<&Block>,
) -> bool {
    let c = lower_cond(ctx, cond);
    let then_bb = ctx.b.new_block();
    let cont_bb = ctx.b.new_block();
    let else_bb = if else_block.is_some() {
        ctx.b.new_block()
    } else {
        cont_bb
    };
    ctx.b.terminate(Terminator::CondBr {
        cond: c,
        then_blk: then_bb,
        else_blk: else_bb,
    });

    ctx.b.switch_to(then_bb);
    let t_term = lower_block(ctx, then_block);
    if !t_term && !ctx.b.is_terminated() {
        ctx.b.terminate(Terminator::Br(cont_bb));
    }

    let mut e_term = false;
    if let Some(eb) = else_block {
        ctx.b.switch_to(else_bb);
        e_term = lower_block(ctx, eb);
        if !e_term && !ctx.b.is_terminated() {
            ctx.b.terminate(Terminator::Br(cont_bb));
        }
    }

    // Se ambos os ramos terminaram (return/break) e havia else, `cont_bb` é
    // inalcançável. Damos-lhe um terminador trivial (Br para si próprio) só para o
    // `verify` o aceitar — `eval_mir` nunca o alcança — e sinalizamos terminação.
    if else_block.is_some() && t_term && e_term {
        ctx.b.switch_to(cont_bb);
        ctx.b.terminate(Terminator::Br(cont_bb));
        return true;
    }

    ctx.b.switch_to(cont_bb);
    false
}

fn lower_for(ctx: &mut Ctx, vars: &[String], iter: &Expr, body: &Block) -> bool {
    ctx.elem_decl = match iter {
        Expr::List(xs) => {
            let first = xs.first().and_then(|x| declared(ctx, x));
            first.filter(|t| xs.iter().all(|x| declared(ctx, x).as_ref() == Some(t)))
        }
        _ => None,
    };
    // só uma variável de laço entra no subset (`for k, v in map` etc. são fallback).
    let [var] = vars else {
        ctx.poison();
        return false;
    };
    // `for i in start..end` (range inteiro) — contador preguiçoso (caso histórico).
    let Expr::Range {
        start,
        end,
        inclusive,
    } = iter
    else {
        // Não é um range: pode ser `for x in <lista escalar>` (AEP-0019 Fase 4). Tenta
        // baixar o iterável; se for `Ty::List(escalar)`, gera um laço por índice (0..len)
        // com `ListGet` — semântica idêntica ao interpretador, que itera uma cópia da
        // lista (imutável nesta fatia, por isso o índice-loop coincide).
        let iter_v = lower_expr_mir(ctx, iter);
        let ity = ctx.b.value_types[iter_v.0 as usize].clone();
        // `for k in map` (itera as CHAVES, como o interpretador) / `for x in set` (elementos).
        match ctx.kind_of(iter_v) {
            Some(DynKind::Map) => return lower_for_map_or_set(ctx, var, iter_v, body, true),
            Some(DynKind::Set) => return lower_for_map_or_set(ctx, var, iter_v, body, false),
            // iterar sobre um handle opaco / Result não é suportado (não é iterável) → fallback.
            Some(_) | None => {}
        }
        return match ity {
            Ty::List(elem) => lower_for_list(ctx, var, iter_v, (*elem).clone(), body),
            Ty::Bytes => lower_for_seq(ctx, var, iter_v, Ty::Bytes, Ty::I64, body),
            _ => {
                ctx.poison();
                false
            }
        };
    };
    let start_v = lower_expr_mir(ctx, start);
    let end_v = lower_expr_mir(ctx, end);
    if ctx.b.value_types[start_v.0 as usize] != Ty::I64
        || ctx.b.value_types[end_v.0 as usize] != Ty::I64
    {
        ctx.poison();
        return false;
    }
    let i_local = ctx.b.new_local(var, Ty::I64);
    ctx.b.emit_store(i_local, start_v);

    let head = ctx.b.new_block();
    let body_bb = ctx.b.new_block();
    let incr = ctx.b.new_block();
    let exit = ctx.b.new_block();
    ctx.b.terminate(Terminator::Br(head));

    ctx.b.switch_to(head);
    let cur = ctx.b.emit(MInst::Load(i_local), Ty::I64);
    let op = if *inclusive { CmpOp::Le } else { CmpOp::Lt };
    let c = ctx.b.emit(
        MInst::Cmp {
            op,
            operand_ty: Ty::I64,
            lhs: cur,
            rhs: end_v,
        },
        Ty::Bool,
    );
    ctx.b.terminate(Terminator::CondBr {
        cond: c,
        then_blk: body_bb,
        else_blk: exit,
    });

    ctx.b.switch_to(body_bb);
    ctx.push_scope();
    ctx.define(var, i_local, Ty::I64);
    ctx.loops.push((incr, exit)); // continue → incr; break → exit
    let term = lower_block(ctx, body);
    ctx.loops.pop();
    ctx.pop_scope();
    if !term && !ctx.b.is_terminated() {
        ctx.b.terminate(Terminator::Br(incr));
    }

    ctx.b.switch_to(incr);
    let cur2 = ctx.b.emit(MInst::Load(i_local), Ty::I64);
    let one = ctx.b.emit(MInst::ConstInt(1), Ty::I64);
    let nxt = ctx.b.emit(
        MInst::Binary {
            op: MBin::Add,
            ty: Ty::I64,
            lhs: cur2,
            rhs: one,
        },
        Ty::I64,
    );
    ctx.b.emit_store(i_local, nxt);
    ctx.b.terminate(Terminator::Br(head));

    ctx.b.switch_to(exit);
    false
}

/// `for x in <lista escalar>` (AEP-0019 Fase 4). Baixa para um laço POR ÍNDICE
/// (`0 <= i < list.len()`), ligando `x = list[i]` (via `ListGet`) a cada iteração.
/// Semântica idêntica ao interpretador: lista imutável nesta fatia, por isso iterar por
/// índice é o mesmo que iterar a cópia que o interpretador faz (`xs.borrow().clone()`).
///
/// A lista (`list_v`) é guardada num local (slot) — o `Store` retém-na (+1) e o fim da
/// função liberta-a; isto cobre tanto `for x in xs` (borrow de um local) como
/// `for x in [1,2,3]` (temporário-dono, libertado no fim do bloco onde nasce, mas
/// retido pelo slot enquanto o laço corre). Cada `ListGet` produz um escalar (sem
/// refcount), por isso o laço é leak-free.
fn lower_for_list(ctx: &mut Ctx, var: &str, list_v: MVal, elem_ty: Ty, body: &Block) -> bool {
    lower_for_seq(ctx, var, list_v, Ty::List(Box::new(elem_ty.clone())), elem_ty, body)
}

/// O laço de `lower_for_list` sobre uma lista ou um `bytes` (`seq_ty`), com elementos `elem_ty`.
fn lower_for_seq(ctx: &mut Ctx, var: &str, list_v: MVal, seq_ty: Ty, elem_ty: Ty, body: &Block) -> bool {
    let decl = ctx.elem_decl.take().filter(|_| !ctx.assigned.contains(var));
    let is_bytes = matches!(seq_ty, Ty::Bytes);
    // guarda a lista num slot dedicado (retida pelo Store; libertada no fim da função).
    let list_local = ctx.b.new_local("__forlist", seq_ty.clone());
    ctx.b.emit_store(list_local, list_v);

    // i = 0; n = list.len()
    let i_local = ctx.b.new_local("__fori", Ty::I64);
    let zero = ctx.b.emit(MInst::ConstInt(0), Ty::I64);
    ctx.b.emit_store(i_local, zero);

    let head = ctx.b.new_block();
    let body_bb = ctx.b.new_block();
    let incr = ctx.b.new_block();
    let exit = ctx.b.new_block();
    ctx.b.terminate(Terminator::Br(head));

    let dynamic = elem_ty.is_dynamic();

    // head: i < list.len() ?
    ctx.b.switch_to(head);
    let list_h = ctx.b.emit(MInst::Load(list_local), seq_ty.clone());
    let n = if is_bytes {
        ctx.b.emit(MInst::BytesLen { bytes: list_h }, Ty::I64)
    } else if dynamic {
        ctx.b.emit(MInst::DynListLen { list: list_h }, Ty::I64)
    } else {
        ctx.b.emit(MInst::ListLen { list: list_h }, Ty::I64)
    };
    let cur = ctx.b.emit(MInst::Load(i_local), Ty::I64);
    let c = ctx.b.emit(
        MInst::Cmp {
            op: CmpOp::Lt,
            operand_ty: Ty::I64,
            lhs: cur,
            rhs: n,
        },
        Ty::Bool,
    );
    ctx.b.terminate(Terminator::CondBr {
        cond: c,
        then_blk: body_bb,
        else_blk: exit,
    });

    // body: x = list[i]; <body>
    ctx.b.switch_to(body_bb);
    ctx.push_scope();
    let list_b = ctx.b.emit(MInst::Load(list_local), seq_ty);
    let i_b = ctx.b.emit(MInst::Load(i_local), Ty::I64);
    let elem = if is_bytes {
        ctx.b.emit(MInst::BytesGet { bytes: list_b, index: i_b }, Ty::I64)
    } else if dynamic {
        ctx.b.emit(MInst::DynListGet { list: list_b, index: i_b }, Ty::Dynamic)
    } else {
        ctx.b.emit(
            MInst::ListGet {
                list: list_b,
                index: i_b,
                elem_ty: elem_ty.clone(),
            },
            elem_ty.clone(),
        )
    };
    let var_local = ctx.b.new_local(var, elem_ty.clone());
    ctx.b.emit_store(var_local, elem);
    if let Some(t) = decl {
        ctx.local_decl.insert(var_local.0, t);
    }
    ctx.define(var, var_local, elem_ty);
    ctx.loops.push((incr, exit)); // continue → incr; break → exit
    let term = lower_block(ctx, body);
    ctx.loops.pop();
    ctx.pop_scope();
    if !term && !ctx.b.is_terminated() {
        ctx.b.terminate(Terminator::Br(incr));
    }

    // incr: i = i + 1
    ctx.b.switch_to(incr);
    let cur2 = ctx.b.emit(MInst::Load(i_local), Ty::I64);
    let one = ctx.b.emit(MInst::ConstInt(1), Ty::I64);
    let nxt = ctx.b.emit(
        MInst::Binary {
            op: MBin::Add,
            ty: Ty::I64,
            lhs: cur2,
            rhs: one,
        },
        Ty::I64,
    );
    ctx.b.emit_store(i_local, nxt);
    ctx.b.terminate(Terminator::Br(head));

    ctx.b.switch_to(exit);
    false
}

/// `for k in map` (itera as CHAVES, como o interpretador) ou `for x in set` (itera os
/// elementos). Baixa para um laço POR ÍNDICE (`0 <= i < len`) ligando a variável a cada chave/
/// elemento (`AyValue`/`Ty::Dynamic`) via `MapKeyAt`/`SetElemAt`. O mapa/conjunto é guardado num
/// slot (retido pelo Store; libertado no fim da função). `is_map` escolhe len/elem-at.
fn lower_for_map_or_set(ctx: &mut Ctx, var: &str, coll_v: MVal, body: &Block, is_map: bool) -> bool {
    // guarda a coleção num slot dedicado (Dynamic — retida pelo Store, libertada no fim da fn).
    let coll_local = ctx.b.new_local("__forcoll", Ty::Dynamic);
    ctx.b.emit_store(coll_local, coll_v);

    let i_local = ctx.b.new_local("__fori", Ty::I64);
    let zero = ctx.b.emit(MInst::ConstInt(0), Ty::I64);
    ctx.b.emit_store(i_local, zero);

    let head = ctx.b.new_block();
    let body_bb = ctx.b.new_block();
    let incr = ctx.b.new_block();
    let exit = ctx.b.new_block();
    ctx.b.terminate(Terminator::Br(head));

    // head: i < len ?
    ctx.b.switch_to(head);
    let coll_h = ctx.b.emit(MInst::Load(coll_local), Ty::Dynamic);
    let n = if is_map {
        ctx.b.emit(MInst::MapLen { map: coll_h }, Ty::I64)
    } else {
        ctx.b.emit(MInst::SetLen { set: coll_h }, Ty::I64)
    };
    let cur = ctx.b.emit(MInst::Load(i_local), Ty::I64);
    let c = ctx.b.emit(
        MInst::Cmp { op: CmpOp::Lt, operand_ty: Ty::I64, lhs: cur, rhs: n },
        Ty::Bool,
    );
    ctx.b.terminate(Terminator::CondBr { cond: c, then_blk: body_bb, else_blk: exit });

    // body: x = coll[i]; <body>
    ctx.b.switch_to(body_bb);
    ctx.push_scope();
    let coll_b = ctx.b.emit(MInst::Load(coll_local), Ty::Dynamic);
    let i_b = ctx.b.emit(MInst::Load(i_local), Ty::I64);
    let elem = if is_map {
        ctx.b.emit(MInst::MapKeyAt { map: coll_b, index: i_b }, Ty::Dynamic)
    } else {
        ctx.b.emit(MInst::SetElemAt { set: coll_b, index: i_b }, Ty::Dynamic)
    };
    let var_local = ctx.b.new_local(var, Ty::Dynamic);
    ctx.b.emit_store(var_local, elem);
    ctx.define(var, var_local, Ty::Dynamic);
    ctx.loops.push((incr, exit));
    let term = lower_block(ctx, body);
    ctx.loops.pop();
    ctx.pop_scope();
    if !term && !ctx.b.is_terminated() {
        ctx.b.terminate(Terminator::Br(incr));
    }

    // incr: i = i + 1
    ctx.b.switch_to(incr);
    let cur2 = ctx.b.emit(MInst::Load(i_local), Ty::I64);
    let one = ctx.b.emit(MInst::ConstInt(1), Ty::I64);
    let nxt = ctx.b.emit(
        MInst::Binary { op: MBin::Add, ty: Ty::I64, lhs: cur2, rhs: one },
        Ty::I64,
    );
    ctx.b.emit_store(i_local, nxt);
    ctx.b.terminate(Terminator::Br(head));

    ctx.b.switch_to(exit);
    false
}

/// `match r { Ok(x) => ..., Err(e) => ..., _ => ... }` sobre um Result (AEP-0019 Fase 4).
/// Baixa para um diamante de CFG sobre `is_ok`. Suporta os braços `Ok(p)`/`Err(p)` (com `p`
/// um nome a ligar ou `_`) e um `_`/nome catch-all. O nome ligado recebe o PAYLOAD do Result
/// (um `AyValue`/Dynamic) — espelha `match_ctor` do interpretador (que liga o interior). Formas
/// fora disto (Ok/Err com aridade != 1, padrões aninhados, scrutinee não-Result) → fallback.
fn lower_match_result(ctx: &mut Ctx, scrutinee: &Expr, arms: &[ayize_parser::ast::MatchArm]) -> bool {
    let scrut = lower_expr_mir(ctx, scrutinee);
    let sty = ctx.ty_of(scrut);
    if !sty.is_dynamic() {
        ctx.poison();
        return false;
    }
    // Classifica os braços: o de `Ok`, o de `Err`, e/ou um catch-all (`_`/nome).
    // Cada braço de ctor liga, no máximo, UM nome (`Ok(x)`); `Ok(_)` não liga. Catch-all
    // (`_`/nome) cobre o ramo que não tiver um braço próprio.
    let mut ok_arm: Option<(Option<&str>, &Block)> = None;
    let mut err_arm: Option<(Option<&str>, &Block)> = None;
    let mut catch_arm: Option<&Block> = None;
    for a in arms {
        if catch_arm.is_some() {
            break; // braços após o catch-all são inalcançáveis
        }
        match &a.pattern {
            Pattern::Ctor(n, pats) if (n == "Ok" || n == "Err") && pats.len() == 1 => {
                let bind = match &pats[0] {
                    Pattern::Wildcard => None,
                    Pattern::Binding(name) => Some(name.as_str()),
                    _ => {
                        ctx.poison(); // padrão aninhado (`Ok(Ok(x))`, `Ok(1)`) fora do subset
                        return false;
                    }
                };
                if n == "Ok" {
                    ok_arm = Some((bind, &a.body));
                } else {
                    err_arm = Some((bind, &a.body));
                }
            }
            Pattern::Wildcard => catch_arm = Some(&a.body),
            Pattern::Binding(_) => catch_arm = Some(&a.body),
            _ => {
                ctx.poison();
                return false;
            }
        }
    }
    // Tem de haver cobertura de AMBOS os ramos (Ok e Err): cada um por um braço próprio ou
    // pelo catch-all. Senão, fallback (o interpretador erraria com "no arm matched").
    if (ok_arm.is_none() || err_arm.is_none()) && catch_arm.is_none() {
        ctx.poison();
        return false;
    }

    // guarda o Result num slot (sobrevive ao diamante; detém +1).
    let ok_kind = ctx.kind_of(scrut);
    let rslot = ctx.b.new_local("__m_r", Ty::Dynamic);
    ctx.b.emit_store(rslot, scrut);

    let r1 = ctx.b.emit(MInst::Load(rslot), Ty::Dynamic);
    let is_ok = ctx.b.emit(MInst::ResultIsOk { value: r1 }, Ty::Bool);
    let ok_bb = ctx.b.new_block();
    let err_bb = ctx.b.new_block();
    let after = ctx.b.new_block();
    ctx.b.terminate(Terminator::CondBr {
        cond: is_ok,
        then_blk: ok_bb,
        else_blk: err_bb,
    });

    // Emite um ramo (ok ou err): liga o payload (se houver nome) e baixa o corpo.
    let mut any_fallthrough = false;
    let mut emit_branch =
        |ctx: &mut Ctx, bb: BlockId, arm: Option<(Option<&str>, &Block)>, kind: Option<DynKind>| {
            ctx.b.switch_to(bb);
            let (bind, body) = match arm {
                Some(x) => x,
                None => (None, catch_arm.expect("coberto acima")),
            };
            ctx.push_scope();
            if let Some(name) = bind {
                // liga o nome ao PAYLOAD do Result (um AyValue/Dynamic), como `match_ctor`.
                let r = ctx.b.emit(MInst::Load(rslot), Ty::Dynamic);
                let p = ctx.b.emit(MInst::ResultPayload { value: r }, Ty::Dynamic);
                let p = ok_payload(ctx, kind, p);
                let ty = ctx.ty_of(p);
                let l = ctx.b.new_local(name, ty.clone());
                ctx.b.emit_store(l, p);
                if let Some(k) = ctx.kind_of(p) {
                    ctx.local_kind.insert(l.0, k);
                }
                ctx.define(name, l, ty);
            }
            let term = lower_block(ctx, body);
            ctx.pop_scope();
            if !term && !ctx.b.is_terminated() {
                ctx.b.terminate(Terminator::Br(after));
                any_fallthrough = true;
            }
        };
    emit_branch(ctx, ok_bb, ok_arm, ok_kind);
    emit_branch(ctx, err_bb, err_arm, None);

    if any_fallthrough {
        ctx.b.switch_to(after);
        false
    } else {
        ctx.b.switch_to(after);
        ctx.b.terminate(Terminator::Br(after));
        true
    }
}

fn lower_match(ctx: &mut Ctx, scrutinee: &Expr, arms: &[ayize_parser::ast::MatchArm]) -> bool {
    // As guardas ficam no interpretador (o AOT recusa o programa).
    if arms.iter().any(|a| a.guard.is_some()) {
        ctx.poison();
        return false;
    }
    // `match r { Ok(x) => ..., Err(e) => ... }` sobre um Result (AEP-0019 Fase 4): se algum
    // braço é um construtor `Ok`/`Err`, este é um match de Result → caminho dedicado.
    if arms
        .iter()
        .any(|a| matches!(&a.pattern, Pattern::Ctor(n, _) if n == "Ok" || n == "Err"))
    {
        return lower_match_result(ctx, scrutinee, arms);
    }
    // `match s { Circle(r) => ..., Empty => ..., _ => ... }` sobre um enum (AEP-0019 Fase 4): se
    // algum braço é um construtor cujo nome é uma variante conhecida, OU uma variante nulária
    // referida como `Pattern::Ctor`/`Pattern::Binding`. Caminho dedicado (switch por variant_id).
    if arms.iter().any(|a| match &a.pattern {
        Pattern::Ctor(n, _) => ctx.variant_idx.contains_key(n.as_str()),
        _ => false,
    }) {
        return lower_match_enum(ctx, scrutinee, arms);
    }
    // subset: match sobre inteiro/bool com um catch-all (_/nome), sem padrões string/ctor.
    let has_catchall = arms
        .iter()
        .any(|a| matches!(a.pattern, Pattern::Wildcard | Pattern::Binding(_)));
    let unsupported = arms.iter().any(|a| {
        !matches!(a.pattern, Pattern::Int(_) | Pattern::Bool(_) | Pattern::Wildcard | Pattern::Binding(_))
    });
    if !has_catchall || unsupported {
        ctx.poison();
        return false;
    }
    let scrut = lower_expr_mir(ctx, scrutinee);
    if ctx.b.value_types[scrut.0 as usize] != Ty::I64 {
        ctx.poison();
        return false;
    }

    // Cria os blocos: um por braço-literal + o catch-all + o "after".
    let after = ctx.b.new_block();
    let mut cases: Vec<(i64, BlockId)> = Vec::new();
    let mut default_blk: Option<BlockId> = None;
    let mut arm_plan: Vec<(BlockId, &Block, Option<&str>)> = Vec::new();

    for arm in arms {
        match &arm.pattern {
            Pattern::Int(n) => {
                let bb = ctx.b.new_block();
                cases.push((*n, bb));
                arm_plan.push((bb, &arm.body, None));
            }
            Pattern::Bool(b) => {
                let bb = ctx.b.new_block();
                cases.push((i64::from(*b), bb));
                arm_plan.push((bb, &arm.body, None));
            }
            Pattern::Wildcard => {
                let bb = ctx.b.new_block();
                default_blk = Some(bb);
                arm_plan.push((bb, &arm.body, None));
                break; // braços após o catch-all são inalcançáveis
            }
            Pattern::Binding(name) => {
                let bb = ctx.b.new_block();
                default_blk = Some(bb);
                arm_plan.push((bb, &arm.body, Some(name)));
                break;
            }
            _ => unreachable!("filtrado acima"),
        }
    }

    let default = default_blk.expect("há catch-all (verificado acima)");
    ctx.b.terminate(Terminator::Switch {
        scrutinee: scrut,
        cases,
        default,
    });

    let mut any_fallthrough = false;
    for (bb, body, bind) in arm_plan {
        ctx.b.switch_to(bb);
        ctx.push_scope();
        if let Some(name) = bind {
            // liga o nome ao valor do scrutinee (um local I64).
            let l = ctx.b.new_local(name, Ty::I64);
            ctx.b.emit_store(l, scrut);
            ctx.define(name, l, Ty::I64);
        }
        let term = lower_block(ctx, body);
        ctx.pop_scope();
        if !term && !ctx.b.is_terminated() {
            ctx.b.terminate(Terminator::Br(after));
            any_fallthrough = true;
        }
    }

    if any_fallthrough {
        ctx.b.switch_to(after);
        false
    } else {
        // todos os braços terminaram: `after` é inalcançável; damos-lhe um terminador
        // trivial para o verify aceitar (eval_mir nunca o alcança).
        ctx.b.switch_to(after);
        ctx.b.terminate(Terminator::Br(after));
        true
    }
}

/// O plano de um braço de variante num `match` de enum: `(bloco, corpo, ligações dos campos,
/// aridade)`. As ligações são `None` (`_`) ou `Some(nome)` por campo, na ordem de declaração.
type EnumArmPlan<'a> = (BlockId, &'a Block, Vec<Option<&'a str>>, usize);

/// `match s { Circle(r) => ..., Rect(w, h) => ..., Empty => ..., _ => ... }` sobre um enum
/// (AEP-0019 Fase 4). Baixa para um SWITCH sobre o `variant_id` do scrutinee, com cada braço a
/// ligar os campos da sua variante (via `EnumField` → um local `Dynamic` por campo). Espelha o
/// `match_ctor` do interpretador (que casa por NOME da variante e liga os campos do payload).
///
/// Semântica de exaustividade IDÊNTICA ao interpretador: sem um braço que cubra a variante (nem
/// um `_` catch-all), nenhum braço casa → E0547. Aceitamos um match EXAUSTIVO (todas as variantes
/// cobertas) OU um `_` catch-all; o ramo `default` de um match exaustivo sem `_` acende E0547
/// (`MatchFail`, provavelmente inalcançável). Match não-exaustivo SEM `_` → fallback (o
/// interpretador é a verdade — dá E0547 em runtime conforme o valor). Formas fora do subset
/// (padrões aninhados `Circle(Circle(x))`/`Circle(1)`, variantes de enums DIFERENTES no mesmo
/// match, aridade errada) → fallback.
fn lower_match_enum(ctx: &mut Ctx, scrutinee: &Expr, arms: &[ayize_parser::ast::MatchArm]) -> bool {
    let scrut = lower_expr_mir(ctx, scrutinee);
    let sty = ctx.ty_of(scrut);
    if !sty.is_dynamic() {
        ctx.poison();
        return false;
    }

    // Classifica os braços. Cada braço de ctor refere uma variante (type_id deve ser o MESMO em
    // todos); guarda os campos a ligar (nomes ou `_`). Um `_`/binding é o catch-all.
    // `(variant_id, arity, binds, body)` por braço de ctor.
    struct EnumArm<'a> {
        variant_id: u32,
        arity: usize,
        binds: Vec<Option<&'a str>>,
        body: &'a Block,
    }
    let mut type_id: Option<u32> = None;
    let mut enum_arms: Vec<EnumArm> = Vec::new();
    let mut catch_arm: Option<&Block> = None;
    let mut seen: Vec<u32> = Vec::new(); // variant_ids já cobertos (braços duplicados → inalcançáveis)

    for a in arms {
        if catch_arm.is_some() {
            break; // braços após o catch-all são inalcançáveis (como o interpretador, top-down)
        }
        match &a.pattern {
            Pattern::Ctor(n, pats) => {
                let Some(&(tid, vid, arity)) = ctx.variant_idx.get(n.as_str()) else {
                    ctx.poison(); // um ctor que não é variante conhecida (nem Ok/Err) → fallback
                    return false;
                };
                // todas as variantes têm de ser do MESMO enum (senão o switch por id é ambíguo).
                match type_id {
                    None => type_id = Some(tid),
                    Some(t) if t == tid => {}
                    Some(_) => {
                        ctx.poison();
                        return false;
                    }
                }
                if pats.len() != arity {
                    ctx.poison(); // aridade errada → o interpretador é a verdade
                    return false;
                }
                let mut binds: Vec<Option<&str>> = Vec::with_capacity(arity);
                for p in pats {
                    match p {
                        Pattern::Wildcard => binds.push(None),
                        Pattern::Binding(name) => binds.push(Some(name.as_str())),
                        _ => {
                            ctx.poison(); // padrão aninhado (`Circle(1)`, `Circle(Circle(x))`)
                            return false;
                        }
                    }
                }
                if seen.contains(&vid) {
                    continue; // braço duplicado da mesma variante — inalcançável; ignora
                }
                seen.push(vid);
                enum_arms.push(EnumArm { variant_id: vid, arity, binds, body: &a.body });
            }
            Pattern::Wildcard | Pattern::Binding(_) => catch_arm = Some(&a.body),
            _ => {
                ctx.poison(); // padrão int/str num match de enum → fora do subset
                return false;
            }
        }
    }

    // Exaustividade: ou um `_` catch-all, ou TODAS as variantes do enum cobertas. Sem cobertura
    // total nem catch-all → fallback (o interpretador daria E0547 conforme o valor em runtime).
    let tid = match type_id {
        Some(t) => t,
        None => {
            ctx.poison();
            return false;
        }
    };
    let total_variants = ctx.prog.enums[tid as usize].variants.len();
    if catch_arm.is_none() && seen.len() != total_variants {
        ctx.poison();
        return false;
    }

    // guarda o enum num slot (sobrevive ao switch; detém +1).
    let eslot = ctx.b.new_local("__m_e", Ty::Dynamic);
    ctx.b.emit_store(eslot, scrut);

    // o variant_id do scrutinee → o switch despacha. (type_id colidente de outro enum cairia num
    // case errado; na prática os braços vêm de UM enum e o scrutinee é desse tipo — como o
    // interpretador, que casa por nome. Um valor de tipo errado sem case próprio → catch-all.)
    let e1 = ctx.b.emit(MInst::Load(eslot), Ty::Dynamic);
    let vsel = ctx.b.emit(MInst::EnumVariant { value: e1 }, Ty::I64);

    let after = ctx.b.new_block();
    let default_bb = ctx.b.new_block(); // o catch-all
    let mut cases: Vec<(i64, BlockId)> = Vec::new();
    let mut plan: Vec<EnumArmPlan> = Vec::new();
    for arm in &enum_arms {
        let bb = ctx.b.new_block();
        cases.push((i64::from(arm.variant_id), bb));
        plan.push((bb, arm.body, arm.binds.clone(), arm.arity));
    }
    ctx.b.terminate(Terminator::Switch {
        scrutinee: vsel,
        cases,
        default: default_bb,
    });

    let mut any_fallthrough = false;
    // os braços de variante: ligam os campos e baixam o corpo.
    for (bb, body, binds, arity) in plan {
        ctx.b.switch_to(bb);
        ctx.push_scope();
        for (i, bind) in binds.iter().enumerate().take(arity) {
            if let Some(name) = bind {
                let e = ctx.b.emit(MInst::Load(eslot), Ty::Dynamic);
                let f = ctx.b.emit(MInst::EnumField { value: e, index: i as u32 }, Ty::Dynamic);
                let l = ctx.b.new_local(name, Ty::Dynamic);
                ctx.b.emit_store(l, f);
                ctx.define(name, l, Ty::Dynamic);
            }
        }
        let term = lower_block(ctx, body);
        ctx.pop_scope();
        if !term && !ctx.b.is_terminated() {
            ctx.b.terminate(Terminator::Br(after));
            any_fallthrough = true;
        }
    }

    // o default: o catch-all (se houver), senão — match exaustivo sem `_` — acende E0547
    // (`MatchFail`, ramo provavelmente inalcançável) e salta para `after`.
    ctx.b.switch_to(default_bb);
    if let Some(catch_body) = catch_arm {
        ctx.push_scope();
        let term = lower_block(ctx, catch_body);
        ctx.pop_scope();
        if !term && !ctx.b.is_terminated() {
            ctx.b.terminate(Terminator::Br(after));
            any_fallthrough = true;
        }
    } else {
        ctx.b.emit(MInst::MatchFail, Ty::Unit);
        ctx.b.terminate(Terminator::Br(after));
        any_fallthrough = true;
    }

    if any_fallthrough {
        ctx.b.switch_to(after);
        false
    } else {
        ctx.b.switch_to(after);
        ctx.b.terminate(Terminator::Br(after));
        true
    }
}

/// Um valor PLACEHOLDER do tipo `ty`, para o ramo `default` (inalcançável) de um `match-expr` de
/// enum exaustivo. Só escalares (0/0.0/false) e `Str` (vazia) — os tipos com placeholder trivial.
/// Outros (ex.: `Dynamic`) → poison: um `match-expr` exaustivo SEM `_` cujos braços produzem
/// `Dynamic` cai no interpretador (correto; raro). Com um `_` catch-all, este caminho não corre.
fn default_value(ctx: &mut Ctx, ty: &Ty) -> MVal {
    match ty {
        Ty::I64 => ctx.b.emit(MInst::ConstInt(0), Ty::I64),
        Ty::F64 => ctx.b.emit(MInst::ConstFloat(0.0), Ty::F64),
        Ty::Bool => ctx.b.emit(MInst::ConstBool(false), Ty::Bool),
        Ty::Str => ctx.b.emit(MInst::StrConst(Vec::new()), Ty::Str),
        Ty::Bytes => ctx.b.emit(MInst::BytesConst(Vec::new()), Ty::Bytes),
        _ => ctx.poison(),
    }
}

/// O valor de um corpo de braço de `match-expr`: baixa os statements que NÃO são a cauda e depois
/// avalia a expressão final (a "cauda"), devolvendo o seu `MVal`. Um corpo que não termine numa
/// expressão (ex.: acaba num `return`/`if` sem valor) → `None` (o chamador faz fallback). Espelha
/// o interpretador (o valor de um bloco é o da sua última expressão).
fn lower_arm_body_value(ctx: &mut Ctx, body: &Block) -> Option<MVal> {
    let n = body.len();
    if n == 0 {
        return None; // bloco vazio em posição de valor — fora do subset
    }
    // baixa todos menos o último statement.
    for sp in body.iter().take(n - 1) {
        if ctx.b.is_terminated() {
            return None;
        }
        if lower_stmt(ctx, &sp.node) {
            return None; // terminou cedo (return/break) — não há cauda de valor
        }
    }
    // o último statement TEM de ser uma expressão (a cauda de valor).
    match &body[n - 1].node {
        Stmt::Expr(e) => Some(lower_expr_mir(ctx, e)),
        _ => None,
    }
}

/// `match s { Circle(r) => 3.14 * r * r, ..., _ => 0.0 }` em posição de VALOR (AEP-0019 Fase 4).
/// Como `lower_match_enum`, mas cada braço escreve o valor da sua cauda num slot de RESULTADO; o
/// `match` produz esse slot. Todos os braços têm de produzir o MESMO tipo (o interpretador é
/// dinâmico, mas o codegen tipa o slot); divergência de tipo / braço sem cauda → fallback.
fn lower_match_enum_value(
    ctx: &mut Ctx,
    scrutinee: &Expr,
    arms: &[ayize_parser::ast::MatchArm],
) -> MVal {
    let scrut = lower_expr_mir(ctx, scrutinee);
    if !ctx.ty_of(scrut).is_dynamic() {
        return ctx.poison();
    }

    // classifica os braços (mesma validação de `lower_match_enum`).
    struct EArm<'a> {
        variant_id: u32,
        arity: usize,
        binds: Vec<Option<&'a str>>,
        body: &'a Block,
    }
    let mut type_id: Option<u32> = None;
    let mut earms: Vec<EArm> = Vec::new();
    let mut catch_body: Option<&Block> = None;
    let mut seen: Vec<u32> = Vec::new();
    for a in arms {
        if catch_body.is_some() {
            break;
        }
        match &a.pattern {
            Pattern::Ctor(n, pats) => {
                let Some(&(tid, vid, arity)) = ctx.variant_idx.get(n.as_str()) else {
                    return ctx.poison();
                };
                match type_id {
                    None => type_id = Some(tid),
                    Some(t) if t == tid => {}
                    Some(_) => return ctx.poison(),
                }
                if pats.len() != arity {
                    return ctx.poison();
                }
                let mut binds = Vec::with_capacity(arity);
                for p in pats {
                    match p {
                        Pattern::Wildcard => binds.push(None),
                        Pattern::Binding(name) => binds.push(Some(name.as_str())),
                        _ => return ctx.poison(),
                    }
                }
                if seen.contains(&vid) {
                    continue;
                }
                seen.push(vid);
                earms.push(EArm { variant_id: vid, arity, binds, body: &a.body });
            }
            Pattern::Wildcard | Pattern::Binding(_) => catch_body = Some(&a.body),
            _ => return ctx.poison(),
        }
    }

    // Exaustividade: ou um `_` catch-all, ou TODAS as variantes do enum cobertas. Sem cobertura
    // total nem catch-all → fallback (o interpretador daria E0547 em runtime conforme o valor).
    let tid = match type_id {
        Some(t) => t,
        None => return ctx.poison(),
    };
    let total_variants = ctx.prog.enums[tid as usize].variants.len();
    let exhaustive = catch_body.is_some() || seen.len() == total_variants;
    if !exhaustive {
        return ctx.poison();
    }

    // slot do enum + slot do resultado (tipo determinado pelo 1º braço; os outros têm de bater).
    let eslot = ctx.b.new_local("__mv_e", Ty::Dynamic);
    ctx.b.emit_store(eslot, scrut);
    let e1 = ctx.b.emit(MInst::Load(eslot), Ty::Dynamic);
    let vsel = ctx.b.emit(MInst::EnumVariant { value: e1 }, Ty::I64);

    let after = ctx.b.new_block();
    let default_bb = ctx.b.new_block();
    let mut cases: Vec<(i64, BlockId)> = Vec::new();
    let mut plan: Vec<EnumArmPlan> = Vec::new();
    for arm in &earms {
        let bb = ctx.b.new_block();
        cases.push((i64::from(arm.variant_id), bb));
        plan.push((bb, arm.body, arm.binds.clone(), arm.arity));
    }
    ctx.b.terminate(Terminator::Switch { scrutinee: vsel, cases, default: default_bb });

    // Emite cada braço (liga campos + avalia a cauda) SEM ainda escrever no slot — guardamos o
    // `(bb, valor)`. Depois UNIFICAMOS os tipos: se todos batem, é o tipo do slot; se diferem mas
    // são todos boxáveis, o tipo comum é `Dynamic` (boxamos cada um). Espelha o interpretador,
    // dinâmico: `match` cujos braços produzem tipos diferentes devolve o valor dinâmico de cada um.
    let lower_arm = |ctx: &mut Ctx, bb: BlockId, body: &Block, binds: &[Option<&str>], arity: usize|
     -> Option<(BlockId, MVal)> {
        ctx.b.switch_to(bb);
        ctx.push_scope();
        for (i, bind) in binds.iter().enumerate().take(arity) {
            if let Some(name) = bind {
                let e = ctx.b.emit(MInst::Load(eslot), Ty::Dynamic);
                let f = ctx.b.emit(MInst::EnumField { value: e, index: i as u32 }, Ty::Dynamic);
                let l = ctx.b.new_local(name, Ty::Dynamic);
                ctx.b.emit_store(l, f);
                ctx.define(name, l, Ty::Dynamic);
            }
        }
        let v = lower_arm_body_value(ctx, body);
        ctx.pop_scope();
        let v = v?;
        if ctx.b.is_terminated() {
            return None; // a cauda terminou o fluxo (ex.: `return`) — fora do subset de match-expr
        }
        // o bloco corrente (após lower do corpo) pode diferir de `bb` (if/match aninhado no corpo).
        Some((ctx.b.current, v))
    };

    let mut results: Vec<(BlockId, MVal)> = Vec::with_capacity(plan.len() + 1);
    for (bb, body, binds, arity) in &plan {
        match lower_arm(ctx, *bb, body, binds, *arity) {
            Some(r) => results.push(r),
            None => return ctx.poison(),
        }
    }
    // o default: catch-all (produz valor) OU — match exaustivo sem catch-all — acende E0547 e
    // produz um placeholder (provavelmente inalcançável; mesma semântica E0547 do interpretador).
    let has_catch = catch_body.is_some();
    if let Some(cbody) = catch_body {
        match lower_arm(ctx, default_bb, cbody, &[], 0) {
            Some(r) => results.push(r),
            None => return ctx.poison(),
        }
    }

    // unifica o tipo dos resultados.
    let first_ty = ctx.ty_of(results[0].1);
    let all_same = results.iter().all(|(_, v)| ctx.ty_of(*v) == first_ty);
    let unified = if all_same { first_ty.clone() } else { Ty::Dynamic };

    // cria o slot de resultado e, em cada bloco-de-saída do braço, boxa (se preciso) + store + Br.
    let result_slot = ctx.b.new_local(crate::tail::MATCH_RESULT, unified.clone());
    for (bb, v) in &results {
        ctx.b.switch_to(*bb);
        let stored = if ctx.ty_of(*v) == unified {
            *v
        } else if unified.is_dynamic() {
            let bv = ctx.box_to_dynamic(*v);
            if ctx.poisoned {
                return bv;
            }
            bv
        } else {
            return ctx.poison();
        };
        ctx.b.emit_store(result_slot, stored);
        ctx.b.terminate(Terminator::Br(after));
    }

    // se exaustivo SEM catch-all, o default sinaliza E0547 e escreve um placeholder.
    if !has_catch {
        ctx.b.switch_to(default_bb);
        ctx.b.emit(MInst::MatchFail, Ty::Unit);
        let dv = if unified.is_dynamic() {
            // placeholder dinâmico: boxa um inteiro 0 (inalcançável; só para tipar o store).
            let z = ctx.b.emit(MInst::ConstInt(0), Ty::I64);
            ctx.box_to_dynamic(z)
        } else {
            default_value(ctx, &unified)
        };
        if ctx.poisoned {
            return dv;
        }
        ctx.b.emit_store(result_slot, dv);
        ctx.b.terminate(Terminator::Br(after));
    }

    ctx.b.switch_to(after);
    ctx.b.emit(MInst::Load(result_slot), unified)
}

/// Baixa uma condição (`if`/`while`) para um `Bool`. Int/float → `!= 0`; bool → o
/// próprio. Curto-circuito de `&&`/`||` é tratado em `lower_logical`.
fn lower_cond(ctx: &mut Ctx, e: &Expr) -> MVal {
    let v = lower_expr_mir(ctx, e);
    as_cond(ctx, v)
}

fn as_cond(ctx: &mut Ctx, v: MVal) -> MVal {
    let ty = ctx.b.value_types[v.0 as usize].clone();
    match ty {
        Ty::Bool => v,
        Ty::I64 => {
            let z = ctx.b.emit(MInst::ConstInt(0), Ty::I64);
            ctx.b.emit(
                MInst::Cmp {
                    op: CmpOp::Ne,
                    operand_ty: Ty::I64,
                    lhs: v,
                    rhs: z,
                },
                Ty::Bool,
            )
        }
        Ty::F64 => {
            let z = ctx.b.emit(MInst::ConstFloat(0.0), Ty::F64);
            ctx.b.emit(
                MInst::Cmp {
                    op: CmpOp::Ne,
                    operand_ty: Ty::F64,
                    lhs: v,
                    rhs: z,
                },
                Ty::Bool,
            )
        }
        // condição DINÂMICA → `ayize_rt_dyn_truthy` (a Ayize é estrita: não-bool acende
        // E0505/E0510 no runtime → fallback no JIT que dá o erro exacto, aborta no AOT).
        Ty::Dynamic => ctx.b.emit(MInst::DynTruthy { value: v }, Ty::Bool),
        _ => {
            // condição não-escalar → fallback; devolvemos um Bool dynamic-ish.
            ctx.poisoned = true;
            ctx.b.emit(MInst::ConstBool(false), Ty::Bool)
        }
    }
}

/// Coerção de um valor para o tipo `want`. Int→float emite `IntToFloat` (a coerção
/// do AEP-5, aqui no lowering). Outras incompatibilidades → fallback (poison).
fn coerce(ctx: &mut Ctx, v: MVal, want: &Ty) -> MVal {
    let got = ctx.b.value_types[v.0 as usize].clone();
    if &got == want {
        return v;
    }
    match (&got, want) {
        (Ty::I64, Ty::F64) => ctx.b.emit(MInst::IntToFloat(v), Ty::F64),
        _ => {
            // qualquer outra coerção (float→int, struct mismatch, dynamic) → fallback.
            ctx.poisoned = true;
            v
        }
    }
}

/// Baixa uma expressão para a MIR, devolvendo o `ValueId` do resultado. Tudo o que
/// esteja fora do subset → um nó `Dynamic` (poison).
fn lower_expr_mir(ctx: &mut Ctx, e: &Expr) -> MVal {
    match e {
        Expr::Int(n) => ctx.b.emit(MInst::ConstInt(*n), Ty::I64),
        Expr::Float(x) => ctx.b.emit(MInst::ConstFloat(x.value), Ty::F64),
        Expr::Bool(b) => ctx.b.emit(MInst::ConstBool(*b), Ty::Bool),
        Expr::Ident(name, _) => match ctx.lookup(name) {
            Some((l, ty)) => {
                let v = ctx.b.emit(MInst::Load(l), ty);
                // reconstitui o kind (mapa/conjunto) guardado no slot, se houver.
                if let Some(k) = ctx.local_kind.get(&l.0).copied() {
                    ctx.mark_kind(v, k);
                }
                v
            }
            // Uma variante NULÁRIA de enum (`Empty`) resolve directamente para o valor de enum
            // (como o interpretador, que define `Empty` no env como `Value::Enum{payload: []}`).
            // Uma função de TOPO usada como valor (`http.serve(addr, h)`, `xs.map(dobro)`) é a
            // lambda que lhe reencaminha os argumentos, `fn(a0, …) { return h(a0, …) }` — o
            // caminho das closures já compila. Antes caía fora do subset, e um `http.serve` com
            // um handler com nome não tinha build nativo (AEP-0044, B5).
            None if ctx.prog.func_idx.contains_key(name.as_str()) => {
                let idx = ctx.prog.func_idx[name.as_str()] as usize;
                let arity = ctx.sigs.get(idx).map(|(p, _)| p.len()).unwrap_or(0);
                let params: Vec<ayize_parser::name::Name> =
                    (0..arity).map(|i| ayize_parser::name::Name::new(&format!("__fnref{i}"))).collect();
                let call = Expr::Call {
                    callee: Box::new(Expr::Ident(*name, 0..0)),
                    args: params
                        .iter()
                        .map(|p| ayize_parser::ast::CallArg::Positional(Expr::Ident(*p, 0..0)))
                        .collect(),
                };
                let body = Block::new(vec![ayize_parser::ast::Spanned::no_span(0, Stmt::Return(Some(call)))], 0);
                lower_lambda(ctx, &texts(&params), None, &body, None)
            }
            None => match ctx.variant_idx.get(name.as_str()).copied() {
                Some((type_id, variant_id, 0)) => {
                    lower_enum_ctor(ctx, type_id, variant_id, 0, &[])
                }
                // um nome de variante COM campos usado sem os aplicar (`Circle` sozinho) é um
                // construtor chamável no interpretador (`EnumCtor`) — fora do subset nativo.
                _ => ctx.poison(),
            },
        },
        Expr::Unary { op: UnOp::Neg, expr } => {
            let v = lower_expr_mir(ctx, expr);
            if ctx.kind_of(v) == Some(DynKind::Column) {
                return column_method(ctx, v, "-x", vec![]);
            }
            let ty = ctx.b.value_types[v.0 as usize].clone();
            if matches!(ty, Ty::I64 | Ty::F64) {
                ctx.b.emit(
                    MInst::Unary {
                        op: MUn::Neg,
                        ty: ty.clone(),
                        val: v,
                    },
                    ty,
                )
            } else if matches!(ty, Ty::Dynamic) {
                // `-x` dinâmico → `ayize_rt_dyn_neg` (int verificado/float; outro → E0510).
                ctx.b.emit(MInst::DynUnary { op: MUn::Neg, val: v }, Ty::Dynamic)
            } else {
                ctx.poison()
            }
        }
        Expr::Unary { op: UnOp::Not, expr } => {
            let v = lower_expr_mir(ctx, expr);
            if ctx.kind_of(v) == Some(DynKind::Column) {
                return column_method(ctx, v, "!", vec![]);
            }
            let c = as_cond(ctx, v);
            ctx.b.emit(
                MInst::Unary {
                    op: MUn::Not,
                    ty: Ty::Bool,
                    val: c,
                },
                Ty::Bool,
            )
        }
        Expr::Binary {
            op: op @ (BinOp::And | BinOp::Or),
            left,
            right,
        } => lower_logical(ctx, op, left, right),
        // `x in b` ≡ `b.contains(x)`; o contentor avalia-se primeiro, como no interpretador.
        Expr::Binary { op: BinOp::In, left, right } => {
            let b = lower_expr_mir(ctx, right);
            if ctx.ty_of(b) != Ty::Bytes {
                return ctx.poison();
            }
            lower_bytes_method(ctx, b, "contains", std::slice::from_ref(&**left))
        }
        Expr::Binary { op, left, right } => {
            let a = lower_expr_mir(ctx, left);
            let b = lower_expr_mir(ctx, right);
            lower_binop(ctx, op, a, b)
        }
        // `P { ..p, x: 1 }` (AEP-0057) ainda não baixa.
        Expr::StructLit { base: Some(_), .. } => ctx.poison(),
        Expr::StructLit { name, fields, .. } => {
            let Some(&sidx) = ctx.struct_idx.get(name) else {
                return ctx.poison();
            };
            // Um campo GENUINAMENTE fora do subset (`Unsupported`) ainda envenena. Os structs de
            // HEAP (campo não-escalar) têm TODOS os campos como `Dynamic` no registo — boxamos
            // cada valor para `AyValue`. Os de CAMINHO RÁPIDO mantêm os campos escalares.
            let sd = &ctx.prog.structs[sidx as usize];
            if sd.fields.iter().any(|(_, t)| t.is_unsupported()) {
                return ctx.poison();
            }
            let heap = sd.is_heap();
            let field_specs: Vec<(String, Ty)> = sd.fields.clone();
            let mut field_vals: Vec<MVal> = Vec::with_capacity(field_specs.len());
            for (fname, fty) in &field_specs {
                let Some((_, fexpr)) = fields.iter().find(|(n, _)| n == fname) else {
                    return ctx.poison();
                };
                let v = lower_expr_mir(ctx, fexpr);
                if heap {
                    // caminho de heap: cada campo é um `AyValue` (`Ty::Dynamic`). Boxa o valor;
                    // um valor não-boxável (struct/tuplo aninhado) → fallback.
                    field_vals.push(ctx.box_field(v));
                } else {
                    // caminho rápido: o interpretador NÃO coage int→float ao guardar num campo
                    // float (guarda o int). Para não divergir, exigimos o tipo EXACTO.
                    if &ctx.b.value_types[v.0 as usize] != fty {
                        return ctx.poison();
                    }
                    field_vals.push(v);
                }
            }
            ctx.b.emit(
                MInst::StructMake {
                    struct_idx: sidx,
                    fields: field_vals,
                },
                Ty::Struct(sidx),
            )
        }
        // Os tipos do `ffi` (`ffi.i32`) são strings constantes.
        Expr::Field { base, name }
            if matches!(base.as_ref(), Expr::Ident(m, _)
                if m == "ffi" && ctx.lookup(m).is_none() && ctx.is_imported_module(m)) =>
        {
            match ayize_interp::ffi_type_name(name) {
                Some(t) => ctx.b.emit(MInst::StrConst(t.as_bytes().to_vec()), Ty::Str),
                None => ctx.poison(),
            }
        }
        Expr::Field { base, name } => {
            let bv = lower_expr_mir(ctx, base);
            let bty = ctx.b.value_types[bv.0 as usize].clone();
            // base DINÂMICO (ex.: variável capturada numa closure, ou struct a fluir como `Dynamic`):
            // o tipo do struct só se conhece em runtime → procura o campo POR NOME (`DynField`),
            // espelhando o `Expr::Field` do interpretador. O resultado é `Dynamic` (temporário-dono).
            if matches!(bty, Ty::Dynamic) {
                // `p.norma` como valor (AEP-0056): o nativo não o faz, e daria E0541.
                let method = format!(".{name}");
                if ctx.prog.func_idx.keys().any(|f| f.ends_with(&method)) {
                    return ctx.poison();
                }
                return ctx
                    .b
                    .emit(MInst::DynField { base: bv, name: name.clone() }, Ty::Dynamic);
            }
            let Ty::Struct(si) = bty else {
                return ctx.poison();
            };
            let sd = &ctx.prog.structs[si as usize];
            let Some(fidx) = sd.fields.iter().position(|(n, _)| n == name) else {
                return ctx.poison();
            };
            let fty = sd.fields[fidx].1.clone();
            // campo `Unsupported` (não há representação) → fallback.
            if fty.is_unsupported() {
                return ctx.poison();
            }
            if sd.is_heap() {
                // caminho de HEAP: o slot é um `AyValue` → `StructGet` produz `Dynamic`; depois
                // desboxa de volta ao tipo DECLARADO do campo, para que o resto do lowering o trate
                // como antes (`u.age` continua a ser um `int`). Tipos não-desboxáveis (struct/lista
                // escalar aninhada) ficam `Dynamic` (suportados onde um `Dynamic` o é).
                let dynv = ctx.b.emit(
                    MInst::StructGet {
                        base: bv,
                        field_idx: fidx as u32,
                        field_ty: Ty::Dynamic,
                    },
                    Ty::Dynamic,
                );
                return ctx.unbox_from_dynamic(dynv, &fty);
            }
            ctx.b.emit(
                MInst::StructGet {
                    base: bv,
                    field_idx: fidx as u32,
                    field_ty: fty.clone(),
                },
                fty,
            )
        }
        Expr::Tuple(items) => {
            if items.is_empty() {
                return ctx.poison(); // tuplo vazio () — fora do subset
            }
            let mut vals = Vec::with_capacity(items.len());
            let mut tys = Vec::with_capacity(items.len());
            for it in items {
                let v = lower_expr_mir(ctx, it);
                let ty = ctx.b.value_types[v.0 as usize].clone();
                if !matches!(ty, Ty::I64 | Ty::F64 | Ty::Bool) {
                    return ctx.poison(); // só elementos escalares
                }
                tys.push(ty);
                vals.push(v);
            }
            ctx.b.emit(MInst::TupleMake { elems: vals }, Ty::Tuple(tys))
        }
        // Literal de lista `[e1, e2, ...]` (AEP-0019 Fase 4).
        //   - TODOS os elementos do MESMO tipo escalar (I64 ou F64) → `List(I64/F64)` —
        //     CAMINHO RÁPIDO, sem boxing (inalterado).
        //   - Caso contrário (mistos `[1, 2.0]`, strings/bools, heterogéneos `[1, "a", true]`)
        //     → `List(Dynamic)`: cada elemento boxado num `AyValue` (`DynListNew`). Suportado
        //     nativamente desde esta fatia.
        //   - Lista vazia (tipo de elemento desconhecido) ou elemento GENUINAMENTE não
        //     suportado (struct/closure/lista aninhada) → fallback.
        Expr::List(items) => {
            if items.is_empty() {
                // lista vazia: tipo de elemento desconhecido → fora desta fatia.
                return ctx.poison();
            }
            // baixa todos os elementos primeiro.
            let mut vals = Vec::with_capacity(items.len());
            for it in items {
                vals.push(lower_expr_mir(ctx, it));
            }
            if ctx.poisoned {
                return *vals.last().unwrap();
            }
            // caminho rápido: todos do MESMO tipo escalar I64/F64.
            let tys: Vec<Ty> = vals.iter().map(|v| ctx.ty_of(*v)).collect();
            let first = tys[0].clone();
            let all_same_scalar = matches!(first, Ty::I64 | Ty::F64)
                && tys.iter().all(|t| t == &first);
            if all_same_scalar {
                return ctx.b.emit(
                    MInst::ListNew {
                        elem_ty: first.clone(),
                        elems: vals,
                    },
                    Ty::List(Box::new(first)),
                );
            }
            // caminho dinâmico: boxa cada elemento (escalar/str/list-dyn) num AyValue. Um
            // elemento não boxável (struct/tuplo/lista escalar) → `box_to_dynamic` faz poison.
            let boxed: Vec<MVal> = vals.iter().map(|v| ctx.box_to_dynamic(*v)).collect();
            if ctx.poisoned {
                return *boxed.last().unwrap();
            }
            ctx.b.emit(
                MInst::DynListNew { elems: boxed },
                Ty::List(Box::new(Ty::Dynamic)),
            )
        }
        // Literal de mapa `{k: v, ...}` (AEP-0019 Fase 4) → um `AyValue` Map (`Ty::Dynamic`).
        // As chaves TÊM de ser strings (como o interpretador, E0548 caso contrário) — chave
        // não-Str → fallback. Os valores são boxados para `AyValue`. Ordem de inserção + regra
        // de chave-repetida tratadas pelo runtime (`ayize_rt_map_insert`).
        Expr::Map(pairs) => {
            let mut out: Vec<(MVal, MVal)> = Vec::with_capacity(pairs.len());
            for (kexpr, vexpr) in pairs {
                let kv = lower_expr_mir(ctx, kexpr);
                if ctx.ty_of(kv) != Ty::Str {
                    return ctx.poison(); // chave não-string → interpretador (E0548)
                }
                let vv = lower_expr_mir(ctx, vexpr);
                let bvv = ctx.box_value_for_dyn_container(vv);
                if ctx.poisoned {
                    return bvv;
                }
                out.push((kv, bvv));
            }
            let m = ctx.b.emit(MInst::MapNew { pairs: out }, Ty::Dynamic);
            ctx.mark_kind(m, DynKind::Map)
        }
        // Literal de conjunto `set{...}` → um `AyValue` Set (`Ty::Dynamic`). Elementos boxados;
        // dedup + ordem tratados pelo runtime (`ayize_rt_set_add`).
        Expr::SetLit(items) => {
            let mut elems: Vec<MVal> = Vec::with_capacity(items.len());
            for it in items {
                let v = lower_expr_mir(ctx, it);
                let bv = ctx.box_to_dynamic(v);
                if ctx.poisoned {
                    return bv;
                }
                elems.push(bv);
            }
            let s = ctx.b.emit(MInst::SetNew { elems }, Ty::Dynamic);
            ctx.mark_kind(s, DynKind::Set)
        }
        Expr::Index { base, index } => {
            let bv = lower_expr_mir(ctx, base);
            let bty = ctx.b.value_types[bv.0 as usize].clone();
            // Mapa conhecido: `m[k]` → `MapGet` (verificado, E0553 em falta). Chave tem de ser Str.
            if ctx.kind_of(bv) == Some(DynKind::Map) {
                let iv = lower_expr_mir(ctx, index);
                if ctx.ty_of(iv) != Ty::Str {
                    return ctx.poison();
                }
                return ctx.b.emit(MInst::MapGet { map: bv, key: iv }, Ty::Dynamic);
            }
            // `df["qtd"]`: só uma tabela se indexa com uma string; outro objecto dá o erro na ponte.
            if ctx.kind_of(bv) == Some(DynKind::Object) {
                let iv = lower_expr_mir(ctx, index);
                return if ctx.ty_of(iv) == Ty::Str { column_method(ctx, bv, "[]", vec![iv]) } else { ctx.poison() };
            }
            match bty {
                // Lista: `list[i]` → `ListGet` (escalar) ou `DynListGet` (`List(Dynamic)`),
                // ambos VERIFICADOS por limites (negativos do fim, como o interpretador). O
                // índice tem de ser I64.
                Ty::List(elem) => {
                    let iv = lower_expr_mir(ctx, index);
                    if ctx.b.value_types[iv.0 as usize] != Ty::I64 {
                        return ctx.poison();
                    }
                    let elem_ty = (*elem).clone();
                    if elem_ty.is_dynamic() {
                        ctx.b.emit(MInst::DynListGet { list: bv, index: iv }, Ty::Dynamic)
                    } else {
                        ctx.b.emit(
                            MInst::ListGet {
                                list: bv,
                                index: iv,
                                elem_ty: elem_ty.clone(),
                            },
                            elem_ty,
                        )
                    }
                }
                // Tuplo: índice literal constante (tamanho/tipos fixos em compile-time).
                Ty::Tuple(elems) => {
                    let Expr::Int(n) = index.as_ref() else {
                        return ctx.poison(); // índice tem de ser literal
                    };
                    if *n < 0 || (*n as usize) >= elems.len() {
                        return ctx.poison();
                    }
                    let idx = *n as usize;
                    let elem_ty = elems[idx].clone();
                    ctx.b.emit(
                        MInst::TupleExtract {
                            base: bv,
                            index: idx,
                            elem_ty: elem_ty.clone(),
                        },
                        elem_ty,
                    )
                }
                // `b[i]` → o byte (a fatia `b[a..c]` é o `Expr::Slice`). O índice tem de ser I64.
                Ty::Bytes => {
                    let iv = lower_expr_mir(ctx, index);
                    if ctx.ty_of(iv) != Ty::I64 {
                        return ctx.poison();
                    }
                    ctx.b.emit(MInst::BytesGet { bytes: bv, index: iv }, Ty::I64)
                }
                _ => ctx.poison(), // só listas/tuplos/bytes indexáveis no subset
            }
        }
        // `b[a..c]`, `b[a..]`, `b[..c]`, `b[..]` sobre `bytes` → `BytesSlice` (uma vista, sem cópia);
        // sobre uma lista ou uma string, a ponte `__slice.range` (as regras do interpretador).
        Expr::Slice { base, start, end, inclusive } => {
            let bv = lower_expr_mir(ctx, base);
            let bty = ctx.ty_of(bv);
            if matches!(bty, Ty::Str | Ty::List(_)) {
                return lower_slice_bridge(ctx, bv, &bty, [start.as_deref(), end.as_deref()], *inclusive);
            }
            if bty != Ty::Bytes {
                return ctx.poison();
            }
            let start = match start {
                Some(e) => lower_expr_mir(ctx, e),
                None => ctx.b.emit(MInst::ConstInt(0), Ty::I64),
            };
            let (end, inclusive) = match end {
                Some(e) => (lower_expr_mir(ctx, e), *inclusive),
                None => (ctx.b.emit(MInst::BytesLen { bytes: bv }, Ty::I64), false),
            };
            if ctx.ty_of(start) != Ty::I64 || ctx.ty_of(end) != Ty::I64 {
                return ctx.poison();
            }
            ctx.b.emit(MInst::BytesSlice { bytes: bv, start, end, inclusive }, Ty::Bytes)
        }
        // Literal de string → `StrConst` (uma `AyStr` refcontada no codegen).
        Expr::Str(s) => ctx
            .b
            .emit(MInst::StrConst(s.clone().into_bytes()), Ty::Str),
        Expr::Bytes(b) => ctx.b.emit(MInst::BytesConst(b.clone()), Ty::Bytes),
        Expr::Call { callee, args } => {
            if args.iter().any(|a| matches!(a, CallArg::Named(..))) {
                match named_call_args(ctx, callee, args) {
                    Some(ordered) => lower_call(ctx, callee, &ordered),
                    // não se sabe ligar os nomes como o interpretador: fallback.
                    None => ctx.poison(),
                }
            } else {
                lower_call(ctx, callee, &args.iter().map(|a| a.expr().clone()).collect::<Vec<_>>())
            }
        }
        // `match` em posição de VALOR (`return match s { ... }`, `let x = match ...`) sobre um
        // ENUM (AEP-0019 Fase 4). As outras formas (int/Result match-expr) mantêm-se fora do subset
        // (fallback, como sempre). Cada braço produz o valor da sua última expressão.
        Expr::Match { scrutinee, arms } => {
            let is_enum = arms.iter().any(|a| match &a.pattern {
                Pattern::Ctor(n, _) => ctx.variant_idx.contains_key(n.as_str()),
                _ => false,
            });
            if is_enum && arms.iter().all(|a| a.guard.is_none()) {
                lower_match_enum_value(ctx, scrutinee, arms)
            } else {
                ctx.poison()
            }
        }
        // operador `?` (`Expr::Try`) → diamante de CFG sobre `is_ok` (AEP-0019 Fase 4).
        Expr::Try { expr } => lower_try(ctx, expr),
        // interpolação de string (`"...${x}..."`) → fold de `StrConcat` (AEP-0019 Fase 4).
        Expr::Interp(parts) => lower_interp(ctx, parts),
        // closure `fn(x) => ...` → lambda içada + `ClosureNew` (AEP-0019 Fase 4).
        Expr::Lambda { params, types, body, def } => {
            lower_lambda(ctx, &texts(params), types.as_deref(), body, def.as_ref().map(|d| d.name.as_str()))
        }
        // listas, sets, maps, ranges soltos, if-expr, ?, etc. → fora desta fatia
        // (fallback ao interpretador).
        _ => ctx.poison(),
    }
}

/// Baixa uma string interpolada (`"...${e}..."`) para um **fold à esquerda de `StrConcat`**,
/// espelhando o interpretador (`eval.rs::Expr::Interp`, que faz `out.push_str` por parte na
/// ordem). Cada parte vira uma `Str`:
///
/// - `Text(s)` → `StrConst(s)`;
/// - `Expr(e)` → baixa `e`; se já é `Str`, usa-se directamente; se é escalar
///   (`I64`/`F64`/`Bool`), insere-se um `ToStr` (formatação == `Display` do interpretador);
///   `Dynamic` e listas rendem-se por `DynToStr`; qualquer outro tipo (tuplo/struct) → `poison` (a interpolação inteira
///   vira `Dynamic`: fallback no JIT, erro limpo no AOT).
///
/// Concatena tudo por ordem. Uma interpolação vazia ou só-texto colapsa numa só `StrConst`
/// (não há fold). Cada `ToStr` e cada `StrConcat` intermédio é um temporário-dono (+1) que o
/// codegen liberta no fim do bloco — por isso a interpolação num laço fica limitada (sem fuga).
fn lower_interp(ctx: &mut Ctx, parts: &[InterpPart]) -> MVal {
    // Baixa cada parte para uma `Str` (ou poison se fora do subset).
    let mut acc: Option<MVal> = None;
    for part in parts {
        let piece = match part {
            InterpPart::Text(t) => ctx
                .b
                .emit(MInst::StrConst(t.clone().into_bytes()), Ty::Str),
            // `${e:spec}`: o executável formata pela ponte da stdlib, com a função do
            // interpretador, para os dois darem o mesmo texto (AEP-0048, §1).
            InterpPart::Expr(e, Some(spec)) => {
                let v = lower_expr_mir(ctx, e);
                if ctx.poisoned {
                    return v;
                }
                let vty = ctx.ty_of(v);
                let boxed = match &vty {
                    Ty::List(elem) if matches!(**elem, Ty::I64 | Ty::F64) => {
                        let elem_is_float = matches!(**elem, Ty::F64);
                        ctx.b.emit(MInst::ScalarListToDyn { list: v, elem_is_float }, Ty::Dynamic)
                    }
                    _ => ctx.box_to_dynamic(v),
                };
                if ctx.poisoned {
                    return boxed;
                }
                let raw = ctx.b.emit(MInst::StrConst(spec.raw.clone().into_bytes()), Ty::Str);
                let raw = ctx.box_to_dynamic(raw);
                let out = ctx.b.emit(
                    MInst::StdCall { module: "__fmt".into(), func: "format".into(), args: vec![boxed, raw] },
                    Ty::Dynamic,
                );
                ctx.b.emit(MInst::DynToStr { value: out }, Ty::Str)
            }
            InterpPart::Expr(e, None) => {
                let v = lower_expr_mir(ctx, e);
                let ty = ctx.b.value_types[v.0 as usize].clone();
                match ty {
                    Ty::Str => v,
                    Ty::I64 | Ty::F64 | Ty::Bool => ctx.b.emit(
                        MInst::ToStr {
                            value: v,
                            from_ty: ty,
                        },
                        Ty::Str,
                    ),
                    // valor dinâmico (`AyValue`) → `DynToStr` (Display idêntico ao interp).
                    Ty::Dynamic => ctx.b.emit(MInst::DynToStr { value: v }, Ty::Str),
                    Ty::Bytes => {
                        let boxed = ctx.box_to_dynamic(v);
                        ctx.b.emit(MInst::DynToStr { value: boxed }, Ty::Str)
                    }
                    // listas (ex.: o resultado de `xs.map(f)`) → boxa-se e rende pelo mesmo Display.
                    Ty::List(_) => {
                        let boxed = list_to_dynamic(ctx, v, &ty);
                        if ctx.poisoned {
                            return boxed;
                        }
                        ctx.b.emit(MInst::DynToStr { value: boxed }, Ty::Str)
                    }
                    // tuplos/structs → a interpolação inteira é fallback.
                    _ => return ctx.poison(),
                }
            }
        };
        if ctx.poisoned {
            return piece;
        }
        acc = Some(match acc {
            None => piece,
            Some(prev) => ctx
                .b
                .emit(MInst::StrConcat { lhs: prev, rhs: piece }, Ty::Str),
        });
    }
    // Interpolação vazia (`parts` vazio, raríssimo) → string vazia.
    acc.unwrap_or_else(|| ctx.b.emit(MInst::StrConst(Vec::new()), Ty::Str))
}

/// Operador `?` (`Expr::Try`) — desempacota `Ok(v)` → `v`; em `Err(e)`, RETORNA o `Err` da
/// função envolvente (que tem de devolver `Result`/`Dynamic` — senão fallback, como a verdade
/// do interpretador). Baixa para um **diamante de CFG** sobre `is_ok`:
///
/// ```text
///   r = <expr>                 ; um AyValue Result (Dynamic)
///   store __try = r            ; o slot detém +1; sobrevive aos blocos do diamante
///   ok = is_ok(load __try)
///   CondBr ok ? ok_bb : err_bb
/// err_bb: Ret(load __try)      ; devolve o MESMO Err — idêntico a re-embrulhar Propagate(e)
/// ok_bb:  p = payload(load __try)  ; o interior do Ok (+1, temporário-dono); CONTINUA aqui
/// ```
///
/// O Err-path passa pelo `gen_block_exit` normal (`Ret`): retém o valor devolvido + liberta
/// todos os slots refcontados da função → leak-free na saída antecipada. O Ok-path continua no
/// `ok_bb` com `p` (o payload desempacotado) como valor do `?`.
///
/// Pré-condição: a função envolvente devolve `Dynamic` (Result). Caso contrário, `Ret` de um
/// Dynamic não tipa → `poison` (fallback ao interpretador, que é a verdade).
fn lower_try(ctx: &mut Ctx, expr: &Expr) -> MVal {
    let v = lower_expr_mir(ctx, expr);
    if ctx.poisoned {
        return v;
    }
    // se o operando é um `Result<Object>` conhecido (`ctor(...)?`), o payload desempacotado é um
    // `Object` → marca-se nesse ponto, para o `.metodo()` seguinte despachar por `StdMethod`.
    let kind = ctx.kind_of(v);
    // o `?` exige um Result (Dynamic). Se o tipo estático não for Dynamic, tentamos boxar
    // (ex.: já é um Result mas chegou tipado) — mas na prática um Result é sempre Dynamic.
    let vty = ctx.ty_of(v);
    let rv = if vty.is_dynamic() {
        v
    } else {
        // não-dinâmico: o `?` aplicado a um valor que não pode ser Result → o interpretador
        // dá E0523. Box para Dynamic se possível, senão poison; o runtime `result_is_ok`
        // acende E0510 (tag errado) → fallback no JIT que dá o erro exacto.
        let b = ctx.box_to_dynamic(v);
        if ctx.poisoned {
            return b;
        }
        b
    };
    // a função TEM de devolver um Result (Dynamic) para o `?` propagar. Senão, fallback.
    if !matches!(ctx.b.ret, Ty::Dynamic) || ctx.ret_key.is_some() {
        return ctx.poison();
    }

    // guarda o Result num slot (detém +1; sobrevive ao diamante).
    let slot = ctx.b.new_local("__try", Ty::Dynamic);
    ctx.b.emit_store(slot, rv);

    let r1 = ctx.b.emit(MInst::Load(slot), Ty::Dynamic);
    let ok = ctx.b.emit(MInst::ResultIsOk { value: r1 }, Ty::Bool);
    let ok_bb = ctx.b.new_block();
    let err_bb = ctx.b.new_block();
    ctx.b.terminate(Terminator::CondBr {
        cond: ok,
        then_blk: ok_bb,
        else_blk: err_bb,
    });

    // err_bb: devolve o Err (o MESMO Result) — re-embrulhar Propagate(e) dá `Err(e)`, igual.
    ctx.b.switch_to(err_bb);
    let r_err = ctx.b.emit(MInst::Load(slot), Ty::Dynamic);
    ctx.b.terminate(Terminator::Ret(Some(r_err)));

    // ok_bb: desempacota o payload (temporário-dono, +1) e CONTINUA aqui.
    ctx.b.switch_to(ok_bb);
    let r_ok = ctx.b.emit(MInst::Load(slot), Ty::Dynamic);
    let payload = ctx.b.emit(MInst::ResultPayload { value: r_ok }, Ty::Dynamic);
    ok_payload(ctx, kind, payload)
}

/// O interior de um `Ok`, com o tipo que o sabor do `Result` diz.
fn ok_payload(ctx: &mut Ctx, kind: Option<DynKind>, payload: MVal) -> MVal {
    match kind {
        Some(DynKind::ResultObject) => ctx.mark_kind(payload, DynKind::Object),
        Some(DynKind::ResultBytes) => ctx.unbox_from_dynamic(payload, &Ty::Bytes),
        Some(DynKind::ResultKey(k)) => ctx.mark_kind(payload, DynKind::Key(k)),
        Some(DynKind::ResultPair(a, b)) => ctx.mark_kind(payload, DynKind::Pair(a, b)),
        _ => payload,
    }
}

/// O resultado de uma função ou método do `crypto`, com o tipo que a tabela diz.
fn key_result(ctx: &mut Ctx, r: MVal, out: KeyOut) -> MVal {
    if ctx.poisoned {
        return r;
    }
    match out {
        KeyOut::Bool => ctx.unbox_from_dynamic(r, &Ty::Bool),
        KeyOut::Str => ctx.unbox_from_dynamic(r, &Ty::Str),
        KeyOut::Bytes => ctx.unbox_from_dynamic(r, &Ty::Bytes),
        KeyOut::Key(k) => ctx.mark_kind(r, DynKind::Key(k)),
        KeyOut::ResultBytes => ctx.mark_kind(r, DynKind::ResultBytes),
        KeyOut::ResultKey(k) => ctx.mark_kind(r, DynKind::ResultKey(k)),
        KeyOut::ResultPair(a, b) => ctx.mark_kind(r, DynKind::ResultPair(a, b)),
    }
}

/// O tipo de chave que uma anotação pede.
fn key_annotation(t: Option<&Type>) -> Option<KeyTy> {
    match t {
        Some(Type::Named(n)) => KeyTy::parse(n),
        _ => None,
    }
}

/// `Ok(e)`/`Err(e)` — boxa `e` para `AyValue` e constrói o Result (`ResultOk`/`ResultErr`).
/// O resultado é um `AyValue` Result (Dynamic). Um payload não boxável (struct/tuplo/…) →
/// `box_to_dynamic` faz poison (fallback). Espelha `ayize_ok`/`ayize_err` do interpretador.
fn lower_result_ctor(ctx: &mut Ctx, is_ok: bool, payload: &Expr) -> MVal {
    let p = lower_expr_mir(ctx, payload);
    let bp = ctx.box_to_dynamic(p);
    if ctx.poisoned {
        return bp;
    }
    let inst = if is_ok {
        MInst::ResultOk { value: bp }
    } else {
        MInst::ResultErr { value: bp }
    };
    ctx.b.emit(inst, Ty::Dynamic)
}

/// `Circle(2.0)`/`Empty` — constrói um valor de enum. Cada campo é boxado para `AyValue`; o
/// resultado é um `AyValue` Enum (Dynamic). Aridade errada (≠ nº de campos declarado) → fallback
/// (o interpretador erra com E05xx; deixamo-lo a ele dar a mensagem exacta). Um campo não boxável
/// (struct/tuplo/lista escalar como payload) → `box_to_dynamic` faz poison. Espelha `Value::Enum`.
fn lower_enum_ctor(
    ctx: &mut Ctx,
    type_id: u32,
    variant_id: u32,
    arity: usize,
    args: &[Expr],
) -> MVal {
    if args.len() != arity {
        return ctx.poison(); // aridade errada → o interpretador é a verdade (E05xx)
    }
    let mut argv: Vec<MVal> = Vec::with_capacity(arity);
    for a in args {
        let v = lower_expr_mir(ctx, a);
        let bv = ctx.box_to_dynamic(v);
        if ctx.poisoned {
            return bv;
        }
        argv.push(bv);
    }
    ctx.b.emit(
        MInst::EnumNew {
            type_id,
            variant_id,
            args: argv,
        },
        Ty::Dynamic,
    )
}

/// `is_ok(r)`/`is_err(r)` (forma livre) → `ResultIsOk` (negado para `is_err`). `r` boxado p/
/// Dynamic se necessário (deve já ser um Result/Dynamic). Espelha `ayize_is_ok`/`ayize_is_err`.
fn lower_result_is_ok(ctx: &mut Ctx, arg: &Expr, negate: bool) -> MVal {
    let v = lower_expr_mir(ctx, arg);
    let rv = ctx.box_to_dynamic(v);
    if ctx.poisoned {
        return rv;
    }
    let ok = ctx.b.emit(MInst::ResultIsOk { value: rv }, Ty::Bool);
    if negate {
        ctx.b.emit(MInst::Unary { op: MUn::Not, ty: Ty::Bool, val: ok }, Ty::Bool)
    } else {
        ok
    }
}

/// `unwrap_or(r, d)` (forma livre) → diamante `is_ok ? payload(r) : d`. Ver `lower_unwrap_or_on`.
fn lower_result_unwrap_or(ctx: &mut Ctx, rarg: &Expr, darg: &Expr) -> MVal {
    let v = lower_expr_mir(ctx, rarg);
    let rv = ctx.box_to_dynamic(v);
    if ctx.poisoned {
        return rv;
    }
    lower_unwrap_or_on(ctx, rv, darg)
}

/// `r.unwrap_or(d)` — o interior do `Ok`, ou `d` se `Err`. `r` (`base`) é um `AyValue` Result.
/// Diamante de CFG sobre `is_ok`, escrevendo o resultado (Dynamic) num slot, espelhando
/// `ayize_unwrap_or` do interpretador (`Ok` → interior; senão → default). Tanto o payload como
/// `d` são boxados para Dynamic (o default pode ser de qualquer tipo).
fn lower_unwrap_or_on(ctx: &mut Ctx, base: MVal, darg: &Expr) -> MVal {
    let of_bytes = ctx.kind_of(base) == Some(DynKind::ResultBytes);
    // guarda o Result num slot (sobrevive ao diamante; detém +1).
    let rslot = ctx.b.new_local("__uo_r", Ty::Dynamic);
    ctx.b.emit_store(rslot, base);
    let res = ctx.b.new_local("__uo", Ty::Dynamic);

    let r1 = ctx.b.emit(MInst::Load(rslot), Ty::Dynamic);
    let ok = ctx.b.emit(MInst::ResultIsOk { value: r1 }, Ty::Bool);
    let ok_bb = ctx.b.new_block();
    let else_bb = ctx.b.new_block();
    let join_bb = ctx.b.new_block();
    ctx.b.terminate(Terminator::CondBr {
        cond: ok,
        then_blk: ok_bb,
        else_blk: else_bb,
    });

    // ok_bb: res = payload(r) (temporário-dono +1; o Store retém de novo, o tmp é solto no fim).
    ctx.b.switch_to(ok_bb);
    let r_ok = ctx.b.emit(MInst::Load(rslot), Ty::Dynamic);
    let p = ctx.b.emit(MInst::ResultPayload { value: r_ok }, Ty::Dynamic);
    ctx.b.emit_store(res, p);
    ctx.b.terminate(Terminator::Br(join_bb));

    // else_bb: res = box(d).
    ctx.b.switch_to(else_bb);
    let d = lower_expr_mir(ctx, darg);
    let bd = ctx.box_to_dynamic(d);
    if ctx.poisoned {
        return bd;
    }
    ctx.b.emit_store(res, bd);
    ctx.b.terminate(Terminator::Br(join_bb));

    ctx.b.switch_to(join_bb);
    let r = ctx.b.emit(MInst::Load(res), Ty::Dynamic);
    if of_bytes && ctx.ty_of(d) == Ty::Bytes {
        return ctx.unbox_from_dynamic(r, &Ty::Bytes);
    }
    r
}

/// `&&`/`||` **EAGER** (sem curto-circuito), espelhando o interpretador
/// (`apply_binop` em `ayize-interp/src/eval.rs`), que avalia AMBOS os operandos antes de
/// Baixa `&&`/`||` com **curto-circuito**, espelhando o interpretador: `right` só é
/// avaliado quando `left` não decide o resultado. Emite um diamante de CFG —
///
/// ```text
///   lhs = <left>                 ; no bloco corrente
///   CondBr lhs ? rhs_bb : short_bb   (&&)   |   CondBr lhs ? short_bb : rhs_bb   (||)
/// rhs_bb:   r = <right>; store res = r; Br join
/// short_bb: store res = <const>; Br join     ; && ⇒ false, || ⇒ true
/// join:     res
/// ```
///
/// O resultado vive num local (`alloca`); o `mem2reg` do LLVM promove-o a SSA/phi.
/// Como `right` deixa de ser sempre avaliado, uma `div`/`%` por zero do lado direito
/// nunca chega a executar quando o `left` curto-circuita — exatamente como hoje no
/// interpretador (sem E0501).
fn lower_logical(ctx: &mut Ctx, op: &BinOp, left: &Expr, right: &Expr) -> MVal {
    let lhs = lower_cond(ctx, left);

    // `&&`: continua para `right` quando `lhs` é true; curto-circuita a false.
    // `||`: continua para `right` quando `lhs` é false; curto-circuita a true.
    let (short_const, lhs_takes_short) = match op {
        BinOp::And => (false, false),
        BinOp::Or => (true, true),
        _ => unreachable!(),
    };

    let res = ctx.b.new_local("__sc", Ty::Bool);
    let rhs_bb = ctx.b.new_block();
    let short_bb = ctx.b.new_block();
    let join_bb = ctx.b.new_block();

    // `lhs == true` ⇒ ramo `then_blk`. Para `&&` o curto-circuito é no `false`
    // (else); para `||` é no `true` (then) — colocamos cada bloco no lado certo.
    let (then_blk, else_blk) = if lhs_takes_short {
        (short_bb, rhs_bb)
    } else {
        (rhs_bb, short_bb)
    };
    ctx.b.terminate(Terminator::CondBr {
        cond: lhs,
        then_blk,
        else_blk,
    });

    // Ramo que avalia o lado direito.
    ctx.b.switch_to(rhs_bb);
    let rhs = lower_cond(ctx, right);
    ctx.b.emit_store(res, rhs);
    ctx.b.terminate(Terminator::Br(join_bb));

    // Ramo de curto-circuito: o resultado é a constante.
    ctx.b.switch_to(short_bb);
    let k = ctx.b.emit(MInst::ConstBool(short_const), Ty::Bool);
    ctx.b.emit_store(res, k);
    ctx.b.terminate(Terminator::Br(join_bb));

    // Junção: lê o resultado.
    ctx.b.switch_to(join_bb);
    ctx.b.emit(MInst::Load(res), Ty::Bool)
}

/// Um operador ou índice que dá uma coluna, pela ponte dos métodos: `modules::operator_method`.
fn column_method(ctx: &mut Ctx, recv: MVal, name: &str, args: Vec<MVal>) -> MVal {
    let args: Vec<MVal> = args.into_iter().map(|a| ctx.box_to_dynamic(a)).collect();
    if ctx.poisoned {
        return recv;
    }
    let r = ctx.b.emit(MInst::StdMethod { recv, name: name.to_string(), args }, Ty::Dynamic);
    ctx.mark_kind(r, DynKind::Column)
}

/// O símbolo de um operador que uma coluna tem.
fn column_op(op: &BinOp) -> Option<&'static str> {
    Some(match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Gt => ">",
        BinOp::Lt => "<",
        BinOp::Ge => ">=",
        BinOp::Le => "<=",
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
        BinOp::BitAnd => "&",
        BinOp::BitOr => "|",
        _ => return None,
    })
}

/// Aritmética/comparação binária com a coerção int×float do AEP-5 (aqui, no lowering).
fn lower_binop(ctx: &mut Ctx, op: &BinOp, a: MVal, b: MVal) -> MVal {
    let column = |ctx: &Ctx, v: MVal| ctx.kind_of(v) == Some(DynKind::Column);
    if column(ctx, a) || column(ctx, b) {
        let Some(sym) = column_op(op) else { return ctx.poison() };
        return if column(ctx, a) { column_method(ctx, a, sym, vec![b]) } else { column_method(ctx, b, &format!("{sym}r"), vec![a]) };
    }
    let aty = ctx.b.value_types[a.0 as usize].clone();
    let bty = ctx.b.value_types[b.0 as usize].clone();

    // `bytes`: vai pelas ops dinâmicas, que delegam no interpretador. Entre dois `bytes` há `+` e
    // comparações; com outro tipo só `==`/`!=` (falso/verdadeiro). O resto é E0510 → fallback.
    if matches!(aty, Ty::Bytes) || matches!(bty, Ty::Bytes) {
        let both = aty == bty;
        let equality = matches!(op, BinOp::Eq | BinOp::Ne);
        let order = matches!(op, BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge);
        let known = aty != Ty::Dynamic && bty != Ty::Dynamic;
        if known && !(equality || both && (order || matches!(op, BinOp::Add))) {
            return ctx.poison();
        }
        let (a, b) = (ctx.box_to_dynamic(a), ctx.box_to_dynamic(b));
        if ctx.poisoned {
            return b;
        }
        let r = lower_binop(ctx, op, a, b);
        return if both && matches!(op, BinOp::Add) { ctx.unbox_from_dynamic(r, &Ty::Bytes) } else { r };
    }

    // Operação DINÂMICA: se algum operando é `AyValue`, boxa o outro e despacha para as ops
    // `ayize_rt_dyn_*` (coerção/erros idênticos ao `apply_binop`). Cobre o caso "o tipo não se
    // fixa num escalar mas em runtime é int+int" (ex.: elemento de lista heterogénea).
    if matches!(aty, Ty::Dynamic) || matches!(bty, Ty::Dynamic) {
        let da = ctx.box_to_dynamic(a);
        let db = ctx.box_to_dynamic(b);
        if ctx.poisoned {
            return db;
        }
        // comparações → Bool (DynCmp); aritmética → AyValue (DynBinary).
        let cmp = match op {
            BinOp::Eq => Some(CmpOp::Eq),
            BinOp::Ne => Some(CmpOp::Ne),
            BinOp::Lt => Some(CmpOp::Lt),
            BinOp::Gt => Some(CmpOp::Gt),
            BinOp::Le => Some(CmpOp::Le),
            BinOp::Ge => Some(CmpOp::Ge),
            _ => None,
        };
        if let Some(cop) = cmp {
            return ctx.b.emit(MInst::DynCmp { op: cop, lhs: da, rhs: db }, Ty::Bool);
        }
        let bop = match op {
            BinOp::Add => MBin::Add,
            BinOp::Sub => MBin::Sub,
            BinOp::Mul => MBin::Mul,
            BinOp::Div => MBin::Div,
            BinOp::Mod => MBin::Mod,
            BinOp::Pow => MBin::Pow,
            // `&&`/`||`/`|>` não chegam aqui (são tratados antes); defensivo.
            _ => return ctx.poison(),
        };
        return ctx.b.emit(MInst::DynBinary { op: bop, lhs: da, rhs: db }, Ty::Dynamic);
    }

    // Structs de HEAP: `==`/`!=` comparam estruturalmente (type_id + campos), via `DynCmp`
    // (`ayize_rt_dyn_eq` sobre os `AyValue` Struct) — idêntico ao `PartialEq` do interpretador.
    // Qualquer outro operador entre structs é erro no interpretador → fallback. (Os structs de
    // caminho rápido não têm representação dinâmica → caem no fallback, como antes.)
    if let (Ty::Struct(ia), Ty::Struct(ib)) = (&aty, &bty) {
        if ia == ib && ctx.prog.structs[*ia as usize].is_heap() {
            let cop = match op {
                BinOp::Eq => Some(CmpOp::Eq),
                BinOp::Ne => Some(CmpOp::Ne),
                _ => None,
            };
            if let Some(cop) = cop {
                let da = ctx.box_to_dynamic(a);
                let db = ctx.box_to_dynamic(b);
                if ctx.poisoned {
                    return db;
                }
                return ctx.b.emit(MInst::DynCmp { op: cop, lhs: da, rhs: db }, Ty::Bool);
            }
        }
        return ctx.poison();
    }

    // `xs + ys` (AEP-0057): uma lista nova, pela soma dinâmica.
    if let (BinOp::Add, Ty::List(_), Ty::List(_)) = (op, &aty, &bty) {
        let (a, b) = (list_to_dynamic(ctx, a, &aty), list_to_dynamic(ctx, b, &bty));
        if ctx.poisoned {
            return b;
        }
        let r = ctx.b.emit(MInst::DynBinary { op: MBin::Add, lhs: a, rhs: b }, Ty::Dynamic);
        return ctx.unbox_from_dynamic(r, &Ty::List(Box::new(Ty::Dynamic)));
    }

    // Strings (AEP-0019 Fase 4): `+` concatena; `==`/`!=` comparam byte-a-byte; a ordem vai
    // pela comparação dinâmica. Qualquer outro operador entre strings é erro no interpretador
    // (E0510) → fallback.
    if matches!(aty, Ty::Str) && matches!(bty, Ty::Str) {
        let order = match op {
            BinOp::Lt => Some(CmpOp::Lt),
            BinOp::Gt => Some(CmpOp::Gt),
            BinOp::Le => Some(CmpOp::Le),
            BinOp::Ge => Some(CmpOp::Ge),
            _ => None,
        };
        if let Some(op) = order {
            let (lhs, rhs) = (ctx.box_to_dynamic(a), ctx.box_to_dynamic(b));
            return if ctx.poisoned { rhs } else { ctx.b.emit(MInst::DynCmp { op, lhs, rhs }, Ty::Bool) };
        }
        return match op {
            BinOp::Add => ctx.b.emit(MInst::StrConcat { lhs: a, rhs: b }, Ty::Str),
            BinOp::Eq => ctx
                .b
                .emit(MInst::StrEq { lhs: a, rhs: b, negate: false }, Ty::Bool),
            BinOp::Ne => ctx
                .b
                .emit(MInst::StrEq { lhs: a, rhs: b, negate: true }, Ty::Bool),
            _ => ctx.poison(),
        };
    }

    // se algum é float → opera em float (promove o int).
    let float = matches!(aty, Ty::F64) || matches!(bty, Ty::F64);
    let (a, b, oper_ty) = if float {
        let a = coerce(ctx, a, &Ty::F64);
        let b = coerce(ctx, b, &Ty::F64);
        (a, b, Ty::F64)
    } else if matches!(aty, Ty::I64) && matches!(bty, Ty::I64) {
        (a, b, Ty::I64)
    } else {
        // bool×bool ou tipos não-numéricos: comparações de bool são ok, resto fallback.
        if matches!(aty, Ty::Bool) && matches!(bty, Ty::Bool) {
            // só ==/!= entre bools (cmp); aritmética sobre bool → fallback.
            match op {
                BinOp::Eq | BinOp::Ne => {
                    let cop = if matches!(op, BinOp::Eq) { CmpOp::Eq } else { CmpOp::Ne };
                    return ctx.b.emit(
                        MInst::Cmp {
                            op: cop,
                            operand_ty: Ty::Bool,
                            lhs: a,
                            rhs: b,
                        },
                        Ty::Bool,
                    );
                }
                _ => return ctx.poison(),
            }
        }
        return ctx.poison();
    };

    // comparações → Bool.
    let cmp = |op: CmpOp| (op,);
    let cmp_op = match op {
        BinOp::Lt => Some(cmp(CmpOp::Lt).0),
        BinOp::Gt => Some(cmp(CmpOp::Gt).0),
        BinOp::Le => Some(cmp(CmpOp::Le).0),
        BinOp::Ge => Some(cmp(CmpOp::Ge).0),
        BinOp::Eq => Some(cmp(CmpOp::Eq).0),
        BinOp::Ne => Some(cmp(CmpOp::Ne).0),
        _ => None,
    };
    if let Some(cop) = cmp_op {
        return ctx.b.emit(
            MInst::Cmp {
                op: cop,
                operand_ty: oper_ty,
                lhs: a,
                rhs: b,
            },
            Ty::Bool,
        );
    }

    // aritmética.
    let bop = match op {
        BinOp::Add => MBin::Add,
        BinOp::Sub => MBin::Sub,
        BinOp::Mul => MBin::Mul,
        BinOp::Div => MBin::Div,
        BinOp::Mod => {
            if matches!(oper_ty, Ty::F64) {
                // o interpretador não define `%` para floats no subset → fallback.
                return ctx.poison();
            }
            MBin::Mod
        }
        BinOp::Pow => MBin::Pow,
        _ => return ctx.poison(),
    };
    ctx.b.emit(
        MInst::Binary {
            op: bop,
            ty: oper_ty.clone(),
            lhs: a,
            rhs: b,
        },
        oper_ty,
    )
}

/// `print(x)` → instrução `Print`. Devolve um valor de tipo `Unit` (o `print` do
/// interpretador devolve `nil`). Só UM argumento escalar/string; o resto → fallback.
fn lower_print(ctx: &mut Ctx, args: &[Expr]) -> MVal {
    if args.len() != 1 {
        return ctx.poison(); // print() / print(a, b, ...) → interpretador (junta com espaço)
    }
    let v = lower_expr_mir(ctx, &args[0]);
    let ty = ctx.b.value_types[v.0 as usize].clone();
    match ty {
        // escalares/string → `Print` directo (caminho rápido, inalterado).
        Ty::I64 | Ty::F64 | Ty::Bool | Ty::Str => {
            ctx.b.emit(MInst::Print { value: v, ty }, Ty::Unit)
        }
        // valor dinâmico (`AyValue`) → `DynPrint` (Display idêntico ao interpretador, incl.
        // listas/nil). Cobre `for x in [1, "a", true] { print(x) }`. É um efeito; damos-lhe
        // tipo `Unit` (o seu valor SSA nunca é lido em codegen), como o `Print`.
        Ty::Dynamic => ctx.b.emit(MInst::DynPrint { value: v }, Ty::Unit),
        Ty::Bytes => {
            let bv = ctx.box_to_dynamic(v);
            ctx.b.emit(MInst::DynPrint { value: bv }, Ty::Unit)
        }
        // um struct de HEAP boxa-se para `AyValue` (TAG_STRUCT) e imprime via `DynPrint` — o
        // `ay_display` do runtime rende-o `T { a: 1, name: "x" }`, idêntico ao interpretador.
        Ty::Struct(idx) if ctx.prog.structs[idx as usize].is_heap() => {
            let bv = ctx.box_to_dynamic(v);
            if ctx.poisoned {
                return bv;
            }
            ctx.b.emit(MInst::DynPrint { value: bv }, Ty::Unit)
        }
        // listas → o mesmo caminho da interpolação (`"${xs}"`).
        Ty::List(_) => {
            let bv = list_to_dynamic(ctx, v, &ty);
            if ctx.poisoned {
                return bv;
            }
            ctx.b.emit(MInst::DynPrint { value: bv }, Ty::Unit)
        }
        _ => ctx.poison(),
    }
}

/// Converte uma lista nativa num `AyValue` dinâmico, para a render com o `Display` do runtime
/// (idêntico ao do interpretador). Uma lista escalar passa por `ScalarListToDyn` (não guarda o
/// tipo por-slot); uma `List(Dynamic)` só embrulha o handle. Outros elementos → fallback.
fn list_to_dynamic(ctx: &mut Ctx, v: MVal, ty: &Ty) -> MVal {
    match ty {
        Ty::List(e) if matches!(**e, Ty::I64 | Ty::F64) => {
            let elem_is_float = matches!(**e, Ty::F64);
            ctx.b.emit(MInst::ScalarListToDyn { list: v, elem_is_float }, Ty::Dynamic)
        }
        _ => ctx.box_to_dynamic(v),
    }
}

/// Argumento de chave string (posicional 0) para um método de mapa. Fallback se não-Str.
fn map_key_arg(ctx: &mut Ctx, args: &[Expr]) -> Option<MVal> {
    if args.len() != 1 {
        return None;
    }
    let kv = lower_expr_mir(ctx, &args[0]);
    if ctx.ty_of(kv) != Ty::Str {
        return None;
    }
    Some(kv)
}

/// `m.len()` → I64 (comparação == 0 para `is_empty`).
fn map_len_eq_zero(ctx: &mut Ctx, m: MVal) -> MVal {
    let len = ctx.b.emit(MInst::MapLen { map: m }, Ty::I64);
    let zero = ctx.b.emit(MInst::ConstInt(0), Ty::I64);
    ctx.b.emit(
        MInst::Cmp { op: CmpOp::Eq, operand_ty: Ty::I64, lhs: len, rhs: zero },
        Ty::Bool,
    )
}

/// Despacha um método de MAPA (`m` é um `AyValue` Map). Espelha `map_method`/`builtin_method`
/// do interpretador. Métodos fora do subset nativo (`entries`/`merge`) → fallback.
fn lower_map_method(ctx: &mut Ctx, m: MVal, name: &str, args: &[Expr]) -> MVal {
    match (name, args.len()) {
        ("len", 0) => ctx.b.emit(MInst::MapLen { map: m }, Ty::I64),
        ("is_empty", 0) => map_len_eq_zero(ctx, m),
        ("keys", 0) => ctx
            .b
            .emit(MInst::MapKeysValues { map: m, keys: true }, Ty::List(Box::new(Ty::Dynamic))),
        ("values", 0) => ctx
            .b
            .emit(MInst::MapKeysValues { map: m, keys: false }, Ty::List(Box::new(Ty::Dynamic))),
        ("contains", 1) => match map_key_arg(ctx, args) {
            Some(k) => ctx.b.emit(MInst::MapContains { map: m, key: k }, Ty::Bool),
            None => ctx.poison(),
        },
        ("get", 1) => match map_key_arg(ctx, args) {
            Some(k) => ctx.b.emit(MInst::MapGetOrNil { map: m, key: k }, Ty::Dynamic),
            None => ctx.poison(),
        },
        ("remove", 1) => match map_key_arg(ctx, args) {
            Some(k) => ctx.b.emit(MInst::MapRemove { map: m, key: k }, Ty::Dynamic),
            None => ctx.poison(),
        },
        // entries()/merge() e outros → interpretador (fora do subset nativo desta fatia).
        _ => ctx.poison(),
    }
}

/// `s.len()` → I64.
fn set_len(ctx: &mut Ctx, s: MVal) -> MVal {
    ctx.b.emit(MInst::SetLen { set: s }, Ty::I64)
}

/// Despacha um método de CONJUNTO (`s` é um `AyValue` Set). Espelha `set_method`/`builtin_method`.
/// `clear` (muta) está fora do subset desta fatia → fallback.
fn lower_set_method(ctx: &mut Ctx, s: MVal, name: &str, args: &[Expr]) -> MVal {
    match (name, args.len()) {
        ("len", 0) => set_len(ctx, s),
        ("is_empty", 0) => {
            let len = set_len(ctx, s);
            let zero = ctx.b.emit(MInst::ConstInt(0), Ty::I64);
            ctx.b.emit(
                MInst::Cmp { op: CmpOp::Eq, operand_ty: Ty::I64, lhs: len, rhs: zero },
                Ty::Bool,
            )
        }
        ("add", 1) => {
            let v = lower_expr_mir(ctx, &args[0]);
            let bv = ctx.box_to_dynamic(v);
            if ctx.poisoned {
                return bv;
            }
            ctx.b.emit(MInst::SetAdd { set: s, value: bv }, Ty::Bool)
        }
        ("contains", 1) => {
            let v = lower_expr_mir(ctx, &args[0]);
            let bv = ctx.box_to_dynamic(v);
            if ctx.poisoned {
                return bv;
            }
            ctx.b.emit(MInst::SetContains { set: s, value: bv }, Ty::Bool)
        }
        ("remove", 1) => {
            let v = lower_expr_mir(ctx, &args[0]);
            let bv = ctx.box_to_dynamic(v);
            if ctx.poisoned {
                return bv;
            }
            ctx.b.emit(MInst::SetRemove { set: s, value: bv }, Ty::Bool)
        }
        ("to_list", 0) => ctx
            .b
            .emit(MInst::SetToList { set: s }, Ty::List(Box::new(Ty::Dynamic))),
        ("union" | "inter" | "diff", 1) => {
            let other = lower_expr_mir(ctx, &args[0]);
            // o argumento tem de ser um conjunto conhecido (o interpretador aceita set ou list;
            // aqui exigimos um set para fixar o kind — list → fallback).
            if ctx.kind_of(other) != Some(DynKind::Set) {
                return ctx.poison();
            }
            let op = match name {
                "union" => 0u8,
                "inter" => 1u8,
                _ => 2u8,
            };
            let r = ctx.b.emit(MInst::SetBinOp { set: s, other, op }, Ty::Dynamic);
            ctx.mark_kind(r, DynKind::Set)
        }
        _ => ctx.poison(),
    }
}

/// Chamada: função de topo `f(args)` ou método `obj.m(args)`.
/// Os argumentos de uma chamada com argumentos nomeados, reordenados pelos parâmetros do alvo,
/// como o interpretador os liga (os posicionais pela posição, depois os nomeados pelo nome).
/// `None` (→ fallback) quando isso não se decide aqui: o alvo não é uma função ou um método do
/// programa nem do `crypto` (builtins, o resto da stdlib, closures), um nome não existe ou repete-se, um parâmetro fica sem
/// argumento (o interpretador dá E0581), ou a reordenação mudaria a ordem de avaliação de mais do
/// que um argumento com efeitos ou que pode falhar.
fn named_call_args(ctx: &Ctx, callee: &Expr, args: &[CallArg]) -> Option<Vec<Expr>> {
    if let Some(sig) = crypto_sig(ctx, callee) {
        let params: Vec<String> = sig.params.iter().map(|p| p.name.clone()).collect();
        let required = sig.params.iter().take_while(|p| !p.optional).count();
        return order_named(&params, required, args);
    }
    let acc = ctx.lifted.borrow();
    let params: &[String] = match callee {
        // função de topo, não sombreada por um local (uma closure guardada num `let`).
        Expr::Ident(n, _) if ctx.lookup(n).is_none() => acc.params.get(n.as_str())?,
        // método sobre um local de tipo struct conhecido: o `self` não é um argumento.
        Expr::Field { base, name } => {
            let Expr::Ident(b, _) = base.as_ref() else { return None };
            let (_, Ty::Struct(si)) = ctx.lookup(b)? else { return None };
            let tname = &ctx.prog.structs.get(si as usize)?.name;
            acc.params.get(&format!("{tname}.{name}"))?.get(1..)?
        }
        _ => return None,
    };
    order_named(params, params.len(), args)
}

/// A assinatura de uma função do `crypto` com chaves, ou de um método de uma chave guardada num local.
fn crypto_sig(ctx: &Ctx, callee: &Expr) -> Option<&'static ayize_parser::stdlib::Sig> {
    let Expr::Field { base, name } = callee else { return None };
    let Expr::Ident(b, _) = base.as_ref() else { return None };
    let lib = ayize_parser::stdlib::stdlib();
    let group = match ctx.lookup(b) {
        Some((l, _)) => {
            let Some(DynKind::Key(k)) = ctx.local_kind.get(&l.0) else { return None };
            lib.types.get(k.name())?
        }
        None if b == "crypto" && ctx.is_imported_module(b) => lib.modules.get("crypto")?,
        None => return None,
    };
    match group.fns.get(name.as_str())?.as_slice() {
        [one] => Some(one),
        _ => None,
    }
}

/// Os argumentos pela ordem de `params`; só os que vêm depois dos `required` primeiros podem faltar, e só no fim.
fn order_named(params: &[String], required: usize, args: &[CallArg]) -> Option<Vec<Expr>> {
    // slot do parâmetro → índice do argumento na fonte.
    let mut slots: Vec<Option<usize>> = vec![None; params.len()];
    let mut pos = 0;
    for (ai, a) in args.iter().enumerate() {
        let pi = match a {
            CallArg::Positional(_) => {
                pos += 1;
                pos - 1
            }
            CallArg::Named(k, _) => params.iter().position(|p| p == k)?,
        };
        let slot = slots.get_mut(pi)?;
        if slot.is_some() {
            return None;
        }
        *slot = Some(ai);
    }
    while slots.len() > required && slots.last() == Some(&None) {
        slots.pop();
    }
    let order: Vec<usize> = slots.into_iter().collect::<Option<_>>()?;
    // A ordem de avaliação é a da fonte. Reordenar só é invisível se no máximo um argumento
    // tiver efeitos ou puder falhar (os outros são literais ou nomes).
    let reordered = order.windows(2).any(|w| w[0] > w[1]);
    let pure = |e: &Expr| matches!(e, Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Nil | Expr::Ident(..));
    if reordered && args.iter().filter(|a| !pure(a.expr())).count() > 1 {
        return None;
    }
    Some(order.into_iter().map(|i| args[i].expr().clone()).collect())
}

fn lower_call(ctx: &mut Ctx, callee: &Expr, args: &[Expr]) -> MVal {
    // `print(x)` — builtin nativo (AEP-0019 Fase 4). Suportamos UM argumento de tipo
    // representável (I64/F64/Bool/Str); qualquer outra forma → fallback ao interpretador
    // (que junta múltiplos args com espaço, formata listas/structs, etc.).
    if let Expr::Ident(n, _) = callee {
        if n == "print" {
            return lower_print(ctx, args);
        }
        // Construtores/predicados de Result (builtins nativos, AEP-0019 Fase 4):
        //   `Ok(e)`/`Err(e)`     → ResultOk/ResultErr (e boxado para AyValue);
        //   `is_ok(r)`/`is_err(r)` → ResultIsOk (negado p/ is_err);
        //   `unwrap_or(r, d)`    → diamante is_ok ? payload : d.
        match n.as_str() {
            "Ok" | "Err" if args.len() == 1 => return lower_result_ctor(ctx, n == "Ok", &args[0]),
            // `Ok()`, o valor de um `Result<(), E>`, é `Ok(nil)`.
            "Ok" if args.is_empty() => {
                let nil = ctx.b.emit(MInst::BoxNil, Ty::Dynamic);
                return ctx.b.emit(MInst::ResultOk { value: nil }, Ty::Dynamic);
            }
            "is_ok" | "is_err" if args.len() == 1 => {
                return lower_result_is_ok(ctx, &args[0], n == "is_err");
            }
            "len" if args.len() == 1 && ctx.lookup(n).is_none() && !ctx.prog.func_idx.contains_key(n.as_str()) => {
                return lower_len(ctx, &args[0]);
            }
            // A única conversão numérica sem falha possível; `int(x)` pode dar E0521 e fica no interpretador.
            "float" if args.len() == 1 && ctx.lookup(n).is_none() && !ctx.prog.func_idx.contains_key(n.as_str()) => {
                let v = lower_expr_mir(ctx, &args[0]);
                return match ctx.ty_of(v) {
                    Ty::I64 => ctx.b.emit(MInst::IntToFloat(v), Ty::F64),
                    Ty::F64 => v,
                    _ => ctx.poison(),
                };
            }
            "unwrap_or" if args.len() == 2 => {
                return lower_result_unwrap_or(ctx, &args[0], &args[1]);
            }
            _ => {}
        }
        // Construção de uma variante de enum com campos: `Circle(2.0)`, `Rect(3.0, 4.0)`.
        // (As nulárias `Empty` são `Expr::Ident` — tratadas no lowering de `Ident`.)
        if let Some(&(type_id, variant_id, arity)) = ctx.variant_idx.get(n.as_str()) {
            if ctx.lifted.borrow().sized_variants.contains(&(type_id, variant_id)) {
                return ctx.poison();
            }
            return lower_enum_ctor(ctx, type_id, variant_id, arity, args);
        }
        // Chamada de ordem superior por VARIÁVEL: `g(args)` onde `g` é um LOCAL `Dynamic` (uma
        // closure guardada num `let`/parâmetro). Tem precedência sobre a resolução de fn de topo
        // SÓ se não houver fn de topo com esse nome (uma variável-shadow de uma fn é rara; o
        // interpretador procura primeiro o binding local — aqui o local existe no escopo, por isso
        // é o que conta). Não-closure em runtime → erro de tag (fallback/abort), como E0530.
        if let Some((_, Ty::Dynamic)) = ctx.lookup(n) {
            return lower_closure_call(ctx, callee, args);
        }
    }

    // Chamada directa de uma lambda — `(fn(x) => x + 1)(5)` — ou de qualquer expressão que produza
    // um `Dynamic` (closure): `fns[0](x)`, `make()(y)`, etc. (Os callees `Ident`/`Field`
    // tratam-se a seguir; aqui apanhamos só o `Lambda` directo, que não é nenhum dos dois.)
    if matches!(callee, Expr::Lambda { .. }) {
        return lower_closure_call(ctx, callee, args);
    }

    let (fname, self_val): (String, Option<MVal>) = match callee {
        Expr::Ident(n, _) => (n.to_string(), None),
        Expr::Field { base, name } => {
            // Chamada à stdlib VALOR-PURA: `math.sqrt(x)`, `json.parse(s)` — onde `base` é um módulo
            // IMPORTADO (não um local shadow) e `(module, func)` está na allow-list (AEP-0022 Fase 1).
            // Baixa para `StdCall` (a ponte de marshalling) em vez de envenenar. Fora da allow-list
            // (ou módulo não-importado) → cai nos caminhos seguintes (métodos nativos / fallback).
            if let Expr::Ident(m, _) = base.as_ref() {
                if ctx.lookup(m).is_none() && ctx.is_imported_module(m) {
                    // Fase 1: funções valor-puro. Fase 2: funções que lidam em valores+objectos
                    // (handles opacos). Ambas baixam para a MESMA ponte (`StdCall`); a Fase 2 marca
                    // o resultado como `Object` (quando o construtor devolve um Object nu) para o
                    // despacho de métodos seguinte (`tensor.reshape(...).matmul(...)`).
                    if crate::stdlib_allow::is_value_pure_fn(m, name) {
                        let r = lower_std_call(ctx, m, name, args);
                        if m == "bytes" && !ctx.poisoned {
                            return ctx.unbox_from_dynamic(r, &Ty::Bytes);
                        }
                        return r;
                    }
                    // Função de módulo que recebe um callback SÍNCRONO (`retry.run`, AEP-0022 Fase 3):
                    // a ponte marshala o callback como `Value::NativeClosure` (trampolim).
                    if crate::stdlib_allow::is_callback_fn(m, name) {
                        return lower_std_call(ctx, m, name, args);
                    }
                    // Dados-paralelos (`parallel.map`, AEP-0022): o callback nativo *snapshotável*
                    // atravessa para threads-worker (env deep-copiado + reconstruído thread-local;
                    // flag de erro thread-local); não-snapshotável → serial em `par_map` (correto).
                    if crate::stdlib_allow::is_native_parallel_fn(m, name) {
                        return lower_std_call(ctx, m, name, args);
                    }
                    // Função EFEITOSA (io/fs/os/net/http/sql — AEP-0022 Fase 4): baixa para a MESMA
                    // ponte. O binário nativo executa o efeito de SO em tempo de execução (o mesmo
                    // código de `ayize-stdlib` que o interpretador). Os construtores de conexão/
                    // socket devolvem `Result<Object>` → marca-se `ResultObject` para o `?`/`unwrap`
                    // emergir um `Object` (despacho de métodos sobre a conexão: `db.query(...)`).
                    if crate::stdlib_allow::is_effect_fn(m, name) {
                        let r = lower_std_call(ctx, m, name, args);
                        if !ctx.poisoned && crate::stdlib_allow::fn_returns_result_object(m, name) {
                            return ctx.mark_kind(r, DynKind::ResultObject);
                        }
                        if m == "bytes" && !ctx.poisoned {
                            return ctx.mark_kind(r, DynKind::ResultBytes);
                        }
                        return r;
                    }
                    if let Some(out) = (m == "crypto").then(|| crate::stdlib_allow::crypto_fn(name)).flatten() {
                        let r = lower_std_call(ctx, m, name, args);
                        return key_result(ctx, r, out);
                    }
                    if crate::stdlib_allow::is_object_fn(m, name) {
                        let r = lower_std_call(ctx, m, name, args);
                        if !ctx.poisoned {
                            if m == "ffi" {
                                return ctx.mark_kind(r, DynKind::FfiBuffer);
                            }
                            if m == "data" && name == "column" {
                                return ctx.mark_kind(r, DynKind::Column);
                            }
                            if crate::stdlib_allow::fn_returns_object(m, name) {
                                return ctx.mark_kind(r, DynKind::Object);
                            }
                            // construtor falível (`regex.new`/`sci.matrix`/`from_rows`) → Result<Object>.
                            if crate::stdlib_allow::fn_returns_result_object(m, name) {
                                return ctx.mark_kind(r, DynKind::ResultObject);
                            }
                        }
                        return r;
                    }
                }
            }
            let bv = lower_expr_mir(ctx, base);
            let bty = ctx.b.value_types[bv.0 as usize].clone();
            // Métodos de mapa/conjunto (AEP-0019 Fase 4) — despacho pelo kind rastreado, já que
            // ambos são `Ty::Dynamic`. A forma (literal/método/`for`) fixou o kind em compile-time.
            match ctx.kind_of(bv) {
                Some(DynKind::Map) => return lower_map_method(ctx, bv, name, args),
                Some(DynKind::Set) => return lower_set_method(ctx, bv, name, args),
                // Método sobre um handle OPACO (Tensor/Var/Frame/… — AEP-0022 Fase 2): o receptor é
                // COMPROVADAMENTE um Object (kind rastreado), por isso despacha-se por `StdMethod`
                // (a ponte → `call_method`). Sem risco de regressão: um não-Object nunca tem este
                // kind. Marca o resultado `Object` se o método devolve um Object (encadeamento).
                Some(DynKind::Object) if crate::stdlib_allow::is_object_method(name) => {
                    return lower_std_method(ctx, bv, name, args);
                }
                Some(DynKind::Object) => {}
                Some(DynKind::Column) => {
                    let r = lower_std_method(ctx, bv, name, args);
                    return match name.as_str() {
                        _ if ctx.poisoned => r,
                        "value_counts" => ctx.mark_kind(r, DynKind::Object),
                        "rolling" => ctx.mark_kind(r, DynKind::Rolling),
                        n if crate::stdlib_allow::column_method_returns_column(n) => ctx.mark_kind(r, DynKind::Column),
                        _ => r,
                    };
                }
                Some(DynKind::Rolling) => {
                    let r = lower_std_method(ctx, bv, name, args);
                    return if ctx.poisoned { r } else { ctx.mark_kind(r, DynKind::Column) };
                }
                Some(DynKind::FfiBuffer) => {
                    let r = lower_std_method(ctx, bv, name, args);
                    return if name == "bytes" && !ctx.poisoned { ctx.unbox_from_dynamic(r, &Ty::Bytes) } else { r };
                }
                // Um `Result<Object>` não é methodável directamente (só `?`/`unwrap`/`is_ok`, tratados
                // adiante/no `lower_try`); cai para os caminhos nativos/fallback.
                Some(DynKind::ResultObject | DynKind::ResultBytes | DynKind::ResultKey(_) | DynKind::ResultPair(..)) => {}
                // Uma chave do `crypto`: o tipo é conhecido, e com ele o do resultado.
                Some(DynKind::Key(k)) => {
                    let Some(out) = crate::stdlib_allow::key_method(k, name) else { return ctx.poison() };
                    let r = lower_std_method(ctx, bv, name, args);
                    // os nomes da lista genérica (`method_returns_object`) não valem para uma chave.
                    ctx.dyn_kind.remove(&r.0);
                    return key_result(ctx, r, out);
                }
                Some(DynKind::Pair(..)) => return ctx.poison(),
                None if bty.is_dynamic()
                    && crate::stdlib_allow::is_ffi_method(name)
                    && ctx.is_imported_module("ffi")
                    && !ctx.program_has_member(name) =>
                {
                    return lower_std_method(ctx, bv, name, args);
                }
                None => {}
            }
            // Métodos nativos de lista (AEP-0019 Fase 4):
            //   `list.len()`        → `ListLen`  (sem argumentos);
            //   `list.push(v)`      → `ListPush` (1 arg escalar do tipo do elemento).
            // Funções de ordem superior de lista com callback (AEP-0022 Fase 3):
            //   `list.map(f)`/`filter(f)`/`reduce(f, init)`/`find(f)`/`sort_by(f)`/`flat_map(f)`/
            //   `position(f)` → ponte (`StdMethod` → `eval::dispatch_builtin_method`), com o callback
            //   marshalado como `Value::NativeClosure` (trampolim). Qualquer outro método (`pop`/…)
            //   fica fora desta fatia → fallback.
            if let Ty::List(elem) = &bty {
                // `get(i, omissão)`: a omissão pode ter outro tipo que o elemento → fallback.
                if name == "get" && args.len() > 1 {
                    return ctx.poison();
                }
                // HOFs com callback (map/filter/…) E métodos de valor puro (sum/reverse/sort/
                // contains/min/max/join/…) baixam pela mesma ponte — receptor (escalar ou dinâmico)
                // marshalado, resultado desboxado ao tipo concreto. `len`/`push` têm caminho nativo
                // dedicado abaixo. Completa a superfície de lista no nativo (painel Pike).
                if crate::stdlib_allow::is_list_hof(name)
                    || crate::stdlib_allow::is_list_value_method(name)
                {
                    return lower_list_bridge_method(ctx, bv, &bty, name, args);
                }
                // `with`/`without` (AEP-0057): a ponte copia o que está dentro dos elementos, e a cópia da
                // linguagem partilha-o. Só com números não há diferença.
                if matches!(**elem, Ty::I64 | Ty::F64) && matches!((name.as_str(), args.len()), ("with", 2) | ("without", 1)) {
                    return lower_list_bridge_method(ctx, bv, &bty, name, args);
                }
                let elem_ty = (**elem).clone();
                if name == "len" && args.is_empty() {
                    // `len` é igual para listas escalares e dinâmicas (conta elementos).
                    return if elem_ty.is_dynamic() {
                        ctx.b.emit(MInst::DynListLen { list: bv }, Ty::I64)
                    } else {
                        ctx.b.emit(MInst::ListLen { list: bv }, Ty::I64)
                    };
                }
                if name == "push" && args.len() == 1 {
                    // lista DINÂMICA: boxa o argumento e empurra um `AyValue`.
                    if elem_ty.is_dynamic() {
                        let v = lower_expr_mir(ctx, &args[0]);
                        let bv2 = ctx.box_to_dynamic(v);
                        if ctx.poisoned {
                            return bv2;
                        }
                        return ctx.b.emit(MInst::DynListPush { list: bv, value: bv2 }, Ty::Unit);
                    }
                    // lista ESCALAR (I64/F64) — caminho rápido (inalterado).
                    if !matches!(elem_ty, Ty::I64 | Ty::F64) {
                        return ctx.poison();
                    }
                    let v = lower_expr_mir(ctx, &args[0]);
                    // O interpretador NÃO coage; o tipo do argumento tem de bater com o do
                    // elemento (push de int em list<int>); divergência → fallback.
                    if ctx.b.value_types[v.0 as usize] != elem_ty {
                        return ctx.poison();
                    }
                    // `push` é um efeito que devolve `nil` no interpretador. Emitimos o
                    // `ListPush` com tipo `Unit` (o seu valor SSA nunca é lido em codegen; um
                    // eventual `Stmt::Expr`/`let` descarta-o sem envenenar — como o `Print`).
                    return ctx.b.emit(
                        MInst::ListPush {
                            list: bv,
                            value: v,
                            elem_ty,
                        },
                        Ty::Unit,
                    );
                }
                // `xs.pop()` numa lista DINÂMICA — remove+devolve o último (Dynamic) ou Nil, MUTANDO
                // a célula in-place (AEP-0025 f2). Listas escalares ficam em fallback (o retorno
                // elemento-ou-nil não tipa como o escalar; ver AEP-0025).
                if name == "pop" && args.is_empty() && elem_ty.is_dynamic() {
                    return ctx.b.emit(MInst::DynListPop { list: bv }, Ty::Dynamic);
                }
                return ctx.poison();
            }
            // Métodos fluentes de Result sobre um valor DINÂMICO (`r.is_ok()`, `r.is_err()`,
            // `r.unwrap_or(d)`) — AEP-0019 Fase 4. `bv` já é um `AyValue`; o runtime verifica o
            // tag (não-Result → E0510 → fallback/abort). Espelha `builtin_method` do interp.
            if matches!(bty, Ty::Dynamic) {
                match (name.as_str(), args.len()) {
                    ("is_ok", 0) => return ctx.b.emit(MInst::ResultIsOk { value: bv }, Ty::Bool),
                    ("is_err", 0) => {
                        let ok = ctx.b.emit(MInst::ResultIsOk { value: bv }, Ty::Bool);
                        return ctx.b.emit(
                            MInst::Unary { op: MUn::Not, ty: Ty::Bool, val: ok },
                            Ty::Bool,
                        );
                    }
                    ("unwrap_or", 1) => {
                        return lower_unwrap_or_on(ctx, bv, &args[0]);
                    }
                    // Métodos de string PUROS sobre um valor DINÂMICO que (em runtime) é uma string —
                    // ex.: a variável de laço `w` de um `for w in lista_dinâmica`, um valor de mapa, um
                    // elemento boxado. Despacham pela MESMA ponte `StdMethod` → `dispatch_builtin_method`;
                    // o runtime verifica o tipo real (não-string com método de string → E0542, como o
                    // interpretador). Só métodos PUROS (a ponte marshala uma cópia; mutação não persiste)
                    // — daí `is_str_method` e não os métodos de lista in-place (push/sort/…).
                    (m, _) if crate::stdlib_allow::is_str_method(m) => {
                        return lower_str_method(ctx, bv, name, args);
                    }
                    // HOFs de lista PUROS sobre um valor DINÂMICO que (em runtime) é uma lista —
                    // `xs.map(f)`/`filter`/`reduce`/`find`/`position`/`sort_by`/`flat_map`. O receptor
                    // já é um `AyValue`; despacha pela ponte (o callback marshala como `NativeClosure`,
                    // como no caminho de lista tipada). Resultado `Dynamic` (lista ou escalar). Puros —
                    // a mutação in-place (push/sort) sobre dinâmico continua em fallback. Inclui
                    // também os métodos de VALOR PURO (sum/sort/unique/min/max/join/…) — os nomes que
                    // também são de string já casaram em `is_str_method` acima, sem ambiguidade; o
                    // runtime verifica o tipo real. Mutantes (push/pop) continuam em fallback. (Pike)
                    (m, _)
                        if crate::stdlib_allow::is_list_hof(m)
                            || crate::stdlib_allow::is_result_hof(m)
                            || crate::stdlib_allow::is_list_value_method(m) =>
                    {
                        return lower_dyn_bridge_method(ctx, bv, name, args);
                    }
                    // Métodos que só os `bytes` têm (`to_str`, `hex`, …), sobre o elemento de uma lista ou o
                    // valor de um mapa. Se o programa declara um método com este nome, o receptor pode
                    // ser um struct, que não atravessa a ponte → fallback.
                    (m, _)
                        if crate::stdlib_allow::bytes_method_ret(m).is_some()
                            && !ctx.prog.func_idx.keys().any(|f| f.split_once('.').is_some_and(|(_, n)| n == m)) =>
                    {
                        return lower_dyn_bridge_method(ctx, bv, name, args);
                    }
                    _ => return ctx.poison(),
                }
            }
            if matches!(bty, Ty::Bytes) {
                return lower_bytes_method(ctx, bv, name, args);
            }
            // Métodos de STRING (AEP-0019 Fase 1): `s.upper()`, `s.len()`, `s.split(sep)`, … Despacham
            // pela ponte `StdMethod` → `eval::dispatch_builtin_method` (a MESMA lógica do interpretador)
            // — equivalência por construção. Allowlist (`is_str_method`) para nomes desconhecidos caírem
            // em fallback honesto. O resultado é `Dynamic` (int/string/lista/bool conforme o método).
            if matches!(bty, Ty::Str) {
                if crate::stdlib_allow::is_str_method(name) {
                    return lower_str_method(ctx, bv, name, args);
                }
                return ctx.poison();
            }
            let Ty::Struct(si) = bty else {
                return ctx.poison();
            };
            let tname = ctx.prog.structs[si as usize].name.clone();
            (format!("{tname}.{name}"), Some(bv))
        }
        // Qualquer outro callee (`fns[0](x)`, `make()(y)`, …): se produzir um `Dynamic` (uma
        // closure), é uma chamada de ordem superior; senão, fora do subset → fallback.
        _ => return lower_closure_call(ctx, callee, args),
    };

    let Some(&fidx) = ctx.prog.func_idx.get(&fname) else {
        return ctx.poison(); // chamada a algo não-lowrável (nativo, etc.)
    };
    let (param_tys, ret_ty) = ctx.sigs[fidx as usize].clone();
    if ret_ty.is_unsupported() || param_tys.iter().any(Ty::is_unsupported) {
        return ctx.poison(); // a função-alvo é ela própria fallback
    }

    let (param_keys, ret_key) = ctx.lifted.borrow().keys[fidx as usize].clone();
    let mut argv: Vec<MVal> = Vec::with_capacity(param_tys.len());
    let mut pi = 0;
    if let Some(sv) = self_val {
        // o 1º parâmetro é self (um struct); tem de bater.
        if param_tys.first() != Some(&ctx.b.value_types[sv.0 as usize].clone()) {
            return ctx.poison();
        }
        argv.push(sv);
        pi = 1;
    }
    if param_tys.len() - pi != args.len() {
        return ctx.poison();
    }
    let wants = ctx.lifted.borrow().wants.get(&fname).cloned().unwrap_or_default();
    for (i, (a, pty)) in args.iter().zip(&param_tys[pi..]).enumerate() {
        if let Some(k) = param_keys[pi + i] {
            let v = lower_expr_mir(ctx, a);
            if ctx.kind_of(v) != Some(DynKind::Key(k)) {
                return ctx.poison(); // não se sabe se é: o interpretador confere-o
            }
            argv.push(v);
            continue;
        }
        let want = wants.get(pi + i).and_then(Option::as_ref);
        if matches!(a, Expr::Nil | Expr::List(_)) && want.is_some_and(|w| !proven(ctx, a, &Ty::Dynamic, w)) {
            return ctx.poison();
        }
        if let Some(v) = pty.is_dynamic().then(|| lower_literal_arg(ctx, a)).flatten() {
            argv.push(v);
            continue;
        }
        let v = lower_expr_mir(ctx, a);
        let vty = ctx.ty_of(v);
        if want.is_some_and(|w| !proven(ctx, a, &vty, w)) {
            return ctx.poison();
        }
        let arg = if &vty == pty {
            v
        } else if pty.is_dynamic() {
            // contexto dinâmico recebe um valor tipado → Box.
            ctx.box_to_dynamic(v)
        } else if vty.is_dynamic() && matches!(pty, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Str | Ty::Bytes) {
            // contexto tipado recebe um valor dinâmico → Unbox (verificado em runtime; tag
            // errado acende E0510, igual ao type-error do interpretador ao passar o tipo errado).
            ctx.b.emit(MInst::Unbox { value: v, to_ty: pty.clone() }, pty.clone())
        } else {
            // O interpretador NÃO coage argumentos (ex.: int→float); tipo incompatível → fallback.
            return ctx.poison();
        };
        argv.push(arg);
    }

    let r = ctx.b.emit(
        MInst::Call {
            func: fidx,
            args: argv,
            ret_ty: ret_ty.clone(),
        },
        ret_ty,
    );
    ctx.b.call_at.push((r, ctx.span.0));
    match ret_key {
        Some(k) => ctx.mark_kind(r, DynKind::Key(k)),
        None => r,
    }
}

/// Os literais que só têm tipo onde são recebidos: `nil` e `[]`. Como argumento de uma chamada
/// dinâmica o tipo não faz falta (`strlen(nil)`, `lib.fn("getpid", [], ffi.i32)`).
fn lower_literal_arg(ctx: &mut Ctx, e: &Expr) -> Option<MVal> {
    match e {
        Expr::Nil => Some(ctx.b.emit(MInst::BoxNil, Ty::Dynamic)),
        Expr::List(xs) if xs.is_empty() => {
            let l = ctx.b.emit(MInst::DynListNew { elems: Vec::new() }, Ty::List(Box::new(Ty::Dynamic)));
            Some(ctx.box_to_dynamic(l))
        }
        _ => None,
    }
}

/// `len(x)` quando o tipo de `x` se conhece aqui: o mesmo que `x.len()`. Os outros → fallback.
fn lower_len(ctx: &mut Ctx, arg: &Expr) -> MVal {
    let v = lower_expr_mir(ctx, arg);
    match ctx.ty_of(v) {
        Ty::Bytes => ctx.b.emit(MInst::BytesLen { bytes: v }, Ty::I64),
        Ty::List(e) if e.is_dynamic() => ctx.b.emit(MInst::DynListLen { list: v }, Ty::I64),
        Ty::List(_) => ctx.b.emit(MInst::ListLen { list: v }, Ty::I64),
        Ty::Str => {
            let recv = ctx.box_to_dynamic(v);
            let r = ctx.b.emit(MInst::StdMethod { recv, name: "len".to_string(), args: Vec::new() }, Ty::Dynamic);
            ctx.unbox_from_dynamic(r, &Ty::I64)
        }
        _ => ctx.poison(),
    }
}

/// `xs[a..b]` sobre uma lista ou uma string: a ponte `__slice.range(base, a, b, modo)`, que corta
/// como o interpretador (E0502 incluído). O `modo` diz em bits que limites há (1 = início, 2 = fim)
/// e se é `..=` (4); um limite omisso vai como 0. O resultado volta ao tipo da base, salvo o de
/// uma lista escalar, que fica dinâmico.
fn lower_slice_bridge(ctx: &mut Ctx, bv: MVal, bty: &Ty, bounds: [Option<&Expr>; 2], inclusive: bool) -> MVal {
    let base = ctx.box_value_for_dyn_container(bv);
    let mut args = vec![base];
    let mut mode = if inclusive { 4 } else { 0 };
    for (bit, bound) in [1, 2].into_iter().zip(bounds) {
        let v = match bound {
            Some(e) => {
                mode |= bit;
                lower_expr_mir(ctx, e)
            }
            None => ctx.b.emit(MInst::ConstInt(0), Ty::I64),
        };
        if ctx.ty_of(v) != Ty::I64 {
            return ctx.poison();
        }
        args.push(ctx.box_to_dynamic(v));
    }
    let m = ctx.b.emit(MInst::ConstInt(mode), Ty::I64);
    args.push(ctx.box_to_dynamic(m));
    if ctx.poisoned {
        return base;
    }
    let r = ctx.b.emit(
        MInst::StdCall { module: "__slice".to_string(), func: "range".to_string(), args },
        Ty::Dynamic,
    );
    match bty {
        // Uma lista escalar foi para a ponte com uma etiqueta por elemento, e o `Unbox` não a tira:
        // a fatia continua um valor dinâmico (como o resultado de um `map`).
        Ty::List(e) if matches!(**e, Ty::I64 | Ty::F64) => r,
        _ => ctx.unbox_from_dynamic(r, bty),
    }
}

/// Baixa uma chamada à stdlib VALOR-PURA `module.func(args...)` para a ponte de marshalling
/// (`Inst::StdCall`) — AEP-0022 Fase 1. Lowra cada argumento, boxa-o para `AyValue` (`Dynamic`)
/// — convertendo uma lista ESCALAR numa dinâmica *tagged* primeiro (`ScalarListToDyn`), para a
/// ponte a conseguir marshallar — e emite `StdCall { module, func, args }`. O resultado é
/// `Ty::Dynamic` (a stdlib é dinâmica). Um argumento não-boxável (struct/tuplo aninhado) → o
/// `box_to_dynamic` envenena (fallback honesto). O pré-requisito (módulo importado + allow-list)
/// já foi verificado pelo chamador.
fn lower_std_call(ctx: &mut Ctx, module: &str, func: &str, args: &[Expr]) -> MVal {
    let mut argv: Vec<MVal> = Vec::with_capacity(args.len());
    for a in args {
        if let Some(v) = lower_literal_arg(ctx, a) {
            argv.push(v);
            continue;
        }
        let v = lower_expr_mir(ctx, a);
        if ctx.poisoned {
            return v;
        }
        let vty = ctx.ty_of(v);
        let boxed = match &vty {
            // lista ESCALAR (I64/F64): converte para uma dinâmica *tagged* antes de boxar — a ponte
            // só marshala listas com tag por elemento.
            Ty::List(elem) if matches!(**elem, Ty::I64 | Ty::F64) => {
                let elem_is_float = matches!(**elem, Ty::F64);
                ctx.b.emit(MInst::ScalarListToDyn { list: v, elem_is_float }, Ty::Dynamic)
            }
            // tudo o resto (escalar/Str/List(Dynamic)/Map/Set/Result/Dynamic) → o box uniforme.
            _ => ctx.box_to_dynamic(v),
        };
        if ctx.poisoned {
            return boxed;
        }
        argv.push(boxed);
    }
    ctx.b.emit(
        MInst::StdCall {
            module: module.to_string(),
            func: func.to_string(),
            args: argv,
        },
        Ty::Dynamic,
    )
}

/// Baixa uma chamada de método `recv.method(args...)` sobre um handle OPACO (`Object`) para a ponte
/// (`Inst::StdMethod`) — AEP-0022 Fase 2. O `recv` já é um `AyValue` (`Dynamic`) COMPROVADAMENTE
/// Object (kind rastreado). Boxa cada argumento para `AyValue` (incl. converter uma lista escalar
/// numa dinâmica *tagged*, como `lower_std_call`) e emite `StdMethod { recv, name, args }`. O
/// resultado é `Ty::Dynamic`; marca-se `Object` se o método devolve um Object (encadeamento). Um
/// argumento não-boxável → `box_to_dynamic` envenena (fallback honesto).
fn lower_std_method(ctx: &mut Ctx, recv: MVal, method: &str, args: &[Expr]) -> MVal {
    let mut argv: Vec<MVal> = Vec::with_capacity(args.len());
    for a in args {
        if let Some(v) = lower_literal_arg(ctx, a) {
            argv.push(v);
            continue;
        }
        let v = lower_expr_mir(ctx, a);
        if ctx.poisoned {
            return v;
        }
        let vty = ctx.ty_of(v);
        let boxed = match &vty {
            Ty::List(elem) if matches!(**elem, Ty::I64 | Ty::F64) => {
                let elem_is_float = matches!(**elem, Ty::F64);
                ctx.b.emit(MInst::ScalarListToDyn { list: v, elem_is_float }, Ty::Dynamic)
            }
            _ => ctx.box_to_dynamic(v),
        };
        if ctx.poisoned {
            return boxed;
        }
        argv.push(boxed);
    }
    let r = ctx.b.emit(
        MInst::StdMethod {
            recv,
            name: method.to_string(),
            args: argv,
        },
        Ty::Dynamic,
    );
    if crate::stdlib_allow::method_returns_object(method) {
        return ctx.mark_kind(r, DynKind::Object);
    }
    if crate::stdlib_allow::method_returns_result_object(method) {
        return ctx.mark_kind(r, DynKind::ResultObject);
    }
    // só o `BytesBuilder` tem `build`.
    if method == "build" {
        return ctx.unbox_from_dynamic(r, &Ty::Bytes);
    }
    r
}

/// Um método de `bytes`: o `len` lê o tamanho; os outros vão pela ponte ao `bytes::method` do
/// interpretador, e o resultado desembrulha-se para o tipo do método.
fn lower_bytes_method(ctx: &mut Ctx, recv: MVal, method: &str, args: &[Expr]) -> MVal {
    if method == "len" && args.is_empty() {
        return ctx.b.emit(MInst::BytesLen { bytes: recv }, Ty::I64);
    }
    let Some(ret) = crate::stdlib_allow::bytes_method_ret(method) else {
        return ctx.poison();
    };
    let recv = ctx.box_to_dynamic(recv);
    let mut argv = Vec::with_capacity(args.len());
    for a in args {
        let v = lower_expr_mir(ctx, a);
        argv.push(ctx.box_to_dynamic(v));
    }
    if ctx.poisoned {
        return recv;
    }
    let r = ctx.b.emit(MInst::StdMethod { recv, name: method.to_string(), args: argv }, Ty::Dynamic);
    unbox_method_result(ctx, r, Some(ret))
}

/// Desembrulha o resultado de um método para o tipo com este nome (o de `str_method_ret`).
/// `"dynamic"` ou desconhecido fica `Dynamic`.
fn unbox_method_result(ctx: &mut Ctx, r: MVal, ret: Option<&str>) -> MVal {
    let want = match ret {
        Some("str") => Ty::Str,
        Some("bytes") => Ty::Bytes,
        Some("int") => Ty::I64,
        Some("bool") => Ty::Bool,
        Some("list") => Ty::List(Box::new(Ty::Dynamic)),
        _ => return r,
    };
    ctx.unbox_from_dynamic(r, &want)
}

/// Baixa um método de lista (HOF com callback `map`/`filter`/… OU valor-puro `sum`/`reverse`/`sort`/
/// `contains`/…) pela ponte `StdMethod` → `dispatch_builtin_method` — a MESMA lógica do interpretador,
/// logo equivalência por construção. Marshala o receptor (lista escalar → `ScalarListToDyn`; já
/// dinâmica → boxa o handle) e os argumentos, e desboxa o resultado ao tipo nativo (`list_bridge_ret`).
fn lower_list_bridge_method(ctx: &mut Ctx, recv: MVal, recv_ty: &Ty, method: &str, args: &[Expr]) -> MVal {
    // O receptor tem de cruzar a fronteira como um `AyValue` dinâmico *tagged* (a ponte marshala
    // elemento-a-elemento; uma lista escalar crua não guarda o tipo por-slot).
    let recv_dyn = match recv_ty {
        Ty::List(elem) if matches!(**elem, Ty::I64 | Ty::F64) => {
            let elem_is_float = matches!(**elem, Ty::F64);
            ctx.b.emit(MInst::ScalarListToDyn { list: recv, elem_is_float }, Ty::Dynamic)
        }
        // lista já dinâmica (`List(Dynamic)`) → boxa o handle num `AyValue` (+1).
        _ => ctx.box_to_dynamic(recv),
    };
    if ctx.poisoned {
        return recv_dyn;
    }
    let mut argv: Vec<MVal> = Vec::with_capacity(args.len());
    for a in args {
        let v = lower_expr_mir(ctx, a);
        if ctx.poisoned {
            return v;
        }
        let vty = ctx.ty_of(v);
        let boxed = match &vty {
            Ty::List(e) if matches!(**e, Ty::I64 | Ty::F64) => {
                let elem_is_float = matches!(**e, Ty::F64);
                ctx.b.emit(MInst::ScalarListToDyn { list: v, elem_is_float }, Ty::Dynamic)
            }
            _ => ctx.box_to_dynamic(v),
        };
        if ctx.poisoned {
            return boxed;
        }
        argv.push(boxed);
    }
    let result = ctx.b.emit(
        MInst::StdMethod {
            recv: recv_dyn,
            name: method.to_string(),
            args: argv,
        },
        Ty::Dynamic,
    );
    // O elemento ESCALAR conhecido do receptor (se for `list<int>`/`list<float>`) permite desboxar os
    // métodos de valor cujo tipo de retorno DEPENDE do elemento (sum/min/max/mean/first/last/get).
    let scalar_elem = match recv_ty {
        Ty::List(e) if matches!(**e, Ty::I64 | Ty::F64) => Some((**e).clone()),
        _ => None,
    };
    unbox_list_bridge_result(ctx, result, method, scalar_elem.as_ref())
}

/// Desboxa o resultado `Dynamic` de um método de lista baixado pela ponte ao tipo NATIVO concreto,
/// para encadear/fluir em contexto tipado. Tipos FIXOS via `list_bridge_ret` (list/bool/int/str). Para
/// os métodos cujo retorno DEPENDE do tipo do elemento, `elem` (o escalar do receptor, se conhecido)
/// resolve-o (AEP-0025 fatia 1): `sum`/`min`/`max`/`first`/`last`/`get` → o próprio elemento;
/// `mean` → sempre `F64`. Sem elemento conhecido (receptor dinâmico / `list<dynamic>`) → fica
/// `Dynamic` (fallback honesto). Partilhado por `lower_list_bridge_method` e `lower_dyn_bridge_method`.
fn unbox_list_bridge_result(ctx: &mut Ctx, result: MVal, method: &str, elem: Option<&Ty>) -> MVal {
    if let Some(kind) = crate::stdlib_allow::list_bridge_ret(method) {
        let want = match kind {
            "list" => Ty::List(Box::new(Ty::Dynamic)),
            "int" => Ty::I64,
            "bool" => Ty::Bool,
            "str" => Ty::Str,
            _ => return result,
        };
        return ctx.unbox_from_dynamic(result, &want);
    }
    // Métodos dependentes do elemento — só desboxáveis se o elemento escalar do receptor é conhecido.
    if let Some(e) = elem {
        let want = match method {
            "sum" | "min" | "max" | "first" | "last" | "get" => e.clone(),
            "mean" => Ty::F64, // a média de inteiros é float (== interpretador)
            _ => return result,
        };
        return ctx.unbox_from_dynamic(result, &want);
    }
    result // escalar/elemento sem tipo conhecido → fica Dynamic
}

/// Baixa um método de STRING (`s.upper()`, `s.len()`, `s.split(sep)`, …) pela ponte `StdMethod`
/// (AEP-0019 Fase 1): boxa o receptor `Ty::Str` e os argumentos em `AyValue` dinâmicos e emite
/// `StdMethod { recv, name, args }`, que o runtime despacha por `eval::dispatch_builtin_method` — a
/// MESMA lógica do interpretador, logo o resultado é idêntico. Devolve `Ty::Dynamic` (o método decide
/// se é int/string/lista/bool; o consumidor desboxa/coage ou cai em fallback honesto se precisar de
/// um tipo concreto não-desboxável). Um argumento não-boxável → fallback.
fn lower_str_method(ctx: &mut Ctx, recv: MVal, method: &str, args: &[Expr]) -> MVal {
    let of_str = ctx.ty_of(recv) == Ty::Str;
    let recv_dyn = ctx.box_to_dynamic(recv);
    if ctx.poisoned {
        return recv_dyn;
    }
    let mut argv: Vec<MVal> = Vec::with_capacity(args.len());
    for a in args {
        let v = lower_expr_mir(ctx, a);
        if ctx.poisoned {
            return v;
        }
        let boxed = ctx.box_to_dynamic(v);
        if ctx.poisoned {
            return boxed;
        }
        argv.push(boxed);
    }
    let result = ctx.b.emit(
        MInst::StdMethod {
            recv: recv_dyn,
            name: method.to_string(),
            args: argv,
        },
        Ty::Dynamic,
    );
    // Desboxa o resultado `Dynamic` da ponte para o tipo NATIVO conhecido do método, para fluir em
    // contextos tipados (concat de string, retorno `int`, comparação) sem cair em fallback. Métodos
    // que devolvem `Result` (to_int/to_float) ficam `Dynamic` (o `?`/`unwrap` trata-os).
    //
    // `slice` e `reverse` devolvem o tipo do receptor: se ele é `Dynamic` pode ser uma lista ou um
    // `bytes`, e desembrulhar uma string abortaria um programa válido.
    if !of_str && matches!(method, "slice" | "reverse") {
        return result;
    }
    unbox_method_result(ctx, result, crate::stdlib_allow::str_method_ret(method))
}

/// Baixa um método PURO sobre um receptor já `Dynamic` (ex.: HOF de lista `xs.map(f)` quando `xs`
/// flui como `Dynamic`) pela ponte `StdMethod` → `dispatch_builtin_method`. O receptor já é um
/// `AyValue`; boxa os argumentos (o callback como `NativeClosure`-trampolim) e devolve `Ty::Dynamic`
/// (o runtime verifica o tipo real — método inexistente nesse tipo → E0542, como o interpretador).
fn lower_dyn_bridge_method(ctx: &mut Ctx, recv: MVal, method: &str, args: &[Expr]) -> MVal {
    let mut argv: Vec<MVal> = Vec::with_capacity(args.len());
    for a in args {
        let v = lower_expr_mir(ctx, a);
        if ctx.poisoned {
            return v;
        }
        let boxed = ctx.box_to_dynamic(v);
        if ctx.poisoned {
            return boxed;
        }
        argv.push(boxed);
    }
    let result = ctx.b.emit(
        MInst::StdMethod {
            recv,
            name: method.to_string(),
            args: argv,
        },
        Ty::Dynamic,
    );
    // Sobre um `Dynamic`, `map` tanto pode ser o da lista como o do `Result` (AEP-0060): desboxar a
    // lista fazia `"8".to_int().map(f)` falhar com E0510 no nativo. Fica `Dynamic`.
    if method == "map" {
        return result;
    }
    // Receptor `Dynamic` → o tipo do elemento é desconhecido; os métodos dependentes do elemento
    // ficam `Dynamic` (fallback honesto se um tipo concreto for exigido).
    unbox_list_bridge_result(ctx, result, method, None)
}

/// Baixa uma chamada de ordem superior `f(args...)` onde `f` é (ou avalia para) uma closure
/// (`AyValue` `Dynamic`). Lowra o callee; se não for `Dynamic`, fora do subset → fallback. Boxa
/// cada argumento para `AyValue` e emite `ClosureCall` (que carrega o `fn_ptr`+env da célula e
/// chama indirectamente). Tag errado / aridade errada em runtime → flag de erro (fallback/abort),
/// como o interpretador (E0530 "cannot call …" / E0581 aridade).
fn lower_closure_call(ctx: &mut Ctx, callee: &Expr, args: &[Expr]) -> MVal {
    let cv = lower_expr_mir(ctx, callee);
    if ctx.poisoned {
        return cv;
    }
    if !ctx.ty_of(cv).is_dynamic() {
        // não é uma closure (escalar/struct/…): fora do subset.
        return ctx.poison();
    }
    let mut argv: Vec<MVal> = Vec::with_capacity(args.len());
    for a in args {
        if let Some(v) = lower_literal_arg(ctx, a) {
            argv.push(v);
            continue;
        }
        let v = lower_expr_mir(ctx, a);
        let boxed = ctx.box_to_dynamic(v);
        if ctx.poisoned {
            return boxed;
        }
        argv.push(boxed);
    }
    let v = ctx.b.emit(MInst::ClosureCall { callee: cv, args: argv }, Ty::Dynamic);
    ctx.b.call_at.push((v, ctx.span.0));
    v
}

/// Baixa uma lambda `fn(params) body` (closure). Estratégia (AEP-0019 Fase 4):
///   1. **Análise de capturas:** as variáveis livres do corpo que resolvem para um LOCAL do
///      escopo envolvente são as capturas. Nomes que resolvem globalmente (funções de topo,
///      builtins, variantes de enum) NÃO capturam — resolvem-se dentro da função içada.
///   2. **Semântica de captura:** capturamos por VALOR no momento da criação (*snapshot*). Isto só
///      é observávelmente igual ao interpretador (que partilha o binding VIVO) quando a variável
///      capturada NUNCA é reatribuída. Se ALGUMA captura for alvo de `Stmt::Assign` no corpo
///      envolvente ou na própria lambda → FALLBACK (não dar um resultado errado).
///   3. **Lambda lifting:** o corpo vira uma função de topo `(env, params...) -> Dynamic`, com os
///      params e as capturas como locais `Dynamic` (as capturas inicializadas por `Inst::Capture`).
///   4. **Construção:** `ClosureNew` com os valores actuais das capturas (boxados para `AyValue`).
///
/// As anotações são verificadas à entrada e no `return` ([`checkable`]).
fn lower_lambda(ctx: &mut Ctx, params: &[String], types: Option<&ayize_parser::ast::LambdaTypes>, body: &Block, me: Option<&str>) -> MVal {
    let checks = match types {
        None => LambdaChecks { params: Vec::new(), ret: None },
        Some(t) => {
            let params = t.params.iter().map(|t| checkable(ctx, t.as_ref())).collect::<Option<Vec<_>>>();
            match (params, checkable(ctx, t.ret.as_ref())) {
                (Some(params), Some(ret)) => LambdaChecks { params, ret },
                _ => return ctx.poison(),
            }
        }
    };
    // 1) variáveis livres → só as que resolvem para um LOCAL envolvente são capturas.
    let mut free = lambda_free_vars(params, body);
    // Uma `fn` local que se chama a si própria não se captura: faz outra closure igual ao entrar.
    let me = me.filter(|m| free.iter().any(|f| f == m));
    free.retain(|f| Some(f.as_str()) != me);
    let mut captures: Vec<(String, LocalId, Ty)> = Vec::new();
    for name in &free {
        // Se o nome resolve para um LOCAL envolvente, é uma captura; caso contrário resolve-se
        // globalmente (fn de topo / variante / builtin) dentro da função içada — não captura. (Se
        // afinal não existir, o lowering da função içada envenena-se lá.)
        if let Some((local, ty)) = ctx.lookup(name) {
            // 2) captura reatribuída algures → semântica viva ≠ snapshot → fallback.
            if ctx.assigned.contains(name) {
                return ctx.poison();
            }
            // 2b) um struct de CAMINHO RÁPIDO capturado e MUTADO por campo (`x.f = ...`) divergiria
            // do interpretador (que dá semântica de referência) se boxado por cópia (`StructBoxDyn`)
            // → fallback. Os structs de HEAP são refcontados (partilham a célula) — mutação visível,
            // como no interpretador — por isso ESSES não precisam de cair em fallback.
            if let Ty::Struct(si) = &ty {
                if !ctx.prog.structs[*si as usize].is_heap() && ctx.field_mutated.contains(name) {
                    return ctx.poison();
                }
            }
            captures.push((name.clone(), local, ty));
        }
    }

    // 3) lambda lifting: reserva o índice e baixa o corpo numa função içada nova.
    let lifted_idx = {
        let acc = ctx.lifted.borrow();
        acc.base + acc.funcs.len() as u32
    };
    // empurra um placeholder para reservar a posição (preenchido a seguir, mesma ordem de índice).
    {
        let mut acc = ctx.lifted.borrow_mut();
        acc.funcs.push(placeholder_fn());
    }
    let pos = (lifted_idx - ctx.lifted.borrow().base) as usize;

    let capture_tys: Vec<Ty> = captures.iter().map(|(_, _, t)| t.clone()).collect();
    let lifted = lower_lifted_lambda(
        ctx.prog,
        ctx.lifted,
        ctx.sigs,
        ctx.struct_idx,
        ctx.variant_idx,
        lifted_idx,
        params,
        checks,
        body,
        &captures.iter().map(|(n, _, _)| n.clone()).collect::<Vec<_>>(),
        &capture_tys,
        me,
    );
    let lifted_poisoned = lifted.has_unsupported();
    {
        let mut acc = ctx.lifted.borrow_mut();
        acc.funcs[pos] = lifted;
    }
    // se o corpo da lambda não é compilável, a closure inteira cai em fallback.
    if lifted_poisoned {
        return ctx.poison();
    }

    // 4) construção: boxa o valor ACTUAL de cada captura para `AyValue` e emite `ClosureNew`.
    let mut cap_vals: Vec<MVal> = Vec::with_capacity(captures.len());
    for (_, local, ty) in &captures {
        let loaded = ctx.b.emit(MInst::Load(*local), ty.clone());
        let boxed = ctx.box_to_dynamic(loaded);
        if ctx.poisoned {
            return boxed;
        }
        cap_vals.push(boxed);
    }
    ctx.b.emit(
        MInst::ClosureNew { lifted_fn: lifted_idx, captures: cap_vals },
        Ty::Dynamic,
    )
}

/// Uma função-placeholder vazia (só para reservar uma posição no acumulador de lambdas içadas; é
/// sempre substituída de imediato pela função içada real).
fn placeholder_fn() -> MirFunction {
    let mut b = FnBuilder::new("<lifted-placeholder>".to_string(), Vec::new(), Ty::Unit);
    b.terminate(Terminator::Ret(None));
    let mut mf = b.finish();
    mf.lifted_captures = Some(0);
    mf
}

/// Baixa o corpo de uma lambda numa **função de topo içada** (lambda-lifted). A função tem:
///   - `params`: cada parâmetro da lambda como um local `Dynamic` (as lambdas são dinâmicas);
///   - `captures`: cada variável livre como um local `Dynamic`, inicializado no prólogo por
///     `Inst::Capture { index }` (lido do env implícito);
///   - retorno `Dynamic` (o `return` boxa; cair fora devolve `nil`).
#[allow(clippy::too_many_arguments)]
fn lower_lifted_lambda(
    prog: &MirProgram,
    lifted: &std::cell::RefCell<LiftAccum>,
    sigs: &[(Vec<Ty>, Ty)],
    struct_idx: &HashMap<String, u32>,
    variant_idx: &HashMap<String, (u32, u32, usize)>,
    lifted_idx: u32,
    params: &[String],
    checks: LambdaChecks,
    body: &Block,
    capture_names: &[String],
    _capture_tys: &[Ty],
    me: Option<&str>,
) -> MirFunction {
    let n_captures = capture_names.len() as u32;
    // assinatura: os params da lambda são todos Dynamic; o retorno é Dynamic.
    let param_tys: Vec<Ty> = params.iter().map(|_| Ty::Dynamic).collect();

    let mut assigned: std::collections::HashSet<String> = std::collections::HashSet::new();
    assigned_names_in_block(body, &mut assigned);
    let mut field_mutated: std::collections::HashSet<String> = std::collections::HashSet::new();
    field_mutated_names_in_block(body, &mut field_mutated);

    let name = format!("<lambda#{lifted_idx}>");
    let mut b = FnBuilder::new(name, param_tys.clone(), Ty::Dynamic);
    b.lifted_captures = Some(n_captures);

    let mut ctx = Ctx {
        prog,
        lifted,
        sigs,
        struct_idx,
        variant_idx,
        b,
        scope: vec![HashMap::new()],
        loops: Vec::new(),
        poisoned: false,
        dyn_kind: HashMap::new(),
        local_kind: HashMap::new(),
        assigned,
        field_mutated,
        span: (0, 0),
        ret_check: checks.ret,
        ret_want: None,
        local_decl: HashMap::new(),
        elem_decl: None,
        first_poison: None,
        ret_key: None,
    };

    // prólogo: as CAPTURAS primeiro — cada uma um local `Dynamic` inicializado por `Capture{i}`.
    // (A ordem dos índices das capturas bate com a da `ClosureNew`, ambas da `lambda_free_vars`.)
    for (i, name) in capture_names.iter().enumerate() {
        let cap = ctx.b.emit(MInst::Capture { index: i as u32 }, Ty::Dynamic);
        let l = ctx.b.new_local(name, Ty::Dynamic);
        ctx.b.emit_store(l, cap);
        ctx.define(name, l, Ty::Dynamic);
    }
    // depois os PARÂMETROS da lambda (locais `Dynamic`, preenchidos pelo codegen a partir dos args): têm de
    // ser os locais logo a seguir aos das capturas.
    let param_locals: Vec<LocalId> = params.iter().map(|p| ctx.b.new_local(p, Ty::Dynamic)).collect();
    if let Some(me) = me {
        let captures = (0..n_captures).map(|index| ctx.b.emit(MInst::Capture { index }, Ty::Dynamic)).collect();
        let v = ctx.b.emit(MInst::ClosureNew { lifted_fn: lifted_idx, captures }, Ty::Dynamic);
        let l = ctx.b.new_local(me, Ty::Dynamic);
        ctx.b.emit_store(l, v);
        ctx.b.me = Some(l);
        ctx.define(me, l, Ty::Dynamic); // um parâmetro com o mesmo nome esconde-a, a seguir
    }
    for (i, (p, l)) in params.iter().zip(param_locals).enumerate() {
        ctx.define(p, l, Ty::Dynamic);
        if let Some(Some(want)) = checks.params.get(i) {
            let v = ctx.b.emit(MInst::Load(l), Ty::Dynamic);
            ctx.b.emit(MInst::Unbox { value: v, to_ty: want.clone() }, want.clone());
        }
    }

    let terminated = lower_block(&mut ctx, body);
    // cair fora sem `return` → o interpretador devolve `nil`. Emitimos um `nil` dinâmico e retornamos.
    if !terminated && !ctx.b.is_terminated() {
        let nil = ctx.b.emit(MInst::BoxNil, Ty::Dynamic);
        ctx.check_ret(nil);
        ctx.b.terminate(Terminator::Ret(Some(nil)));
    }

    let mut mf = ctx.b.finish();
    if ctx.poisoned {
        mf.ret = Ty::Unsupported;
        mf.unsupported_at = Some(ctx.first_poison.unwrap_or((0, 0)));
    }
    mf
}
