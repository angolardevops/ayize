//! Formatter canónico da Ayize — um pretty-printer da AST.
//!
//! Reparse + reimpressão com regras fixas. Por construção, o output é sempre
//! sintaticamente válido (é a serialização de uma AST). É idempotente.

use ayize_parser::ast::{
    BinOp, Block, CheckpointDecl, Contract, DatasetDecl, Dim, EnumDecl, Expr, Field, Function,
    GraphDecl, ImplBlock, ItemRef, MethodKind, MethodSig, ModelDecl, SelectOp, Spanned, Stmt,
    StructDecl, Type, TypeDecl, UnOp,
};

use ayize_lexer::Token;
use ayize_parser::ast::escape_str as escape;
use ayize_parser::Parser;
use std::cell::RefCell;

const IND: &str = "    "; // 4 espaços

// ── Comentários como trivia (v0.4: formatter lossless) ────────────────────────
//
// O formatter é um pretty-printer da AST, mas os comentários `//`/`/* */` não vivem na
// AST (são trivia do lexer). Para os preservar sem enfiar um parâmetro por todas as
// funções livres, mantemos o estado de trivia num `thread_local`, inicializado no início
// de `format_program` e limpo no fim. Cada comentário é reanexado como *leading* (linha
// própria, antes do primeiro statement/item numa linha posterior) ou *trailing* (colado
// ao código na mesma linha). O invariante duro: NENHUM comentário se perde.

/// Um comentário pendente de reemissão.
struct CommentTriv {
    /// Linha 1-based do comentário na fonte.
    line: u32,
    /// `true` se nada além de whitespace o precede na sua linha (comentário de linha
    /// própria); `false` se vem depois de código (comentário de fim-de-linha).
    own_line: bool,
    /// Texto canónico já pronto a emitir (`// ...` ou `/* ... */`).
    text: String,
    /// Offset (bytes) do início do comentário na fonte.
    start: usize,
}

/// Estado de trivia durante uma reimpressão.
struct CommentSink {
    pending: Vec<CommentTriv>,
    next: usize,
    /// `blank[l]` = a linha 1-based `l` da fonte é só whitespace. Serve para preservar UMA linha
    /// em branco entre statements de um bloco, como o `gofmt` (agrupamento intencional do autor);
    /// várias seguidas colapsam numa, e nunca há uma logo a seguir a `{` nem antes de `}`.
    blank: Vec<bool>,
    /// [`line_starts`] da fonte.
    starts: Vec<usize>,
    /// A fonte, para reemitir tal como está uma instrução com um comentário por dentro
    /// ([`stmt_verbatim`]).
    src: String,
}

thread_local! {
    static COMMENTS: RefCell<Option<CommentSink>> = const { RefCell::new(None) };
}

/// Offsets (bytes) onde cada linha começa — para converter um offset na sua linha.
fn line_starts(src: &str) -> Vec<usize> {
    let mut v = vec![0];
    for (i, b) in src.bytes().enumerate() {
        if b == b'\n' {
            v.push(i + 1);
        }
    }
    v
}

/// A linha 1-based do offset `off`.
fn line_of(starts: &[usize], off: usize) -> u32 {
    starts.partition_point(|&s| s <= off) as u32
}

/// Inicializa o sink de trivia a partir dos comentários (span, texto) do lexer.
fn comments_init(src: &str, comments: Vec<(ayize_lexer::Span, String)>) {
    let starts = line_starts(src);
    let pending = comments
        .into_iter()
        .map(|(span, text)| {
            let line = line_of(&starts, span.start);
            let ls = starts[(line as usize).saturating_sub(1)];
            let own_line = src[ls..span.start].trim().is_empty();
            CommentTriv { line, own_line, text, start: span.start }
        })
        .collect();
    let mut blank = vec![false];
    blank.extend(src.split('\n').map(|l| l.trim().is_empty()));
    COMMENTS.with(|c| *c.borrow_mut() = Some(CommentSink { pending, next: 0, blank, starts, src: src.to_string() }));
}

/// Limpa o sink no fim (o `thread_local` não deve vazar entre chamadas).
fn comments_clear() {
    COMMENTS.with(|c| *c.borrow_mut() = None);
}

/// Re-indenta um comentário (possivelmente multi-linha) ao `indent` corrente. Um comentário
/// de uma só linha passa intacto, com o `indent` à frente (byte-idêntico ao emit antigo).
/// Num bloco `/* … */` multi-linha, a 1.ª linha recebe o `indent` e cada continuação é
/// desalinhada do whitespace comum (o mínimo de espaços/tabs à esquerda das linhas não
/// vazias) e re-alinhada ao mesmo `indent` — senão as continuações ficavam na coluna
/// original da fonte. Linhas em branco do bloco ficam vazias (sem trailing whitespace).
fn reindent_comment(text: &str, indent: &str) -> String {
    if !text.contains('\n') {
        return format!("{indent}{text}");
    }
    let mut lines = text.split('\n');
    let first = lines.next().unwrap_or("");
    let rest: Vec<&str> = lines.collect();
    // O whitespace comum é ASCII (espaços/tabs), pelo que os índices em bytes coincidem
    // com os de caracteres — `l[common..]` nunca parte um char multi-byte.
    let common = rest
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    let mut out = String::with_capacity(text.len() + indent.len());
    out.push_str(indent);
    out.push_str(first);
    for l in rest {
        out.push('\n');
        if l.trim().is_empty() {
            continue; // linha em branco: sem indent nem trailing whitespace
        }
        out.push_str(indent);
        out.push_str(&l[common..]);
    }
    out
}

/// Uma instrução que o formatador escreve numa linha (um literal, uma chamada) mas que na fonte
/// ocupa várias e tem comentários lá dentro sai TAL COMO ESTÁ na fonte, re-indentada a `indent`; os
/// comentários de dentro consomem-se. Sem isto, juntar as linhas empurrava esses comentários para
/// depois da instrução, para um sítio que já não diz respeito ao que comentavam.
/// `None` quando não é o caso (sem sink, sem posição, ou sem comentários por dentro).
fn stmt_verbatim(s: &Spanned<Stmt>, indent: &str) -> Option<String> {
    COMMENTS.with(|c| {
        let mut guard = c.borrow_mut();
        let sink = guard.as_mut()?;
        let (start, end) = (s.span.start, s.span.end);
        if end <= start || end > sink.src.len() {
            return None;
        }
        let inside = |cm: &CommentTriv| cm.start >= start && cm.start < end;
        if !sink.pending.get(sink.next).is_some_and(inside) {
            return None;
        }
        let text = sink.src.get(start..end)?;
        if !text.contains('\n') {
            return None;
        }
        while sink.pending.get(sink.next).is_some_and(inside) {
            sink.next += 1;
        }
        // A indentação da primeira linha na fonte é a referência: as continuações guardam o que
        // tinham a mais do que ela.
        let ls = sink.starts[(line_of(&sink.starts, start) as usize).saturating_sub(1)];
        let base = &sink.src[ls..start];
        let base = &base[..base.len() - base.trim_start().len()];
        let mut lines = text.split('\n');
        let mut out = lines.next().unwrap_or("").trim_end().to_string();
        for l in lines {
            out.push('\n');
            if l.trim().is_empty() {
                continue;
            }
            out.push_str(indent);
            out.push_str(l.strip_prefix(base).unwrap_or(l.trim_start()).trim_end());
        }
        Some(out)
    })
}

/// A última linha de um statement (a primeira, se ele não tiver posição na fonte).
fn last_line(s: &Spanned<Stmt>) -> u32 {
    COMMENTS.with(|c| match c.borrow().as_ref() {
        Some(sink) if s.span.end > s.span.start => line_of(&sink.starts, s.span.end - 1),
        _ => s.line,
    })
}

/// `true` se a linha imediatamente antes de `line` (1-based) é uma linha em branco na fonte.
fn blank_before(line: u32) -> bool {
    COMMENTS.with(|c| {
        let guard = c.borrow();
        let Some(sink) = guard.as_ref() else { return false };
        line > 1 && sink.blank.get(line as usize - 1).copied().unwrap_or(false)
    })
}

/// Como [`comments_leading`], mas dentro de um bloco: um comentário que na fonte tinha uma linha
/// em branco antes dele mantém UMA (excepto o primeiro item do bloco, `*first`). Actualiza `first`.
fn comments_leading_spaced(before_line: u32, indent: &str, first: &mut bool) -> String {
    COMMENTS.with(|c| {
        let mut guard = c.borrow_mut();
        let Some(sink) = guard.as_mut() else { return String::new() };
        let mut out = String::new();
        while sink.next < sink.pending.len() && sink.pending[sink.next].line < before_line {
            let line = sink.pending[sink.next].line;
            let blank = line > 1 && sink.blank.get(line as usize - 1).copied().unwrap_or(false);
            if blank && !*first {
                out.push('\n');
            }
            out.push_str(&reindent_comment(&sink.pending[sink.next].text, indent));
            out.push('\n');
            sink.next += 1;
            *first = false;
        }
        out
    })
}

/// Emite e consome todos os comentários pendentes cuja linha `< before_line`, cada um na
/// sua própria linha, indentados por `indent` (blocos multi-linha re-indentados em todas as
/// linhas físicas). Devolve `""` se não houver sink/pendentes.
fn comments_leading(before_line: u32, indent: &str) -> String {
    COMMENTS.with(|c| {
        let mut guard = c.borrow_mut();
        let Some(sink) = guard.as_mut() else { return String::new() };
        let mut out = String::new();
        while sink.next < sink.pending.len() && sink.pending[sink.next].line < before_line {
            out.push_str(&reindent_comment(&sink.pending[sink.next].text, indent));
            out.push('\n');
            sink.next += 1;
        }
        out
    })
}

