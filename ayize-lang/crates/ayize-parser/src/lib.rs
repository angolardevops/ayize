//! Parser da Ayize — recursive descent (estrutura) + Pratt (expressões).
//!
//! Consome os `(Token, Span)` do `ayize-lexer` e produz a AST de `ast.rs`.

pub mod ast;
pub mod builtin_types;
pub mod cover;
mod consts;

/// Dobra as constantes de um programa lido sem passar pelo `parse_program` (o REPL lê item a item).
pub fn fold_consts(prog: &mut ast::Program) -> Result<(), ParseError> {
    consts::fold(prog)?;
    model::resolve_infer(prog);
    Ok(())
}
pub mod fmtspec;
pub mod model;
pub mod name;
pub mod num;
pub mod pattern;
pub mod show;
pub mod stdlib;
pub mod similar;
pub mod train;
pub mod visit;
mod expr;
mod stmt;

use ast::*;
use std::sync::Arc;
use ayize_lexer::{Span, Token};

/// Profundidade máxima de aninhamento aceite pelo parser: níveis de expressões
/// (`[[…]]`, `((…))`, `-(-(…))`, cadeias `a + b + …`, `x[0][0]…`), blocos/statements
/// (`if … { if … { … } }`), tipos (`[[[int]]]`) e padrões. Acima disto o parse
/// falha com um erro limpo em vez de abortar o processo com *stack overflow*
/// (o parser, a análise, o avaliador e o formatter são recursivos sobre a AST).
/// Como o `MAXSTACK` do parser do CPython (200 parêntesis) ou o `maxNestLev` do
/// parser do Go: código real fica muito abaixo de 1000 níveis.
pub const MAX_NESTING: usize = 256;

/// Num padrão ou numa dimensão, `9223372036854775808` (2^63) só existe como `-9223372036854775808`.
const INT_LITERAL_TOO_BIG: &str =
    "integer literal 9223372036854775808 is out of range: the maximum is 9223372036854775807, \
     and only `-9223372036854775808` = i64::MIN is valid";

#[derive(Debug, Clone, PartialEq)]
pub struct ParseError {
    pub msg: String,
    pub span: Span,
}

pub struct Parser {
    toks: Vec<(Token, Span)>,
    pos: usize,
    /// Quando `true`, um `Ident {` NÃO é lido como literal de struct (para resolver
    /// a ambiguidade com o `{` de blocos em `if cond { ... }`). Ligado ao parsear
    /// condições de `if`/`while`/`for`; desligado dentro de `(...)` e args de chamada.
    no_struct_literal: bool,
    /// Dentro de `base[…]`: um `..` antes de `,` é uma fatia aberta (`t[a.., 0]`).
    in_subscript: bool,
    /// Offsets (em bytes) onde cada linha começa, para converter o `Span` de um
    /// token na sua linha 1-indexada (tracebacks). Vazio → linhas desconhecidas (0).
    line_starts: Vec<usize>,
    /// Profundidade de recursão actual (expressões, statements, tipos, padrões).
    depth: usize,
    /// Altura (em nós) da sub-árvore parseada mais funda no contexto actual — ver
    /// `parse_expr`. Junto com `depth`, limita a altura da AST a ~[`MAX_NESTING`].
    height: usize,
    /// Os membros do item de topo em curso (`ItemLayout::members`).
    members: Vec<Span>,
    /// Ver [`Self::implied_values`].
    implied: Vec<Span>,
    /// A fonte, só para o formatter (ver [`Parser::keep_spelling`]).
    spelling: Option<Arc<str>>,
    /// Tipos declarados neste ficheiro com o nome de um alias (`struct byte`): ganham ao alias.
    shadowed: Vec<String>,
    /// Leu um `infer`: só então vale a pena procurar o tipo declarado do modelo.
    saw_infer: bool,
}

impl Parser {
    pub fn new(toks: Vec<(Token, Span)>) -> Self {
        let shadowed = toks
            .windows(2)
            .filter_map(|w| match (&w[0].0, &w[1].0) {
                (Token::Struct | Token::Enum | Token::Type | Token::Contract, Token::Ident(n)) if num::canonical(n) != n => {
                    Some(n.clone())
                }
                _ => None,
            })
            .collect();
        Self {
            spelling: None,
            shadowed,
            saw_infer: false,
            toks,
            pos: 0,
            no_struct_literal: false,
            in_subscript: false,
            line_starts: Vec::new(),
            depth: 0,
            height: 0,
            members: Vec::new(),
            implied: Vec::new(),
        }
    }

    /// Depois de parsear: o último passo de cada corpo que devolvia `nil` e passou a devolver o valor de
    /// uma chamada (AEP-0056), por ordem. É o que `ayize fix --return-nil` usa.
    pub fn implied_values(&self) -> Vec<Span> {
        let mut spans = self.implied.clone();
        spans.sort_by_key(|s| (s.start, s.end));
        spans.dedup();
        spans
    }

    /// Guarda como cada número e cada tipo foi escrito (`0xFF`, `1_000`, `byte`): o formatter não pode
    /// trocar `0xFF` por `255`. Só ele pede isto, e por isso só ele vê um [`Expr::Spelled`].
    pub fn keep_spelling(mut self, src: &str) -> Self {
        self.spelling = Some(src.into());
        self
    }

    /// `e`, com o texto do literal que o parser acabou de ler, se não for o que o formatter escreveria.
    fn spelled(&self, e: Expr) -> Expr {
        let Some(text) = self.spelling.as_ref().and_then(|s| s.get(self.prev_span())) else { return e };
        let plain = text.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'));
        if plain {
            e
        } else {
            Expr::Spelled(text.to_string(), Box::new(e))
        }
    }

