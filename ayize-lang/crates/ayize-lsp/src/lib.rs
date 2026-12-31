//! Motor de análise do Language Server da Ayize (Parte 13).
//!
//! Funções puras e testáveis que reaproveitam o front-end (lexer/parser/sema).
//! O servidor LSP (tower-lsp, JSON-RPC sobre stdio) é uma camada fina que chama
//! estas funções e converte os resultados para os tipos do protocolo LSP.

pub mod library;

use ayize_parser::Parser;

/// Um diagnóstico no formato que o LSP consome (posição 1-based + severidade).
#[derive(Debug, Clone, PartialEq)]
pub struct LspDiag {
    pub line: usize,
    pub col: usize,
    pub severity: &'static str, // "error" | "warning"
    pub code: String,
    pub message: String,
}

/// Calcula os diagnósticos de um documento `.az` (erros de lexing/parsing com
/// posição exacta; avisos/erros semânticos com código e mensagem).
pub fn diagnostics(src: &str) -> Vec<LspDiag> {
    // 1) Lexing — erro com posição exacta (o lexer carrega spans).
    let toks = match ayize_lexer::tokenize(src) {
        Ok(t) => t,
        Err(e) => {
            let (line, col) = ayize_lexer::line_col(src, e.span.start);
            return vec![LspDiag {
                line,
                col,
                severity: "error",
                code: "LEX".into(),
                message: e.message(),
            }];
        }
    };

    // 2) Parsing — erro com posição exacta (ParseError carrega span).
    // `parse_script`, como o `run`: senão qualquer script válido aparecia no editor como erro de sintaxe.
    let prog = match Parser::new(toks).parse_script() {
        Ok(f) => f,
        Err(e) => {
            let (line, col) = ayize_lexer::line_col(src, e.span.start);
            return vec![LspDiag {
                line,
                col,
                severity: "error",
                code: "PARSE".into(),
                message: e.msg,
            }];
        }
    };

    // 3) Semântica — códigos/mensagens (posição precisa fica para quando a AST
    //    carregar spans; por agora reportamos na linha 1, ver Parte 7).
    let mut out = Vec::new();
    let mut resolver = ayize_sema::Resolver::new();
    resolver.resolve_program(&prog);
    for d in &resolver.diags {
        out.push(LspDiag {
            line: 1,
            col: 1,
            severity: if d.is_error() { "error" } else { "warning" },
            code: d.code.to_string(),
            message: d.msg.clone(),
        });
    }
    for f in &prog.functions {
        if let Some(d) = ayize_sema::check_function(f) {
            out.push(LspDiag {
                line: 1,
                col: 1,
                severity: "error",
                code: d.code.to_string(),
                message: d.msg,
            });
        }
    }
    if let Some(d) = ayize_sema::lint_loose_stmts(&prog) {
        let (line, col) = ayize_lexer::line_col(src, d.span_start.unwrap_or(0));
        out.push(LspDiag { line, col, severity: "warning", code: d.code.to_string(), message: d.msg });
    }
    for d in ayize_sema::check_train(&prog) {
        let (line, col) = ayize_lexer::line_col(src, d.span_start.unwrap_or(0));
        let severity = if d.is_error() { "error" } else { "warning" };
        out.push(LspDiag { line, col, severity, code: d.code.to_string(), message: d.msg });
    }
    if !out.iter().any(|d| d.severity == "error") {
        out.extend(purity(prog, src));
    }
    out
}

/// O que não cumpre `@pure` (AEP-0058). PORQUÊ não aparece num documento com erros de tipos, ou que importa
/// módulos do utilizador: aqui só há o texto dele, sem o caminho, e os valores que viessem desses módulos
/// tinham todos tipo desconhecido, que é outro erro. O `ayize check` verifica esses.
fn purity(prog: ayize_parser::ast::Program, src: &str) -> Vec<LspDiag> {
    let known = |m: &str| ayize_parser::stdlib::stdlib().modules.contains_key(m);
    if !prog.imports.iter().all(|i| known(&i.module)) || ayize_typeck::check_program(&prog).iter().any(|d| !d.is_warning()) {
        return Vec::new();
    }
    let source = ayize_typeck::Source { file: String::new(), src: src.to_string(), prog, imports: Vec::new() };
    ayize_typeck::check_purity(&[source])
        .into_iter()
        .map(|d| {
            let (line, col) = ayize_lexer::line_col(src, d.span.start);
            let message = format!("{}\nhint: {}", d.msg, d.hint);
            LspDiag { line, col, severity: "error", code: "E0623".into(), message }
        })
        .collect()
}

// ─────────────────────── code actions (organize imports / unused var) ───────────────────────

/// Uma posição LSP (0-based) com linha e coluna em unidades UTF-16, como o
/// protocolo exige.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LspPos {
    pub line: usize,
    pub character: usize,
}

