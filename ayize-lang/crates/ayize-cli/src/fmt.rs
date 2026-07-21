//! Formatter canónico da Ayize — um pretty-printer da AST.
//!
//! Reparse + reimpressão com regras fixas. Por construção, o output é sempre
//! sintaticamente válido (é a serialização de uma AST). É idempotente.

use ayize_parser::ast::{
    BinOp, Block, CheckpointDecl, Contract, DatasetDecl, Dim, EnumDecl, Expr, Function,
    GraphDecl, ImplBlock, MethodSig, ModelDecl, Pattern, SelectOp, Stmt,
    StructDecl, Type, TypeDecl, UnOp,
};

/// Formata um padrão de `match`.
fn fmt_pattern(p: &Pattern) -> String {
    match p {
        Pattern::Int(n) => n.to_string(),
        Pattern::Str(s) => format!("{s:?}"),
        Pattern::Bool(b) => b.to_string(),
        Pattern::Wildcard => "_".to_string(),
        Pattern::Binding(name) => name.clone(),
        Pattern::Ctor(name, args) => {
            if args.is_empty() {
                name.clone()
            } else {
                let parts: Vec<String> = args.iter().map(fmt_pattern).collect();
                format!("{name}({})", parts.join(", "))
            }
        }
    }
}
use ayize_parser::Parser;

const IND: &str = "    "; // 4 espaços

/// Formata um programa-fonte. Erro se não parsear.
pub fn format_program(src: &str) -> Result<String, String> {
    let toks = ayize_lexer::tokenize(src).map_err(|e| format!("lexing error: {e:?}"))?;
    let prog = Parser::new(toks)
        .parse_script()
        .map_err(|e| format!("parsing error: {e:?}"))?;
    // Os `import`s vêm primeiro e NÃO podem ser descartados (pilar: sem perdas — formatar
    // um programa nunca pode partir as suas dependências). Sem `as`, o binding é o módulo.
    let imports: String = prog
        .imports
        .iter()
        .map(|imp| {
            let (module, binding) = (&imp.module, &imp.binding);
            if module == binding {
                format!("import {module}\n")
            } else {
                format!("import {module} as {binding}\n")
            }
        })
        .collect();

    let mut items: Vec<String> = prog.contracts.iter().map(fmt_contract).collect();
    items.extend(prog.enums.iter().map(fmt_enum_decl));
    items.extend(prog.types.iter().map(fmt_type_decl));
    // v0.3: novos construtos
    items.extend(prog.structs.iter().map(fmt_struct_decl));
    items.extend(prog.impl_blocks.iter().map(fmt_impl_block));
    items.extend(prog.models.iter().map(fmt_model_decl));
    items.extend(prog.graphs.iter().map(fmt_graph_decl));
    items.extend(prog.datasets.iter().map(fmt_dataset_decl));
    items.extend(prog.checkpoints.iter().map(fmt_checkpoint_decl));
    items.extend(prog.functions.iter().map(fmt_function));

    let body = items.join("\n\n");
    Ok(match (imports.is_empty(), body.is_empty()) {
        (true, _) => body + "\n",
        (false, true) => imports, // só imports já terminam em '\n'
        (false, false) => format!("{imports}\n{body}\n"), // linha em branco entre imports e o resto
    })
}

// ── v0.3 formatters ──────────────────────────────────────────────────────────

fn fmt_struct_decl(s: &StructDecl) -> String {
    let mut out = String::new();
    for ann in &s.annotations { out.push_str(&format!("@{ann}\n")); }
    if let Some(doc) = &s.doc { for line in doc.lines() { out.push_str(&format!("/// {line}\n")); } }
    out.push_str(&format!("struct {} {{\n", s.name));
    for f in &s.fields {
        match &f.ty {
            Some(ty) => out.push_str(&format!("{IND}{}: {}\n", f.name, fmt_type(ty))),
            None     => out.push_str(&format!("{IND}{}\n", f.name)),
        }
    }
    out.push('}');
    out
}