/// Se o próximo comentário pendente for de fim-de-linha na linha `code_line`, consome-o e
/// devolve `  {texto}` (dois espaços + comentário) para colar ao fim do código.
fn comments_trailing(code_line: u32) -> String {
    COMMENTS.with(|c| {
        let mut guard = c.borrow_mut();
        let Some(sink) = guard.as_mut() else { return String::new() };
        if sink.next < sink.pending.len() {
            let cm = &sink.pending[sink.next];
            if !cm.own_line && cm.line == code_line {
                let s = format!("  {}", cm.text);
                sink.next += 1;
                return s;
            }
        }
        String::new()
    })
}

/// Emite e consome TODOS os comentários que sobraram (cada um na sua linha, sem indent).
/// A rede de segurança que garante a propriedade (c): nenhum comentário se perde.
fn comments_flush_remaining() -> String {
    COMMENTS.with(|c| {
        let mut guard = c.borrow_mut();
        let Some(sink) = guard.as_mut() else { return String::new() };
        let mut out = String::new();
        while sink.next < sink.pending.len() {
            out.push_str(&sink.pending[sink.next].text);
            out.push('\n');
            sink.next += 1;
        }
        out
    })
}

/// A linha 1-based do início de um item de topo (o token do seu nome / span).
fn item_line(prog: &ayize_parser::ast::Program, starts: &[usize], item: &ItemRef) -> u32 {
    let off = match item {
        ItemRef::Import(i)     => prog.imports[*i].span.start,
        ItemRef::Function(i)   => prog.functions[*i].name_span.start,
        ItemRef::Type(i)       => prog.types[*i].name_span.start,
        ItemRef::Contract(i)   => prog.contracts[*i].name_span.start,
        ItemRef::Enum(i)       => prog.enums[*i].name_span.start,
        ItemRef::Struct(i)     => prog.structs[*i].name_span.start,
        ItemRef::Impl(i)       => prog.impl_blocks[*i].span.start,
        ItemRef::Model(i)      => prog.models[*i].name_span.start,
        ItemRef::Graph(i)      => prog.graphs[*i].name_span.start,
        ItemRef::Dataset(i)    => prog.datasets[*i].name_span.start,
        ItemRef::Checkpoint(i) => prog.checkpoints[*i].name_span.start,
        ItemRef::Const(i)      => prog.consts[*i].name_span.start,
    };
    line_of(starts, off)
}

/// Onde estão os membros de uma declaração e o seu `}` de fecho.
struct Layout<'a> {
    /// A linha do nome. Entre as `@anotações` e ela pode haver um `///`, que a linguagem só aceita aí.
    head: u32,
    spans: &'a [ayize_lexer::Span],
    /// (primeira, última) linha de cada membro.
    lines: Vec<(u32, u32)>,
    close: u32,
}

/// Imprime os membros de uma declaração, um por linha (ou mais, num método), com os seus comentários.
/// `body(i)` só é chamado na sua vez: o corpo de um método também consome comentários.
fn fmt_members(lay: &Layout, mut body: impl FnMut(usize) -> String) -> String {
    let mut out = String::new();
    for (i, &(first, last)) in lay.lines.iter().enumerate() {
        out.push_str(&comments_leading(first, IND));
        for (n, line) in body(i).lines().enumerate() {
            if n > 0 {
                out.push('\n');
            }
            if !line.is_empty() {
                out.push_str(IND);
                out.push_str(line);
            }
        }
        // `{ x: int, y: int } // nota`: o comentário é do último que está na linha.
        if lay.lines.get(i + 1).map_or(lay.close, |l| l.0) > last {
            out.push_str(&comments_trailing(last));
        }
        out.push('\n');
    }
    out.push_str(&comments_leading(lay.close, IND));
    out
}

/// Formata um único `import` (sem `\n` final; o join trata do espaçamento).
fn fmt_import(imp: &ayize_parser::ast::Import) -> String {
    if imp.module == imp.binding {
        format!("import {}", imp.module)
    } else {
        format!("import {} as {}", imp.module, imp.binding)
    }
}

/// Formata um programa-fonte. Erro se não parsear.
///
/// Os itens de topo são reemitidos pela **ordem de fonte** (`prog.item_order`), não
/// agrupados por categoria — reordenar declarações seria uma perda. Um `import` fica
/// colado ao seguinte (sem linha em branco); qualquer outro par de itens é separado
/// por uma linha em branco. Os statements de topo de um script ficam onde estavam, entre
/// as declarações, sem o wrapper `fn main() { ... }`. Os comentários
/// (trivia, `///` incluídos) são reanexados como leading/trailing — nenhum se perde (pilar: sem perdas).
///
/// Corre numa thread de stack larga (reserva virtual, como o `run`/`check` do driver):
/// o parser e a impressão são recursivos sobre a AST, e na stack da thread principal
/// um ficheiro com aninhamento fundo abortava o processo (`fmt` com 10k `[`). O
/// parser limita o aninhamento (`MAX_NESTING`) e esta stack cobre esse limite.
pub fn format_program(src: &str) -> Result<String, String> {
    let s = src.to_string();
    std::thread::Builder::new()
        .stack_size(FMT_STACK)
        .spawn(move || format_program_inner(&s))
        .map_err(|e| format!("cannot start the formatter thread: {e}"))?
        .join()
        .unwrap_or_else(|_| {
            Err("[E0500] internal formatter error (this is a bug; please report)".to_string())
        })
}

/// Stack do formatter (virtual; o custo real é o que a recursão usar).
const FMT_STACK: usize = 256 * 1024 * 1024;

fn format_program_inner(src: &str) -> Result<String, String> {
    let (toks, mut comments) =
        ayize_lexer::tokenize_with_comments(src).map_err(|e| format!("lexing error: {e:?}"))?;
    let parse = |toks| {
        // `with_src`: os statements ficam anotados com a sua linha — necessário para
        // ancorar os comentários (leading/trailing) por linha.
        Parser::new(toks).with_src(src).keep_spelling(src).parse_script().map_err(|e| format!("parsing error: {e:?}"))
    };
    // Os `///` seguem pelo caminho dos outros comentários. PORQUÊ: a AST só guarda os das declarações,
    // e os restantes (antes de um statement, num campo, no fim de um bloco) apagavam-se do ficheiro.
    // Primeiro parseia-se com eles: um `///` onde a linguagem não o aceita continua a ser um erro.
    let is_doc = |(t, _): &(Token, _)| matches!(t, Token::DocComment(_));
    let prog = if toks.iter().any(is_doc) {
        parse(toks.clone())?;
        let (docs, code): (Vec<_>, Vec<_>) = toks.into_iter().partition(is_doc);
        comments.extend(docs.into_iter().filter_map(|(t, span)| match t {
            Token::DocComment(s) => Some((span, format!("/// {s}").trim_end().to_string())),
            _ => None,
        }));
        comments.sort_by_key(|(span, _)| span.start);
        parse(code)?
    } else {
        parse(toks)?
    };

    comments_init(src, comments);
    let starts = line_starts(src);

    // Itens e grupos de statements soltos, pela ordem de fonte. PORQUÊ não juntar os statements no fim:
    // os comentários saem por ordem, e o de um `let` colava-se à função que vem depois dele.
    let loose: &[Spanned<Stmt>] = if prog.synthetic_main {
        prog.functions.iter().find(|f| f.name == "main").map_or(&[], |f| &f.body.stmts)
    } else {
        &prog.loose_stmts
    };
    let mut loose = loose.iter().peekable();

    // (texto, é_import?) por peça. O texto já inclui os comentários *leading* (na linha própria,
    // antes do item) — assim a linha em branco separadora fica antes do bloco de comentário, não
    // entre ele e o item.
    // O segundo campo junta itens seguidos do mesmo grupo sem linha em branco: 1 são os
    // `import`, 2 os `const`; 0 é o resto, sempre separado.
    let mut pieces: Vec<(String, u8)> = Vec::with_capacity(prog.item_order.len() + 1);
    let mut group = |until: usize, pieces: &mut Vec<(String, u8)>| {
        let mut stmts = Vec::new();
        while let Some(s) = loose.next_if(|s| s.span.start < until) {
            stmts.push(s.clone());
        }
        if !stmts.is_empty() {
            pieces.push((fmt_block(&Block::new(stmts, 0), 0).trim_end_matches('\n').to_string(), 0));
        }
    };
    if let Some(at) = &prog.file_pure {
        let line = line_of(&starts, at.start);
        let leading = comments_leading(line, "");
        pieces.push((format!("{leading}@file:pure{}", comments_trailing(line)), 0));
    }
    for (item, layout) in prog.item_order.iter().zip(&prog.item_layout) {
        group(layout.span.start, &mut pieces);
        let leading = comments_leading(line_of(&starts, layout.span.start), "");
        let lines = |s: &ayize_lexer::Span| (line_of(&starts, s.start), line_of(&starts, s.end.saturating_sub(1)));
        let close = lines(&layout.span).1;
        let lay = Layout {
            head: item_line(&prog, &starts, item),
            spans: &layout.members,
            lines: layout.members.iter().map(lines).collect(),
            close,
        };
        let (body, is_import) = match item {
            ItemRef::Import(i)     => (fmt_import(&prog.imports[*i]), 1),
            ItemRef::Const(i)      => (fmt_const(&prog.consts[*i]), 2),
            ItemRef::Function(i)   => (fmt_top_function(&prog.functions[*i], &lay), 0),
            ItemRef::Type(i)       => (fmt_type_decl(&prog.types[*i], &lay), 0),
            ItemRef::Contract(i)   => (fmt_contract(&prog.contracts[*i], &lay), 0),
            ItemRef::Enum(i)       => (fmt_enum_decl(&prog.enums[*i], &lay), 0),
            ItemRef::Struct(i)     => (fmt_struct_decl(&prog.structs[*i], &lay), 0),
            ItemRef::Impl(i)       => (fmt_impl_block(&prog.impl_blocks[*i], &lay), 0),
            ItemRef::Model(i)      => (fmt_model_decl(&prog.models[*i], &lay), 0),
            ItemRef::Graph(i)      => (fmt_graph_decl(&prog.graphs[*i], &lay), 0),
            ItemRef::Dataset(i)    => (fmt_dataset_decl(&prog.datasets[*i], &lay), 0),
            ItemRef::Checkpoint(i) => (fmt_checkpoint_decl(&prog.checkpoints[*i], &lay), 0),
        };
        // Comentário de fim-de-linha: cola-se à última linha do item (o `}` de fecho, ou o próprio
        // `import`), em vez de migrar para o item seguinte.
        let trailing = comments_trailing(close);
        pieces.push((format!("{leading}{body}{trailing}"), is_import));
    }
    group(usize::MAX, &mut pieces);

    let mut out = String::new();
    for (i, (text, is_import)) in pieces.iter().enumerate() {
        if i > 0 {
            // Imports consecutivos coleados; caso contrário, uma linha em branco.
            if *is_import != 0 && pieces[i - 1].1 == *is_import {
                out.push('\n');
            } else {
                out.push_str("\n\n");
            }
        }
        out.push_str(text);
    }
    // Rede de segurança: qualquer comentário ainda por emitir (ex.: no fim do último
    // bloco, ou num ficheiro só de comentários) é despejado aqui — nenhum se perde.
    let remaining = comments_flush_remaining();
    comments_clear();
    if !remaining.is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(remaining.trim_end_matches('\n'));
    }
    out.push('\n');
    Ok(out)
}