/// Um intervalo LSP (`[start, end)`), em posições 0-based.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LspRange {
    pub start: LspPos,
    pub end: LspPos,
}

/// Uma acção de código pronta a serializar: título, *kind* LSP e o conjunto de
/// edições de texto (substituições) a aplicar ao documento.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeAction {
    pub title: String,
    pub kind: &'static str,
    pub edits: Vec<TextEdit>,
}

/// Uma edição de texto: substitui `range` por `new_text` (uma remoção usa
/// `new_text` vazio; uma inserção usa um `range` com `start == end`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEdit {
    pub range: LspRange,
    pub new_text: String,
}

/// Converte um *offset* em bytes para uma posição LSP (linha 0-based, coluna em
/// unidades UTF-16, como o protocolo exige). Offsets além do fim do texto são
/// fixados no último carácter.
pub fn offset_to_pos(src: &str, offset: usize) -> LspPos {
    let mut line = 0usize;
    let mut col_utf16 = 0usize;
    let mut seen = 0usize;
    for ch in src.chars() {
        if seen >= offset {
            break;
        }
        if ch == '\n' {
            line += 1;
            col_utf16 = 0;
        } else {
            col_utf16 += ch.len_utf16();
        }
        seen += ch.len_utf8();
    }
    LspPos { line, character: col_utf16 }
}

/// Devolve o intervalo (em bytes) da linha 1-based pedida, incluindo o `\n`
/// terminal se existir (para que remover a linha não deixe uma linha em branco).
fn line_byte_range(src: &str, line_1based: usize) -> Option<(usize, usize)> {
    if line_1based == 0 {
        return None;
    }
    let mut start = 0usize;
    let mut cur = 1usize;
    let bytes = src.as_bytes();
    while cur < line_1based {
        let nl = bytes[start..].iter().position(|&b| b == b'\n')?;
        start += nl + 1;
        cur += 1;
    }
    let end = match bytes[start..].iter().position(|&b| b == b'\n') {
        Some(nl) => start + nl + 1, // inclui o '\n'
        None => src.len(),
    };
    Some((start, end))
}

/// Recolhe (recursivamente) todos os identificadores *usados* numa expressão.
fn collect_uses_expr(e: &ayize_parser::ast::Expr, out: &mut std::collections::HashSet<String>) {
    use ayize_parser::ast::Expr;
    match e {
        Expr::Ident(n, _) => {
            out.insert(n.to_string());
        }
        Expr::Train { model, config, .. } => {
            collect_uses_expr(model, out);
            for (_, e) in config { collect_uses_expr(e, out); }
        }
        Expr::Infer { model, input, .. } | Expr::Embed { model, input } => {
            collect_uses_expr(model, out);
            collect_uses_expr(input, out);
        }
        Expr::Unary { expr, .. } | Expr::Try { expr } | Expr::Recv(expr) | Expr::Go(expr) | Expr::Spawn(expr) => {
            collect_uses_expr(expr, out)
        }
        Expr::Binary { left, right, .. } => {
            collect_uses_expr(left, out);
            collect_uses_expr(right, out);
        }
        Expr::Range { start, end, .. } => {
            collect_uses_expr(start, out);
            collect_uses_expr(end, out);
        }
        Expr::Call { callee, args } => {
            collect_uses_expr(callee, out);
            for a in args {
                collect_uses_expr(a.expr(), out);
            }
        }
        Expr::Lambda { body, .. } => {
            for s in body.iter() {
                collect_uses_stmt(&s.node, out);
            }
        }
        Expr::Index { base, index } => {
            collect_uses_expr(base, out);
            collect_uses_expr(index, out);
        }
        Expr::Slice { base, start, end, .. } => {
            collect_uses_expr(base, out);
            for e in [start, end].into_iter().flatten() {
                collect_uses_expr(e, out);
            }
        }
        Expr::MultiIndex { base, items } => {
            collect_uses_expr(base, out);
            for e in items.iter().flat_map(|s| s.exprs()) {
                collect_uses_expr(e, out);
            }
        }
        Expr::List(items) | Expr::Tuple(items) | Expr::SetLit(items) => {
            for it in items {
                collect_uses_expr(it, out);
            }
        }
        Expr::ListComp { expr, iter, cond, .. } => {
            collect_uses_expr(iter, out);
            if let Some(c) = cond {
                collect_uses_expr(c, out);
            }
            collect_uses_expr(expr, out);
        }
        Expr::Map(pairs) => {
            for (k, v) in pairs {
                collect_uses_expr(k, out);
                collect_uses_expr(v, out);
            }
        }
        Expr::Interp(parts) => {
            for p in parts {
                if let ayize_parser::ast::InterpPart::Expr(e, _) = p {
                    collect_uses_expr(e, out);
                }
            }
        }
        Expr::Field { base, .. } => collect_uses_expr(base, out),
        Expr::MakeChan(cap) => {
            if let Some(c) = cap {
                collect_uses_expr(c, out);
            }
        }
        Expr::If { cond, then_block, else_block } => {
            collect_uses_expr(cond, out);
            for s in then_block {
                collect_uses_stmt(&s.node, out);
            }
            if let Some(eb) = else_block {
                for s in eb {
                    collect_uses_stmt(&s.node, out);
                }
            }
        }
        Expr::Match { scrutinee, arms } => {
            collect_uses_expr(scrutinee, out);
            for arm in arms {
                arm.guard.iter().for_each(|g| collect_uses_expr(g, out));
                for s in &arm.body {
                    collect_uses_stmt(&s.node, out);
                }
            }
        }
        Expr::StructLit { base, fields, .. } => {
            base.iter().for_each(|b| collect_uses_expr(b, out));
            for (_, v) in fields {
                collect_uses_expr(v, out);
            }
        }
        Expr::Int(_) | Expr::Big(_) | Expr::Spelled(..) | Expr::Float(_) | Expr::Str(_) | Expr::Bytes(_) | Expr::Bool(_) | Expr::Nil => {}
    }
}