    /// Associa a fonte ao parser para que os statements fiquem anotados com a sua
    /// linha (base dos tracebacks). Os entrypoints de produção usam isto; os testes
    /// que só verificam a forma da AST podem continuar com `Parser::new`.
    pub fn with_src(mut self, src: &str) -> Self {
        let mut starts = vec![0];
        for (i, b) in src.bytes().enumerate() {
            if b == b'\n' {
                starts.push(i + 1);
            }
        }
        self.line_starts = starts;
        self
    }

    /// A linha 1-indexada do token actual (0 se a fonte não foi associada).
    fn cur_line(&self) -> u32 {
        if self.line_starts.is_empty() {
            return 0;
        }
        let off = self.toks.get(self.pos).map(|(_, s)| s.start).unwrap_or(0);
        self.line_starts.partition_point(|&s| s <= off) as u32
    }

    /// O span (bytes) do token **actual** (`0..0` se já não há tokens).
    fn cur_span(&self) -> Span {
        self.toks
            .get(self.pos)
            .map(|(_, s)| s.clone())
            .unwrap_or(0..0)
    }

    /// O span (bytes) do **último token consumido** (`0..0` no início).
    fn prev_span(&self) -> Span {
        if self.pos == 0 {
            0..0
        } else {
            self.toks[self.pos - 1].1.clone()
        }
    }

    /// O fim (byte) do último token consumido — o fim natural do que acabou de
    /// ser parseado.
    fn prev_end(&self) -> usize {
        self.prev_span().end
    }

    fn peek(&self) -> Option<&Token> {
        self.toks.get(self.pos).map(|(t, _)| t)
    }

    /// `true` se já não há mais tokens (usado pelo REPL para parsear vários
    /// statements seguidos).
    pub fn at_end(&self) -> bool {
        self.peek().is_none()
    }

