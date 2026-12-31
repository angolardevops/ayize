//! Expressões via Pratt parsing (precedência por "binding power").

use crate::name::Name;
use crate::ast::*;
use crate::{ParseError, Parser};
use ayize_lexer::Token;

/// O texto-fonte de uma palavra-chave, para a poder usar como nome de membro depois de
/// `.` (ex.: `canvas.set(...)`, `e.is(...)`, `df.select(...)`) sem colidir com a keyword.
pub(crate) fn keyword_text(t: &Token) -> Option<&'static str> {
    Some(match t {
        Token::Fn => "fn",
        Token::Let => "let",
        Token::Mut => "mut",
        Token::If => "if",
        Token::Else => "else",
        Token::For => "for",
        Token::In => "in",
        Token::While => "while",
        Token::Loop => "loop",
        Token::Break => "break",
        Token::Continue => "continue",
        Token::Return => "return",
        Token::Match => "match",
        Token::Defer => "defer",
        Token::Spawn => "spawn",
        Token::Select => "select",
        Token::Contract => "contract",
        Token::Enum => "enum",
        Token::Const => "const",
        Token::Type => "type",
        Token::Import => "import",
        Token::True => "true",
        Token::False => "false",
        Token::Nil => "nil",
        Token::Tensor => "tensor",
        Token::Chan => "chan",
        Token::Dyn => "dyn",
        Token::List => "list",
        Token::Set => "set",
        Token::Train    => "train",
        Token::Infer    => "infer",
        Token::Finetune => "finetune",
        Token::Embed    => "embed",
        Token::On       => "on",
        // v0.3 keywords (aceitar como nomes de membro após `.`)
        Token::Struct     => "struct",
        Token::Impl       => "impl",
        // Token::For já tratado acima (linha 16)
        Token::Model      => "model",
        Token::Graph      => "graph",
        Token::Dataset    => "dataset",
        Token::Checkpoint => "checkpoint",
        // embedding/optimizer/tokenizer/scheduler são identificadores, não tokens keyword
        _ => return None,
    })
}

/// Um intervalo sem um dos limites fora de `[]` (AEP-0048 §3).
const OPEN_RANGE: &str = "a range has both ends here, as in `0..n`: the open forms `a..`, `..b` and `..` \
     exist only inside `[]`, as in `xs[a..]`";

/// A força de ligação de `..`/`..=`.
const RANGE_BP: (u8, u8) = (3, 4);

/// O conteúdo de `base[…]`.
enum Bracket {
    Index(Box<Expr>),
    /// O início, o fim (omissos = princípio, fim) e se `..=`.
    Slice(Option<Box<Expr>>, Option<Box<Expr>>, bool),
    /// Mais de um componente: `t[i, a..b]`.
    Many(Vec<Subscript>),
}

/// Força de ligação dos operadores binários: `(esquerda, direita)`.
/// `esquerda < direita` ⇒ associativo à esquerda; `esquerda > direita` ⇒ à direita.
fn infix_bp(tok: &Token) -> Option<(u8, u8)> {
    use Token::*;
    Some(match tok {
        PipeOp => (1, 2),                          // |>  — o mais fraco
        DotDot | DotDotEq => RANGE_BP,             // `..`/`..=` (range) — bem fraco
        OrOr => (5, 6),
        AndAnd => (7, 8),
        EqEq | NotEq | Lt | Gt | Le | Ge | In => (9, 10), // `in` = pertença (membership)
        // Como no Rust: `x & MASK == 0` é `(x & MASK) == 0`, e não a armadilha do C.
        Pipe => (11, 12),
        Caret => (13, 14),
        Amp => (15, 16),
        Shl => SHIFT_BP,                           // `>>` são dois tokens: ver `at_shr`
        Plus | Minus => (19, 20),
        Star | Slash | Percent | At => (23, 24),   // @ junto a * e /
        Power => (26, 25),                          // **  — mais forte e à direita
        _ => return None,
    })
}

const SHIFT_BP: (u8, u8) = (17, 18);
/// O operando de um prefixo (`-x`, `<- c`): apanha o que liga como o `*` ou mais.
const PREFIX_BP: u8 = 23;

/// Remove as aspas exteriores de um literal de string e processa os escapes.
fn unquote(raw: &str) -> String {
    let inner = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(raw);
    unescape(inner)
}

/// Processa as sequências de escape de uma string: `\n \t \r \\ \" \' \0`. Um
/// escape desconhecido (`\x`) mantém o carácter seguinte sem a barra.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('0') => out.push('\0'),
            Some('\\') => out.push('\\'),
            Some('"') => out.push('"'),
            Some('\'') => out.push('\''),
            Some(other) => out.push(other), // escape desconhecido: mantém o carácter
            None => out.push('\\'),         // barra solta no fim
        }
    }
    out
}