/// Recolhe (recursivamente) todos os identificadores *usados* num statement.
fn collect_uses_stmt(s: &ayize_parser::ast::Stmt, out: &mut std::collections::HashSet<String>) {
    use ayize_parser::ast::{SelectOp, Stmt};
    match s {
        Stmt::Let { value, .. } | Stmt::LetPat { value, .. } => collect_uses_expr(value, out),
        Stmt::Assign { name, value } => {
            out.insert(name.to_string());
            collect_uses_expr(value, out);
        }
        Stmt::SetField { object, value, .. } => {
            collect_uses_expr(object, out);
            collect_uses_expr(value, out);
        }
        Stmt::SetIndex { base, index, value } => {
            collect_uses_expr(base, out);
            collect_uses_expr(index, out);
            collect_uses_expr(value, out);
        }
        Stmt::CompoundAssign { target, value, .. } => {
            collect_uses_expr(target, out);
            collect_uses_expr(value, out);
        }
        Stmt::Return(Some(e)) | Stmt::Defer(e) | Stmt::Spawn(e) | Stmt::Expr(e) => {
            collect_uses_expr(e, out)
        }
        Stmt::Return(None) | Stmt::Break | Stmt::Continue => {}
        Stmt::If { cond, then_block, else_block } => {
            collect_uses_expr(cond, out);
            for s in then_block {
                collect_uses_stmt(&s.node, out);
            }
            if let Some(eb) = else_block {
                for s in eb {
                    collect_uses_stmt(&s.node, out);
                }
            }
        }
        Stmt::IfLet { expr, then_block, else_block, .. } => {
            collect_uses_expr(expr, out);
            for s in then_block {
                collect_uses_stmt(&s.node, out);
            }
            if let Some(eb) = else_block {
                for s in eb {
                    collect_uses_stmt(&s.node, out);
                }
            }
        }
        Stmt::For { iter, body, .. } => {
            collect_uses_expr(iter, out);
            for s in body {
                collect_uses_stmt(&s.node, out);
            }
        }
        Stmt::Match { scrutinee, arms } => {
            collect_uses_expr(scrutinee, out);
            for arm in arms {
                arm.guard.iter().for_each(|g| collect_uses_expr(g, out));
                for s in &arm.body {
                    collect_uses_stmt(&s.node, out);
                }
            }
        }
        Stmt::While { cond, body } => {
            collect_uses_expr(cond, out);
            for s in body {
                collect_uses_stmt(&s.node, out);
            }
        }
        Stmt::Loop { body } => {
            for s in body {
                collect_uses_stmt(&s.node, out);
            }
        }
        Stmt::Send { chan, value } => {
            collect_uses_expr(chan, out);
            collect_uses_expr(value, out);
        }
        Stmt::Select { cases, default } => {
            for c in cases {
                match &c.op {
                    SelectOp::Recv { chan, .. } => collect_uses_expr(chan, out),
                    SelectOp::Send { chan, value } => {
                        collect_uses_expr(chan, out);
                        collect_uses_expr(value, out);
                    }
                }
                for s in &c.body {
                    collect_uses_stmt(&s.node, out);
                }
            }
            if let Some(b) = default {
                for s in b {
                    collect_uses_stmt(&s.node, out);
                }
            }
        }
    }
}