fn fmt_impl_block(b: &ImplBlock) -> String {
    let mut out = String::new();
    if let Some(doc) = &b.doc { for line in doc.lines() { out.push_str(&format!("/// {line}\n")); } }
    match &b.contract {
        Some(c) => out.push_str(&format!("impl {} for {} {{\n", c, b.for_type)),
        None    => out.push_str(&format!("impl {} {{\n", b.for_type)),
    }
    for m in &b.methods {
        for line in fmt_function(m).lines() {
            out.push_str(&format!("{IND}{line}\n"));
        }
    }
    out.push('}');
    out
}

fn fmt_model_decl(m: &ModelDecl) -> String {
    let mut out = String::new();
    for ann in &m.annotations { out.push_str(&format!("@{ann}\n")); }
    if let Some(doc) = &m.doc { for line in doc.lines() { out.push_str(&format!("/// {line}\n")); } }
    out.push_str(&format!("model {} {{\n", m.name));
    for (k, v) in &m.fields {
        out.push_str(&format!("{IND}{k}: {}\n", fmt_expr(v, 0)));
    }
    out.push('}');
    out
}

fn fmt_graph_decl(g: &GraphDecl) -> String {
    let mut out = String::new();
    if let Some(doc) = &g.doc { for line in doc.lines() { out.push_str(&format!("/// {line}\n")); } }
    out.push_str(&format!("graph {} {{\n{IND}", g.name));
    let nodes: Vec<String> = g.nodes.iter().map(|n| {
        if n.args.is_empty() {
            n.name.clone()
        } else {
            let args: Vec<String> = n.args.iter().map(|a| fmt_expr(a, 0)).collect();
            format!("{}({})", n.name, args.join(", "))
        }
    }).collect();
    out.push_str(&nodes.join(" -> "));
    out.push_str("\n}");
    out
}

fn fmt_dataset_decl(d: &DatasetDecl) -> String {
    let mut out = String::new();
    for ann in &d.annotations { out.push_str(&format!("@{ann}\n")); }
    if let Some(doc) = &d.doc { for line in doc.lines() { out.push_str(&format!("/// {line}\n")); } }
    out.push_str(&format!("dataset {} {{\n", d.name));
    for (k, v) in &d.fields {
        out.push_str(&format!("{IND}{k}: {}\n", fmt_expr(v, 0)));
    }
    out.push('}');
    out
}

fn fmt_checkpoint_decl(c: &CheckpointDecl) -> String {
    let mut out = String::new();
    if let Some(doc) = &c.doc { for line in doc.lines() { out.push_str(&format!("/// {line}\n")); } }
    out.push_str(&format!("checkpoint {} {{\n", c.name));
    for (k, v) in &c.fields {
        out.push_str(&format!("{IND}{k}: {}\n", fmt_expr(v, 0)));
    }
    out.push('}');
    out
}

/// Formata `enum Nome { Variante, Variante(Tipo, ...), ... }`.
fn fmt_enum_decl(e: &EnumDecl) -> String {
    let mut s = String::new();
    if let Some(doc) = &e.doc {
        for line in doc.lines() {
            s.push_str("/// ");
            s.push_str(line);
            s.push('\n');
        }
    }
    s.push_str(&format!("enum {} {{\n", e.name));
    for v in &e.variants {
        if v.fields.is_empty() {
            s.push_str(&format!("{IND}{}\n", v.name));
        } else {
            let fs: Vec<String> = v.fields.iter().map(fmt_type).collect();
            s.push_str(&format!("{IND}{}({})\n", v.name, fs.join(", ")));
        }
    }
    s.push('}');
    s
}

/// Formata `contract Nome { fn metodo(self, ...) -> Ret ... }` (assinaturas).
fn fmt_contract(c: &Contract) -> String {
    let mut s = String::new();
    if let Some(doc) = &c.doc {
        for line in doc.lines() {
            s.push_str(&format!("/// {line}\n"));
        }
    }
    s.push_str(&format!("contract {} {{\n", c.name));
    for m in &c.methods {
        s.push_str(&format!("{IND}{}\n", fmt_method_sig(m)));
    }
    s.push('}');
    s
}

