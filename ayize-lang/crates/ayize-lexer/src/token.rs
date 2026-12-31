//! Tokens da linguagem Ayize.
//!
//! O `enum Token` é a definição completa do vocabulário léxico da Ayize.
//! Os atributos `#[token]` casam texto exacto; `#[regex]` casam padrões.
//! O `logos` gera um DFA a partir destas anotações e aplica *maximal munch*
//! (o padrão mais longo ganha) automaticamente.

use logos::{Lexer, Logos};

/// Um literal decimal: o valor, e o texto de onde veio. O `float` não chega: um `decimal` (AEP-0074) lê-se do
/// texto, porque `1.10` e `0.1234567890123456789` não sobrevivem a 64 bits.
#[derive(Clone)]
pub struct FloatLit {
    pub value: f64,
    /// Como está no código, com os `_`.
    pub text: Box<str>,
}

impl PartialEq for FloatLit {
    fn eq(&self, o: &FloatLit) -> bool {
        self.value == o.value
    }
}

// O valor chega para as mensagens de erro do parser.
impl std::fmt::Debug for FloatLit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.value.fmt(f)
    }
}

/// O valor de um literal inteiro, em qualquer base e com `_` entre algarismos (`0xFF`, `0b1010`,
/// `1_000`). O padrão aceita algarismos a mais (`0b12`) para o erro ser um só, e não dois tokens.
fn int_value(text: &str) -> Option<u64> {
    let digits = text.replace('_', "");
    match digits.get(..2) {
        Some("0x") => u64::from_str_radix(&digits[2..], 16).ok(),
        Some("0o") => u64::from_str_radix(&digits[2..], 8).ok(),
        Some("0b") => u64::from_str_radix(&digits[2..], 2).ok(),
        _ => digits.parse().ok(),
    }
}

/// `2^63` (o módulo de `i64::MIN`) vira `i64::MIN` — ver o comentário em `Token::Int`. Acima disso é
/// com o [`Token::big`].
fn lex_int(lex: &mut Lexer<Token>) -> Option<i64> {
    match int_value(lex.slice())? {
        n if n <= i64::MAX as u64 => Some(n as i64),
        n if n == i64::MIN.unsigned_abs() => Some(i64::MIN),
        _ => None,
    }
}

fn lex_float(lex: &mut Lexer<Token>) -> Option<FloatLit> {
    let value = lex.slice().replace('_', "").parse().ok()?;
    Some(FloatLit { value, text: lex.slice().into() })
}

/// Lê uma string `"..."` a partir da aspa de abertura (já consumida). Suporta
/// interpolação `${...}` com aspas lá dentro: dentro de um `${...}` (chavetas
/// balanceadas) uma `"` abre/fecha uma string ANINHADA e não termina a exterior.
/// Devolve a fatia completa (com as duas aspas) ou `None` se a string não fechar.
fn lex_string(lex: &mut Lexer<Token>) -> Option<String> {
    let bytes = lex.remainder().as_bytes();
    let mut i = 0;
    let mut brace_depth = 0usize; // profundidade de `${ ... }`
    let mut in_inner_str = false; // dentro de uma string aninhada num `${...}`
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            i += 2; // salta o escape (no texto exterior ou numa string aninhada)
            continue;
        }
        if brace_depth == 0 {
            // texto da string exterior
            if b == b'$' && bytes.get(i + 1) == Some(&b'{') {
                brace_depth = 1;
                i += 2;
                continue;
            }
            if b == b'"' {
                lex.bump(i + 1); // consome até à aspa de fecho (inclusive)
                return Some(lex.slice().to_string());
            }
        } else if in_inner_str {
            if b == b'"' {
                in_inner_str = false;
            }
        } else {
            match b {
                b'"' => in_inner_str = true,
                b'{' => brace_depth += 1,
                b'}' => brace_depth -= 1,
                _ => {}
            }
        }
        i += 1;
    }
    None // string não terminada
}