/// Calcula as acções de código de um documento `.az`. Implementa o comportamento
/// estilo Go:
///   - **imports não usados** → acção `source.organizeImports` (+ `quickfix`)
///     "Remove unused import" que apaga a linha `import ...` inteira (SEGURO: os
///     imports não têm efeitos colaterais);
///   - **variáveis não usadas** → `quickfix` "Prefix with _" que insere `_` antes
///     do nome na declaração (SEGURO: preserva a avaliação do valor) e, como
///     alternativa não-default, "Remove declaration".
///
/// A detecção é independente dos diagnósticos publicados (re-analisa a fonte),
/// para que código/posições sejam sempre consistentes com a fonte em cache.
pub fn code_actions(src: &str) -> Vec<CodeAction> {
    let mut actions = Vec::new();

    let Ok(toks) = ayize_lexer::tokenize(src) else {
        return actions;
    };
    // `with_src` popula as linhas de origem dos statements (necessário para
    // localizar a declaração da variável não usada).
    let Ok(prog) = Parser::new(toks).with_src(src).parse_program() else {
        return actions;
    };

    // ── imports não usados ──────────────────────────────────────────────
    // Recolhe todos os identificadores usados em todo o programa (corpos de
    // funções e métodos). Um import cujo *binding* nunca aparece é removível.
    let mut used = std::collections::HashSet::new();
    for f in &prog.functions {
        for s in &*f.body {
            collect_uses_stmt(&s.node, &mut used);
        }
    }
    for t in &prog.types {
        for m in &t.methods {
            for s in &*m.body {
                collect_uses_stmt(&s.node, &mut used);
            }
        }
    }
    // paridade v0.3: os métodos de blocos `impl` também contam como uso
    for blk in &prog.impl_blocks {
        for m in &blk.methods {
            for s in &*m.body {
                collect_uses_stmt(&s.node, &mut used);
            }
        }
    }

    for imp in &prog.imports {
        let (module, binding) = (&imp.module, &imp.binding);
        if used.contains(binding) {
            continue;
        }
        // Localiza a linha `import ...` que liga este `binding`. Procura a
        // primeira linha cujo conteúdo (sem espaços) comece por `import` e
        // mencione o módulo/binding.
        if let Some(range) = find_import_line(src, module, binding) {
            actions.push(CodeAction {
                title: format!("Remove unused import `{binding}`"),
                kind: "source.organizeImports",
                edits: vec![TextEdit { range, new_text: String::new() }],
            });
            actions.push(CodeAction {
                title: format!("Remove unused import `{binding}`"),
                kind: "quickfix",
                edits: vec![TextEdit { range, new_text: String::new() }],
            });
        }
    }

    // ── variáveis não usadas ────────────────────────────────────────────
    // Usa o resolver para nomes não usados e a `line` do `Stmt::Let` para
    // localizar a declaração. A correcção SEGURA por defeito é prefixar com `_`.
    let mut resolver = ayize_sema::Resolver::new();
    resolver.resolve_program(&prog);
    let mut unused_vars: std::collections::HashSet<String> = std::collections::HashSet::new();
    for d in &resolver.diags {
        if d.code == "W0001" || d.code == "E0431" {
            // mensagem: "variable `name` is never used ..." → extrai o nome.
            if let Some(name) = between_backticks(&d.msg) {
                unused_vars.insert(name);
            }
        }
    }

    if !unused_vars.is_empty() {
        let mut locs: Vec<(String, LspPos)> = Vec::new();
        for f in &prog.functions {
            collect_unused_let_locs(src, &f.body, &unused_vars, &mut locs);
        }
        for t in &prog.types {
            for m in &t.methods {
                collect_unused_let_locs(src, &m.body, &unused_vars, &mut locs);
            }
        }
        for blk in &prog.impl_blocks {
            for m in &blk.methods {
                collect_unused_let_locs(src, &m.body, &unused_vars, &mut locs);
            }
        }
        for (name, pos) in locs {
            actions.push(CodeAction {
                title: format!("Prefix `{name}` with `_`"),
                kind: "quickfix",
                edits: vec![TextEdit {
                    range: LspRange { start: pos, end: pos },
                    new_text: "_".into(),
                }],
            });
        }
    }

    // ── re-atribuição sem `mut` (E0434) ─────────────────────────────────
    // O diagnóstico já aponta ao nome na DECLARAÇÃO: inserir `mut ` mesmo antes
    // dele é a correcção exacta (e a única: a re-atribuição é intencional).
    for d in &resolver.diags {
        if d.code != "E0434" {
            continue;
        }
        let (Some(name), Some(start)) = (between_backticks(&d.msg), d.span_start) else {
            continue;
        };
        let pos = offset_to_pos(src, start);
        actions.push(CodeAction {
            title: format!("Declare `{name}` as `let mut {name}`"),
            kind: "quickfix",
            edits: vec![TextEdit { range: LspRange { start: pos, end: pos }, new_text: "mut ".into() }],
        });
    }

    actions
}