fn fmt_method_sig(m: &MethodSig) -> String {
    let params: Vec<String> = m
        .params
        .iter()
        .map(|p| match &p.ty {
            Some(t) => format!("{}: {}", p.name, fmt_type(t)),
            None => p.name.clone(),
        })
        .collect();
    let ret = match &m.ret {
        Some(t) => format!(" -> {}", fmt_type(t)),
        None => String::new(),
    };
    format!("fn {}({}){ret}", m.name, params.join(", "))
}

/// Formata uma declaração `type Nome { campos... métodos... }`.
fn fmt_type_decl(t: &TypeDecl) -> String {
    let mut s = String::new();
    if let Some(doc) = &t.doc {
        for line in doc.lines() {
            s.push_str("/// ");
            s.push_str(line);
            s.push('\n');
        }
    }
    let impls = if t.implements.is_empty() {
        String::new()
    } else {
        format!(" : {}", t.implements.join(", "))
    };
    s.push_str(&format!("type {}{impls} {{\n", t.name));
    for f in &t.fields {
        match &f.ty {
            Some(ty) => s.push_str(&format!("{IND}{}: {}\n", f.name, fmt_type(ty))),
            None => s.push_str(&format!("{IND}{}\n", f.name)),
        }
    }
    for m in &t.methods {
        // indenta cada linha do método um nível.
        for line in fmt_function(m).lines() {
            s.push_str(&format!("{IND}{line}\n"));
        }
    }
    s.push('}');
    s
}

/// Formata os statements de um bloco em linha (para `if`/`match`-expressão).
fn fmt_block_inline(b: &Block) -> String {
    b.iter().map(|s| fmt_stmt(&s.node, 0)).collect::<Vec<_>>().join("\n")
}

fn fmt_function(f: &Function) -> String {
    let mut s = String::new();
    // Preserva o doc-comment (`///`), uma linha de cada vez, antes da função.
    if let Some(doc) = &f.doc {
        for line in doc.lines() {
            s.push_str("/// ");
            s.push_str(line);
            s.push('\n');
        }
    }
    s.push_str("fn ");
    s.push_str(&f.name);
    s.push('(');
    let params: Vec<String> = f
        .params
        .iter()
        .map(|p| match &p.ty {
            Some(t) => format!("{}: {}", p.name, fmt_type(t)),
            None => p.name.clone(),
        })
        .collect();
    s.push_str(&params.join(", "));
    s.push(')');
    if let Some(r) = &f.ret {
        s.push_str(&format!(" -> {}", fmt_type(r)));
    }
    s.push_str(" {\n");
    s.push_str(&fmt_block(&f.body, 1));
    s.push('}');
    s
}

fn fmt_block(b: &Block, depth: usize) -> String {
    let mut out = String::new();
    for stmt in b {
        out.push_str(&IND.repeat(depth));
        out.push_str(&fmt_stmt(&stmt.node, depth));
        out.push('\n');
    }
    out
}