    fn advance(&mut self) -> Option<Token> {
        let t = self.toks.get(self.pos).map(|(t, _)| t.clone());
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    fn eat(&mut self, want: &Token) -> bool {
        if self.peek() == Some(want) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, want: Token) -> Result<(), ParseError> {
        if self.eat(&want) {
            Ok(())
        } else {
            Err(self.error(&format!("expected {:?}", want)))
        }
    }

    /// `true` se o próximo token é o literal `9223372036854775808` (lexado como
    /// `Int(i64::MIN)`) e o que vem a seguir NÃO se liga mais forte do que o `-`
    /// unário (`**`, `.`, `[`, `(`) — só aí `-9223372036854775808` é `i64::MIN`.
    fn at_min_int_literal(&self) -> bool {
        matches!(self.toks.get(self.pos), Some((Token::Int(i64::MIN), _)))
            && !matches!(
                self.toks.get(self.pos + 1).map(|(t, _)| t),
                Some(Token::Power | Token::Dot | Token::LBracket | Token::LParen)
            )
    }

    /// Erro apontado ao token JÁ consumido (o literal fora de gama).
    fn error_prev(&self, msg: &str) -> ParseError {
        ParseError { msg: msg.to_string(), span: self.prev_span() }
    }

    /// Erro apontado a um span guardado antes (ex.: o `@` de uma anotação).
    fn error_at(&self, span: &Span, msg: &str) -> ParseError {
        ParseError { msg: msg.to_string(), span: span.clone() }
    }

    fn error(&self, msg: &str) -> ParseError {
        let span = self
            .toks
            .get(self.pos)
            .map(|(_, s)| s.clone())
            .unwrap_or(0..0);
        ParseError {
            msg: msg.to_string(),
            span,
        }
    }

    /// Entra num nível de aninhamento; erro limpo acima de [`MAX_NESTING`]. Quem
    /// chama decrementa `depth` ao sair (também no caminho de erro: o parse aborta
    /// de qualquer forma, mas mantém o contador coerente para o REPL/LSP).
    fn enter_nesting(&mut self) -> Result<(), ParseError> {
        if self.depth >= MAX_NESTING {
            return Err(self.nesting_error());
        }
        self.depth += 1;
        Ok(())
    }

    fn nesting_error(&self) -> ParseError {
        // Sem parêntesis na mensagem: `improve_parse_msg` apaga os `)`.
        self.error(&format!(
            "too deeply nested — more than {MAX_NESTING} levels of nested expressions, \
             blocks or types; split it into smaller expressions or functions"
        ))
    }

    /// Consome `///` consecutivos (um por linha) e junta-os num único doc-string.
    /// Devolve `None` se não houver doc-comment.
    fn collect_doc(&mut self) -> Option<String> {
        let mut lines = Vec::new();
        while let Some(Token::DocComment(_)) = self.peek() {
            if let Some(Token::DocComment(s)) = self.advance() {
                lines.push(s);
            }
        }
        if lines.is_empty() {
            None
        } else {
            Some(lines.join("\n"))
        }
    }

    /// Consome e devolve um identificador, ou erro.
    fn ident(&mut self) -> Result<String, ParseError> {
        match self.advance() {
            Some(Token::Ident(s)) => Ok(s),
            // Todas as keywords podem ser usadas como identificadores em posição de nome.
            // Permite `let train = ...`, `fn train(dataset)`, `model.predict`, etc.
            // A disambiguação com declarações de topo é feita por contexto (parse_item_into).
            // v0.3 — construtos declarativos:
            Some(Token::Model)      => Ok("model".into()),
            Some(Token::Graph)      => Ok("graph".into()),
            Some(Token::Dataset)    => Ok("dataset".into()),
            Some(Token::Checkpoint) => Ok("checkpoint".into()),
            Some(Token::Struct)     => Ok("struct".into()),
            Some(Token::Impl)       => Ok("impl".into()),
            // v0.2 — expressões AI-nativas:
            Some(Token::Train)    => Ok("train".into()),
            Some(Token::Finetune) => Ok("finetune".into()),
            Some(Token::Infer)    => Ok("infer".into()),
            Some(Token::Embed)    => Ok("embed".into()),
            Some(Token::On)       => Ok("on".into()),
            // Outros keywords frequentemente usados como nomes
            _ => Err(self.error("expected an identifier")),
        }
    }

    /// Um bloco `{ stmt* }`. Doc-comments soltos dentro de um bloco são ignorados
    /// (os `///` documentam declarações de topo, não statements internos).
    fn parse_block(&mut self) -> Result<Block, ParseError> {
        self.expect(Token::LBrace)?;
        let mut stmts = Vec::new();
        while self.peek() != Some(&Token::RBrace) && self.peek().is_some() {
            if self.eat(&Token::Semicolon) {
                continue; // `;` é separador/terminador opcional de statements (não-op)
            }
            if matches!(self.peek(), Some(Token::DocComment(_))) {
                self.advance(); // descarta doc-comment solto
                continue;
            }
            stmts.push(self.parse_spanned_stmt()?);
        }
        // A linha do `}` ANTES de o consumir — o formatter usa-a para ancorar os
        // comentários trailing ao escopo deste bloco (não deixar migrar para o item
        // seguinte). `cur_line()` aponta ao token actual, que é agora o `RBrace`.
        let close_line = self.cur_line();
        self.expect(Token::RBrace)?;
        Ok(Block::new(stmts, close_line))
    }

    /// Um statement anotado com a sua linha **e** o seu span de bytes reais
    /// (do primeiro ao último token consumido). Usado por `parse_block`, pelos
    /// corpos de `match`/`select`, pelo modo script e pelo REPL.
    pub fn parse_spanned_stmt(&mut self) -> Result<Spanned<Stmt>, ParseError> {
        let line = self.cur_line();
        let start = self.cur_span().start;
        let node = self.parse_stmt()?;
        Ok(Spanned { line, span: start..self.prev_end(), node })
    }

    /// `nome`, já lido, com o tipo do módulo que se lhe siga: `lib` ou `lib.P` (AEP-0075 §1). Na AST é um só
    /// nome, com o ponto. O prefixo tem um só segmento.
    pub(crate) fn qualified(&mut self, name: String) -> Result<String, ParseError> {
        if !self.eat(&Token::Dot) {
            return Ok(name);
        }
        let full = format!("{name}.{}", self.ident()?);
        if self.peek() == Some(&Token::Dot) {
            return Err(self.error(&format!(
                "a type name has at most one module prefix: import the module that declares the type, instead of `{full}.…`"
            )));
        }
        Ok(full)
    }

    /// Um nome de contrato: `Show` ou `lib.Show`.
    pub(crate) fn contract_name(&mut self) -> Result<String, ParseError> {
        let name = self.ident()?;
        self.qualified(name)
    }

    /// Um tipo: `int`, `User`, `lib.User`, `tensor<T>`, `chan<T>`, `list<T>`, `?T`, `dyn`.
    pub fn parse_type(&mut self) -> Result<Type, ParseError> {
        self.enter_nesting()?;
        let r = self.parse_type_inner();
        self.depth -= 1;
        r
    }

    fn parse_type_inner(&mut self) -> Result<Type, ParseError> {
        match self.advance() {
            Some(Token::Tensor) => {
                self.expect(Token::Lt)?;
                // Aqui o nome é um dtype, e os dtypes têm os nomes deles (`tensor<f64>`).
                let t = match self.peek().cloned() {
                    Some(Token::Ident(n)) => {
                        self.advance();
                        Type::Named(n)
                    }
                    _ => self.parse_type()?,
                };
                self.expect(Token::Gt)?;
                // forma opcional: `tensor<T>[d1, d2, ...]`
                let shape = if self.eat(&Token::LBracket) {
                    let mut dims = Vec::new();
                    while self.peek() != Some(&Token::RBracket) {
                        dims.push(self.parse_dim()?);
                        if !self.eat(&Token::Comma) {
                            break;
                        }
                    }
                    self.expect(Token::RBracket)?;
                    dims
                } else {
                    Vec::new()
                };
                Ok(Type::Tensor(Box::new(t), shape))
            }
            Some(Token::Chan) => {
                self.expect(Token::Lt)?;
                let t = self.parse_type()?;
                self.expect(Token::Gt)?;
                Ok(Type::Chan(Box::new(t)))
            }
            Some(Token::List) => {
                self.expect(Token::Lt)?;
                let t = self.parse_type()?;
                self.expect(Token::Gt)?;
                Ok(Type::List(Box::new(t)))
            }
            Some(Token::Set) => {
                self.expect(Token::Lt)?;
                let t = self.parse_type()?;
                self.expect(Token::Gt)?;
                Ok(Type::Set(Box::new(t)))
            }
            // Açúcar sintático `[T]` para `list<T>` — simétrico com o literal de
            // lista `[1, 2, 3]` (como em Swift). Mais leve que `list<T>`.
            Some(Token::LBracket) => {
                let t = self.parse_type()?;
                self.expect(Token::RBracket)?;
                Ok(Type::List(Box::new(t)))
            }
            Some(Token::Dyn) => Ok(Type::Dyn),
            // `(A, B)` é um tuplo, `()` a ausência de valor, e `(T)` só agrupa.
            Some(Token::LParen) => {
                let mut ts = self.parse_type_list()?;
                Ok(if ts.len() == 1 { ts.remove(0) } else { Type::Tuple(ts) })
            }
            Some(Token::Fn) => {
                self.expect(Token::LParen)?;
                let params = self.parse_type_list()?;
                let ret = if self.eat(&Token::Arrow) { Some(Box::new(self.parse_type()?)) } else { None };
                Ok(Type::Func(params, ret))
            }
            Some(Token::Question) => Ok(Type::Optional(Box::new(self.parse_type()?))),
            Some(Token::Ident(s)) => {
                let s = self.qualified(s)?;
                // Argumentos genéricos opcionais: `Result<int, string>`, `Option<T>`,
                // `Foo<A, B>` — guardados em `Type::Applied` (para o formatter), mas
                // verificados como o nome sozinho (genéricos apagados).
                if self.eat(&Token::Lt) {
                    let mut args = Vec::new();
                    loop {
                        args.push(self.parse_type()?);
                        if !self.eat(&Token::Comma) {
                            break;
                        }
                    }
                    self.expect(Token::Gt)?;
                    return Ok(Type::Applied(s, args));
                }
                if self.spelling.is_none() && !self.shadowed.contains(&s) {
                    return Ok(Type::Named(num::canonical(&s).to_string()));
                }
                Ok(Type::Named(s))
            }
            other => Err(self.error(&format!("expected a type, found {:?}", other))),
        }
    }

    /// Tipos separados por vírgulas até ao `)`, que consome.
    fn parse_type_list(&mut self) -> Result<Vec<Type>, ParseError> {
        let mut ts = Vec::new();
        while self.peek() != Some(&Token::RParen) {
            ts.push(self.parse_type()?);
            if !self.eat(&Token::Comma) {
                break;
            }
        }
        self.expect(Token::RParen)?;
        Ok(ts)
    }

    /// Uma dimensão de tensor: um inteiro literal (`512`) ou um nome simbólico (`d`).
    fn parse_dim(&mut self) -> Result<Dim, ParseError> {
        match self.advance() {
            Some(Token::Int(i64::MIN)) => Err(self.error_prev(INT_LITERAL_TOO_BIG)),
            Some(Token::Int(n)) => Ok(Dim::Lit(n as usize)),
            Some(Token::Ident(s)) => Ok(Dim::Named(s)),
            _ => Err(self.error("expected a dimension (a name or an integer)")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AEP-0075: `lib.P` é um nome só, em qualquer sítio onde caiba um tipo, um contrato ou uma variante.
    #[test]
    fn nomes_com_o_prefixo_do_modulo() {
        let read = |s: &str| Parser::new(ayize_lexer::tokenize(s).unwrap()).parse_program();
        let p = read("fn f<T: lib.C>(p: lib.P, xs: [?lib.G<int>]) -> lib.P => p\nimpl lib.C for Q { fn m(self) => 1 }").unwrap();
        assert_eq!(p.functions[0].type_params[0].bounds, ["lib.C"]);
        assert_eq!(p.functions[0].ret, Some(Type::Named("lib.P".into())));
        assert_eq!(p.impl_blocks[0].contract.as_deref(), Some("lib.C"));
        assert!(matches!(pe("lib.P { x: 1 }"), Expr::StructLit { name, .. } if name == "lib.P"));
        assert!(matches!(pe("lib.P {}"), Expr::StructLit { name, .. } if name == "lib.P"));
        assert!(matches!(pe("lib.x"), Expr::Field { .. }));
        // Numa condição, o `{` abre o bloco: `a.b` é um campo.
        assert!(read("fn f(a) { if a.b { x: 1 } }").is_err());
        assert!(read("fn f(a) { if a.b { g() } }").is_ok());
        let Expr::Match { arms, .. } = pe("match v { lib.Tom(n) => 1, lib.Verde => 2, lib.P { x } => 3 }") else { panic!() };
        assert!(matches!(&arms[0].pattern, Pattern::Ctor(n, ps) if n == "lib.Tom" && ps.len() == 1));
        assert!(matches!(&arms[1].pattern, Pattern::Ctor(n, ps) if n == "lib.Verde" && ps.is_empty()));
        assert!(matches!(&arms[2].pattern, Pattern::Struct { name, .. } if name == "lib.P"));
        for bad in ["fn f(p: a.b.P) => p", "impl lib.P { fn m(self) => 1 }", "impl C for lib.P { fn m(self) => 1 }"] {
            assert!(read(bad).is_err(), "{bad}");
        }
    }

    fn pe(s: &str) -> Expr {
        let toks = ayize_lexer::tokenize(s).unwrap();
        Parser::new(toks).parse_expr(0).unwrap()
    }

    /// `(declarações, statements do main implícito)` de um script.
    fn script(s: &str) -> (usize, usize) {
        let p = Parser::new(ayize_lexer::tokenize(s).unwrap()).parse_script().unwrap();
        let main = p.functions.iter().find(|f| f.name == "main").map_or(0, |f| f.body.stmts.len());
        (p.item_order.len(), main)
    }

    #[test]
    fn um_nome_dado_duas_vezes_e_erro() {
        let erro = |s: &str| Parser::new(ayize_lexer::tokenize(s).unwrap()).parse_expr(0).map(|_| ()).unwrap_err();
        for s in ["train m { epochs: 2, epochs: 9 }", "finetune m { lr: 1, lr: 2 }", "f(epochs: 1, epochs: 2)"] {
            let e = erro(s);
            assert!(e.msg.starts_with("E0581") && e.msg.contains("given twice"), "{s}: {}", e.msg);
            // aponta ao segundo nome, não ao primeiro
            let nome = &s[e.span.clone()];
            assert_eq!(e.span.start, s.rfind(nome).unwrap(), "{s}");
        }
        // o mesmo nome em blocos ou chamadas diferentes não é repetição
        pe("f(lr: g(lr: 1), x: train m { lr: 2 })");
    }

    #[test]
    fn nomes_de_modulo_no_topo_de_um_script() {
        for k in ["model", "graph", "dataset", "checkpoint"] {
            assert_eq!(script(&format!("{k}.f(1)")), (0, 1), "{k}.f(1)");
            assert_eq!(script(&format!("/// doc\n{k}.f(1)")), (0, 1), "doc + {k}.f(1)");
            assert_eq!(script(&format!("{k} = 2")), (0, 1), "{k} = 2");
            assert_eq!(script(k), (0, 1), "{k} sozinho");
        }
        // Com um nome a seguir continuam a ser declarações.
        for d in ["model M { a: 1 }", "/// doc\ndataset D { a: 1 }", "@model model M { a: 1 }", "checkpoint C { a: 1 }", "graph G { a -> b }"] {
            assert_eq!(script(d), (1, 0), "{d}");
        }
    }

    fn pt(s: &str) -> Type {
        let toks = ayize_lexer::tokenize(s).unwrap();
        Parser::new(toks).parse_type().unwrap()
    }

    #[test]
    fn palavra_chave_como_nome_de_metodo() {
        // `x.set(1)`, `e.is("io")`, `df.select(...)`, `t.type` — depois de `.` uma
        // palavra-chave é um nome de membro válido (não colide com a keyword).
        for src in ["x.set(1)", "e.is(\"io\")", "df.select(\"a\")", "obj.match(1)", "v.type"] {
            let toks = ayize_lexer::tokenize(src).unwrap();
            assert!(Parser::new(toks).parse_expr(0).is_ok(), "falhou a parsear `{src}`");
        }
        // confirma a estrutura: `x.set(1)` → Call sobre Field "set".
        match pe("x.set(1)") {
            Expr::Call { callee, .. } => match *callee {
                Expr::Field { name, .. } => assert_eq!(name, "set"),
                other => panic!("esperava Field, veio {other:?}"),
            },
            other => panic!("esperava Call, veio {other:?}"),
        }
    }

    #[test]
    fn comentario_de_bloco_e_ignorado() {
        let toks = ayize_lexer::tokenize("1 /* nota */ + /* outra\nmultilinha */ 2").unwrap();
        // os comentários não geram tokens: sobra `1 + 2`.
        assert_eq!(toks.len(), 3);
    }

    #[test]
    fn literal_de_bytes() {
        let parse = |src: &str| Parser::new(ayize_lexer::tokenize(src).unwrap()).parse_expr(0);
        let bytes = |src: &str| match parse(src) {
            Ok(Expr::Bytes(b)) => b,
            other => panic!("`{src}`: {other:?}"),
        };
        assert_eq!(bytes(r#"b"a\n\x00\xFf\"${x}""#), b"a\n\x00\xff\"${x}");
        // O inverso (o do `ayize fmt` e do `print`) volta aos mesmos bytes, para todos os valores.
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(bytes(&format!("b\"{}\"", crate::ast::escape_bytes(&all))), all);
        for (src, want) in [
            (r#"b"\q""#, "unknown escape"),
            (r#"b"\x1""#, "two hex digits"),
            (r#"b"\x+1""#, "two hex digits"),
            (r#"b"é""#, "not ASCII"),
        ] {
            let e = format!("{:?}", parse(src).unwrap_err());
            assert!(e.contains(want), "`{src}`: {e}");
        }
        assert!(ayize_lexer::tokenize(r#"b"aberto"#).is_err());
        // `b` sozinho continua a ser um nome.
        assert!(matches!(parse("b"), Ok(Expr::Ident(n, _)) if n == "b"));
    }

    #[test]
    fn match_parse() {
        let toks = ayize_lexer::tokenize("match n { 1 => print(1), \"a\" => print(2), _ => print(0) }").unwrap();
        match Parser::new(toks).parse_stmt().unwrap() {
            Stmt::Match { arms, .. } => {
                assert_eq!(arms.len(), 3);
                assert!(matches!(arms[0].pattern, Pattern::Int(1)));
                assert!(matches!(&arms[1].pattern, Pattern::Str(s) if s == "a"));
                assert!(matches!(arms[2].pattern, Pattern::Wildcard));
            }
            other => panic!("esperava match, veio {other:?}"),
        }
    }

    #[test]
    fn set_index_parse() {
        // `xs[1] = 9` → Stmt::SetIndex; `xs[0] += 1` → SetIndex com Binary.
        let toks = ayize_lexer::tokenize("xs[1] = 9").unwrap();
        assert!(matches!(Parser::new(toks).parse_stmt().unwrap(), Stmt::SetIndex { .. }));
        let toks = ayize_lexer::tokenize("xs[0] += 1").unwrap();
        match Parser::new(toks).parse_stmt().unwrap() {
            // v0.4: já não desugara — é um `CompoundAssign` cujo alvo é o lugar `xs[0]`.
            Stmt::CompoundAssign { target: Expr::Index { .. }, op: BinOp::Add, .. } => {}
            other => panic!("esperava CompoundAssign sobre Index, veio {other:?}"),
        }
    }

    #[test]
    fn lambda_parse() {
        // `fn(x) => x + 1` — corpo conciso vira `{ return x + 1 }`.
        match pe("fn(x) => x + 1") {
            Expr::Lambda { params, types, body, .. } => {
                assert_eq!(&params[..], ["x"]);
                assert!(types.is_none());
                assert_eq!(body.len(), 1);
                assert!(matches!(body[0].node, Stmt::Return(Some(_))));
            }
            other => panic!("esperava lambda, veio {other:?}"),
        }
        // bloco: `fn(a, b) { return a }`
        assert!(matches!(pe("fn(a, b) { return a }"), Expr::Lambda { .. }));
        // as anotações ficam, uma por parâmetro
        match pe("fn(a: int, b) -> [int] => a") {
            Expr::Lambda { types: Some(t), .. } => {
                assert_eq!(t.params, [Some(Type::Named("int".into())), None]);
                assert_eq!(t.ret, Some(Type::List(Box::new(Type::Named("int".into())))));
            }
            other => panic!("esperava anotações, veio {other:?}"),
        }
    }

    #[test]
    fn compound_assign_e_no_proprio() {
        // v0.4: `x += 1` já NÃO desugara — é um `Stmt::CompoundAssign` (nó próprio), para
        // o avaliador avaliar o lugar uma só vez e o formatter imprimir `+=`.
        let toks = ayize_lexer::tokenize("x += 1").unwrap();
        match Parser::new(toks).parse_stmt().unwrap() {
            Stmt::CompoundAssign { target, op, value } => {
                assert!(matches!(target, Expr::Ident(ref n, _) if n == "x"));
                assert_eq!(op, BinOp::Add);
                assert!(matches!(value, Expr::Int(1)));
            }
            other => panic!("esperava CompoundAssign, veio {other:?}"),
        }
    }

    #[test]
    fn in_e_binop_nao_desugara() {
        // v0.4: `x in xs` vira `Binary { op: In }`, não `xs.contains(x)`.
        let toks = ayize_lexer::tokenize("x in xs").unwrap();
        match Parser::new(toks).parse_expr(0).unwrap() {
            Expr::Binary { op: BinOp::In, left, right } => {
                assert!(matches!(*left, Expr::Ident(ref n, _) if n == "x"));
                assert!(matches!(*right, Expr::Ident(ref n, _) if n == "xs"));
            }
            other => panic!("esperava Binary In, veio {other:?}"),
        }
    }

    #[test]
    fn bracket_type_e_acucar_de_list() {
        // `[T]` é exactamente `list<T>` (mesma AST).
        assert_eq!(pt("[Int]"), pt("list<Int>"));
        assert!(matches!(pt("[String]"), Type::List(_)));
        // aninhado: `[[Int]]` → lista de listas
        match pt("[[Int]]") {
            Type::List(inner) => assert!(matches!(*inner, Type::List(_))),
            other => panic!("esperava lista aninhada, veio {other:?}"),
        }
        // dentro de outros tipos: `?[Int]` (opcional de lista)
        assert!(matches!(pt("?[Int]"), Type::Optional(_)));
        // tuplos, `()`, agrupamento e funções
        assert!(matches!(pt("(int, string)"), Type::Tuple(ts) if ts.len() == 2));
        assert!(matches!(pt("()"), Type::Tuple(ts) if ts.is_empty()));
        assert_eq!(pt("(int)"), Type::Named("int".into()));
        assert!(matches!(pt("fn(int, [float]) -> bool"), Type::Func(ps, Some(_)) if ps.len() == 2));
        assert!(matches!(pt("fn()"), Type::Func(ps, None) if ps.is_empty()));
        assert!(matches!(pt("?fn(int) -> int"), Type::Optional(t) if matches!(*t, Type::Func(..))));
    }

    #[test]
    fn tuplo_vs_agrupamento() {
        // `(e)` é só agrupamento; `(a, b)` é um tuplo; `()` é o tuplo vazio.
        assert!(!matches!(pe("(1 + 2)"), Expr::Tuple(_)));
        match pe("(1, 2, 3)") {
            Expr::Tuple(items) => assert_eq!(items.len(), 3),
            other => panic!("esperava tuplo, veio {other:?}"),
        }
        match pe("()") {
            Expr::Tuple(items) => assert!(items.is_empty()),
            other => panic!("esperava tuplo vazio, veio {other:?}"),
        }
        // vírgula final tolerada
        assert!(matches!(pe("(1, 2,)"), Expr::Tuple(_)));
    }

    #[test]
    fn mapa_literal() {
        // `{}` é o mapa vazio; `{k: v, ...}` é um mapa (vírgula final tolerada).
        match pe("{}") {
            Expr::Map(pairs) => assert!(pairs.is_empty()),
            other => panic!("esperava mapa vazio, veio {other:?}"),
        }
        match pe("{\"a\": 1, \"b\": 2,}") {
            Expr::Map(pairs) => assert_eq!(pairs.len(), 2),
            other => panic!("esperava mapa, veio {other:?}"),
        }
    }

    #[test]
    fn matmul_liga_mais_que_soma() {
        // a + b @ c  ==  a + (b @ c)
        match pe("a + b @ c") {
            Expr::Binary {
                op: BinOp::Add,
                right,
                ..
            } => {
                assert!(matches!(
                    *right,
                    Expr::Binary {
                        op: BinOp::MatMul,
                        ..
                    }
                ));
            }
            other => panic!("esperava Add no topo, veio {:?}", other),
        }
    }

    #[test]
    fn estrela_liga_mais_que_soma() {
        // 2 + 3 * 4  ==  2 + (3 * 4)
        match pe("2 + 3 * 4") {
            Expr::Binary {
                op: BinOp::Add,
                right,
                ..
            } => {
                assert!(matches!(*right, Expr::Binary { op: BinOp::Mul, .. }))
            }
            other => panic!("{:?}", other),
        }
    }

    #[test]
    fn power_associa_a_direita() {
        // 2 ** 3 ** 2  ==  2 ** (3 ** 2)
        match pe("2 ** 3 ** 2") {
            Expr::Binary {
                op: BinOp::Pow,
                right,
                ..
            } => {
                assert!(matches!(*right, Expr::Binary { op: BinOp::Pow, .. }))
            }
            other => panic!("{:?}", other),
        }
    }

    #[test]
    fn pipe_e_o_mais_fraco() {
        // a + b |> f  ==  (a + b) |> f
        match pe("a + b |> f") {
            Expr::Binary {
                op: BinOp::Pipe,
                left,
                ..
            } => {
                assert!(matches!(*left, Expr::Binary { op: BinOp::Add, .. }))
            }
            other => panic!("{:?}", other),
        }
    }

    #[test]
    fn chamada_campo_try() {
        // x.f(1)?  ->  Try(Call(Field(x, "f"), [1]))
        assert!(matches!(pe("x.f(1)?"), Expr::Try { .. }));
    }

    #[test]
    fn parseia_funcao() {
        let toks = ayize_lexer::tokenize("fn add(a: int, b: int) -> int { return a + b }").unwrap();
        let f = Parser::new(toks).parse_function().unwrap();
        assert_eq!(f.name, "add");
        assert_eq!(f.params.len(), 2);
        assert!(f.ret.is_some());
        assert_eq!(f.body.len(), 1);
    }

    #[test]
    fn let_mut_com_tipo() {
        let toks = ayize_lexer::tokenize("let mut x: int = 5").unwrap();
        match Parser::new(toks).parse_stmt().unwrap() {
            Stmt::Let {
                name, mutable, ty, ..
            } => {
                assert_eq!(name, "x");
                assert!(mutable);
                assert!(ty.is_some());
            }
            other => panic!("{:?}", other),
        }
    }

    #[test]
    fn type_decl_com_campos_e_metodos() {
        let toks = ayize_lexer::tokenize(
            "type User { name: string age: int fn greet(self) -> string { return self.name } }",
        )
        .unwrap();
        let prog = Parser::new(toks).parse_program().unwrap();
        assert_eq!(prog.types.len(), 1);
        let t = &prog.types[0];
        assert_eq!(t.name, "User");
        assert_eq!(t.fields.len(), 2);
        assert_eq!(t.fields[0].name, "name");
        assert_eq!(t.methods.len(), 1);
        assert_eq!(t.methods[0].name, "greet");
    }

    #[test]
    fn semicolon_e_separador_e_terminador_opcional() {
        // `;` separa statements na mesma linha, termina um statement, e
        // `;` extra / final / entre declarações de topo são no-ops.
        let src = "import a;\nfn main() { let mut x = 0; x = x + 1;; let y = x + 1\n return y; }";
        let toks = ayize_lexer::tokenize(src).unwrap();
        let prog = Parser::new(toks).parse_program().unwrap();
        assert_eq!(prog.functions.len(), 1);
        // 3 statements reais no corpo (os `;` extra não geram statements vazios)
        assert_eq!(prog.functions[0].body.len(), 4);
        // sem `;`, a mesma semântica continua a funcionar
        let toks2 =
            ayize_lexer::tokenize("fn main() { let mut x = 0\n x = x + 1\n return x }").unwrap();
        assert_eq!(
            Parser::new(toks2).parse_program().unwrap().functions[0]
                .body
                .len(),
            3
        );
    }

    #[test]
    fn struct_literal_vs_bloco_de_if() {
        // `if cond { }` — cond NÃO é um literal de struct
        let toks = ayize_lexer::tokenize("if ok { return 1 }").unwrap();
        assert!(matches!(
            Parser::new(toks).parse_stmt().unwrap(),
            Stmt::If { .. }
        ));
        // `let p = P { x: 1 }` — AQUI é um literal de struct
        let toks = ayize_lexer::tokenize("let p = P { x: 1 }").unwrap();
        match Parser::new(toks).parse_stmt().unwrap() {
            Stmt::Let {
                value: Expr::StructLit { name, .. },
                ..
            } => assert_eq!(name, "P"),
            other => panic!("expected a struct literal, got {other:?}"),
        }
    }

    #[test]
    fn nil_literal_e_if_let() {
        assert!(matches!(pe("nil"), Expr::Nil));
        let toks = ayize_lexer::tokenize("if let v = o { return v } else { return 0 }").unwrap();
        match Parser::new(toks).parse_stmt().unwrap() {
            Stmt::IfLet {
                name, else_block, ..
            } => {
                assert_eq!(name, "v");
                assert!(else_block.is_some());
            }
            other => panic!("expected IfLet, got {other:?}"),
        }
    }

    #[test]
    fn doc_comment_anexa_a_funcao() {
        let toks = ayize_lexer::tokenize(
            "/// Soma dois inteiros.\n/// Devolve a + b.\nfn add(a, b) { return a + b }",
        )
        .unwrap();
        let f = Parser::new(toks).parse_function().unwrap();
        assert_eq!(f.name, "add");
        assert_eq!(
            f.doc.as_deref(),
            Some("Soma dois inteiros.\nDevolve a + b.")
        );
    }

    #[test]
    fn funcao_sem_doc_tem_doc_none() {
        let toks = ayize_lexer::tokenize("fn f() { return 1 }").unwrap();
        assert_eq!(Parser::new(toks).parse_function().unwrap().doc, None);
    }

    #[test]
    fn tipo_generico_parseia_e_ignora_args() {
        // `Result<int, string>` e `Option<T>` em anotações de tipo (tipagem gradual).
        for src in [
            "fn d(a: int, b: int) -> Result<int, string> { return Ok(a / b) }",
            "fn f(x: Option<int>) -> Foo<A, B> { return x }",
        ] {
            let toks = ayize_lexer::tokenize(src).unwrap();
            assert!(Parser::new(toks).parse_function().is_ok(), "falhou: {src}");
        }
    }

    #[test]
    fn spans_reais_registados_na_ast() {
        // Fundação da fase 1 de spans: o parser regista o byte-span real de cada
        // statement, do nome de cada declaração e de cada identificador.
        let src = "import log\nfn soma(a, b) {\n    return a + b\n}";
        let toks = ayize_lexer::tokenize(src).unwrap();
        let prog = Parser::new(toks).with_src(src).parse_program().unwrap();
        // import: span do statement completo
        assert_eq!(prog.imports[0].span, 0..10);
        assert_eq!(&src[prog.imports[0].span.clone()], "import log");
        // fn: name_span aponta para `soma`; params para `a` e `b`
        let f = &prog.functions[0];
        assert_eq!(&src[f.name_span.clone()], "soma");
        assert_eq!(&src[f.params[0].name_span.clone()], "a");
        assert_eq!(&src[f.params[1].name_span.clone()], "b");
        // statement: span cobre `return a + b`; linha continua correcta
        let st = &f.body[0];
        assert_eq!(&src[st.span.clone()], "return a + b");
        assert_eq!(st.line, 3);
        // identificadores dentro da expressão têm o span do token
        if let Stmt::Return(Some(Expr::Binary { left, right, .. })) = &st.node {
            let (Expr::Ident(_, la), Expr::Ident(_, rb)) = (left.as_ref(), right.as_ref()) else {
                panic!("esperava Ident + Ident");
            };
            assert_eq!(&src[la.clone()], "a");
            assert_eq!(&src[rb.clone()], "b");
        } else {
            panic!("esperava return binário");
        }
        // AST sintética: no_span marca span desconhecido (0..0)
        let s = Spanned::no_span(1, Stmt::Break);
        assert_eq!(s.span, 0..0);
    }

    #[test]
    fn while_loop_break_continue() {
        fn stmt(s: &str) -> Stmt {
            let toks = ayize_lexer::tokenize(s).unwrap();
            Parser::new(toks).parse_stmt().unwrap()
        }
        assert!(matches!(
            stmt("while i < 5 { i = i + 1 }"),
            Stmt::While { .. }
        ));
        assert!(matches!(stmt("loop { break }"), Stmt::Loop { .. }));
        assert!(matches!(stmt("break"), Stmt::Break));
        assert!(matches!(stmt("continue"), Stmt::Continue));
    }

    /// Regressão (auditoria 2026-12): 2M de `[` aninhados abortavam `run`/`check` com
    /// *stack overflow* (exit 134) e o `fmt` abortava já aos 10k. Agora acima de
    /// `MAX_NESTING` o parse falha com um erro limpo — e abaixo continua a funcionar.
    /// (Em release, `MAX_NESTING` níveis cabem em < 1 MiB de stack; em debug os
    /// frames são ~10× maiores, por isso o teste corre numa thread de 32 MiB.)
    #[test]
    fn aninhamento_profundo_e_erro_limpo_nao_stack_overflow() {
        std::thread::Builder::new()
            .stack_size(32 << 20)
            .spawn(aninhamento_profundo)
            .unwrap()
            .join()
            .unwrap();
    }

    fn aninhamento_profundo() {
        fn parse(src: &str) -> Result<Program, ParseError> {
            Parser::new(ayize_lexer::tokenize(src).unwrap()).parse_script()
        }
        let n = MAX_NESTING;
        let deep: Vec<(&str, String)> = vec![
            ("lista", format!("let y = {}1{}", "[".repeat(n), "]".repeat(n))),
            ("parens", format!("let y = {}1{}", "(".repeat(n), ")".repeat(n))),
            ("unário", format!("let y = {}1", "-".repeat(n))),
            ("cadeia +", format!("let y = {}", vec!["1"; n + 1].join(" + "))),
            ("potência", format!("let y = {}", vec!["2"; n + 1].join(" ** "))),
            ("índices", format!("let y = x{}", "[0]".repeat(n))),
            ("chamadas", format!("let y = f{}", "()".repeat(n))),
            ("campos", format!("let y = x{}", ".a".repeat(n))),
            ("blocos", format!("{}1{}", "if true { ".repeat(n), " }".repeat(n))),
            ("else if", format!("if a {{ 1 }}{} else {{ 2 }}", " else if a { 1 }".repeat(n))),
            ("lambdas", format!("let y = {}1", "fn() => ".repeat(n))),
            ("tipos", format!("fn f(x: {}int{}) {{ }}", "[".repeat(n), "]".repeat(n))),
        ];
        for (what, src) in &deep {
            let e = parse(src).expect_err(what);
            assert!(e.msg.contains("too deeply nested"), "{what}: {}", e.msg);
        }
        // muito acima do limite (o caso da auditoria): erro, não abort.
        let huge = format!("let y = {}1{}", "[".repeat(2_000_000), "]".repeat(2_000_000));
        assert!(parse(&huge).unwrap_err().msg.contains("too deeply nested"));
        // abaixo do limite: continua válido.
        let m = MAX_NESTING - 10;
        assert!(parse(&format!("let y = {}1{}", "[".repeat(m), "]".repeat(m))).is_ok());
        assert!(parse(&format!("{}1{}", "if true { ".repeat(m), " }".repeat(m))).is_ok());
        assert!(parse(&format!("let y = {}", vec!["1"; m].join(" + "))).is_ok());
        assert!(parse(&format!("let y = x{}", ".a".repeat(m))).is_ok());
        // muitos IRMÃOS não contam como aninhamento.
        let wide = format!(
            "let y = [{}]\n{}",
            vec!["1 + 1"; 50_000].join(", "),
            "let z = 1\n".repeat(5_000)
        );
        assert!(parse(&wide).is_ok());
    }

    #[test]
    fn nomes_dentro_de_interpolacao_tem_span_absoluto() {
        // Antes, o trecho `${...}` era re-lexado à parte e os spans saíam relativos a ele:
        // um E0425 sobre `zz` apontava à linha 1, coluna 0 do ficheiro.
        let src = "let s = \"café ${n + zz} e ${\"in ${yy}\"}\"";
        let e = match Parser::new(ayize_lexer::tokenize(src).unwrap()).parse_stmt().unwrap() {
            Stmt::Let { value, .. } => value,
            other => panic!("esperava let, veio {other:?}"),
        };
        let mut idents = Vec::new();
        fn walk(e: &Expr, out: &mut Vec<(String, Span)>) {
            match e {
                Expr::Ident(n, sp) => out.push((n.to_string(), sp.clone())),
                Expr::Binary { left, right, .. } => {
                    walk(left, out);
                    walk(right, out);
                }
                Expr::Interp(parts) => {
                    for p in parts {
                        if let InterpPart::Expr(x, _) = p {
                            walk(x, out);
                        }
                    }
                }
                _ => {}
            }
        }
        walk(&e, &mut idents);
        assert_eq!(idents.len(), 3, "{idents:?}");
        for (name, sp) in idents {
            assert_eq!(&src[sp.clone()], name, "span de `{name}` não aponta ao nome: {sp:?}");
        }
    }
}