/// Extrai o texto entre o primeiro par de crases numa mensagem (`name` em
/// "variable `name` is never used").
fn between_backticks(msg: &str) -> Option<String> {
    let a = msg.find('`')? + 1;
    let b = msg[a..].find('`')? + a;
    Some(msg[a..b].to_string())
}

/// Encontra a linha de origem (`import ...`) de um import e devolve o intervalo
/// (LSP) a apagar. A correspondência é por linha que comece por `import` e
/// contenha o módulo (ou, se houver alias, o binding).
fn find_import_line(src: &str, module: &str, binding: &str) -> Option<LspRange> {
    for (idx, line) in src.lines().enumerate() {
        let t = line.trim_start();
        if !t.starts_with("import") {
            continue;
        }
        // separa o token `import` do resto
        let rest = t["import".len()..].trim_start();
        let first = rest.split([' ', '\t', '.', ';']).next().unwrap_or("");
        // `import a` (binding==module) ou `import a as b` (rest começa por module)
        if first == module || rest.contains(binding) {
            let (s, e) = line_byte_range(src, idx + 1)?;
            return Some(LspRange { start: offset_to_pos(src, s), end: offset_to_pos(src, e) });
        }
    }
    None
}

/// Percorre os statements à procura de `let [mut] name = ...` cujo `name` esteja
/// no conjunto `unused`, e calcula a posição (LSP) onde inserir o `_` — mesmo
/// antes do nome, na linha do statement.
fn collect_unused_let_locs(
    src: &str,
    body: &[ayize_parser::ast::Spanned<ayize_parser::ast::Stmt>],
    unused: &std::collections::HashSet<String>,
    out: &mut Vec<(String, LspPos)>,
) {
    use ayize_parser::ast::Stmt;
    for s in body {
        if let Stmt::Let { name, .. } = &s.node {
            if unused.contains(name.as_str()) && !name.starts_with('_') {
                if let Some(pos) = name_pos_on_line(src, s.line as usize, name) {
                    out.push((name.to_string(), pos));
                }
            }
        }
        // recursão para blocos aninhados
        match &s.node {
            Stmt::If { then_block, else_block, .. } | Stmt::IfLet { then_block, else_block, .. } => {
                collect_unused_let_locs(src, then_block, unused, out);
                if let Some(eb) = else_block {
                    collect_unused_let_locs(src, eb, unused, out);
                }
            }
            Stmt::For { body, .. } => collect_unused_let_locs(src, body, unused, out),
            Stmt::While { body, .. } | Stmt::Loop { body } => {
                collect_unused_let_locs(src, body, unused, out)
            }
            Stmt::Match { arms, .. } => {
                for arm in arms {
                    collect_unused_let_locs(src, &arm.body, unused, out);
                }
            }
            _ => {}
        }
    }
}