fn fmt_stmt(s: &Stmt, depth: usize) -> String {
    match s {
        Stmt::Let {
            name,
            mutable,
            ty,
            value,
            ..
        } => {
            let m = if *mutable { "mut " } else { "" };
            let t = match ty {
                Some(t) => format!(": {}", fmt_type(t)),
                None => String::new(),
            };
            format!("let {m}{name}{t} = {}", fmt_expr(value, 0))
        }
        Stmt::LetTuple { names, value } => {
            format!("let ({}) = {}", names.join(", "), fmt_expr(value, 0))
        }
        Stmt::Assign { name, value } => format!("{name} = {}", fmt_expr(value, 0)),
        Stmt::SetField {
            object,
            field,
            value,
        } => {
            format!("{}.{field} = {}", fmt_expr(object, 15), fmt_expr(value, 0))
        }
        Stmt::SetIndex { base, index, value } => {
            format!("{}[{}] = {}", fmt_expr(base, 15), fmt_expr(index, 0), fmt_expr(value, 0))
        }
        Stmt::Return(Some(e)) => format!("return {}", fmt_expr(e, 0)),
        Stmt::Return(None) => "return".to_string(),
        Stmt::If {
            cond,
            then_block,
            else_block,
        } => {
            let mut s = format!(
                "if {} {{\n{}{}}}",
                fmt_expr(cond, 0),
                fmt_block(then_block, depth + 1),
                IND.repeat(depth)
            );
            if let Some(eb) = else_block {
                // else-if: bloco com um único `if`
                if eb.len() == 1 {
                    if let Stmt::If { .. } = &eb[0].node {
                        s.push_str(&format!(" else {}", fmt_stmt(&eb[0].node, depth)));
                        return s;
                    }
                }
                s.push_str(&format!(
                    " else {{\n{}{}}}",
                    fmt_block(eb, depth + 1),
                    IND.repeat(depth)
                ));
            }
            s
        }
        Stmt::IfLet {
            name,
            expr,
            then_block,
            else_block,
        } => {
            let mut s = format!(
                "if let {name} = {} {{\n{}{}}}",
                fmt_expr(expr, 0),
                fmt_block(then_block, depth + 1),
                IND.repeat(depth)
            );
            if let Some(eb) = else_block {
                s.push_str(&format!(
                    " else {{\n{}{}}}",
                    fmt_block(eb, depth + 1),
                    IND.repeat(depth)
                ));
            }
            s
        }
        Stmt::For { vars, iter, body } => {
            let pat = if vars.len() == 1 {
                vars[0].clone()
            } else {
                format!("({})", vars.join(", "))
            };
            format!(
                "for {pat} in {} {{\n{}{}}}",
                fmt_expr(iter, 0),
                fmt_block(body, depth + 1),
                IND.repeat(depth)
            )
        }
        Stmt::While { cond, body } => format!(
            "while {} {{\n{}{}}}",
            fmt_expr(cond, 0),
            fmt_block(body, depth + 1),
            IND.repeat(depth)
        ),
        Stmt::Loop { body } => format!(
            "loop {{\n{}{}}}",
            fmt_block(body, depth + 1),
            IND.repeat(depth)
        ),
        Stmt::Match { scrutinee, arms } => {
            let mut s = format!("match {} {{\n", fmt_expr(scrutinee, 0));
            for arm in arms {
                s.push_str(&IND.repeat(depth + 1));
                s.push_str(&format!("{} => {{\n", fmt_pattern(&arm.pattern)));
                s.push_str(&fmt_block(&arm.body, depth + 2));
                s.push_str(&IND.repeat(depth + 1));
                s.push_str("}\n");
            }
            s.push_str(&IND.repeat(depth));
            s.push('}');
            s
        }
        Stmt::Select { cases, default } => {
            let mut s = String::from("select {\n");
            for c in cases {
                s.push_str(&IND.repeat(depth + 1));
                let op = match &c.op {
                    SelectOp::Recv { var: Some(v), chan } => {
                        format!("case {v} = <- {}:", fmt_expr(chan, 0))
                    }
                    SelectOp::Recv { var: None, chan } => format!("case <- {}:", fmt_expr(chan, 0)),
                    SelectOp::Send { chan, value } => {
                        format!("case {} <- {}:", fmt_expr(chan, 0), fmt_expr(value, 0))
                    }
                };
                s.push_str(&format!("{op} {{\n"));
                s.push_str(&fmt_block(&c.body, depth + 2));
                s.push_str(&IND.repeat(depth + 1));
                s.push_str("}\n");
            }
            if let Some(b) = default {
                s.push_str(&IND.repeat(depth + 1));
                s.push_str("default: {\n");
                s.push_str(&fmt_block(b, depth + 2));
                s.push_str(&IND.repeat(depth + 1));
                s.push_str("}\n");
            }
            s.push_str(&IND.repeat(depth));
            s.push('}');
            s
        }
        Stmt::Break => "break".to_string(),
        Stmt::Continue => "continue".to_string(),
        Stmt::Defer(e) => format!("defer {}", fmt_expr(e, 0)),
        Stmt::Spawn(e) => format!("spawn {}", fmt_expr(e, 0)),
        Stmt::Send { chan, value } => format!("{} <- {}", fmt_expr(chan, 0), fmt_expr(value, 0)),
        Stmt::Expr(e) => fmt_expr(e, 0),
    }
}