// ── v0.3 formatters ──────────────────────────────────────────────────────────

/// `<T, U: A + B>` (vazio se a declaração não for genérica).
fn fmt_type_params(tps: &[ayize_parser::ast::TypeParam]) -> String {
    if tps.is_empty() {
        return String::new();
    }
    let items: Vec<String> = tps
        .iter()
        .map(|t| if t.bounds.is_empty() { t.name.clone() } else { format!("{}: {}", t.name, t.bounds.join(" + ")) })
        .collect();
    format!("<{}>", items.join(", "))
}

fn fmt_field(f: &Field) -> String {
    match &f.ty {
        Some(ty) => format!("{}: {}", f.name, fmt_type(ty)),
        None => f.name.clone(),
    }
}

fn fmt_struct_decl(s: &StructDecl, lay: &Layout) -> String {
    let mut out = String::new();
    for ann in &s.annotations { out.push_str(&format!("@{ann}\n")); }
    out.push_str(&comments_leading(lay.head, ""));
    out.push_str(&format!("struct {}{} {{\n", s.name, fmt_type_params(&s.type_params)));
    out.push_str(&fmt_members(lay, |i| fmt_field(&s.fields[i])));
    out.push('}');
    out
}

fn fmt_impl_block(b: &ImplBlock, lay: &Layout) -> String {
    let mut out = String::new();
    match &b.contract {
        Some(c) => out.push_str(&format!("impl {} for {}{} {{\n", c, b.for_type, fmt_type_params(&b.type_params))),
        None    => out.push_str(&format!("impl {}{} {{\n", b.for_type, fmt_type_params(&b.type_params))),
    }
    out.push_str(&fmt_members(lay, |i| {
        // As anotações de propriedade fazem parte do método: sem elas, o `fmt`
        // transformaria um getter num método normal (perda silenciosa de semântica).
        // Ordem canónica: `/// doc`, depois `@property`/`@setter`, depois o `fn`.
        let ann = match b.kind(i) {
            MethodKind::Getter => "@property\n",
            MethodKind::Setter => "@setter\n",
            MethodKind::Plain => "",
        };
        // `@pure` vem primeiro: `fmt_function` só a põe junto do `fn`.
        let m = &b.methods[i];
        format!("{}{ann}{}", pure_ann(m.pure), fmt_function(m))
    }));
    out.push('}');
    out
}

fn fmt_model_decl(m: &ModelDecl, lay: &Layout) -> String {
    let mut out = String::new();
    for ann in &m.annotations { out.push_str(&format!("@{ann}\n")); }
    out.push_str(&comments_leading(lay.head, ""));
    out.push_str(&format!("model {} {{\n", m.name));
    out.push_str(&fmt_members(lay, |i| {
        let (k, v) = &m.fields[i];
        format!("{k}: {}", fmt_expr(v, 0))
    }));
    out.push('}');
    out
}

fn fmt_graph_decl(g: &GraphDecl, lay: &Layout) -> String {
    let mut out = String::new();
    out.push_str(&format!("graph {} {{\n{}{IND}", g.name, comments_leading(lay.close, IND)));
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

fn fmt_dataset_decl(d: &DatasetDecl, lay: &Layout) -> String {
    let mut out = String::new();
    for ann in &d.annotations { out.push_str(&format!("@{ann}\n")); }
    out.push_str(&comments_leading(lay.head, ""));
    out.push_str(&format!("dataset {} {{\n", d.name));
    out.push_str(&fmt_members(lay, |i| {
        let (k, v) = &d.fields[i];
        format!("{k}: {}", fmt_expr(v, 0))
    }));
    out.push('}');
    out
}

fn fmt_checkpoint_decl(c: &CheckpointDecl, lay: &Layout) -> String {
    let mut out = String::new();
    out.push_str(&format!("checkpoint {} {{\n", c.name));
    out.push_str(&fmt_members(lay, |i| {
        let (k, v) = &c.fields[i];
        format!("{k}: {}", fmt_expr(v, 0))
    }));
    out.push('}');
    out
}

/// Formata `const NOME: Tipo = valor`.
fn fmt_const(c: &ayize_parser::ast::ConstDecl) -> String {
    let ty = c.ty.as_ref().map(|t| format!(": {}", fmt_type(t))).unwrap_or_default();
    format!("const {}{ty} = {}", c.name, fmt_expr(&c.value, 0))
}

/// Formata `enum Nome { Variante, Variante(Tipo, ...), ... }`.
fn fmt_enum_decl(e: &EnumDecl, lay: &Layout) -> String {
    let mut s = String::new();
    s.push_str(&format!("enum {}{} {{\n", e.name, fmt_type_params(&e.type_params)));
    s.push_str(&fmt_members(lay, |i| {
        let v = &e.variants[i];
        if v.fields.is_empty() {
            return v.name.clone();
        }
        let fs: Vec<String> = v.fields.iter().map(fmt_type).collect();
        format!("{}({})", v.name, fs.join(", "))
    }));
    s.push('}');
    s
}

/// Formata `contract Nome { fn metodo(self, ...) -> Ret ... }` (assinaturas).
fn fmt_contract(c: &Contract, lay: &Layout) -> String {
    let mut s = String::new();
    s.push_str(&format!("contract {} {{\n", c.name));
    s.push_str(&fmt_members(lay, |i| fmt_method_sig(&c.methods[i])));
    s.push('}');
    s
}

fn fmt_method_sig(m: &MethodSig) -> String {
    let params: Vec<String> = m
        .params
        .iter()
        .map(|p| match &p.ty {
            Some(t) => format!("{}: {}", p.name, fmt_type(t)),
            None => p.name.to_string(),
        })
        .collect();
    let ret = match &m.ret {
        Some(t) => format!(" -> {}", fmt_type(t)),
        None => String::new(),
    };
    format!("{}fn {}({}){ret}", pure_ann(m.pure), m.name, params.join(", "))
}

/// `@pure`, numa linha antes da função.
fn pure_ann(pure: bool) -> &'static str {
    if pure { "@pure\n" } else { "" }
}

/// Formata uma declaração `type Nome { campos... métodos... }`.
fn fmt_type_decl(t: &TypeDecl, lay: &Layout) -> String {
    let mut s = String::new();
    let impls = if t.implements.is_empty() {
        String::new()
    } else {
        format!(" : {}", t.implements.join(", "))
    };
    s.push_str(&format!("type {}{impls} {{\n", t.name));
    // Campos e métodos vêm misturados na fonte: o membro é o método cujo nome está lá dentro.
    let (mut fields, mut methods) = (t.fields.iter(), t.methods.iter().peekable());
    s.push_str(&fmt_members(lay, |i| match methods.next_if(|m| lay.spans[i].contains(&m.name_span.start)) {
        Some(m) => format!("{}{}", pure_ann(m.pure), fmt_function(m)),
        None => fields.next().map(fmt_field).unwrap_or_default(),
    }));
    s.push('}');
    s
}

/// Formata os statements de um bloco em linha (para `if`/`match`-expressão).
fn fmt_block_inline(b: &Block) -> String {
    b.iter().map(|s| fmt_stmt(&s.node, 0)).collect::<Vec<_>>().join("\n")
}

/// Uma função de topo: entre o `@pure` e ela pode haver um `///`.
fn fmt_top_function(f: &Function, lay: &Layout) -> String {
    if !f.pure && f.annotations.is_empty() {
        return fmt_function(f);
    }
    let others: String = f.annotations.iter().map(|a| format!("@{a}\n")).collect();
    format!("{}{others}{}{}", pure_ann(f.pure), comments_leading(lay.head, ""), fmt_function(f))
}

fn fmt_function(f: &Function) -> String {
    let params: Vec<_> = f.params.iter().map(|p| (p.name, p.ty.as_ref())).collect();
    fmt_named_fn(&f.name, &f.type_params, &params, f.ret.as_ref(), &f.body, 0)
}