/// Os bytes de um literal `b"..."`. Ao contrário das strings, um escape desconhecido é erro, e um
/// carácter não-ASCII também: não é óbvio que bytes seriam.
fn unescape_bytes(raw: &str) -> Result<Vec<u8>, String> {
    let inner = raw.strip_prefix("b\"").and_then(|s| s.strip_suffix('"')).unwrap_or(raw);
    let mut out = Vec::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if !c.is_ascii() {
            return Err(format!("`{c}` is not ASCII in a bytes literal (use \\xNN, or \"{c}\".to_bytes())"));
        }
        if c != '\\' {
            out.push(c as u8);
            continue;
        }
        out.push(match chars.next() {
            Some('n') => b'\n',
            Some('t') => b'\t',
            Some('r') => b'\r',
            Some('0') => 0,
            Some('\\') => b'\\',
            Some('"') => b'"',
            Some('\'') => b'\'',
            Some('x') => {
                let hex: String = chars.by_ref().take(2).collect();
                match u8::from_str_radix(&hex, 16) {
                    Ok(b) if hex.len() == 2 && !hex.starts_with('+') => b,
                    _ => return Err(format!("invalid escape `\\x{hex}` in a bytes literal (expected two hex digits)")),
                }
            }
            other => {
                return Err(format!(
                    "unknown escape `\\{}` in a bytes literal (valid: \\n \\t \\r \\0 \\\\ \\\" \\' \\xNN)",
                    other.map(String::from).unwrap_or_default()
                ))
            }
        });
    }
    Ok(out)
}

fn to_binop(t: &Token) -> BinOp {
    use Token::*;
    match t {
        Plus => BinOp::Add,
        Minus => BinOp::Sub,
        Star => BinOp::Mul,
        Slash => BinOp::Div,
        Percent => BinOp::Mod,
        At => BinOp::MatMul,
        Power => BinOp::Pow,
        EqEq => BinOp::Eq,
        NotEq => BinOp::Ne,
        Lt => BinOp::Lt,
        Gt => BinOp::Gt,
        Le => BinOp::Le,
        Ge => BinOp::Ge,
        AndAnd => BinOp::And,
        OrOr => BinOp::Or,
        PipeOp => BinOp::Pipe,
        Pipe => BinOp::BitOr,
        Caret => BinOp::BitXor,
        Amp => BinOp::BitAnd,
        Shl => BinOp::Shl,
        _ => unreachable!("not a binary operator: {:?}", t),
    }
}

impl Parser {
    /// Pratt: analisa uma expressão com força mínima `min_bp`.
    ///
    /// Limitada em profundidade (ver [`crate::MAX_NESTING`]): conta a recursão
    /// (`[[[…]]]`, `((…))`, `- - -x`, `a ** b ** …`) **e** a altura da AST produzida
    /// (`1 + 1 + … + 1`, `x[0][0]…`, `f()()…` não recursam aqui, mas geram uma árvore
    /// tão funda como a recursão — que os passes seguintes percorrem recursivamente).
    pub fn parse_expr(&mut self, min_bp: u8) -> Result<Expr, ParseError> {
        self.enter_nesting()?;
        // `height` passa a medir os filhos DESTA expressão; o pai vê o máximo.
        let saved = std::mem::replace(&mut self.height, 0);
        let r = self.parse_expr_inner(min_bp);
        self.height = saved.max(self.height);
        self.depth -= 1;
        r
    }

    fn parse_expr_inner(&mut self, min_bp: u8) -> Result<Expr, ParseError> {
        let mut left = self.parse_prefix()?;
        // altura do nó prefixo = 1 + a dos filhos que o prefixo parseou (itens de
        // lista, operando de `-`, corpo de lambda, …).
        let mut h = self.height + 1;

        while let Some(tok) = self.peek().cloned() {
            // Pós-fixos (mais fortes que qualquer infixo): () [] . ?
            if self.parse_postfix(&mut left, &tok)? {
                h = self.wrap_height(h)?;
                continue;
            }

            if self.at_shr() {
                if SHIFT_BP.0 < min_bp {
                    break;
                }
                self.advance();
                self.advance();
                let right = self.parse_expr(SHIFT_BP.1)?;
                left = Expr::Binary { op: BinOp::Shr, left: Box::new(left), right: Box::new(right) };
                h = self.wrap_height(h)?;
                continue;
            }
            // `xs[a..]`: um `..` logo antes de `]` é uma fatia aberta, que o `[` resolve; num índice
            // de vários componentes (`t[a.., 0]`), também antes de `,`.
            if matches!(tok, Token::DotDot | Token::DotDotEq)
                && match self.toks.get(self.pos + 1) {
                    Some((Token::RBracket, _)) => true,
                    Some((Token::Comma, _)) => self.in_subscript,
                    _ => false,
                }
            {
                break;
            }
            if tok == Token::At && self.at_annotation() {
                break;
            }
            let (l_bp, r_bp) = match infix_bp(&tok) {
                Some(bp) if bp.0 >= min_bp => bp,
                _ => break,
            };
            let _ = l_bp;
            self.advance(); // consome o operador
            if matches!(tok, Token::DotDot | Token::DotDotEq)
                && matches!(self.peek(), None | Some(Token::LBrace | Token::RParen | Token::Comma))
            {
                return Err(self.error(OPEN_RANGE));
            }
            let right = self.parse_expr(r_bp)?;
            left = if matches!(tok, Token::In) {
                // `a in b` — pertença. NÃO desugarada aqui (era `b.contains(a)`): fica um
                // nó `BinOp::In` para o formatter a imprimir como `in` e o avaliador/
                // compilador reproduzirem a semântica de `contains`.
                Expr::Binary {
                    op: BinOp::In,
                    left: Box::new(left),
                    right: Box::new(right),
                }
            } else if matches!(tok, Token::DotDot | Token::DotDotEq) {
                Expr::Range {
                    start: Box::new(left),
                    end: Box::new(right),
                    inclusive: matches!(tok, Token::DotDotEq),
                }
            } else {
                Expr::Binary {
                    op: to_binop(&tok),
                    left: Box::new(left),
                    right: Box::new(right),
                }
            };
            h = self.wrap_height(h)?;
        }
        self.height = h;
        Ok(left)
    }