fn fmt_type(t: &Type) -> String {
    match t {
        Type::Named(n) => n.clone(),
        Type::Tensor(inner, shape) => {
            let base = format!("tensor<{}>", fmt_type(inner));
            if shape.is_empty() {
                base
            } else {
                let dims: Vec<String> = shape.iter().map(fmt_dim).collect();
                format!("{base}[{}]", dims.join(", "))
            }
        }
        Type::Chan(inner) => format!("chan<{}>", fmt_type(inner)),
        Type::List(inner) => format!("list<{}>", fmt_type(inner)),
        Type::Set(inner) => format!("set<{}>", fmt_type(inner)),
        Type::Optional(inner) => format!("?{}", fmt_type(inner)),
        Type::Dyn => "dyn".to_string(),
    }
}

fn fmt_dim(d: &Dim) -> String {
    match d {
        Dim::Named(n) => n.clone(),
        Dim::Lit(n) => n.to_string(),
    }
}

/// Precedência para decidir parêntesis (igual à do parser).
fn op_bp(op: &BinOp) -> u8 {
    use BinOp::*;
    match op {
        Pipe => 1,
        Or => 3,
        And => 5,
        Eq | Ne | Lt | Gt | Le | Ge => 7,
        Add | Sub => 9,
        Mul | Div | Mod | MatMul => 11,
        Pow => 13,
    }
}

fn op_sym(op: &BinOp) -> &'static str {
    use BinOp::*;
    match op {
        Add => "+",
        Sub => "-",
        Mul => "*",
        Div => "/",
        Mod => "%",
        MatMul => "@",
        Pow => "**",
        Eq => "==",
        Ne => "!=",
        Lt => "<",
        Gt => ">",
        Le => "<=",
        Ge => ">=",
        And => "&&",
        Or => "||",
        Pipe => "|>",
    }
}

/// Re-escapa uma string para a reemitir como literal de código (inverso do
/// `unescape` do parser) — garante que `fmt(fmt(x)) == fmt(x)` e o round-trip.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\0' => out.push_str("\\0"),
            _ => out.push(c),
        }
    }
    out
}