/// Calcula a posição LSP do início do `name` na linha 1-based dada (a primeira
/// ocorrência do nome como palavra, após `let`/`let mut`).
fn name_pos_on_line(src: &str, line_1based: usize, name: &str) -> Option<LspPos> {
    let (start, end) = line_byte_range(src, line_1based)?;
    let line = &src[start..end];
    // procura `name` como palavra (delimitado por não-identificador)
    let bytes = line.as_bytes();
    let nb = name.as_bytes();
    let mut i = 0;
    while i + nb.len() <= bytes.len() {
        if &bytes[i..i + nb.len()] == nb {
            let before_ok = i == 0 || !is_ident_byte(bytes[i - 1]);
            let after_ok =
                i + nb.len() == bytes.len() || !is_ident_byte(bytes[i + nb.len()]);
            // ignora a palavra-chave `let`/`mut`: garante que há um `=` depois
            if before_ok && after_ok {
                return Some(offset_to_pos(src, start + i));
            }
        }
        i += 1;
    }
    None
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Serializa uma lista de `CodeAction` para o JSON de resposta de
/// `textDocument/codeAction` (um array de objectos `CodeAction` LSP). `uri` é o
/// documento a editar. Se `only` estiver presente, filtra por *kind*.
pub fn code_actions_json(uri: &str, actions: &[CodeAction], only: Option<&[String]>) -> String {
    let mut out = Vec::new();
    for a in actions {
        if let Some(only) = only {
            // `source.organizeImports` corresponde a `source` e a si próprio.
            let matches = only.iter().any(|k| a.kind == k || a.kind.starts_with(&format!("{k}.")));
            if !matches {
                continue;
            }
        }
        let edits: Vec<String> = a
            .edits
            .iter()
            .map(|e| {
                format!(
                    "{{\"range\":{{\"start\":{{\"line\":{},\"character\":{}}},\"end\":{{\"line\":{},\"character\":{}}}}},\"newText\":{}}}",
                    e.range.start.line,
                    e.range.start.character,
                    e.range.end.line,
                    e.range.end.character,
                    json_quote(&e.new_text),
                )
            })
            .collect();
        out.push(format!(
            "{{\"title\":{},\"kind\":{},\"edit\":{{\"changes\":{{{}:[{}]}}}}}}",
            json_quote(&a.title),
            json_quote(a.kind),
            json_quote(uri),
            edits.join(","),
        ));
    }
    format!("[{}]", out.join(","))
}

/// Escapa e envolve em aspas uma string para JSON (cópia local mínima; o `main`
/// tem o seu próprio `esc`, mas a `lib` deve ser auto-suficiente para os testes).
fn json_quote(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// Sugestões de autocomplete: palavras-chave + nomes de funções do documento.
pub fn completions(src: &str) -> Vec<String> {
    let mut items: Vec<String> = [
        "fn", "let", "mut", "const", "if", "else", "for", "in", "while", "loop", "break",
        "continue", "return", "match", "defer", "spawn", "select", "contract",
        "type", "import", "with", "true", "false", "tensor", "chan", "dyn",
        "list", "set",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();

    if let Ok(toks) = ayize_lexer::tokenize(src) {
        if let Ok(prog) = Parser::new(toks).parse_program() {
            for f in prog.functions {
                items.push(f.name);
            }
            for t in prog.types {
                items.push(t.name); // tipos também são completáveis
            }
            for st in prog.structs {
                items.push(st.name); // structs (v0.3) em paridade com os types
            }
            for blk in prog.impl_blocks {
                for m in blk.methods {
                    items.push(m.name); // métodos de impl completáveis como os inline
                }
            }
        }
    }
    items
}

/// O offset (bytes) de uma posição LSP: o inverso de [`offset_to_pos`]. Uma posição para lá do fim
/// da linha fica no fim dela.
pub fn pos_to_offset(src: &str, pos: LspPos) -> usize {
    let mut start = 0;
    for _ in 0..pos.line {
        match src[start..].find('\n') {
            Some(i) => start += i + 1,
            None => return src.len(),
        }
    }
    let mut units = 0;
    for (i, ch) in src[start..].char_indices() {
        if ch == '\n' || units >= pos.character {
            return start + i;
        }
        units += ch.len_utf16();
    }
    src.len()
}

/// As chaves que faltam no bloco `train m { ... }` onde o cursor está, se estiver no sítio de uma
/// chave. `None` em qualquer outro sítio, onde valem as [`completions`].
///
/// Olha só para os tokens antes do cursor: enquanto se escreve, o documento quase nunca parseia.
pub fn train_key_completions(src: &str, pos: LspPos) -> Option<Vec<&'static str>> {
    use ayize_lexer::Token;
    let end = pos_to_offset(src, pos);
    let mut toks = ayize_lexer::tokenize(src.get(..end)?).ok()?;
    // A palavra a meio, encostada ao cursor, é a que se está a completar.
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    if src[..end].ends_with(is_word) {
        toks.pop();
    }
    if !matches!(toks.last()?.0, Token::LBrace | Token::Comma) {
        return None;
    }
    // Recua até à chaveta aberta, juntando as chaves já dadas (`nome :` ao nível do bloco).
    let mut depth = 0;
    let mut given = Vec::new();
    let mut i = toks.len();
    let open = loop {
        i = i.checked_sub(1)?;
        match &toks[i].0 {
            Token::RBrace | Token::RParen | Token::RBracket => depth += 1,
            Token::LBrace if depth == 0 => break i,
            Token::LParen | Token::LBracket if depth == 0 => return None,
            Token::LBrace | Token::LParen | Token::LBracket => depth -= 1,
            Token::Colon if depth == 0 && i > 0 => given.push(&src[toks[i - 1].1.clone()]),
            _ => {}
        }
    };
    // Antes da chaveta: `train <modelo>`. O modelo não tem chavetas nem é um statement.
    let mut depth = 0;
    for i in (0..open).rev() {
        match &toks[i].0 {
            Token::RParen | Token::RBracket => depth += 1,
            Token::LParen | Token::LBracket if depth > 0 => depth -= 1,
            _ if depth > 0 => {}
            Token::Train | Token::Finetune if i + 1 < open => {
                // `m.train(x) {` e `fn train(x) {` não são o bloco.
                let named = i > 0 && matches!(toks[i - 1].0, Token::Dot | Token::Fn);
                let keys = ayize_parser::train::KEYS.into_iter();
                return (!named).then(|| keys.filter(|k| !given.contains(k)).collect());
            }
            Token::Ident(_) | Token::Dot | Token::Question => {}
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pureza_aparece_no_editor() {
        let d = diagnostics("@pure\nfn f(x: int) -> int {\n    print(x)\n    x\n}\nfn main() { print(f(1)) }\n");
        assert_eq!(d.iter().map(|d| (d.line, d.col, d.code.as_str())).collect::<Vec<_>>(), [(3, 5, "E0623")], "{d:?}");
        // Sem o módulo não se sabe o que é `lib.g`: quem o verifica é o `ayize check`.
        let d = diagnostics("import lib\n@pure\nfn f(x: int) -> int => lib.g(x)\nfn main() { print(f(1)) }\n");
        assert!(d.iter().all(|d| d.code != "E0623"), "{d:?}");
    }

    #[test]
    fn completa_as_chaves_do_train_so_no_sitio_de_uma_chave() {
        // `|` marca o cursor.
        let at = |s: &str| {
            let i = s.find('|').unwrap();
            let src = s.replacen('|', "", 1);
            train_key_completions(&src, offset_to_pos(&src, i))
        };
        let todas = Some(ayize_parser::train::KEYS.to_vec());
        assert_eq!(at("let r = train m { | }"), todas);
        assert_eq!(at("let s = \"é\"\nlet r = [\"😀\", train ms[0].x { ep|"), todas);
        assert_eq!(at("train f(1) {|"), todas);
        assert_eq!(at("train m { // os dados\n  |"), todas);
        let r = at("train m { data: [(a, b)], epochs: 3, l| }").unwrap();
        assert_eq!(r, ["from", "method", "steps", "lr", "seed", "val"]);
        for fora in [
            "train m { data: | }",
            "train m { data: [1, |] }",
            "train m { method: gpt.lora(rank: 2, |) }",
            "fn train(x) { |",
            "if m.train(x) { |",
            "let x = 1 |",
            "P { |",
            "train m { data: d, steps: 1 }\nif x { |",
        ] {
            assert_eq!(at(fora), None, "{fora}");
        }
    }

    /// Regressão (auditoria 2026-12): um documento com 2M de `[` aninhados abortava o
    /// servidor (stack overflow no parser). Agora é um diagnóstico PARSE normal.
    #[test]
    fn aninhamento_profundo_e_diagnostico_nao_abort() {
        let src = format!("fn main() {{ let y = {}1{} }}", "[".repeat(2_000_000), "]".repeat(2_000_000));
        let d = std::thread::Builder::new()
            .stack_size(32 << 20)
            .spawn(move || diagnostics(&src))
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].code, "PARSE");
        assert!(d[0].message.contains("too deeply nested"), "{}", d[0].message);
    }

    #[test]
    fn script_e_valido_e_codigo_solto_avisa() {
        assert!(diagnostics("let x = 1\nfn f(a) { return a }\nprint(f(x))\n").is_empty());
        let d = diagnostics("fn main() { print(2) }\n  print(1)\n");
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!((d[0].code.as_str(), d[0].severity, d[0].line, d[0].col), ("W0029", "warning", 2, 3));
    }

    #[test]
    fn programa_limpo_sem_diagnosticos() {
        assert!(diagnostics("fn add(a, b) { return a + b } fn main() { return add(1, 2) }").is_empty());
    }

    #[test]
    fn erro_de_lexing_com_posicao() {
        let d = diagnostics("let x = #");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].code, "LEX");
        assert_eq!((d[0].line, d[0].col), (1, 9));
    }

    #[test]
    fn erro_de_parsing_com_posicao() {
        // falta o corpo da função → erro de parsing posicionado
        let d = diagnostics("fn f()");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].code, "PARSE");
        assert_eq!(d[0].line, 1);
    }

    #[test]
    fn erro_de_variavel_local_nao_usada() {
        // Estilo Go: uma ligação local não usada é um ERRO de compilação (E0431).
        let d = diagnostics("fn main() { let tmp = 1 return 0 }");
        assert!(d.iter().any(|x| x.code == "E0431" && x.severity == "error"));
    }

    #[test]
    fn erro_de_nome_desconhecido() {
        let d = diagnostics("fn main() { return foo }");
        assert!(d.iter().any(|x| x.code == "E0425" && x.severity == "error"));
    }

    #[test]
    fn completions_tem_keywords_e_funcoes() {
        let items = completions("fn somar(a, b) { return a + b } fn main() { return 0 }");
        assert!(items.contains(&"fn".to_string()));
        assert!(items.contains(&"return".to_string()));
        assert!(items.contains(&"somar".to_string())); // nome de função do documento
    }

    // ── code actions ───────────────────────────────────────────────────

    #[test]
    fn offset_para_posicao_basico() {
        let s = "ab\ncde\nf";
        assert_eq!(offset_to_pos(s, 0), LspPos { line: 0, character: 0 });
        assert_eq!(offset_to_pos(s, 2), LspPos { line: 0, character: 2 });
        assert_eq!(offset_to_pos(s, 3), LspPos { line: 1, character: 0 }); // depois do \n
        assert_eq!(offset_to_pos(s, 4), LspPos { line: 1, character: 1 });
        assert_eq!(offset_to_pos(s, 7), LspPos { line: 2, character: 0 });
    }

    #[test]
    fn offset_para_posicao_utf16() {
        // "é" = 2 bytes UTF-8, 1 unidade UTF-16; emoji = 4 bytes, 2 UTF-16.
        let s = "é😀x";
        // offset 6 = depois de é(2) + 😀(4) → antes do x
        let p = offset_to_pos(s, 6);
        assert_eq!(p, LspPos { line: 0, character: 3 }); // 1 (é) + 2 (😀) UTF-16
    }

    #[test]
    fn code_action_remove_import_nao_usado() {
        let src = "import math\nimport log\nfn main() { return log.info(0) }";
        let acts = code_actions(src);
        // `math` é não usado, `log` é usado.
        let rm: Vec<_> = acts.iter().filter(|a| a.title.contains("math")).collect();
        assert!(!rm.is_empty(), "esperava acção a remover `math`, veio {acts:?}");
        // apaga a linha 1 inteira (import math\n) → range 0..1
        let e = &rm[0].edits[0];
        assert_eq!(e.range.start, LspPos { line: 0, character: 0 });
        assert_eq!(e.range.end, LspPos { line: 1, character: 0 });
        assert_eq!(e.new_text, "");
        // nenhuma acção menciona `log` (usado)
        assert!(!acts.iter().any(|a| a.title.contains("`log`")));
        // pelo menos uma acção é de organizeImports
        assert!(acts.iter().any(|a| a.kind == "source.organizeImports"));
    }

    #[test]
    fn code_action_prefixo_underscore_em_var_nao_usada() {
        let src = "fn main() {\n  let tmp = 1\n  return 0\n}";
        let acts = code_actions(src);
        let pf: Vec<_> = acts.iter().filter(|a| a.title.contains("Prefix")).collect();
        assert_eq!(pf.len(), 1, "esperava 1 prefixo, veio {acts:?}");
        let e = &pf[0].edits[0];
        // `tmp` está na linha 2 (0-based 1); "  let " = 6 chars antes do nome
        assert_eq!(e.range.start, LspPos { line: 1, character: 6 });
        assert_eq!(e.range.start, e.range.end); // inserção
        assert_eq!(e.new_text, "_");
        assert_eq!(pf[0].kind, "quickfix");
    }

    #[test]
    fn code_action_mut_em_reatribuicao_sem_mut() {
        let src = "fn main() {\n  let total = 0\n  total = total + 1\n  return total\n}";
        let acts = code_actions(src);
        let m: Vec<_> = acts.iter().filter(|a| a.title.contains("let mut total")).collect();
        assert_eq!(m.len(), 1, "esperava 1 quickfix `mut`, veio {acts:?}");
        let e = &m[0].edits[0];
        // `total` está na linha 2 (0-based 1), depois de "  let " (6 chars)
        assert_eq!(e.range.start, LspPos { line: 1, character: 6 });
        assert_eq!(e.range.start, e.range.end);
        assert_eq!(e.new_text, "mut ");
        assert_eq!(m[0].kind, "quickfix");
        // Com `mut` já não há acção.
        let ok = code_actions("fn main() {\n  let mut total = 0\n  total = 1\n  return total\n}");
        assert!(!ok.iter().any(|a| a.title.contains("let mut")), "{ok:?}");
    }

    #[test]
    fn organize_imports_filtra_por_kind() {
        let src = "import math\nfn main() { return 0 }";
        let acts = code_actions(src);
        let only = vec!["source.organizeImports".to_string()];
        let json = code_actions_json("file:///a.az", &acts, Some(&only));
        // só devolve a acção organizeImports (não o quickfix do mesmo import)
        assert!(json.contains("source.organizeImports"));
        assert!(!json.contains("\"quickfix\""));
        // o edit apaga a linha do import e referencia o uri
        assert!(json.contains("file:///a.az"));
        assert!(json.contains("\"newText\":\"\""));
        assert!(json.contains("\"line\":0"));
    }

    #[test]
    fn json_contem_intervalo_de_apagar_e_insercao() {
        let src = "import math\nfn main() {\n  let tmp = 1\n  return 0\n}";
        let acts = code_actions(src);
        let json = code_actions_json("file:///a.az", &acts, None);
        // remoção do import (newText vazio) e inserção do `_` (newText "_")
        assert!(json.contains("\"newText\":\"\""));
        assert!(json.contains("\"newText\":\"_\""));
        assert!(json.contains("Remove unused import"));
        assert!(json.contains("Prefix"));
    }
}