    /// O que vem dentro de `base[…]`, depois do `[`: um índice, os limites de uma fatia (AEP-0048
    /// §3) ou, com vírgulas, um componente por eixo (AEP-0047 §1). Consome o `]`.
    fn parse_index_or_slice(&mut self) -> Result<Bracket, ParseError> {
        let saved = std::mem::replace(&mut self.in_subscript, true);
        let r = self.parse_subscripts();
        self.in_subscript = saved;
        r
    }

    fn parse_subscripts(&mut self) -> Result<Bracket, ParseError> {
        let mut items = vec![self.parse_subscript()?];
        while self.eat(&Token::Comma) {
            if self.peek() == Some(&Token::RBracket) {
                break; // vírgula final
            }
            items.push(self.parse_subscript()?);
        }
        self.expect(Token::RBracket)?;
        let mut it = items.into_iter();
        Ok(match (it.next(), it.next()) {
            (Some(Subscript::At(e)), None) => Bracket::Index(Box::new(e)),
            (Some(Subscript::Span { start, end, inclusive }), None) => Bracket::Slice(start, end, inclusive),
            (first, second) => Bracket::Many(first.into_iter().chain(second).chain(it).collect()),
        })
    }

    /// Um componente: `e`, `a..b`, `a..=b`, `a..`, `..b` ou `..`. Não consome o `,` nem o `]`.
    fn parse_subscript(&mut self) -> Result<Subscript, ParseError> {
        let open = |p: &Self| matches!(p.peek(), Some(Token::DotDot | Token::DotDotEq));
        let closes = |p: &Self| matches!(p.peek(), Some(Token::RBracket | Token::Comma));
        if open(self) {
            let inclusive = self.advance() == Some(Token::DotDotEq);
            if closes(self) {
                if inclusive {
                    return Err(self.error("`..=` needs an end, as in `xs[..=b]`; for all of it, write `xs[..]`"));
                }
                return Ok(Subscript::Span { start: None, end: None, inclusive: false });
            }
            // A força do lado direito de `..`: `xs[..n |> f]` é como `(..n) |> f`, um erro.
            let end = self.parse_expr(RANGE_BP.1)?;
            return Ok(Subscript::Span { start: None, end: Some(Box::new(end)), inclusive });
        }
        Ok(match self.parse_expr(0)? {
            Expr::Range { start, end, inclusive } => Subscript::Span { start: Some(start), end: Some(end), inclusive },
            start if open(self) => {
                if self.advance() == Some(Token::DotDotEq) {
                    return Err(self.error("`..=` needs an end, as in `xs[a..=b]`; to the end, write `xs[a..]`"));
                }
                Subscript::Span { start: Some(Box::new(start)), end: None, inclusive: false }
            }
            index => Subscript::At(index),
        })
    }

    /// `>>`: dois `>` sem nada no meio.
    fn at_shr(&self) -> bool {
        matches!(self.toks.get(self.pos..self.pos + 2), Some([(Token::Gt, a), (Token::Gt, b)]) if a.end == b.start)
    }

    /// Um nó novo embrulha `left` (altura `h`) e os filhos parseados desde então
    /// (já reflectidos em `self.height`): a nova altura é o máximo + 1.
    fn wrap_height(&mut self, h: usize) -> Result<usize, ParseError> {
        let h = h.max(self.height) + 1;
        self.height = h;
        if h > crate::MAX_NESTING {
            return Err(self.nesting_error());
        }
        Ok(h)
    }