/// Uma `fn` com nome, de topo ou local.
fn fmt_named_fn(
    name: &str,
    type_params: &[ayize_parser::ast::TypeParam],
    params: &[(ayize_parser::name::Name, Option<&Type>)],
    ret: Option<&Type>,
    body: &Block,
    depth: usize,
) -> String {
    let params: Vec<String> = params
        .iter()
        .map(|(p, ty)| match ty {
            Some(t) => format!("{}: {}", param_name(p, body), fmt_type(t)),
            None => param_name(p, body),
        })
        .collect();
    let ret = ret.map_or(String::new(), |r| format!(" -> {}", fmt_type(r)));
    let head = format!("fn {name}{}({}){ret}", fmt_type_params(type_params), params.join(", "));
    match body.last().map(|s| &s.node) {
        // Escrita com `=>`: só esses corpos não têm a linha do `}`.
        Some(Stmt::Return(Some(e))) if body.close_line == 0 => format!("{head} => {}", fmt_expr(e, 0)),
        _ => format!("{head} {{\n{}{}}}", fmt_block(body, depth + 1), IND.repeat(depth)),
    }
}

fn fmt_block(b: &Block, depth: usize) -> String {
    let mut out = String::new();
    let indent = IND.repeat(depth);
    // `first`: ainda nada emitido neste bloco — nunca uma linha em branco logo a seguir a `{`.
    let mut first = true;
    // O `let` que desfaz um parâmetro escreve-se na assinatura.
    for stmt in b.iter().filter(|s| !ayize_parser::pattern::is_opening(&s.node)) {
        // Comentários de linha própria entre o statement anterior e este.
        out.push_str(&comments_leading_spaced(stmt.line, &indent, &mut first));
        // Uma linha em branco na fonte antes do statement (agrupamento do autor) é mantida —
        // antes o fmt apagava-as todas e colava o bloco inteiro.
        if !first && stmt.line > 0 && blank_before(stmt.line) {
            out.push('\n');
        }
        first = false;
        out.push_str(&indent);
        let text = match &stmt.node {
            Stmt::Return(Some(e)) if b.tail && b.last().is_some_and(|l| std::ptr::eq(l, stmt)) => fmt_expr(e, 0),
            s => fmt_stmt(s, depth),
        };
        let verbatim = if text.contains('\n') { None } else { stmt_verbatim(stmt, &indent) };
        out.push_str(verbatim.as_deref().unwrap_or(&text));
        // Comentário de fim-de-linha na mesma linha do statement. Em `fn f() { return 1 } // nota`
        // está depois do `}`: fica para quem o fecha.
        let last = last_line(stmt);
        if last != b.close_line {
            out.push_str(&comments_trailing(stmt.line));
            out.push_str(&comments_trailing(last)); // `} // nota` de um `if` com várias linhas
        }
        out.push('\n');
    }
    // Trivia da CAUDA do bloco: os comentários entre o último statement e o `}`
    // (linha < a linha do `}`) pertencem ao ESCOPO deste bloco, não ao construto
    // seguinte. Emiti-los aqui, indentados ao nível dos statements e antes de o
    // chamador escrever o `}`, ancora-os ao bloco (pilar: sem perdas E sem migração).
    // `close_line == 0` (bloco sem chavetas: braço `=>`, `else if`) não dispara.
    out.push_str(&comments_leading_spaced(b.close_line, &indent, &mut first));
    out
}

/// Um parâmetro ou variável de `for`: o nome, ou o padrão com que o corpo o desfaz.
fn param_name(name: &str, body: &Block) -> String {
    ayize_parser::pattern::opened(name, body).map_or_else(|| name.to_string(), |p| p.to_string())
}

/// O padrão e a guarda de um braço.
fn fmt_arm_head(arm: &ayize_parser::ast::MatchArm) -> String {
    match &arm.guard {
        Some(g) => format!("{} if {}", arm.pattern, fmt_expr(g, 0)),
        None => arm.pattern.to_string(),
    }
}