fn fmt_expr(e: &Expr, min_bp: u8) -> String {
    match e {
        Expr::Int(n) => n.to_string(),
        // `{:?}` dá a representação mais curta que faz round-trip e mantém SEMPRE o ponto
        // decimal (3.0 → "3.0", não "3"), preservando o tipo float (pilar: sem perdas).
        Expr::Float(x) => format!("{x:?}"),
        Expr::Str(s) => format!("\"{}\"", escape(s)),
        Expr::Interp(parts) => {
            use ayize_parser::ast::InterpPart;
            let mut out = String::from("\"");
            for part in parts {
                match part {
                    InterpPart::Text(t) => out.push_str(&escape(t)),
                    InterpPart::Expr(e) => {
                        out.push_str("${");
                        out.push_str(&fmt_expr(e, 0));
                        out.push('}');
                    }
                }
            }
            out.push('"');
            out
        }
        Expr::Bool(b) => b.to_string(),
        Expr::Nil => "nil".to_string(),
        Expr::Ident(n, _) => n.clone(),
        Expr::Unary { op, expr } => {
            let s = match op {
                UnOp::Neg => "-",
                UnOp::Not => "!",
            };
            format!("{s}{}", fmt_expr(expr, 14))
        }
        Expr::Binary { op, left, right } => {
            let bp = op_bp(op);
            let inner = format!(
                "{} {} {}",
                fmt_expr(left, bp),
                op_sym(op),
                fmt_expr(right, bp + 1)
            );
            if bp < min_bp {
                format!("({inner})")
            } else {
                inner
            }
        }
        Expr::Range { start, end, inclusive } => {
            let op = if *inclusive { "..=" } else { ".." };
            format!("{}{op}{}", fmt_expr(start, 4), fmt_expr(end, 4))
        }
        Expr::Call { callee, args } => {
            let a: Vec<String> = args.iter().map(|x| match x {
                ayize_parser::ast::CallArg::Positional(e) => fmt_expr(e, 0),
                ayize_parser::ast::CallArg::Named(n, e) => format!("{n}: {}", fmt_expr(e, 0)),
            }).collect();
            format!("{}({})", fmt_expr(callee, 15), a.join(", "))
        }
        Expr::Lambda { params, body } => {
            let ps = params.join(", ");
            // corpo = um único `return e` → forma concisa `fn(p) => e`.
            match body.as_slice() {
                [only] => match &only.node {
                    Stmt::Return(Some(e)) => format!("fn({ps}) => {}", fmt_expr(e, 0)),
                    _ => format!("fn({ps}) {{\n{}}}", fmt_block(body, 1)),
                },
                _ => format!("fn({ps}) {{\n{}}}", fmt_block(body, 1)),
            }
        }
        Expr::Index { base, index } => format!("{}[{}]", fmt_expr(base, 15), fmt_expr(index, 0)),
        Expr::List(items) => {
            let parts: Vec<String> = items.iter().map(|e| fmt_expr(e, 0)).collect();
            format!("[{}]", parts.join(", "))
        }
        Expr::SetLit(items) => {
            let parts: Vec<String> = items.iter().map(|e| fmt_expr(e, 0)).collect();
            format!("set{{{}}}", parts.join(", "))
        }
        Expr::ListComp { expr, var, iter, cond } => {
            let base = format!("[{} for {} in {}", fmt_expr(expr, 0), var, fmt_expr(iter, 0));
            match cond {
                Some(c) => format!("{base} if {}]", fmt_expr(c, 0)),
                None => format!("{base}]"),
            }
        }
        Expr::Tuple(items) => {
            let parts: Vec<String> = items.iter().map(|e| fmt_expr(e, 0)).collect();
            format!("({})", parts.join(", "))
        }
        Expr::Map(pairs) => {
            let parts: Vec<String> = pairs
                .iter()
                .map(|(k, v)| format!("{}: {}", fmt_expr(k, 0), fmt_expr(v, 0)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
        Expr::Field { base, name } => format!("{}.{name}", fmt_expr(base, 15)),
        Expr::Try { expr } => format!("{}?", fmt_expr(expr, 15)),
        Expr::Recv(e) => format!("<- {}", fmt_expr(e, 13)),
        Expr::Go(e) => format!("spawn go {}", fmt_expr(e, 13)),
        Expr::Train { model, config } | Expr::Finetune { model, config } => {
            let kw = if matches!(e, Expr::Train { .. }) { "train" } else { "finetune" };
            let fields: Vec<String> = config.iter()
                .map(|(k, v)| format!("    {k}: {}", fmt_expr(v, 0)))
                .collect();
            format!("{kw} {} {{\n{}\n}}", fmt_expr(model, 14), fields.join(",\n"))
        }
        Expr::Infer { model, input } => {
            format!("infer {} on {}", fmt_expr(model, 14), fmt_expr(input, 0))
        }
        Expr::Embed { model, input } => {
            format!("embed {} on {}", fmt_expr(model, 14), fmt_expr(input, 0))
        }
        Expr::MakeChan(cap) => match cap {
            Some(c) => format!("chan({})", fmt_expr(c, 0)),
            None => "chan()".to_string(),
        },
        Expr::If { cond, then_block, else_block } => {
            let mut s = format!("if {} {{ {} }}", fmt_expr(cond, 0), fmt_block_inline(then_block));
            if let Some(eb) = else_block {
                s.push_str(&format!(" else {{ {} }}", fmt_block_inline(eb)));
            }
            s
        }
        Expr::Match { scrutinee, arms } => {
            let parts: Vec<String> = arms
                .iter()
                .map(|a| format!("{} => {{ {} }}", fmt_pattern(&a.pattern), fmt_block_inline(&a.body)))
                .collect();
            format!("match {} {{ {} }}", fmt_expr(scrutinee, 0), parts.join(", "))
        }
        Expr::StructLit { name, fields } => {
            let parts: Vec<String> = fields
                .iter()
                .map(|(k, v)| format!("{k}: {}", fmt_expr(v, 0)))
                .collect();
            format!("{name} {{ {} }}", parts.join(", "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formata_funcao_bagunçada() {
        let entrada = "fn  add(a:int,b:int)->int{\nreturn a+b }";
        let esperado = "fn add(a: int, b: int) -> int {\n    return a + b\n}\n";
        assert_eq!(format_program(entrada).unwrap(), esperado);
    }

    #[test]
    fn preserva_doc_comment_no_formatter() {
        // o `///` da função sobrevive ao round-trip do formatter.
        let out = format_program("/// Soma a e b.\nfn add(a,b){return a+b}").unwrap();
        assert!(
            out.starts_with("/// Soma a e b.\nfn add(a, b)"),
            "veio: {out}"
        );
    }

    #[test]
    fn preserva_imports_e_floats() {
        // pilar "sem perdas": os imports não podem desaparecer e um float não pode
        // virar int (3.0 → "3.0", nunca "3").
        let entrada = "import math\nimport time as t\nfn main(){let pi=3.0\nlet r=math.sqrt(9.0)\nprint(pi)}";
        let out = format_program(entrada).unwrap();
        assert!(out.contains("import math\n"), "perdeu import math: {out}");
        assert!(out.contains("import time as t\n"), "perdeu o alias: {out}");
        assert!(out.contains("3.0"), "float virou int: {out}");
        assert!(out.contains("math.sqrt(9.0)"), "9.0 virou 9: {out}");
        // idempotência: formatar o resultado dá o mesmo
        assert_eq!(format_program(&out).unwrap(), out);
    }

    #[test]
    fn preserva_precedencia_sem_parens_extra() {
        // 2 + 3 * 4 não deve ganhar parêntesis (mul liga mais que add)
        let out = format_program("fn main(){return 2+3*4}").unwrap();
        assert!(out.contains("return 2 + 3 * 4"));
    }

    #[test]
    fn poe_parens_quando_necessario() {
        // (2 + 3) * 4 precisa de manter os parêntesis
        let out = format_program("fn main(){return (2+3)*4}").unwrap();
        assert!(out.contains("(2 + 3) * 4"));
    }

    #[test]
    fn formatter_e_idempotente() {
        let src = "fn fib(n){if n<2{return n}\nreturn fib(n-1)+fib(n-2)}";
        let uma = format_program(src).unwrap();
        let duas = format_program(&uma).unwrap();
        assert_eq!(uma, duas, "formatar duas vezes deve dar o mesmo");
    }

    #[test]
    fn reescapa_strings_no_round_trip() {
        // Os escapes sobrevivem: o parser desescapa, o formatter reescapa.
        let src = "fn main(){print(\"a\\nb\\t\\\"c\\\"\")}";
        let uma = format_program(src).unwrap();
        assert!(uma.contains(r#""a\nb\t\"c\"""#), "veio: {uma}");
        assert_eq!(uma, format_program(&uma).unwrap()); // idempotente
    }
}