    /// `fn(params) { ... }` ou `fn(params) => expr` — função anónima. O `fn` já foi
    /// consumido. As anotações são opcionais e verificadas em cada chamada, como numa função com nome.
    fn parse_lambda(&mut self) -> Result<Expr, ParseError> {
        self.expect(Token::LParen)?;
        let mut params: Vec<String> = Vec::new();
        let mut types = Vec::new();
        let mut opens = Vec::new();
        while self.peek() != Some(&Token::RParen) {
            let name = self.parse_param_name(&|n| params.iter().any(|p| p == n), &mut opens)?;
            params.push(name);
            types.push(if self.eat(&Token::Colon) { Some(self.parse_type()?) } else { None });
            if !self.eat(&Token::Comma) {
                break;
            }
        }
        self.expect(Token::RParen)?;
        let ret = if self.eat(&Token::Arrow) { Some(self.parse_type()?) } else { None };
        let gives = !ret.as_ref().is_some_and(crate::ast::Type::is_unit);
        let types = (ret.is_some() || types.iter().any(Option::is_some))
            .then(|| std::sync::Arc::new(crate::ast::LambdaTypes { params: types, ret }));
        let body = std::sync::Arc::new(self.parse_fn_body(gives, opens)?);
        Ok(Expr::Lambda { params: params.into_iter().map(Name::from).collect(), types, body, def: None })
    }