fn fmt_stmt(s: &Stmt, depth: usize) -> String {
    match s {
        Stmt::Let { name, value: Expr::Lambda { params, types, body, def: Some(def) }, .. } => {
            let ty = |i: usize| types.as_ref().and_then(|t| t.params[i].as_ref());
            let params: Vec<_> = params.iter().enumerate().map(|(i, p)| (*p, ty(i))).collect();
            let ret = types.as_ref().and_then(|t| t.ret.as_ref());
            let f = fmt_named_fn(name, &def.type_params, &params, ret, body, depth);
            if def.pure { format!("@pure\n{}{f}", IND.repeat(depth)) } else { f }
        }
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
        Stmt::LetPat { pattern, ty, value } => {
            let t = ty.as_ref().map_or(String::new(), |t| format!(": {}", fmt_type(t)));
            format!("let {pattern}{t} = {}", fmt_expr(value, 0))
        }
        Stmt::Assign { name, value } => format!("{name} = {}", fmt_expr(value, 0)),
        Stmt::SetField {
            object,
            field,
            value,
        } => {
            format!("{}.{field} = {}", fmt_expr(object, 19), fmt_expr(value, 0))
        }
        Stmt::SetIndex { base, index, value } => {
            format!("{}[{}] = {}", fmt_expr(base, 19), fmt_expr(index, 0), fmt_expr(value, 0))
        }
        // `alvo op= valor` — impresso como foi escrito (`+=`, `-=`, …), sem re-desugarar.
        Stmt::CompoundAssign { target, op, value } => {
            format!("{} {}= {}", fmt_expr(target, 0), op_sym(op), fmt_expr(value, 0))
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
                fmt_head(cond, 0),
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
                fmt_head(expr, 0),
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
                param_name(&vars[0], body)
            } else {
                format!("({})", vars.join(", "))
            };
            format!(
                "for {pat} in {} {{\n{}{}}}",
                fmt_head(iter, 0),
                fmt_block(body, depth + 1),
                IND.repeat(depth)
            )
        }
        Stmt::While { cond, body } => format!(
            "while {} {{\n{}{}}}",
            fmt_head(cond, 0),
            fmt_block(body, depth + 1),
            IND.repeat(depth)
        ),
        Stmt::Loop { body } => format!(
            "loop {{\n{}{}}}",
            fmt_block(body, depth + 1),
            IND.repeat(depth)
        ),
        Stmt::Match { scrutinee, arms } => {
            let mut s = format!("match {} {{\n", fmt_head(scrutinee, 0));
            let arm_indent = IND.repeat(depth + 1);
            for arm in arms {
                // Comentários entre braços (ou antes do 1º) vivem ao NÍVEL do braço,
                // não dentro do corpo do braço seguinte. A fronteira é a linha de
                // arranque do braço: o seu 1º statement (ou o `}` do corpo, se vazio).
                let arm_line = arm.body.first().map_or(arm.body.close_line, |s0| s0.line);
                s.push_str(&comments_leading(arm_line, &arm_indent));
                s.push_str(&arm_indent);
                s.push_str(&format!("{} => {{\n", fmt_arm_head(arm)));
                s.push_str(&fmt_block(&arm.body, depth + 2));
                s.push_str(&arm_indent);
                s.push_str("}\n");
            }
            s.push_str(&IND.repeat(depth));
            s.push('}');
            s
        }
        Stmt::Select { cases, default } => {
            let mut s = String::from("select {\n");
            let case_indent = IND.repeat(depth + 1);
            for c in cases {
                // Comentários entre casos vivem ao nível do `select` (ver Match).
                let case_line = c.body.first().map_or(c.body.close_line, |s0| s0.line);
                s.push_str(&comments_leading(case_line, &case_indent));
                s.push_str(&case_indent);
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
                let def_line = b.first().map_or(b.close_line, |s0| s0.line);
                s.push_str(&comments_leading(def_line, &case_indent));
                s.push_str(&case_indent);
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
        Type::Applied(n, args) => {
            format!("{n}<{}>", args.iter().map(fmt_type).collect::<Vec<_>>().join(", "))
        }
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
        Type::Tuple(ts) => format!("({})", ts.iter().map(fmt_type).collect::<Vec<_>>().join(", ")),
        Type::Func(ps, r) => {
            let params = ps.iter().map(fmt_type).collect::<Vec<_>>().join(", ");
            match r {
                Some(r) => format!("fn({params}) -> {}", fmt_type(r)),
                None => format!("fn({params})"),
            }
        }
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
/// Envolve em parêntesis um prefixo (`<-`, `spawn go`) num contexto que liga mais forte do que ele.
fn paren_prefix(inner: String, min_bp: u8) -> String {
    const PREFIX_BP: u8 = 14; // como `UNARY_BP`: acima de `+`/comparações, abaixo de `*` e pós-fixos
    if PREFIX_BP < min_bp {
        format!("({inner})")
    } else {
        inner
    }
}

/// Envolve em parêntesis um `infer m on x` que seja operando: a entrada vai até ao fim da expressão, e sem
/// eles `(infer m on x) == y` virava `infer m on (x == y)`.
fn paren_greedy(inner: String, min_bp: u8) -> String {
    if min_bp > 0 {
        format!("({inner})")
    } else {
        inner
    }
}

fn op_bp(op: &BinOp) -> u8 {
    use BinOp::*;
    match op {
        Pipe => 1,
        Or => 3,
        And => 5,
        Eq | Ne | Lt | Gt | Le | Ge | In => 7,
        BitOr => 8,
        BitXor => 9,
        BitAnd => 10,
        Shl | Shr => 11,
        Add | Sub => 13,
        Mul | Div | Mod | MatMul => 15,
        Pow => 17,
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
        In => "in",
        BitAnd => "&",
        BitOr => "|",
        BitXor => "^",
        Shl => "<<",
        Shr => ">>",
    }
}


/// A expressão antes do `{` de um `if`, `while`, `for`, `match` ou `train`. Aí `P {` abre o bloco: um literal de
/// struct que não esteja já dentro de `()`, `[]` ou `{}` precisa de parênteses.
fn fmt_head(e: &Expr, min_bp: u8) -> String {
    let mut e = e.clone();
    guard_literals(&mut e);
    fmt_expr(&e, min_bp)
}

fn guard_literals(e: &mut Expr) {
    match e {
        Expr::StructLit { .. } => {
            let text = format!("({})", fmt_expr(e, 0));
            *e = Expr::Spelled(text, Box::new(Expr::Nil));
        }
        Expr::Binary { left: a, right: b, .. }
        | Expr::Range { start: a, end: b, .. }
        | Expr::Infer { model: a, input: b, .. }
        | Expr::Embed { model: a, input: b } => {
            guard_literals(a);
            guard_literals(b);
        }
        Expr::Unary { expr: x, .. }
        | Expr::Try { expr: x }
        | Expr::Call { callee: x, .. }
        | Expr::Index { base: x, .. }
        | Expr::Slice { base: x, .. }
        | Expr::MultiIndex { base: x, .. }
        | Expr::Field { base: x, .. }
        | Expr::Recv(x)
        | Expr::Go(x)
        | Expr::Spawn(x) => guard_literals(x),
        _ => {}
    }
}

fn fmt_expr(e: &Expr, min_bp: u8) -> String {
    match e {
        Expr::Int(n) => n.to_string(),
        Expr::Big(n) => n.to_string(),
        Expr::Spelled(text, _) => text.clone(),
        // Como foi escrito: num `decimal`, `1.10` não é `1.1`, e há algarismos que um `f64` não guarda.
        Expr::Float(x) => x.text.to_string(),
        Expr::Str(s) => format!("\"{}\"", escape(s)),
        Expr::Bytes(b) => format!("b\"{}\"", ayize_parser::ast::escape_bytes(b)),
        Expr::Interp(parts) => {
            use ayize_parser::ast::InterpPart;
            let mut out = String::from("\"");
            for part in parts {
                match part {
                    InterpPart::Text(t) => out.push_str(&escape(t)),
                    InterpPart::Expr(e, spec) => {
                        out.push_str("${");
                        out.push_str(&fmt_expr(e, 0));
                        if let Some(f) = spec {
                            out.push(':');
                            out.push_str(&f.raw);
                        }
                        out.push('}');
                    }
                }
            }
            out.push('"');
            out
        }
        Expr::Bool(b) => b.to_string(),
        Expr::Nil => "nil".to_string(),
        Expr::Ident(n, _) => n.to_string(),
        Expr::Unary { op, expr } => {
            let s = match op {
                UnOp::Neg => "-",
                UnOp::Not => "!",
                UnOp::BitNot => "~",
            };
            // O unário liga mais forte que `+`/`-`/comparações (bp 13-, na escala do
            // formatter) mas mais fraco que `*`/`@`/`**` e que os pós-fixos (call/index/
            // field/`?`, min_bp 19). Se aparecer num contexto que exige mais força do
            // que a sua, precisa de parêntesis — senão `(-x).f()` viraria `-x.f()`
            // (que reparsearia como `-(x.f())`, mudando a associatividade).
            const UNARY_BP: u8 = 14;
            let inner = format!("{s}{}", fmt_expr(expr, 18));
            if UNARY_BP < min_bp {
                format!("({inner})")
            } else {
                inner
            }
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
            // `(fn(x) => x)(1)`: sem os parênteses, a chamada passava para o corpo.
            let f = match callee.as_ref() {
                Expr::Lambda { .. } | Expr::If { .. } | Expr::Match { .. } => format!("({})", fmt_expr(callee, 0)),
                c => fmt_expr(c, 19),
            };
            format!("{f}({})", a.join(", "))
        }
        Expr::Lambda { params, types, body, .. } => {
            let ps: Vec<String> = params
                .iter()
                .enumerate()
                .map(|(i, p)| match types.as_ref().and_then(|t| t.params[i].as_ref()) {
                    Some(t) => format!("{}: {}", param_name(p, body), fmt_type(t)),
                    None => param_name(p, body),
                })
                .collect();
            let ps = ps.join(", ");
            let ret = types.as_ref().and_then(|t| t.ret.as_ref()).map_or(String::new(), |t| format!(" -> {}", fmt_type(t)));
            // corpo = um único `return e` → forma concisa `fn(p) => e`.
            let written: Vec<_> = body.iter().filter(|s| !ayize_parser::pattern::is_opening(&s.node)).collect();
            match written.as_slice() {
                [Spanned { node: Stmt::Return(Some(e)), .. }] if !body.tail => format!("fn({ps}){ret} => {}", fmt_expr(e, 0)),
                _ => format!("fn({ps}){ret} {{\n{}}}", fmt_block(body, 1)),
            }
        }
        Expr::Index { base, index } => format!("{}[{}]", fmt_expr(base, 19), fmt_expr(index, 0)),
        Expr::Slice { base, start, end, inclusive } => {
            let op = if *inclusive { "..=" } else { ".." };
            let side = |e: &Option<Box<Expr>>| e.as_ref().map_or(String::new(), |e| fmt_expr(e, 4));
            format!("{}[{}{op}{}]", fmt_expr(base, 19), side(start), side(end))
        }
        Expr::MultiIndex { base, items } => {
            let side = |e: &Option<Box<Expr>>| e.as_ref().map_or(String::new(), |e| fmt_expr(e, 4));
            let parts: Vec<String> = items
                .iter()
                .map(|it| match it {
                    ayize_parser::ast::Subscript::At(e) => fmt_expr(e, 0),
                    ayize_parser::ast::Subscript::Span { start, end, inclusive } => {
                        format!("{}{}{}", side(start), if *inclusive { "..=" } else { ".." }, side(end))
                    }
                })
                .collect();
            format!("{}[{}]", fmt_expr(base, 19), parts.join(", "))
        }
        Expr::List(items) => {
            let parts: Vec<String> = items.iter().map(|e| fmt_expr(e, 0)).collect();
            format!("[{}]", parts.join(", "))
        }
        Expr::SetLit(items) => {
            let parts: Vec<String> = items.iter().map(|e| fmt_expr(e, 0)).collect();
            format!("set{{{}}}", parts.join(", "))
        }
        Expr::ListComp { map, expr, pattern, iter, cond } => {
            let (open, item, close) = match expr.as_ref() {
                Expr::Tuple(kv) if *map && kv.len() == 2 => {
                    ("{", format!("{}: {}", fmt_expr(&kv[0], 0), fmt_expr(&kv[1], 0)), "}")
                }
                e => ("[", fmt_expr(e, 0), "]"),
            };
            let cond = cond.as_ref().map_or(String::new(), |c| format!(" if {}", fmt_expr(c, 0)));
            format!("{open}{item} for {pattern} in {}{cond}{close}", fmt_expr(iter, 0))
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
        Expr::Field { base, name } => format!("{}.{name}", fmt_expr(base, 19)),
        Expr::Try { expr } => format!("{}?", fmt_expr(expr, 19)),
        // `<- x`/`spawn go x` são prefixos cujo operando o parser lê com bp 13 (nível de `*`/`@`,
        // = 15 na escala do formatter). Como o unário, ficam ABAIXO de `*` e dos pós-fixos: se
        // aparecerem num contexto mais forte, precisam de parêntesis — senão `(<- c)[0]` virava
        // `<- c[0]` (= `<- (c[0])`) e `(<- c) * 2` virava `<- c * 2` (auditoria 2026-12).
        Expr::Recv(e) => paren_prefix(format!("<- {}", fmt_expr(e, 17)), min_bp),
        Expr::Go(e) => paren_prefix(format!("spawn go {}", fmt_expr(e, 17)), min_bp),
        Expr::Spawn(e) => paren_prefix(format!("spawn {}", fmt_expr(e, 17)), min_bp),
        Expr::Train { model, config, old_word, .. } => {
            let kw = if *old_word { "finetune" } else { "train" };
            let fields: Vec<String> = config.iter()
                .map(|(k, v)| format!("    {}: {}", k.name, fmt_expr(v, 0)))
                .collect();
            format!("{kw} {} {{\n{}\n}}", fmt_head(model, 18), fields.join(",\n"))
        }
        Expr::Infer { model, input, .. } => {
            paren_greedy(format!("infer {} on {}", fmt_expr(model, 18), fmt_expr(input, 0)), min_bp)
        }
        Expr::Embed { model, input } => {
            paren_greedy(format!("embed {} on {}", fmt_expr(model, 18), fmt_expr(input, 0)), min_bp)
        }
        Expr::MakeChan(cap) => match cap {
            Some(c) => format!("chan({})", fmt_expr(c, 0)),
            None => "chan()".to_string(),
        },
        Expr::If { cond, then_block, else_block } => {
            let mut s = format!("if {} {{ {} }}", fmt_head(cond, 0), fmt_block_inline(then_block));
            if let Some(eb) = else_block {
                s.push_str(&format!(" else {{ {} }}", fmt_block_inline(eb)));
            }
            s
        }
        Expr::Match { scrutinee, arms } => {
            let parts: Vec<String> = arms
                .iter()
                .map(|a| format!("{} => {{ {} }}", fmt_arm_head(a), fmt_block_inline(&a.body)))
                .collect();
            format!("match {} {{ {} }}", fmt_head(scrutinee, 0), parts.join(", "))
        }
        Expr::StructLit { name, base, fields } => {
            let base = base.iter().map(|b| format!("..{}", fmt_expr(b, 0)));
            let parts: Vec<String> =
                base.chain(fields.iter().map(|(k, v)| format!("{k}: {}", fmt_expr(v, 0)))).collect();
            format!("{name} {{ {} }}", parts.join(", "))
        }
    }
}

// ── Harness de propriedades do formatter (pilar: SEM PERDAS) ──────────────────
//
// Três invariantes que um formatter lossless deve honrar, verificadas contra todo o
// corpus de conformância (`conformance/*.az`) — a fonte de verdade executável:
//
//   (a) parse(fmt(src)) ≡ parse(src)   — reimprimir não muda a AST (spans normalizados).
//   (b) fmt(fmt(src)) == fmt(src)       — idempotência (ponto fixo).
//   (c) todo o comentário de `src` aparece em fmt(src) — nenhum comentário perdido.
//
// Enquanto uma propriedade não estiver satisfeita, o teste correspondente é `#[ignore]`
// com uma nota: o harness DOCUMENTA a dívida sem partir a CI. À medida que cada etapa
// do plano lossless aterra, a propriedade passa a *gating* (remove-se o `#[ignore]`).
#[cfg(test)]
mod lossless_props {
    use super::format_program;
    use ayize_parser::Parser;
    use std::path::PathBuf;

    /// O directório `conformance/` (corpus de verdade), relativo ao manifesto da crate.
    fn conformance_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../conformance")
    }

    /// Todos os `conformance/*.az`, ordenados (determinismo).
    fn conformance_sources() -> Vec<(String, String)> {
        let dir = conformance_dir();
        let mut cases: Vec<PathBuf> = std::fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("conformance dir {}: {e}", dir.display()))
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "az"))
            .collect();
        cases.sort();
        cases
            .into_iter()
            .map(|p| {
                let src = std::fs::read_to_string(&p)
                    .unwrap_or_else(|e| panic!("ler {}: {e}", p.display()));
                (p.file_name().unwrap().to_string_lossy().into_owned(), src)
            })
            .collect()
    }

    /// A AST de um script, com os spans/linhas normalizados (irrelevantes para a
    /// equivalência estrutural). Devolve o `Debug` normalizado ou `Err` de parse.
    fn structural_ast(src: &str) -> Result<String, String> {
        let toks = ayize_lexer::tokenize(src).map_err(|e| format!("lex: {e:?}"))?;
        let prog = Parser::new(toks)
            .parse_script()
            .map_err(|e| format!("parse: {e:?}"))?;
        Ok(normalize_spans(&format!("{prog:#?}")))
    }

    /// Zera todos os spans (`N..M` → `0..0`) e linhas (`line: N` → `line: 0`) no
    /// `Debug` de uma AST, para comparar SÓ a estrutura. Feito sobre `char`s (UTF-8
    /// seguro — strings de conformância têm acentos). Ranges de `Expr::Range` imprimem
    /// com nomes de campo (`start`/`end`), logo o padrão `dígitos..dígitos` só casa
    /// com `Span`s reais.
    fn normalize_spans(dbg: &str) -> String {
        let chars: Vec<char> = dbg.chars().collect();
        let mut out = String::with_capacity(dbg.len());
        let mut i = 0;
        while i < chars.len() {
            if chars[i].is_ascii_digit() {
                let start = i;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                // `dígitos..dígitos` → span → `0..0`
                if i + 2 < chars.len() && chars[i] == '.' && chars[i + 1] == '.' && chars[i + 2].is_ascii_digit() {
                    i += 2;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                    out.push_str("0..0");
                } else {
                    out.extend(&chars[start..i]);
                }
                continue;
            }
            out.push(chars[i]);
            i += 1;
        }
        // `line: N` e `close_line: N` → `... 0`. Ambos são metadados POSICIONAIS (a
        // linha do statement e a linha do `}` do bloco): irrelevantes para a
        // equivalência ESTRUTURAL, tal como os spans. Sem zerar `close_line`, a AST de
        // `fmt(src)` divergiria da de `src` (as linhas mudam com a reimpressão) e a
        // propriedade (a) falharia por uma diferença puramente de formatação.
        let mut normalized = String::with_capacity(out.len());
        let bytes: Vec<char> = out.chars().collect();
        let close_needle: Vec<char> = "close_line: ".chars().collect();
        let line_needle: Vec<char> = "line: ".chars().collect();
        let mut j = 0;
        while j < bytes.len() {
            // `close_line` primeiro (é o caso mais específico; começa por `close_`).
            let repl = if bytes[j..].starts_with(close_needle.as_slice()) {
                Some((close_needle.len(), "close_line: 0"))
            } else if bytes[j..].starts_with(line_needle.as_slice()) {
                Some((line_needle.len(), "line: 0"))
            } else {
                None
            };
            if let Some((skip, text)) = repl {
                normalized.push_str(text);
                j += skip;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
            } else {
                normalized.push(bytes[j]);
                j += 1;
            }
        }
        normalized
    }

    /// Extrai o texto de cada comentário (`//` e `///`) de `src`, ignorando `//`
    /// dentro de literais de string. O texto é o que vem depois das barras, trimado.
    fn comments_of(src: &str) -> Vec<String> {
        let mut comments = Vec::new();
        let chars: Vec<char> = src.chars().collect();
        let mut i = 0;
        let mut in_str = false;
        while i < chars.len() {
            let c = chars[i];
            if in_str {
                if c == '\\' {
                    i += 2;
                    continue;
                }
                if c == '"' {
                    in_str = false;
                }
                i += 1;
                continue;
            }
            if c == '"' {
                in_str = true;
                i += 1;
                continue;
            }
            if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
                // início de comentário — consome até fim da linha
                let mut j = i + 2;
                let mut text = String::new();
                while j < chars.len() && chars[j] != '\n' {
                    text.push(chars[j]);
                    j += 1;
                }
                // remove barras extra (doc `///`) e whitespace
                let trimmed = text.trim_start_matches('/').trim().to_string();
                if !trimmed.is_empty() {
                    comments.push(trimmed);
                }
                i = j;
                continue;
            }
            i += 1;
        }
        comments
    }

    /// (a) `parse(fmt(src))` estruturalmente igual a `parse(src)` (spans normalizados).
    /// GATING desde a etapa 1: a impressão de `Expr::Unary` passou a respeitar `min_bp`
    /// (o parêntesis de `(-x).f()` é preservado) e os itens de topo são reemitidos pela
    /// ordem de fonte — a AST reparseada é idêntica.
    #[test]
    fn mantem_uma_linha_em_branco_entre_statements() {
        // regressão: o fmt apagava TODAS as linhas em branco dentro dos blocos.
        let src = "fn main() {\n\n    let a = 1\n    let b = 2\n\n\n    // soma\n    print(a + b)\n\n    print(a)\n\n}\n";
        let want = "fn main() {\n    let a = 1\n    let b = 2\n\n    // soma\n    print(a + b)\n\n    print(a)\n}\n";
        let out = format_program(src).expect("formata");
        assert_eq!(out, want);
        assert_eq!(format_program(&out).expect("formata"), out, "idempotente");
    }

    #[test]
    fn um_decimal_escreve_se_como_estava() {
        // Passar por `f64` tirava o zero de `1.10` e os algarismos a mais: num `decimal`, era outro número.
        let src = "fn main() {\n    let a: decimal = 1.10\n    let b: decimal = 0.1234567890123456789012345678\n    print(a, b, 1_000.50, 2e-4)\n}\n";
        assert_eq!(format_program(src).expect("formata"), src);
    }

    #[test]
    fn recv_mantem_parentesis_onde_mudam_o_sentido() {
        // regressão (auditoria 2026-12): o fmt tirava os parêntesis à volta de `<-`.
        for (src, want) in [
            ("let b = (<- c)[0]\n", "(<- c)[0]"),
            ("let b = (<- c) * 2\n", "(<- c) * 2"),
            ("let b = (<- c).len()\n", "(<- c).len()"),
            ("let b = (<- c) == 1\n", "<- c == 1"),
        ] {
            let out = format_program(src).expect("formata");
            assert!(out.contains(want), "{src:?} → {out:?}, esperava {want:?}");
            assert_eq!(structural_ast(&out).ok(), structural_ast(src).ok(), "AST mudou: {src:?} → {out:?}");
        }
    }

    #[test]
    fn infer_e_embed_mantem_parentesis_como_operandos() {
        for (src, want) in [
            ("let b = (infer m on x) == y\n", "(infer m on x) == y"),
            ("let b = (embed m on x)[0]\n", "(embed m on x)[0]"),
            ("let b = (infer m on x) |> f\n", "(infer m on x) |> f"),
            ("let b = infer m on x == y\n", "infer m on x == y"),
            ("let b = f(infer m on x)\n", "f(infer m on x)"),
            ("let b = (train m { data: x }).loss\n", ".loss"),
        ] {
            let out = format_program(src).expect("formata");
            assert!(out.contains(want), "{src:?} → {out:?}, esperava {want:?}");
            assert_eq!(structural_ast(&out).ok(), structural_ast(src).ok(), "AST mudou: {src:?} → {out:?}");
        }
    }

    #[test]
    fn prop_a_reparse_estrutural() {
        let mut fails = Vec::new();
        for (name, src) in conformance_sources() {
            let before = match structural_ast(&src) {
                Ok(a) => a,
                Err(e) => {
                    fails.push(format!("{name}: fonte não parseia: {e}"));
                    continue;
                }
            };
            let formatted = match format_program(&src) {
                Ok(f) => f,
                Err(e) => {
                    fails.push(format!("{name}: fmt falhou: {e}"));
                    continue;
                }
            };
            match structural_ast(&formatted) {
                Ok(after) if after == before => {}
                Ok(_) => fails.push(format!("{name}: AST muda após fmt (estrutura diverge)")),
                Err(e) => fails.push(format!("{name}: fmt(src) não re-parseia: {e}")),
            }
        }
        assert!(fails.is_empty(), "propriedade (a) falhou:\n{}", fails.join("\n"));
    }

    /// (b) `fmt(fmt(src)) == fmt(src)` — idempotência. GATING desde a etapa 1.
    #[test]
    fn prop_b_idempotencia() {
        let mut fails = Vec::new();
        for (name, src) in conformance_sources() {
            let once = match format_program(&src) {
                Ok(f) => f,
                Err(e) => {
                    fails.push(format!("{name}: fmt falhou: {e}"));
                    continue;
                }
            };
            match format_program(&once) {
                Ok(twice) if twice == once => {}
                Ok(_) => fails.push(format!("{name}: fmt não é idempotente")),
                Err(e) => fails.push(format!("{name}: fmt(fmt(src)) falhou: {e}")),
            }
        }
        assert!(fails.is_empty(), "propriedade (b) falhou:\n{}", fails.join("\n"));
    }

    /// Cada comentário `//`/`///` de `src` com a sua **profundidade de chavetas** — o
    /// número de `{` por fechar (fora de strings e de comentários) que o precedem. É a
    /// assinatura de ESCOPO: um comentário que migra para dentro de um bloco ganha
    /// profundidade; um que escapa para fora perde-a; um que salta entre braços de um
    /// `match` muda de profundidade. Reusa a mesma varredura naïve de strings de
    /// `comments_of` (`\` escapa, `"` alterna) — suficiente para o corpus de conformância.
    fn comment_depths(src: &str) -> Vec<(i32, String)> {
        let mut out = Vec::new();
        let chars: Vec<char> = src.chars().collect();
        let mut i = 0;
        let mut depth: i32 = 0;
        let mut in_str = false;
        while i < chars.len() {
            let c = chars[i];
            if in_str {
                if c == '\\' {
                    i += 2;
                    continue;
                }
                if c == '"' {
                    in_str = false;
                }
                i += 1;
                continue;
            }
            match c {
                '"' => {
                    in_str = true;
                    i += 1;
                }
                '{' => {
                    depth += 1;
                    i += 1;
                }
                '}' => {
                    depth -= 1;
                    i += 1;
                }
                '/' if i + 1 < chars.len() && chars[i + 1] == '/' => {
                    let mut j = i + 2;
                    let mut text = String::new();
                    while j < chars.len() && chars[j] != '\n' {
                        text.push(chars[j]);
                        j += 1;
                    }
                    let trimmed = text.trim_start_matches('/').trim().to_string();
                    if !trimmed.is_empty() {
                        out.push((depth, trimmed));
                    }
                    i = j;
                }
                _ => i += 1,
            }
        }
        out
    }

    /// (d) Os comentários saem do mesmo tipo (`//` ou `///`) e pela mesma ordem, e nenhum passa por cima
    /// de código: os nomes e literais que o antecedem são os mesmos. Corre também com cada `//` do corpus
    /// trocado por `///`, onde a linguagem o aceita.
    #[test]
    fn prop_d_comentarios_no_mesmo_sitio() {
        use ayize_lexer::Token;
        // Para cada comentário, quantos nomes/literais vieram antes (a pontuação e os `return` mudam).
        let sitios = |src: &str| -> Vec<(usize, String)> {
            let (toks, comments) = ayize_lexer::tokenize_with_comments(src).expect("lex");
            let conta = |ate: usize| {
                let nome = |t: &Token| matches!(t, Token::Ident(_) | Token::Int(_) | Token::Float(_) | Token::Str(_));
                toks.iter().filter(|(t, s)| s.start < ate && nome(t)).count()
            };
            let docs = toks.iter().filter_map(|(t, s)| match t {
                Token::DocComment(d) => Some((s.start, format!("///{d}"))),
                _ => None,
            });
            let mut all: Vec<_> = comments.into_iter().map(|(s, t)| (s.start, t)).chain(docs).collect();
            all.sort();
            all.into_iter().map(|(at, t)| (conta(at), t)).collect()
        };
        let (mut fails, mut docs) = (Vec::new(), 0);
        for (name, src) in conformance_sources() {
            for (como, src) in [("//", src.clone()), ("///", src.replace("// ", "/// "))] {
                let Ok(out) = format_program(&src) else {
                    assert_eq!(como, "///", "{name}: não formata");
                    continue;
                };
                docs += usize::from(como == "///");
                let (a, b) = (sitios(&src), sitios(&out));
                if let Some((x, y)) = a.iter().zip(&b).find(|(x, y)| x != y) {
                    fails.push(format!("{name} ({como}): {x:?} -> {y:?}"));
                } else if a.len() != b.len() {
                    fails.push(format!("{name} ({como}): {} -> {} comentários", a.len(), b.len()));
                }
            }
        }
        assert!(docs > 20, "só {docs} ficheiros aceitam `///`");
        assert!(fails.is_empty(), "propriedade (d) falhou em {}:\n{}", fails.len(), fails.join("\n"));
    }

    /// (c) Todo o comentário de `src` sobrevive em `fmt(src)`. GATING desde a etapa 2:
    /// os comentários são trivia do lexer (`tokenize_with_comments`) reanexados pelo
    /// formatter como leading/trailing, com flush final — nenhum se perde.
    #[test]
    fn prop_c_comentarios_preservados() {
        let mut fails = Vec::new();
        for (name, src) in conformance_sources() {
            let formatted = match format_program(&src) {
                Ok(f) => f,
                Err(e) => {
                    fails.push(format!("{name}: fmt falhou: {e}"));
                    continue;
                }
            };
            // (c.1) CONSERVAÇÃO — multiconjunto de textos igual: nenhum comentário
            // perdido E nenhum duplicado (mais forte que o antigo `contains`, cego a
            // duplicação).
            let mut a = comments_of(&src);
            let mut b = comments_of(&formatted);
            a.sort();
            b.sort();
            if a != b {
                fails.push(format!(
                    "{name}: conjunto de comentários mudou:\n  fonte: {a:?}\n  fmt:   {b:?}"
                ));
                continue;
            }
            // (c.2) ESCOPO — multiconjunto de (profundidade, texto) igual: nenhum
            // comentário migrou de bloco/nível. Antes o formatter garantia só o TEXTO
            // (c.1); agora que os blocos guardam a linha do `}` (`Block::close_line`), a
            // trivia da cauda é emitida DENTRO do bloco, o trailing de `}` cola ao item,
            // e os comentários entre braços ficam ao nível do braço — o escopo preserva-se.
            let mut da = comment_depths(&src);
            let mut db = comment_depths(&formatted);
            da.sort();
            db.sort();
            if da != db {
                fails.push(format!(
                    "{name}: ESCOPO de comentários mudou (profundidade de chavetas):\n  \
                     fonte: {da:?}\n  fmt:   {db:?}"
                ));
            }
        }
        assert!(fails.is_empty(), "propriedade (c) falhou:\n{}", fails.join("\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AEP-0056: `=>` com nome, `fn` local, e um valor escrito sem `return` ficam como estavam.
    #[test]
    fn fmt_guarda_a_forma_das_funcoes() {
        let src = "fn f(x: int) -> int => x + 1\n\nfn g(n: int) -> int {\n    fn h<T>(a: T, b) -> T {\n        a\n    }\n    \
                   fn k(x) => x\n    if n > 1 {\n        return k(n)\n    }\n    if n == 0 {\n        h(1, 2)\n    } else {\n        \
                   n\n    }\n}\n\nfn i() -> int {\n    return 1\n}\n";
        assert_eq!(format_program(src).unwrap(), src);
        let block = format_program("fn main() { print(fn(x) { x }, fn(x) => x) }").unwrap();
        assert!(block.contains("fn(x) {\n    x\n}, fn(x) => x"), "{block}");
    }

    /// `@property`/`@setter` fazem parte do método: o `fmt` tem de os reimprimir (sem
    /// eles, um getter passava a método normal) e o resultado tem de ser estável.
    #[test]
    fn fmt_preserva_property_e_setter() {
        let src = "struct C { r: int }\nimpl C {\n    @property\n    /// o dobro\n    fn d(self) { return self.r * 2 }\n    @setter\n    fn d(self, v) { self.r = v / 2 }\n}\n";
        let once = format_program(src).unwrap();
        assert!(once.contains("/// o dobro\n    @property\n    fn d(self)") && once.contains("@setter\n"), "{once}");
        assert_eq!(format_program(&once).unwrap(), once, "fmt não é idempotente");
    }

    /// Regressão (auditoria 2026-12): `ayize fmt` abortava (stack overflow, exit 134)
    /// com 10k `[` aninhados. Agora: erro de parse limpo acima do limite, e o
    /// aninhamento aceite pelo parser formata sem rebentar a stack.
    #[test]
    fn fmt_aninhamento_profundo_nao_aborta() {
        let fundo = |n: usize| format!("let y = {}1{}\nprint(y)\n", "[".repeat(n), "]".repeat(n));
        let e = format_program(&fundo(10_000)).unwrap_err();
        assert!(e.contains("too deeply nested"), "{e}");
        let n = ayize_parser::MAX_NESTING - 5;
        let out = format_program(&fundo(n)).unwrap();
        assert!(out.contains(&"[".repeat(n)));
        let ifs = format!("{}print(1){}", "if true { ".repeat(n), " }".repeat(n));
        assert!(format_program(&ifs).is_ok());
    }

    #[test]
    fn closures_guardam_as_anotacoes() {
        // As anotações de uma closure são do autor: antes, o fmt apagava-as (o parser descartava-as).
        let src = "fn main() {\n    let f = fn(x:int,y) -> int => x+y\n    print(f(1, 2))\n}\n";
        let out = format_program(src).expect("formata");
        assert!(out.contains("let f = fn(x: int, y) -> int => x + y\n"), "{out}");
        assert_eq!(format_program(&out).expect("formata"), out, "idempotente");
    }

    #[test]
    fn comentario_dentro_de_um_literal_fica_no_sitio() {
        // Juntar o literal numa linha empurrava o comentário para depois da instrução.
        let src = "struct P { a: int, b: int }\nfn main() {\n    let p = P {\n        a: 1,\n        // o segundo\n        b: 2,\n    }\n    print(p.b) // fim\n}\n";
        let out = format_program(src).expect("formata");
        assert!(
            out.contains("    let p = P {\n        a: 1,\n        // o segundo\n        b: 2,\n    }\n    print(p.b)  // fim\n"),
            "{out}"
        );
        assert_eq!(format_program(&out).expect("formata"), out, "idempotente");
        // Sem comentário por dentro, o literal continua a juntar-se numa linha.
        let sem = format_program("struct P { a: int }\nfn main() {\n    let p = P {\n        a: 1,\n    }\n    print(p.a)\n}\n").expect("formata");
        assert!(sem.contains("    let p = P { a: 1 }\n"), "{sem}");
    }

    #[test]
    fn formata_funcao_bagunçada() {
        let entrada = "fn  add(a:int,b:int)->int{\nreturn a+b }";
        let esperado = "fn add(a: int, b: int) -> int {\n    return a + b\n}\n";
        assert_eq!(format_program(entrada).unwrap(), esperado);
    }

    /// `(fonte, formatado)`: o formatado também tem de ficar igual a si próprio.
    fn fica(casos: &[(&str, &str)]) {
        for (src, want) in casos {
            let got = format_program(src).unwrap_or_else(|e| panic!("{src}\n{e}"));
            assert_eq!(&got, want, "fonte:\n{src}");
            assert_eq!(&format_program(&got).unwrap(), want, "não é idempotente:\n{src}");
        }
    }

    /// Antes, um `///` que não precedesse uma declaração desaparecia do ficheiro.
    #[test]
    fn preserva_doc_comments_fora_das_declaracoes() {
        fica(&[
            ("/// a\n/// b\nlet x = 1\nprint(x)\n", "/// a\n/// b\nlet x = 1\nprint(x)\n"),
            ("let x = 1 /// a\nprint(x)\n/// fim\n", "let x = 1  /// a\nprint(x)\n\n/// fim\n"),
            (
                "fn f() {\n/// a\nlet x = 1\nif x {\n/// b\nprint(x)\n/// c\n}\n}\n",
                "fn f() {\n    /// a\n    let x = 1\n    if x {\n        /// b\n        print(x)\n        /// c\n    }\n}\n",
            ),
            // Ao lado dos `//`, pela ordem em que foram escritos; uma linha vazia não ganha espaços.
            ("// n\n/// a\n///\n/// b\n// m\nfn f() {\n}\n", "// n\n/// a\n///\n/// b\n// m\nfn f() {\n}\n"),
            // Depois das anotações: antes delas a linguagem não o aceita.
            ("// n\n@model\n/// a\nstruct P { x: int }\n", "// n\n@model\n/// a\nstruct P {\n    x: int\n}\n"),
        ]);
        // E continua a recusar um `///` onde a linguagem o recusa.
        assert!(format_program("let xs = [\n/// a\n1]\n").is_err());
    }

    /// Os comentários de um membro saíam da declaração e colavam-se ao item seguinte: um `///`
    /// passava a documentar outra coisa.
    #[test]
    fn comentarios_dos_membros_ficam_na_declaracao() {
        fica(&[
            (
                "struct P {\n/// a\nx: int, // b\ny: int\n// c\n} // d\nfn f() {\n}\n",
                "struct P {\n    /// a\n    x: int  // b\n    y: int\n    // c\n}  // d\n\nfn f() {\n}\n",
            ),
            ("struct P { x: int, y: int } // a\n", "struct P {\n    x: int\n    y: int\n}  // a\n"),
            ("struct P {\nx: int, y: int // a\n}\n", "struct P {\n    x: int\n    y: int  // a\n}\n"),
            ("enum E {\n// a\nA, // b\nB(int)\n// c\n}\n", "enum E {\n    // a\n    A  // b\n    B(int)\n    // c\n}\n"),
            (
                "contract C {\n/// a\nfn f(self) -> int // b\n}\n",
                "contract C {\n    /// a\n    fn f(self) -> int  // b\n}\n",
            ),
            (
                "impl P {\n/// a\nfn f(self) {\n// b\nreturn 1\n} // c\n/// d\n@property\nfn g(self) { return 2 }\n// e\n}\n",
                "impl P {\n    /// a\n    fn f(self) {\n        // b\n        return 1\n    }  // c\n    /// d\n    @property\n    fn g(self) {\n        return 2\n    }\n    // e\n}\n",
            ),
            ("model M {\n/// a\nn: 1 // b\n}\n", "model M {\n    /// a\n    n: 1  // b\n}\n"),
            ("graph G {\n// a\nx -> y\n}\n", "graph G {\n    // a\n    x -> y\n}\n"),
            // `type`: campos e métodos misturados ficam pela ordem de fonte.
            (
                "type T {\n/// a\nfn f(self) { return 1 }\n/// b\nx: int\n}\n",
                "type T {\n    /// a\n    fn f(self) {\n        return 1\n    }\n    /// b\n    x: int\n}\n",
            ),
        ]);
    }

    /// Os statements de um script iam todos para o fim, e os seus comentários ficavam na função.
    #[test]
    fn statements_soltos_ficam_onde_estavam() {
        fica(&[
            (
                "/// sobre x\nlet x = 1 // nota\nfn f() { return 1 } // f\n// sobre y\nlet y = f()\nprint(y)\nimport math\n",
                "/// sobre x\nlet x = 1  // nota\n\nfn f() {\n    return 1\n}  // f\n\n// sobre y\nlet y = f()\nprint(y)\n\nimport math\n",
            ),
            // Um bloco escrito numa linha passa a várias: a nota fica no `}`, e aí se mantém.
            ("if true { print(1) } // a\nprint(2)\n", "if true {\n    print(1)\n}  // a\nprint(2)\n"),
            // Com `fn main()` não correm, mas o `fmt` não apaga código.
            ("print(1)\nfn main() {\n    print(2)\n}\n", "print(1)\n\nfn main() {\n    print(2)\n}\n"),
        ]);
    }

    /// Sem os parênteses, o `{` do literal abria o bloco: o `fmt` deixava um ficheiro que já não se lia.
    #[test]
    fn um_literal_de_struct_numa_condicao_mantem_os_parenteses() {
        fica(&[
            ("if p == (P { x: 1 }) { a() }\n", "if p == (P { x: 1 }) {\n    a()\n}\n"),
            ("while !(lib.P { x: 1 }).fim() { a() }\n", "while !(lib.P { x: 1 }).fim() {\n    a()\n}\n"),
            ("for x in f(P { x: 1 }) { a() }\n", "for x in f(P { x: 1 }) {\n    a()\n}\n"),
            ("let y = match (P { x: 1 }) { P { x } => x }\n", "let y = match (P { x: 1 }) { P { x } => { x } }\n"),
        ]);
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

    // ── Escopo da trivia: as 3 reproduções do Pike (ronda 4) ──────────────────
    //
    // Antes, o formatter preservava o TEXTO dos comentários mas não o ESCOPO — a
    // trivia só se ancorava a statements e os blocos não guardavam a linha do `}`.
    // Com `Block::close_line`, cada comentário fica no bloco/nível onde foi escrito.

    #[test]
    fn comentario_na_ultima_linha_do_bloco_fica_dentro() {
        // (1) `// tail` está antes do `}` de `foo` → tem de ficar DENTRO de `foo`,
        // não migrar para leading de `bar`.
        let src = "fn foo() {\n    let x = 1\n    // tail\n}\nfn bar() {\n    return 2\n}\n";
        let out = format_program(src).unwrap();
        assert_eq!(
            out,
            "fn foo() {\n    let x = 1\n    // tail\n}\n\nfn bar() {\n    return 2\n}\n",
            "veio:\n{out}"
        );
        assert_eq!(format_program(&out).unwrap(), out, "não idempotente");
    }

    #[test]
    fn comentario_na_chaveta_de_fecho_cola_ao_item() {
        // (2) `} // brace` é trailing do `}` de `foo` → tem de colar ao fecho de `foo`,
        // não virar leading de `bar`.
        let src = "fn foo() {\n    return 1\n} // brace\nfn bar() {\n    return 2\n}\n";
        let out = format_program(src).unwrap();
        assert!(
            out.contains("}  // brace\n\nfn bar()"),
            "o comentário de chaveta migrou:\n{out}"
        );
        assert_eq!(format_program(&out).unwrap(), out, "não idempotente");
    }

    #[test]
    fn comentario_entre_bracos_de_match_fica_ao_nivel_do_braco() {
        // (3) `// entre` está entre dois braços → tem de ficar ao nível do braço, não
        // migrar para dentro do corpo do braço seguinte.
        let src = "fn f(n) {\n    match n {\n        0 => {\n            return 1\n        }\n        // entre\n        1 => {\n            return 2\n        }\n    }\n}\n";
        let out = format_program(src).unwrap();
        assert!(
            out.contains("        }\n        // entre\n        1 => {"),
            "o comentário entre braços migrou:\n{out}"
        );
        assert_eq!(format_program(&out).unwrap(), out, "não idempotente");
    }

    #[test]
    fn reescapa_strings_no_round_trip() {
        // Os escapes sobrevivem: o parser desescapa, o formatter reescapa.
        let src = "fn main(){print(\"a\\nb\\t\\\"c\\\"\")}";
        let uma = format_program(src).unwrap();
        assert!(uma.contains(r#""a\nb\t\"c\"""#), "veio: {uma}");
        assert_eq!(uma, format_program(&uma).unwrap()); // idempotente
    }

    #[test]
    fn fmt_preserva_parametros_de_tipo() {
        let src = "contract A { fn a(self) }\nstruct Caixa<T: A, U> { v: T, w: U }\nimpl Caixa<T, U> { fn get(self) -> T { return self.v } }\nenum Op<T> { Algum(T), Nenhum }\nfn f<T: A + A, U>(x: T, y: U) -> U { return y }\n";
        let out = format_program(src).unwrap();
        for want in ["struct Caixa<T: A, U> {", "impl Caixa<T, U> {", "enum Op<T> {", "fn f<T: A + A, U>(x: T, y: U) -> U {"] {
            assert!(out.contains(want), "falta `{want}` em:\n{out}");
        }
        assert_eq!(format_program(&out).unwrap(), out, "não idempotente");
    }
}