/// Lê um literal de bytes `b"..."` a partir da aspa de abertura (já consumida). Sem interpolação:
/// `${` são dois bytes. Os escapes são resolvidos no parser, que sabe dizer qual está mal.
fn lex_bytes(lex: &mut Lexer<Token>) -> Option<String> {
    let rest = lex.remainder().as_bytes();
    let mut i = 0;
    while i < rest.len() {
        match rest[i] {
            b'\\' => i += 2,
            b'"' => {
                lex.bump(i + 1);
                return Some(lex.slice().to_string());
            }
            _ => i += 1,
        }
    }
    None // literal não terminado
}

/// Todos os tokens (o vocabulário léxico) da Ayize. Gerado num DFA pelo `logos`.
#[derive(Logos, Debug, Clone, PartialEq)]
// Entre tokens, ignora espaços em branco (não geram token).
#[logos(skip r"[ \t\r\n\f]+")]
// Shebang (`#!/usr/bin/env ayize` na 1ª linha) — ignorado pelo lexer,
// permitindo que scripts .az sejam executáveis directamente via binfmt_misc.
#[logos(skip r"#![^\n]*")]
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
    #[token("select")]   Select,
    #[token("contract")] Contract,
    #[token("enum")]     Enum,
    #[token("const")]    Const,
    #[token("type")]     Type,
    #[token("import")]   Import,
    // NOTA: `extern`, `pipeline`, `with`, `is` foram removidos do léxico (v0.3 cleanup).
    // Eram keywords reservadas mas sem produções no parser — taxavam o namespace de qualquer
    // variável com esses nomes sem oferecer funcionalidade. Passam a ser identificadores
    // normais até as suas semânticas serem implementadas (v0.5+):
    //   extern  → FFI (planejado)
    //   pipeline → bloco de pipeline declarativo (planejado)
    //   with    → builder pattern (planejado)
    //   is      → type test: `x is Int` (planejado)
    // Código que os usa como nomes de método (`x.with(y)`) continua a funcionar.
    // ── Palavras-chave AI-nativas (tornam IA um conceito da linguagem) ──
    #[token("train")]    Train,
    #[token("infer")]    Infer,
    #[token("finetune")] Finetune,
    #[token("embed")]    Embed,
    #[token("on")]       On,

    // ── Evolução Ayize v0.3: struct/impl/model/graph/dataset/checkpoint ──
    // Separa dados (struct), comportamento (contract), implementação (impl) e
    // conceitos AI de 1ª classe (model, graph, dataset, checkpoint, embedding).
    // Declarações estruturais v0.3 (introduzem novos construtos de 1ª classe)
    #[token("struct")]      Struct,
    #[token("impl")]        Impl,
    // `for` já existe como Token::For (usado em `for x in y`)
    #[token("model")]       Model,
    #[token("graph")]       Graph,
    #[token("dataset")]     Dataset,
    #[token("checkpoint")]  Checkpoint,
    // `reflect` foi DES-RESERVADO (v0.3.x): é agora um builtin normal (função),
    // não uma keyword — uma palavra reservada tem de pagar o seu lugar na gramática.
    // NOTA: `embedding`, `optimizer`, `tokenizer`, `scheduler` são MÓDULOS/IDENTIFICADORES,
    // não keywords léxicas — permanecem como Token::Ident para não quebrar `import tokenizer`.
    // São conceitos AI de 1ª classe expressos como módulos nativos, não palavras-chave.
    #[token("true")]     True,
    #[token("false")]    False,
    #[token("nil")]      Nil,

    // ── Tipos primitivos como palavras-chave (ajudam o parser) ──────
    #[token("tensor")]   Tensor,
    #[token("chan")]     Chan,
    #[token("dyn")]      Dyn,
    #[token("list")]     List,
    #[token("set")]      Set,
    // `dict` foi DES-RESERVADO (v0.3.x): estava reservado sem NENHUMA produção na
    // gramática (mapas usam `{...}`) — o mesmo princípio do cleanup extern/pipeline/with/is.

    // ── Doc comments (`///`) — capturados como token, ao contrário do `//`
    // normal (que é descartado pelo skip). Prioridade explícita para ganhar ao
    // skip de `//` no empate de comprimento. O conteúdo vem sem o `///` e trimado.
    #[regex(r"///[^\n]*", |lex| lex.slice()[3..].trim().to_string(), priority = 10)]
    DocComment(String),

    // ── Comentários normais como TRIVIA (v0.4: formatter lossless) ──
    // Deixaram de ser descartados pelo lexer: são capturados como token para o formatter
    // os poder preservar. O `tokenize()` normal filtra-os (zero mudança para o parser e
    // restantes consumidores); `tokenize_with_comments()` devolve-os com o span. O `///`
    // continua a ganhar (DocComment, priority 10) no empate de comprimento com `//`.
    #[regex(r"//[^\n]*", |lex| lex.slice().to_string())]
    LineComment(String),
    #[regex(r"/\*(?:[^*]|\*[^/])*\*/", |lex| lex.slice().to_string())]
    BlockComment(String),

    // ── Literais (com callback para extrair o valor) ────────────────
    // Float casa mais caracteres que Int → maximal munch escolhe-o sozinho.
    // Notação científica incluída (`2e-4`, `1.5E+10`, `3e8`): é o idioma normal de
    // learning rates e constantes em ML — a doc usava `lr: 2e-4` e não parseava.
    #[regex(r"[0-9][0-9_]*\.[0-9][0-9_]*([eE][+-]?[0-9]+)?", lex_float)]
    #[regex(r"[0-9][0-9_]*[eE][+-]?[0-9]+", lex_float, priority = 5)]
    Float(FloatLit),
    // O literal é sempre NÃO-negativo (o `-` é um operador). `9223372036854775808`
    // (= 2^63, só válido como `-9223372036854775808` = `i64::MIN`) é lexado como
    // `Int(i64::MIN)` — um valor que nenhum outro literal produz — e o parser aceita-o
    // SÓ logo a seguir a um `-` unário (erro claro em qualquer outro sítio).
    #[regex(r"[0-9][0-9_]*", lex_int, priority = 4)]
    #[regex(r"0[xob][0-9a-zA-Z_]*", lex_int, priority = 6)]
    Int(i64),
    /// Um literal acima de `2^63`: é um `u64` (ver [`Token::big`]).
    Big(u64),
    /// `'a'`, `'\n'`: um carácter, com as plicas.
    #[regex(r"'([^'\\\n]|\\[^\n])'", |lex| lex.slice().to_string())]
    Char(String),
    // A string inteira, incl. interpolação ${...} — partida depois (ver interp.rs).
    // Um callback (não uma regex) porque dentro de `${...}` pode haver aspas: em
    // `"${m["k"]}"` ou `"${f("x")}"` a `"` interior NÃO termina a string. O scanner
    // balanceia as chavetas de `${...}` e ignora aspas dentro de strings aninhadas.
    #[token("\"", lex_string)]
    Str(String),
    /// `b"..."`, com o `b` e as aspas.
    #[token("b\"", lex_bytes)]
    Bytes(String),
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
    // Atribuição composta (`x += e` ≡ `x = x + e`) — açúcar resolvido no parser.
    #[token("+=")] PlusEq,
    #[token("-=")] MinusEq,
    #[token("*=")] StarEq,
    #[token("/=")] SlashEq,
    #[token("%=")] PercentEq,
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

    // ── Operações de bits ───────────────────────────────────────────
    // `>>` não é um token: em `list<list<int>>` são dois fechos. O parser junta dois `>` seguidos.
    #[token("&")] Amp,
    #[token("^")] Caret,
    #[token("~")] Tilde,
    #[token("<<")] Shl,
}

impl Token {
    /// O literal inteiro que não cabe em [`Token::Int`]. O `logos` não deixa um padrão escolher entre
    /// dois tokens, por isso o `tokenize` pergunta aqui antes de dar o texto como lixo.
    pub(crate) fn big(text: &str) -> Option<Token> {
        text.starts_with(|c: char| c.is_ascii_digit()).then(|| int_value(text)).flatten().map(Token::Big)
    }
}