    fn parse_prefix(&mut self) -> Result<Expr, ParseError> {
        match self.advance() {
            Some(Token::DotDot | Token::DotDotEq) => Err(self.error(OPEN_RANGE)),
            Some(Token::Int(i64::MIN)) => Ok(self.spelled(Expr::Big(i64::MIN.unsigned_abs()))),
            Some(Token::Int(n)) => Ok(self.spelled(Expr::Int(n))),
            Some(Token::Big(n)) => Ok(self.spelled(Expr::Big(n))),
            Some(Token::Float(f)) => Ok(self.spelled(Expr::Float(f))),
            // Um `char` é uma string de um carácter.
            Some(Token::Char(c)) => {
                let s = unescape(&c[1..c.len() - 1]);
                Ok(self.spelled(Expr::Str(s)))
            }
            Some(Token::Str(s)) => self.parse_string(&s),
            Some(Token::Bytes(s)) => unescape_bytes(&s).map(Expr::Bytes).map_err(|m| self.error(&m)),
            Some(Token::True) => Ok(Expr::Bool(true)),
            Some(Token::False) => Ok(Expr::Bool(false)),
            Some(Token::Nil) => Ok(Expr::Nil),
            // v0.3 keywords em posição de EXPRESSÃO comportam-se como identificadores.
            // Permite `let model = ...`, `model.generate(...)`, `graph.nodes` etc.
            // A disambiguação com declarações de topo (parse_item_into) é por contexto.
            Some(Token::Model)      => Ok(Expr::Ident("model".into(), self.prev_span())),
            Some(Token::Graph)      => Ok(Expr::Ident("graph".into(), self.prev_span())),
            Some(Token::Dataset)    => Ok(Expr::Ident("dataset".into(), self.prev_span())),
            Some(Token::Checkpoint) => Ok(Expr::Ident("checkpoint".into(), self.prev_span())),
            Some(Token::Struct)     => Ok(Expr::Ident("struct".into(), self.prev_span())),
            Some(Token::Impl)       => Ok(Expr::Ident("impl".into(), self.prev_span())),
            Some(Token::Ident(s)) => {
                // Literal de struct `Nome { campo: valor, ... }` — só fora de condições.
                if self.peek() == Some(&Token::LBrace) && !self.no_struct_literal {
                    self.parse_struct_lit(s)
                } else if !self.no_struct_literal && self.at_module_literal() {
                    let name = self.qualified(s)?;
                    self.parse_struct_lit(name)
                } else {
                    Ok(Expr::Ident(s.into(), self.prev_span()))
                }
            }
            // Função anónima: `fn(params) { ... }` ou `fn(params) => expr`.
            Some(Token::Fn) => self.parse_lambda(),
            // `-9223372036854775808` = i64::MIN: o literal sozinho não cabe em i64, por
            // isso a negação é dobrada aqui (antes nem lexava).
            Some(Token::Minus) if self.at_min_int_literal() => {
                self.advance();
                Ok(Expr::Int(i64::MIN))
            }
            Some(Token::Minus) => Ok(Expr::Unary {
                op: UnOp::Neg,
                expr: Box::new(self.parse_expr(PREFIX_BP)?),
            }),
            Some(Token::Tilde) => Ok(Expr::Unary {
                op: UnOp::BitNot,
                expr: Box::new(self.parse_expr(PREFIX_BP)?),
            }),
            Some(Token::Bang) => Ok(Expr::Unary {
                op: UnOp::Not,
                expr: Box::new(self.parse_expr(PREFIX_BP)?),
            }),
            // `if`/`match` em posição de EXPRESSÃO: produzem valor (o da última
            // expressão de cada ramo). Em posição de statement, são tratados pelo
            // parse_stmt (Stmt::If/Stmt::Match).
            Some(Token::If) => {
                let cond = self.parse_cond_expr()?;
                let then_block = self.parse_block()?;
                let else_block = self.parse_else()?;
                Ok(Expr::If { cond: Box::new(cond), then_block, else_block })
            }
            Some(Token::Match) => {
                let scrutinee = self.parse_cond_expr()?;
                let arms = self.parse_match_arms()?;
                Ok(Expr::Match { scrutinee: Box::new(scrutinee), arms })
            }
            // `<- c` — recebe de um canal (prefixo, liga forte ao operando).
            Some(Token::ChanOp) => Ok(Expr::Recv(Box::new(self.parse_expr(PREFIX_BP)?))),
            // `spawn go <chamada>` — tarefa paralela (M:N); `spawn <chamada>` — tarefa
            // cooperativa. As duas produzem uma `Task`. Ligam forte ao operando.
            Some(Token::Spawn) => {
                if matches!(self.peek(), Some(Token::Ident(g)) if g == "go") {
                    self.advance();
                    Ok(Expr::Go(Box::new(self.parse_expr(PREFIX_BP)?)))
                } else {
                    Ok(Expr::Spawn(Box::new(self.parse_expr(PREFIX_BP)?)))
                }
            }
            // ── Expressões AI-nativas ─────────────────────────────────────────
            // `train <model> { chave: expr, ... }`; `finetune` é a grafia antiga do mesmo treino.
            Some(t @ (Token::Train | Token::Finetune)) => {
                let old_word = t == Token::Finetune;
                let word = self.prev_span();
                // Desativa struct-literal para que o `{` seguinte seja o bloco de config,
                // não um literal de struct `Model { ... }`.
                let saved = self.no_struct_literal;
                self.no_struct_literal = true;
                let model = self.parse_expr(24)?;
                self.no_struct_literal = saved;
                let config = self.parse_ai_config()?;
                Ok(Expr::Train { model: Box::new(model), config, word, old_word })
            }
            // `infer <model> on <input>` — inferência.
            Some(Token::Infer) => {
                let model = self.parse_expr(24)?;
                // `on` é Token::On (hard keyword desde v0.2). O path Ident("on") foi removido
                // porque Token::On tem prioridade no léxico — o branch Ident nunca disparava.
                if !self.eat(&Token::On) {
                    return Err(self.error("expected `on` after model in `infer`"));
                }
                let input = self.parse_expr(0)?;
                self.saw_infer = true;
                Ok(Expr::Infer { model: Box::new(model), input: Box::new(input), by: None })
            }
            // `embed <model> on <input>` — extracção de embedding.
            Some(Token::Embed) => {
                let model = self.parse_expr(24)?;
                if !self.eat(&Token::On) {
                    return Err(self.error("expected `on` after model in `embed`"));
                }
                let input = self.parse_expr(0)?;
                Ok(Expr::Embed { model: Box::new(model), input: Box::new(input) })
            }
            // `chan` ou `chan(capacidade)` — cria um canal.
            Some(Token::Chan) => {
                if self.eat(&Token::LParen) {
                    if self.eat(&Token::RParen) {
                        Ok(Expr::MakeChan(None))
                    } else {
                        let cap = self.parse_expr(0)?;
                        self.expect(Token::RParen)?;
                        Ok(Expr::MakeChan(Some(Box::new(cap))))
                    }
                } else {
                    Ok(Expr::MakeChan(None))
                }
            }
            Some(Token::LParen) => {
                // dentro de `(...)` os literais de struct são permitidos de novo.
                let saved = self.no_struct_literal;
                self.no_struct_literal = false;
                // tuplo vazio `()`
                if self.peek() == Some(&Token::RParen) {
                    self.advance();
                    self.no_struct_literal = saved;
                    return Ok(Expr::Tuple(Vec::new()));
                }
                let first = self.parse_expr(0)?;
                let result = if self.peek() == Some(&Token::Comma) {
                    // tuplo `(e1, e2, ...)` (vírgula final opcional)
                    let mut items = vec![first];
                    while self.eat(&Token::Comma) {
                        if self.peek() == Some(&Token::RParen) {
                            break;
                        }
                        items.push(self.parse_expr(0)?);
                    }
                    Expr::Tuple(items)
                } else {
                    first // só agrupamento: `(e)`
                };
                self.expect(Token::RParen)?;
                self.no_struct_literal = saved;
                Ok(result)
            }
            Some(Token::LBrace) => {
                // Literal de mapa `{k: v, ...}` (vírgula final opcional). Em posição
                // de expressão, `{` é sempre um mapa (a Ayize não tem blocos-expressão).
                let saved = self.no_struct_literal;
                self.no_struct_literal = false;
                let mut pairs = Vec::new();
                while self.peek() != Some(&Token::RBrace) {
                    let key = self.parse_expr(0)?;
                    self.expect(Token::Colon)?;
                    let value = self.parse_expr(0)?;
                    if pairs.is_empty() && self.peek() == Some(&Token::For) {
                        let pair = Expr::Tuple(vec![key, value]);
                        let comp = self.parse_comprehension(pair, true)?;
                        self.no_struct_literal = saved;
                        self.expect(Token::RBrace)?;
                        return Ok(comp);
                    }
                    pairs.push((key, value));
                    if !self.eat(&Token::Comma) {
                        break;
                    }
                }
                self.no_struct_literal = saved;
                self.expect(Token::RBrace)?;
                Ok(Expr::Map(pairs))
            }
            Some(Token::LBracket) => {
                // Literal de lista `[e1, e2, ...]` (vírgula final opcional). Dentro
                // dos `[...]` os literais de struct voltam a ser permitidos.
                let saved = self.no_struct_literal;
                self.no_struct_literal = false;
                // Lista vazia.
                if self.peek() == Some(&Token::RBracket) {
                    self.advance();
                    self.no_struct_literal = saved;
                    return Ok(Expr::List(Vec::new()));
                }
                let first = self.parse_expr(0)?;
                // Comprehension: `[expr for var in iter (if cond)?]`.
                if self.peek() == Some(&Token::For) {
                    let comp = self.parse_comprehension(first, false)?;
                    self.no_struct_literal = saved;
                    self.expect(Token::RBracket)?;
                    return Ok(comp);
                }
                // Literal de lista normal `[e1, e2, ...]` (vírgula final opcional).
                let mut items = vec![first];
                if self.eat(&Token::Comma) {
                    while self.peek() != Some(&Token::RBracket) {
                        items.push(self.parse_expr(0)?);
                        if !self.eat(&Token::Comma) {
                            break;
                        }
                    }
                }
                self.no_struct_literal = saved;
                self.expect(Token::RBracket)?;
                Ok(Expr::List(items))
            }
            // Literal de conjunto `set{e1, e2, ...}` (a keyword desambigua do mapa).
            Some(Token::Set) => {
                self.expect(Token::LBrace)?;
                let saved = self.no_struct_literal;
                self.no_struct_literal = false;
                let mut items = Vec::new();
                while self.peek() != Some(&Token::RBrace) {
                    items.push(self.parse_expr(0)?);
                    if !self.eat(&Token::Comma) {
                        break;
                    }
                }
                self.no_struct_literal = saved;
                self.expect(Token::RBrace)?;
                Ok(Expr::SetLit(items))
            }
            other => {
                // Nunca vazar o invólucro Rust (`Some(Tensor)`) — mostra o token.
                let tok = match &other {
                    Some(t) => format!("{t:?}"),
                    None => "end of input".to_string(),
                };
                Err(self.error(&format!("expected an expression, found {tok}")))
            }
        }
    }

