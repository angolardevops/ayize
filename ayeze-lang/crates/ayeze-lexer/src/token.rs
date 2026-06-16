//! Tokens da linguagem Ayeze.
//!
//! O `enum Token` é a definição completa do vocabulário léxico da Ayeze.
//! Os atributos `#[token]` casam texto exacto; `#[regex]` casam padrões.
//! O `logos` gera um DFA a partir destas anotações e aplica *maximal munch*
//! (o padrão mais longo ganha) automaticamente.

use logos::Logos;

/// Todos os tokens (o vocabulário léxico) da Ayeze. Gerado num DFA pelo `logos`.
#[derive(Logos, Debug, Clone, PartialEq)]
// Entre tokens, ignora espaços em branco e comentários de linha (não geram token).
#[logos(skip r"[ \t\r\n\f]+")]
#[logos(skip r"//[^\n]*")]
pub enum Token {
    // ── Palavras-chave ──────────────────────────────────────────────
    #[token("fn")]       Fn,
    #[token("let")]      Let,
    #[token("mut")]      Mut,
    #[token("if")]       If,
    #[token("else")]     Else,
    #[token("for")]      For,
    #[token("in")]       In,
    #[token("while")]    While,
    #[token("loop")]     Loop,
    #[token("break")]    Break,
    #[token("continue")] Continue,
    #[token("return")]   Return,
    #[token("match")]    Match,
    #[token("defer")]    Defer,
    #[token("spawn")]    Spawn,
    #[token("contract")] Contract,
    #[token("type")]     Type,
    #[token("import")]   Import,
    #[token("extern")]   Extern,
    #[token("pipeline")] Pipeline,
    #[token("with")]     With,
    #[token("is")]       Is,
    #[token("true")]     True,
    #[token("false")]    False,
    #[token("nil")]      Nil,

    // ── Tipos primitivos como palavras-chave (ajudam o parser) ──────
    #[token("tensor")]   Tensor,
    #[token("chan")]     Chan,
    #[token("dyn")]      Dyn,
    #[token("list")]     List,
    #[token("set")]      Set,
    #[token("dict")]     Dict,

    // ── Doc comments (`///`) — capturados como token, ao contrário do `//`
    // normal (que é descartado pelo skip). Prioridade explícita para ganhar ao
    // skip de `//` no empate de comprimento. O conteúdo vem sem o `///` e trimado.
    #[regex(r"///[^\n]*", |lex| lex.slice()[3..].trim().to_string(), priority = 10)]
    DocComment(String),

    // ── Literais (com callback para extrair o valor) ────────────────
    // Float casa mais caracteres que Int → maximal munch escolhe-o sozinho.
    #[regex(r"[0-9]+\.[0-9]+", |lex| lex.slice().parse::<f64>().ok())]
    Float(f64),
    #[regex(r"[0-9]+", |lex| lex.slice().parse::<i64>().ok())]
    Int(i64),
    // A string inteira, incl. interpolação ${...} — partida depois (ver interp.rs).
    #[regex(r#""(?:[^"\\]|\\.)*""#, |lex| lex.slice().to_string())]
    Str(String),
    // Identificador: vem DEPOIS das keywords; em empate de comprimento o `#[token]` ganha.
    #[regex(r"[a-zA-Z_][a-zA-Z0-9_]*", |lex| lex.slice().to_string())]
    Ident(String),

    // ── Operadores compostos (maximal munch garante prioridade) ─────
    #[token("->")]  Arrow,
    #[token("<-")]  ChanOp,
    #[token("=>")]  FatArrow,
    #[token("==")]  EqEq,
    #[token("!=")]  NotEq,
    #[token("<=")]  Le,
    #[token(">=")]  Ge,
    #[token("&&")]  AndAnd,
    #[token("||")]  OrOr,
    #[token("..=")] DotDotEq,
    #[token("..")]  DotDot,
    #[token("::")]  ColonColon,
    #[token("|>")]  PipeOp,
    #[token("**")]  Power,

    // ── Operadores simples ──────────────────────────────────────────
    #[token("@")]  At,
    #[token("+")]  Plus,
    #[token("-")]  Minus,
    #[token("*")]  Star,
    #[token("/")]  Slash,
    #[token("%")]  Percent,
    #[token("=")]  Eq,
    #[token("<")]  Lt,
    #[token(">")]  Gt,
    #[token("!")]  Bang,
    #[token("?")]  Question,
    #[token(".")]  Dot,

    // ── Pontuação ───────────────────────────────────────────────────
    #[token("(")] LParen,
    #[token(")")] RParen,
    #[token("{")] LBrace,
    #[token("}")] RBrace,
    #[token("[")] LBracket,
    #[token("]")] RBracket,
    #[token(",")] Comma,
    #[token(";")] Semicolon,
    #[token(":")] Colon,
    #[token("|")] Pipe,
}