    /// Um literal de string, com interpolação `${...}`. Sem `${}`, é um `Expr::Str`
    /// simples; caso contrário, parte-se em fragmentos de texto + sub-expressões
    /// (cada uma re-lexada e parseada aqui), produzindo um `Expr::Interp`.
    pub(crate) fn parse_string(&mut self, raw: &str) -> Result<Expr, ParseError> {
        use ayize_lexer::{split_interpolation_spanned, StrPart};
        let raw_parts = split_interpolation_spanned(raw);
        // Caminho rápido: nenhuma interpolação → string literal pura.
        if !raw_parts.iter().any(|(p, _)| matches!(p, StrPart::Expr(_))) {
            return Ok(Expr::Str(unquote(raw)));
        }
        // Início do `Token::Str` na fonte: os dois chamadores acabaram de o consumir, por isso
        // é o `prev_span`. `0..0` (AST sintética) mantém o comportamento antigo (relativo).
        let str_start = self.prev_span().start;
        let mut parts = Vec::with_capacity(raw_parts.len());
        for (part, offset) in raw_parts {
            match part {
                StrPart::Text(t) => parts.push(InterpPart::Text(unescape(&t))),
                StrPart::Expr(code) => {
                    // Um formato pode ter caracteres que não são tokens (`${s:'^9}`, `${x:?}`): se a
                    // interpolação não se lê inteira, lê-se até ao primeiro `:` que deixa uma
                    // expressão inteira para trás, e o resto é o formato.
                    let mut toks = match ayize_lexer::tokenize(&code) {
                        Ok(t) => t,
                        Err(e) => code
                            .match_indices(':')
                            .find_map(|(k, _)| {
                                let mut t = ayize_lexer::tokenize(&code[..k]).ok()?;
                                let mut probe = Parser::new(t.clone());
                                probe.parse_expr(0).ok().filter(|_| probe.at_end())?;
                                t.push((Token::Colon, k..k + 1));
                                Some(t)
                            })
                            .ok_or_else(|| self.error(&format!("invalid interpolation `${{{code}}}`: {e:?}")))?,
                    };
                    // O trecho foi lexado à parte: os spans saem relativos ao `${`. Desloca-os
                    // para a posição REAL na fonte, para que um diagnóstico sobre um nome dentro
                    // de `"${...}"` aponte à linha/coluna certas (antes: linha 1, coluna 0) e o
                    // LSP (referências/rename) veja o sítio certo. Uma string aninhada
                    // (`"${ f("${x}") }"`) herda o deslocamento: o sub-parser usa estes spans.
                    let shift = str_start + offset;
                    for (_, sp) in toks.iter_mut() {
                        *sp = (sp.start + shift)..(sp.end + shift);
                    }
                    let mut sub = Parser::new(toks);
                    // A sub-expressão herda a profundidade (senão `"${ "${ … }" }"`
                    // contornaria o limite) e devolve a sua altura ao pai.
                    sub.depth = self.depth;
                    sub.spelling = self.spelling.clone();
                    let expr = sub.parse_expr(0)?;
                    self.saw_infer |= sub.saw_infer;
                    // O `${...}` é UMA expressão, e depois dela só pode vir o `:` do formato
                    // (AEP-0048, §1). O `:` é o primeiro fora de `()`, `[]`, `{}` e de strings,
                    // porque o sub-parser pára nele: `"${f(x: 1)}"` continua a ser só uma chamada.
                    let mut spec = None;
                    if !sub.at_end() {
                        if sub.peek() != Some(&Token::Colon) {
                            let msg = format!("interpolation `${{{}}}` must be a single expression", code.trim());
                            return Err(sub.error(&msg));
                        }
                        // o formato é o texto depois do `:`, tal como foi escrito
                        let colon = sub.cur_span().start.saturating_sub(shift).min(code.len());
                        let raw = code.get(colon + 1..).unwrap_or("");
                        match crate::fmtspec::parse(raw) {
                            Ok(f) => spec = Some(f),
                            Err((at, why)) => {
                                let col: usize = raw.chars().take(at).map(char::len_utf8).sum();
                                let pos = shift + colon + 1 + col;
                                let msg = format!("invalid format `{raw}` in `${{{}}}`: {why}", code.trim());
                                return Err(self.error_at(&(pos..pos + 1), &msg));
                            }
                        }
                    }
                    self.height = self.height.max(sub.height);
                    parts.push(InterpPart::Expr(expr, spec));
                }
            }
        }
        Ok(Expr::Interp(parts))
    }

    /// `{ chave: expr, ... }` — o bloco do `train`. Idêntico ao corpo de um struct literal, mas
    /// sem nome.
    fn parse_ai_config(&mut self) -> Result<Vec<(TrainKey, Expr)>, ParseError> {
        self.expect(Token::LBrace)?;
        let saved = self.no_struct_literal;
        self.no_struct_literal = false;
        let mut fields = Vec::new();
        while self.peek() != Some(&Token::RBrace) {
            let fname = self.ident()?;
            if fields.iter().any(|(f, _): &(TrainKey, Expr)| f.name == fname) {
                return Err(self.given_twice(&fname));
            }
            let key = TrainKey { name: fname, span: self.prev_span() };
            self.expect(Token::Colon)?;
            let value = self.parse_expr(0)?;
            fields.push((key, value));
            if !self.eat(&Token::Comma) {
                break;
            }
        }
        self.no_struct_literal = saved;
        self.expect(Token::RBrace)?;
        Ok(fields)
    }

    /// Um nome dado duas vezes no mesmo bloco `train`/`finetune` ou na mesma chamada. Antes
    /// ganhava o último, em silêncio: `epochs: 2, epochs: 9` treinava 9. Chama-se com o nome
    /// repetido acabado de consumir, para o erro apontar a ele.
    fn given_twice(&self, name: &str) -> ParseError {
        self.error_prev(&format!("E0581: `{name}` is given twice: keep only one"))
    }

    /// `for padrão in iter [if cond]`, com o que está antes já lido.
    fn parse_comprehension(&mut self, expr: Expr, map: bool) -> Result<Expr, ParseError> {
        self.expect(Token::For)?;
        let pattern = self.parse_comp_pattern()?;
        self.expect(Token::In)?;
        let iter = Box::new(self.parse_expr(0)?);
        let cond = if self.eat(&Token::If) { Some(Box::new(self.parse_expr(0)?)) } else { None };
        Ok(Expr::ListComp { map, expr: Box::new(expr), pattern, iter, cond })
    }

    /// `true` se depois do nome vem `.P { campo: …`, `.P { ..base` ou `.P {}`: o literal de um tipo de um módulo.
    /// Olha para dentro da chaveta porque `a.b {` também pode ser um campo seguido de outra coisa.
    fn at_module_literal(&self) -> bool {
        let at = |i: usize| self.toks.get(self.pos + i).map(|(t, _)| t);
        matches!((at(0), at(1), at(2)), (Some(Token::Dot), Some(Token::Ident(_)), Some(Token::LBrace)))
            && match at(3) {
                Some(Token::RBrace | Token::DotDot) => true,
                Some(_) => at(4) == Some(&Token::Colon),
                None => false,
            }
    }

    /// `Nome { campo: valor, ... }` ou `Nome { ..base, campo: valor }` — o `Nome` já foi consumido.
    fn parse_struct_lit(&mut self, name: String) -> Result<Expr, ParseError> {
        self.expect(Token::LBrace)?;
        let saved = self.no_struct_literal;
        self.no_struct_literal = false; // valores dos campos permitem literais de struct
        let mut fields: Vec<(String, Expr)> = Vec::new();
        let base = if self.eat(&Token::DotDot) { Some(Box::new(self.parse_expr(0)?)) } else { None };
        let more = base.is_none() || self.eat(&Token::Comma);
        while more && self.peek() != Some(&Token::RBrace) {
            if self.peek() == Some(&Token::DotDot) {
                return Err(self.error("`..base` comes first: `P { ..p, x: 1 }`"));
            }
            let fname = self.ident()?;
            self.expect(Token::Colon)?;
            let value = self.parse_expr(0)?;
            fields.push((fname, value));
            if !self.eat(&Token::Comma) {
                break;
            }
        }
        self.no_struct_literal = saved;
        self.expect(Token::RBrace)?;
        Ok(Expr::StructLit { name, base, fields })
    }

    /// Trata `()` `[]` `.` `?`. Devolve `true` se consumiu algo.
    fn parse_postfix(&mut self, left: &mut Expr, tok: &Token) -> Result<bool, ParseError> {
        match tok {
            Token::LParen => {
                self.advance();
                let saved = self.no_struct_literal;
                self.no_struct_literal = false; // args de chamada permitem literais de struct
                let mut args = Vec::new();
                while self.peek() != Some(&Token::RParen) {
                    // Arg nomeado: `Ident ':'` seguido de uma expressão.
                    // Distingue-se de `expr:` em maps porque aqui estamos dentro de `(`.
                    // Arg nomeado: `label: expr` onde `label` pode ser um Ident OU uma
                    // keyword (ex.: `train: 0.8`, `data: ds`). Verifica que o próximo
                    // token é `:` (sem `::`) antes de consumir o label.
                    let is_kw_named = {
                        let next_is_colon = self.toks.get(self.pos + 1)
                            .is_some_and(|(t, _)| *t == Token::Colon);
                        let cur_is_label = match self.peek() {
                            Some(Token::Ident(_)) => true,
                            Some(t) => keyword_text(t).is_some(),
                            None => false,
                        };
                        cur_is_label && next_is_colon
                    };
                    let arg = if is_kw_named {
                        let label = match self.advance() {
                            Some(Token::Ident(s)) => s,
                            Some(ref t) => keyword_text(t).unwrap_or("").to_string(),
                            None => String::new(),
                        };
                        if args.iter().any(|a| matches!(a, CallArg::Named(n, _) if *n == label)) {
                            return Err(self.given_twice(&label));
                        }
                        self.advance(); // consume ':'
                        let val = self.parse_expr(0)?;
                        CallArg::Named(label, val)
                    } else {
                        CallArg::Positional(self.parse_expr(0)?)
                    };
                    args.push(arg);
                    if !self.eat(&Token::Comma) {
                        break;
                    }
                }
                self.no_struct_literal = saved;
                self.expect(Token::RParen)?;
                *left = Expr::Call {
                    callee: Box::new(std::mem::replace(left, Expr::Nil)),
                    args,
                };
                Ok(true)
            }
            Token::LBracket => {
                self.advance();
                let base = Box::new(std::mem::replace(left, Expr::Nil));
                *left = match self.parse_index_or_slice()? {
                    Bracket::Index(index) => Expr::Index { base, index },
                    Bracket::Slice(start, end, inclusive) => Expr::Slice { base, start, end, inclusive },
                    Bracket::Many(items) => Expr::MultiIndex { base, items },
                };
                Ok(true)
            }
            Token::Dot => {
                self.advance();
                // Aceita um identificador OU uma palavra-chave como nome de membro: depois
                // de `.` não há ambiguidade, por isso `x.set(...)`, `x.type`, `x.match` etc.
                // funcionam mesmo que `set`/`type`/… sejam palavras-chave.
                let name = match self.advance() {
                    Some(Token::Ident(name)) => name,
                    Some(tok) => match keyword_text(&tok) {
                        Some(kw) => kw.to_string(),
                        None => return Err(self.error("expected a field name after '.'")),
                    },
                    None => return Err(self.error("expected a field name after '.'")),
                };
                *left = Expr::Field { base: Box::new(std::mem::replace(left, Expr::Nil)), name };
                Ok(true)
            }
            Token::Question => {
                self.advance();
                *left = Expr::Try {
                    expr: Box::new(std::mem::replace(left, Expr::Nil)),
                };
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}
