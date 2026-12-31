//! Funções e statements via recursive descent.

use crate::model::CASE;
use crate::ast::*;
use crate::name::Name;
use crate::{ParseError, Parser};
use ayize_lexer::{Span, Token};

/// Converte keywords da v0.3 em strings para `collect_annotations`.
fn keyword_as_str(t: &Token) -> Option<&'static str> {
    match t {
        Token::Model      => Some("model"),
        Token::Struct     => Some("struct"),
        Token::Graph      => Some("graph"),
        Token::Dataset    => Some("dataset"),
        Token::Checkpoint => Some("checkpoint"),
        Token::Impl       => Some("impl"),
        Token::Train      => Some("train"),
        Token::Finetune   => Some("finetune"),
        Token::Infer      => Some("infer"),
        Token::Embed      => Some("embed"),
        // embedding/optimizer/tokenizer/scheduler permanecem como Ident
        _ => None,
    }
}

/// Mapeia um token de atribuição composta ao operador binário correspondente.
fn compound_op(t: &Token) -> Option<BinOp> {
    match t {
        Token::PlusEq => Some(BinOp::Add),
        Token::MinusEq => Some(BinOp::Sub),
        Token::StarEq => Some(BinOp::Mul),
        Token::SlashEq => Some(BinOp::Div),
        Token::PercentEq => Some(BinOp::Mod),
        _ => None,
    }
}

/// A anotação que promete uma função sem efeitos (AEP-0058).
const PURE: &str = "pure";

impl Parser {
    /// `[/// doc]* fn nome(params) [-> tipo] { ... }`
    pub fn parse_function(&mut self) -> Result<Function, ParseError> {
        let doc = self.collect_doc(); // doc-comments que precedem a função
        self.parse_function_with_doc(doc)
    }

    /// Como `parse_function`, mas com o doc-comment já recolhido pelo chamador.
    /// `<T, U: Show + Eq>` opcional depois do nome de uma declaração. Vazio se não houver
    /// `<`. Nomes repetidos são erro (dois `T` na mesma lista seriam ambíguos).
    pub(crate) fn parse_type_params(&mut self) -> Result<Vec<TypeParam>, ParseError> {
        let mut out: Vec<TypeParam> = Vec::new();
        if !self.eat(&Token::Lt) {
            return Ok(out);
        }
        while self.peek() != Some(&Token::Gt) {
            let span = self.cur_span();
            let name = self.ident()?;
            if out.iter().any(|t| t.name == name) {
                return Err(self.error_prev(&format!("type parameter `{name}` is declared twice")));
            }
            let mut bounds = Vec::new();
            if self.eat(&Token::Colon) {
                loop {
                    bounds.push(self.contract_name()?);
                    if !self.eat(&Token::Plus) {
                        break;
                    }
                }
            }
            out.push(TypeParam { name, bounds, span });
            if !self.eat(&Token::Comma) {
                break;
            }
        }
        self.expect(Token::Gt)?;
        if out.is_empty() {
            return Err(self.error_prev("empty type parameter list `<>` — remove it or name a parameter"));
        }
        Ok(out)
    }

    pub fn parse_function_with_doc(&mut self, doc: Option<String>) -> Result<Function, ParseError> {
        self.expect(Token::Fn)?;
        let name_span = self.cur_span();
        let name = self.ident()?;
        let type_params = self.parse_type_params()?;
        self.expect(Token::LParen)?;

        let mut params: Vec<Param> = Vec::new();
        let mut opens = Vec::new();
        while self.peek() != Some(&Token::RParen) {
            let pspan = self.cur_span();
            let pname = self.parse_param_name(&|n| params.iter().any(|p| p.name.as_str() == n), &mut opens)?;
            let ty = if self.eat(&Token::Colon) {
                Some(self.parse_type()?)
            } else {
                None
            };
            params.push(Param { name: pname.into(), name_span: pspan, ty });
            if !self.eat(&Token::Comma) {
                break;
            }
        }
        self.expect(Token::RParen)?;

        let ret = if self.eat(&Token::Arrow) {
            Some(self.parse_type()?)
        } else {
            None
        };
        let gives = ret.as_ref().is_some_and(|t| !t.is_unit());
        let body = self.parse_fn_body(gives, opens)?;
        // Com outro tipo, acabar numa chamada sem `return` já era E0555: nada mudou.
        if !matches!(&ret, Some(Type::Optional(_) | Type::Dyn)) {
            self.forget_implied(&body);
        }
        Ok(Function {
            name,
            name_span,
            type_params,
            params,
            ret,
            body: std::sync::Arc::new(body),
            doc,
            pure: false,
            annotations: Vec::new(),
        })
    }

    /// O corpo de uma função: `{ ... }` ou `=> expr`, que é `{ return expr }`. `gives`: um corpo com
    /// chavetas devolve a sua última expressão. `opens` desfaz os parâmetros escritos como padrões.
    pub(crate) fn parse_fn_body(&mut self, gives: bool, opens: Vec<Spanned<Stmt>>) -> Result<Block, ParseError> {
        let mut body: Block = if self.eat(&Token::FatArrow) {
            let line = self.cur_line();
            let start = self.cur_span().start;
            let e = self.parse_expr(0)?;
            let span = start..self.prev_end();
            // Sem chavetas: `close_line = 0` (via `From<Vec>`).
            vec![Spanned { line, span, node: Stmt::Return(Some(e)) }].into()
        } else {
            let mut b = self.parse_block()?;
            if gives {
                if b.ends_in_call() {
                    self.implied.extend(b.last().map(|s| s.span.clone()));
                }
                b.give_last();
            }
            b
        };
        body.stmts.splice(0..0, opens);
        Ok(body)
    }

    fn forget_implied(&mut self, body: &Block) {
        if self.implied.last().is_some_and(|s| body.last().is_some_and(|l| l.span == *s)) {
            self.implied.pop();
        }
    }

    /// `@pure fn nome(…) …` dentro de um corpo: outra anotação não teria efeito.
    fn parse_pure_local_fn(&mut self) -> Result<Stmt, ParseError> {
        let at = self.cur_span();
        let anns = self.collect_annotations()?;
        if self.peek() != Some(&Token::Fn) {
            return Err(self.error_at(&at, &format!("E0618: annotation `@{}` must be followed by a `fn`", anns[0])));
        }
        self.check_annotations(&anns, &at)?;
        self.parse_local_fn(true)
    }

    /// `fn nome(…) …` dentro de um corpo.
    fn parse_local_fn(&mut self, pure: bool) -> Result<Stmt, ParseError> {
        let f = self.parse_function_with_doc(None)?;
        self.forget_implied(&f.body); // não as havia antes
        let name: Name = f.name.into();
        let types: Vec<_> = f.params.iter().map(|p| p.ty.clone()).collect();
        let types = (f.ret.is_some() || types.iter().any(Option::is_some))
            .then(|| std::sync::Arc::new(crate::ast::LambdaTypes { params: types, ret: f.ret }));
        let def = crate::ast::LocalFn {
            name,
            type_params: f.type_params,
            params: f.params.iter().map(|p| p.name_span.clone()).collect(),
            pure,
        };
        let value = Expr::Lambda {
            params: f.params.iter().map(|p| p.name).collect(),
            types,
            body: f.body,
            def: Some(std::sync::Arc::new(def)),
        };
        Ok(Stmt::Let { name, name_span: f.name_span, mutable: false, ty: None, value })
    }

    /// `if let nome = expr { ... } [else { ... }]`  ou  `if cond { ... } [else ...]`
    fn parse_if(&mut self) -> Result<Stmt, ParseError> {
        self.expect(Token::If)?;
        // `if let nome = expr { ... }` — desempacotamento seguro de um opcional.
        if self.eat(&Token::Let) {
            let name = self.ident()?;
            self.expect(Token::Eq)?;
            let expr = self.parse_cond_expr()?;
            let then_block = self.parse_block()?;
            let else_block = self.parse_else()?;
            return Ok(Stmt::IfLet {
                name: name.into(),
                expr,
                then_block,
                else_block,
            });
        }
        let cond = self.parse_cond_expr()?;
        let then_block = self.parse_block()?;
        let else_block = self.parse_else()?;
        Ok(Stmt::If {
            cond,
            then_block,
            else_block,
        })
    }

    /// Parseia uma expressão de condição/iterador: o `{` seguinte é o bloco, NÃO um
    /// literal de struct (desambigua `if cond {` de `Nome {`).
    pub(crate) fn parse_cond_expr(&mut self) -> Result<Expr, ParseError> {
        self.no_struct_literal = true;
        let e = self.parse_expr(0);
        self.no_struct_literal = false;
        e
    }

    /// O `else` opcional (com encadeamento `else if`), partilhado por `if` e `if let`.
    pub(crate) fn parse_else(&mut self) -> Result<Option<Block>, ParseError> {
        if self.eat(&Token::Else) {
            if self.peek() == Some(&Token::If) {
                // else if → bloco com um único `if` (anotado com a sua linha e span).
                // Sem chavetas próprias: `close_line = 0` (o `}` pertence ao `if` interno).
                Ok(Some(vec![self.parse_spanned_stmt()?].into()))
            } else {
                Ok(Some(self.parse_block()?))
            }
        } else {
            Ok(None)
        }
    }

    /// `match expr { padrão => corpo, ... }`. O corpo é um bloco `{ … }` ou um único
    /// statement; vírgula opcional entre braços.
    fn parse_match(&mut self) -> Result<Stmt, ParseError> {
        self.advance(); // 'match'
        let scrutinee = self.parse_cond_expr()?; // sem literais de struct na cabeça
        let arms = self.parse_match_arms()?;
        Ok(Stmt::Match { scrutinee, arms })
    }

    /// Os braços de um `match`: `{ padrão => corpo, ... }` (vírgula opcional). O corpo
    /// é um bloco `{ … }` ou um único statement. Partilhado por `match`-statement e
    /// `match`-expressão.
    pub fn parse_match_arms(&mut self) -> Result<Vec<MatchArm>, ParseError> {
        self.expect(Token::LBrace)?;
        let mut arms = Vec::new();
        while self.peek() != Some(&Token::RBrace) && self.peek().is_some() {
            let pattern = self.parse_pattern()?;
            let guard = if self.eat(&Token::If) { Some(self.parse_expr(0)?) } else { None };
            self.expect(Token::FatArrow)?;
            let body = if self.peek() == Some(&Token::LBrace) {
                self.parse_block()?
            } else {
                // Braço `p => stmt` sem chavetas: `close_line = 0`. O formatter
                // reimprime-o na forma com chavetas; os leading do braço são emitidos
                // pela sua própria linha, não por este `close_line`.
                let start = self.pos;
                match self.parse_spanned_stmt() {
                    Ok(_) if self.peek() == Some(&Token::FatArrow) => return Err(self.swallowed_arm(start, None)),
                    Ok(s) => vec![s].into(),
                    Err(e) => return Err(self.swallowed_arm(start, Some(e))),
                }
            };
            arms.push(MatchArm { pattern, guard, body });
            self.eat(&Token::Comma); // vírgula opcional
        }
        self.expect(Token::RBrace)?;
        Ok(arms)
    }

    /// O erro de um braço sem chavetas que engoliu o padrão seguinte: em `1 => f (a, b) => …` falta a
    /// vírgula, e `f(a, b)` lê-se como uma chamada. Se não foi isso, fica o erro original.
    fn swallowed_arm(&self, start: usize, e: Option<ParseError>) -> ParseError {
        let (mut depth, mut open) = (0usize, None);
        for i in start..self.toks.len() {
            match &self.toks[i].0 {
                Token::LParen | Token::LBracket | Token::LBrace => {
                    if depth == 0 {
                        // `fn (a, b) =>` é um lambda, não um braço.
                        open = Some(i).filter(|_| i > start && !matches!(self.toks[i - 1].0, Token::Fn));
                    }
                    depth += 1;
                }
                Token::RParen | Token::RBracket if depth == 1 => {
                    depth = 0;
                    let arm = matches!(self.toks.get(i + 1), Some((Token::FatArrow | Token::If | Token::Pipe, _)));
                    if let (Some(at), true) = (open, arm) {
                        return self.error_at(&self.toks[at].1.clone(), "missing `,` before this pattern (the arm above has no braces, so this reads as part of it)");
                    }
                }
                Token::RParen | Token::RBracket | Token::RBrace => match depth.checked_sub(1) {
                    Some(d) => depth = d,
                    None => break,
                },
                Token::Comma if depth == 0 => break,
                _ => {}
            }
        }
        e.unwrap_or_else(|| self.error("expected `,` or `}` after a `match` arm"))
    }

    /// `select { case <op>: <corpo> ... default: <corpo> }`. `case`/`default` são
    /// contextuais (não palavras reservadas globais).
    fn parse_select(&mut self) -> Result<Stmt, ParseError> {
        self.advance(); // 'select'
        self.expect(Token::LBrace)?;
        let mut cases = Vec::new();
        let mut default = None;
        loop {
            match self.peek() {
                Some(Token::RBrace) | None => break,
                Some(Token::Ident(s)) if s == "default" => {
                    self.advance();
                    self.expect(Token::Colon)?;
                    default = Some(self.parse_select_body()?);
                }
                Some(Token::Ident(s)) if s == "case" => {
                    self.advance();
                    let op = self.parse_select_op()?;
                    self.expect(Token::Colon)?;
                    let body = self.parse_select_body()?;
                    cases.push(SelectCase { op, body });
                }
                _ => return Err(self.error("expected `case`, `default`, or `}` in `select`")),
            }
        }
        self.expect(Token::RBrace)?;
        Ok(Stmt::Select { cases, default })
    }

    /// A operação de um caso: `<- c`, `v = <- c`, ou `c <- x`.
    fn parse_select_op(&mut self) -> Result<SelectOp, ParseError> {
        if self.eat(&Token::ChanOp) {
            let chan = self.parse_expr(0)?;
            return Ok(SelectOp::Recv { var: None, chan });
        }
        let lhs = self.parse_expr(0)?;
        if self.eat(&Token::Eq) {
            self.expect(Token::ChanOp)?;
            let chan = self.parse_expr(0)?;
            match lhs {
                Expr::Ident(name, _) => Ok(SelectOp::Recv { var: Some(name), chan }),
                _ => Err(self.error("a `select` recv binds a name: `case v = <- c:`")),
            }
        } else if self.eat(&Token::ChanOp) {
            let value = self.parse_expr(0)?;
            Ok(SelectOp::Send { chan: lhs, value })
        } else {
            Err(self.error("expected `<-` in a `select` case (`<- c`, `v = <- c`, or `c <- x`)"))
        }
    }

    /// Corpo de um caso: um bloco `{...}` ou statements até ao próximo `case`/`default`/`}`.
    fn parse_select_body(&mut self) -> Result<Block, ParseError> {
        if self.peek() == Some(&Token::LBrace) {
            return self.parse_block();
        }
        // Corpo sem chavetas (`case <op>: stmt*`): não há `}` próprio, logo `close_line = 0`.
        let mut body = Vec::new();
        loop {
            match self.peek() {
                Some(Token::RBrace) | None => break,
                Some(Token::Ident(s)) if s == "case" || s == "default" => break,
                _ => {
                    body.push(self.parse_spanned_stmt()?);
                }
            }
        }
        Ok(body.into())
    }

    pub(crate) fn parse_pattern(&mut self) -> Result<Pattern, ParseError> {
        self.enter_nesting()?;
        let r = self.parse_alternatives();
        self.depth -= 1;
        r
    }

    fn parse_alternatives(&mut self) -> Result<Pattern, ParseError> {
        let first = self.parse_pattern_inner()?;
        if self.peek() != Some(&Token::Pipe) {
            return Ok(first);
        }
        let mut ps = vec![first];
        while self.eat(&Token::Pipe) {
            ps.push(self.parse_pattern_inner()?);
        }
        Ok(Pattern::Or(ps))
    }

    /// `(p, q)` depois do `(`. Um só elemento leva vírgula, `(p,)`, como o valor.
    fn parse_tuple_pattern(&mut self) -> Result<Pattern, ParseError> {
        let mut ps = Vec::new();
        let mut comma = false;
        while self.peek() != Some(&Token::RParen) {
            ps.push(self.parse_pattern()?);
            comma = self.eat(&Token::Comma);
            if !comma {
                break;
            }
        }
        self.expect(Token::RParen)?;
        match ps.len() {
            0 => Err(self.error_prev("a tuple pattern needs at least one element")),
            1 if !comma => Err(self.error_prev("a one-element tuple pattern needs a comma: `(p,)`")),
            _ => Ok(Pattern::Tuple(ps)),
        }
    }

    /// `[p, ..r, q]` depois do `[`.
    fn parse_list_pattern(&mut self) -> Result<Pattern, ParseError> {
        let (mut before, mut rest, mut after) = (Vec::new(), None, Vec::new());
        while self.peek() != Some(&Token::RBracket) {
            if self.eat(&Token::DotDot) {
                if rest.is_some() {
                    return Err(self.error_prev("a list pattern takes at most one `..`"));
                }
                rest = Some(match self.peek() {
                    Some(Token::Ident(_)) => Some(self.ident()?).filter(|n| n != "_").map(Name::from),
                    _ => None,
                });
            } else {
                let p = self.parse_pattern()?;
                if rest.is_some() { after.push(p) } else { before.push(p) }
            }
            if !self.eat(&Token::Comma) {
                break;
            }
        }
        self.expect(Token::RBracket)?;
        Ok(Pattern::List { before, rest, after })
    }

    /// `P { x, y: p, .. }` depois do `{`.
    fn parse_struct_pattern(&mut self, name: String) -> Result<Pattern, ParseError> {
        let (mut fields, mut rest) = (Vec::new(), false);
        while self.peek() != Some(&Token::RBrace) {
            if self.eat(&Token::DotDot) {
                rest = true;
                self.eat(&Token::Comma);
                break;
            }
            let field = self.ident()?;
            let p = if self.eat(&Token::Colon) {
                self.parse_pattern()?
            } else {
                Pattern::Binding(field.as_str().into())
            };
            fields.push((field, p));
            if !self.eat(&Token::Comma) {
                break;
            }
        }
        self.expect(Token::RBrace)?;
        Ok(Pattern::Struct { name, fields, rest })
    }

    /// `true` se o que vem a seguir a `let`, `for` ou num parâmetro é um padrão, e não um nome.
    fn at_pattern(&self) -> bool {
        match self.peek() {
            Some(Token::LParen | Token::LBracket) => true,
            Some(Token::Ident(_)) => matches!(self.toks.get(self.pos + 1), Some((Token::LBrace | Token::LParen | Token::Dot, _))),
            _ => false,
        }
    }

    /// Um parâmetro: um nome, ou um padrão. O padrão dá nome ao parâmetro, e o `let` que o desfaz junta-se
    /// a `opens`, para abrir o corpo ([`crate::pattern::from_pattern`]).
    pub(crate) fn parse_param_name(
        &mut self,
        taken: &dyn Fn(&str) -> bool,
        opens: &mut Vec<Spanned<Stmt>>,
    ) -> Result<String, ParseError> {
        if !self.at_pattern() {
            return self.ident();
        }
        let (line, start) = (self.cur_line(), self.cur_span().start);
        let pattern = self.parse_pattern()?;
        let mut name = pattern.to_string();
        while taken(&name) {
            name.push('\'');
        }
        let span = start..self.prev_end();
        let value = Expr::Ident(name.as_str().into(), span.clone());
        opens.push(Spanned { line, span, node: Stmt::LetPat { pattern, ty: None, value } });
        Ok(name)
    }

    /// A variável de uma compreensão: um nome ou um padrão.
    pub(crate) fn parse_comp_pattern(&mut self) -> Result<Pattern, ParseError> {
        if self.at_pattern() {
            return self.parse_pattern();
        }
        let n = self.ident()?;
        Ok(if n == "_" { Pattern::Wildcard } else { Pattern::Binding(n.into()) })
    }

    fn parse_pattern_inner(&mut self) -> Result<Pattern, ParseError> {
        match self.peek().cloned() {
            Some(Token::Int(i64::MIN)) => Err(self.error(crate::INT_LITERAL_TOO_BIG)),
            Some(Token::Int(n)) => {
                self.advance();
                Ok(Pattern::Int(n))
            }
            Some(Token::Minus) => {
                self.advance();
                match self.advance() {
                    // `-9223372036854775808` → i64::MIN (`wrapping_neg` é exacto aqui).
                    Some(Token::Int(n)) => Ok(Pattern::Int(n.wrapping_neg())),
                    _ => Err(self.error("expected an integer after '-' in a pattern")),
                }
            }
            Some(Token::True) => {
                self.advance();
                Ok(Pattern::Bool(true))
            }
            Some(Token::False) => {
                self.advance();
                Ok(Pattern::Bool(false))
            }
            Some(Token::Nil) => {
                self.advance();
                Ok(Pattern::Nil)
            }
            Some(Token::LParen) => {
                self.advance();
                self.parse_tuple_pattern()
            }
            Some(Token::LBracket) => {
                self.advance();
                self.parse_list_pattern()
            }
            Some(Token::Str(s)) => {
                self.advance();
                match self.parse_string(&s)? {
                    Expr::Str(text) => Ok(Pattern::Str(text)),
                    _ => Err(self.error("string patterns cannot use interpolation")),
                }
            }
            Some(Token::Ident(name)) => {
                self.advance();
                if name == "_" {
                    return Ok(Pattern::Wildcard);
                }
                let name = self.qualified(name)?;
                // Construtor com campos: `Ok(x)`, `Rect(w, h)`.
                if self.peek() == Some(&Token::LParen) {
                    self.advance();
                    let mut args = Vec::new();
                    while self.peek() != Some(&Token::RParen) {
                        args.push(self.parse_pattern()?);
                        if !self.eat(&Token::Comma) {
                            break;
                        }
                    }
                    self.expect(Token::RParen)?;
                    return Ok(Pattern::Ctor(name, args));
                }
                if self.eat(&Token::LBrace) {
                    return self.parse_struct_pattern(name);
                }
                // PascalCase sem `(` → construtor nulário (`Empty`, `lib.Empty`); senão, binding.
                if name.contains('.') || name.chars().next().is_some_and(char::is_uppercase) {
                    Ok(Pattern::Ctor(name, Vec::new()))
                } else {
                    Ok(Pattern::Binding(name.into()))
                }
            }
            _ => Err(self.error("expected a pattern (literal, `nil`, constructor, struct, tuple, list, name, or `_`)")),
        }
    }

    /// Um statement. Conta um nível de aninhamento (ver [`crate::MAX_NESTING`]):
    /// toda a recursão de statements — blocos aninhados, cadeias `else if` — passa aqui.
    pub fn parse_stmt(&mut self) -> Result<Stmt, ParseError> {
        self.enter_nesting()?;
        let saved = std::mem::replace(&mut self.height, 0);
        let r = self.parse_stmt_inner();
        self.depth -= 1;
        // altura do statement = 1 + a do filho mais fundo (um `else if` não tem
        // bloco próprio, por isso é aqui que a cadeia conta na altura).
        let h = self.height + 1;
        self.height = saved.max(h);
        if r.is_ok() && h > crate::MAX_NESTING {
            return Err(self.nesting_error());
        }
        r
    }

    fn parse_stmt_inner(&mut self) -> Result<Stmt, ParseError> {
        match self.peek() {
            Some(Token::Fn) if !matches!(self.toks.get(self.pos + 1), Some((Token::LParen, _)) | None) => {
                self.parse_local_fn(false)
            }
            Some(Token::At) => self.parse_pure_local_fn(),
            Some(Token::Const) => Err(self.error(
                "E0629: `const` is declared at the top level of a module; inside a function, use `let`",
            )),
            Some(Token::If) => self.parse_if(),
            Some(Token::Match) => self.parse_match(),
            Some(Token::Select) => self.parse_select(),
            Some(Token::For) => {
                self.advance();
                // `for x in …`, `for (a, b, …) in …` ou `for <padrão> in …`. Um tuplo só de nomes fica em
                // `vars`; outro padrão desfaz-se à entrada do corpo.
                let mut opens = Vec::new();
                let paren = self.peek() == Some(&Token::LParen)
                    && matches!(self.toks.get(self.pos + 1), Some((Token::Ident(_), _)))
                    && matches!(self.toks.get(self.pos + 2), Some((Token::RParen, _)));
                let vars: Vec<Name> = if paren {
                    self.advance(); // `for (x) in …` é `for x in …`
                    let v = self.ident()?;
                    self.advance();
                    vec![v.into()]
                } else {
                    let name = self.parse_param_name(&|_| false, &mut opens)?;
                    let flat = opens.first().and_then(|s| match &s.node {
                        Stmt::LetPat { pattern, .. } => pattern.flat().filter(|v| v.len() > 1),
                        _ => None,
                    });
                    match flat {
                        Some(vs) => {
                            opens.clear();
                            vs.into_iter().map(|v| v.unwrap_or_else(|| "_".into())).collect()
                        }
                        None => vec![name.into()],
                    }
                };
                self.expect(Token::In)?;
                let iter = self.parse_cond_expr()?;
                let mut body = self.parse_block()?;
                body.stmts.splice(0..0, opens);
                Ok(Stmt::For { vars, iter, body })
            }
            Some(Token::While) => {
                self.advance();
                let cond = self.parse_cond_expr()?;
                let body = self.parse_block()?;
                Ok(Stmt::While { cond, body })
            }
            Some(Token::Loop) => {
                self.advance();
                let body = self.parse_block()?;
                Ok(Stmt::Loop { body })
            }
            Some(Token::Break) => {
                self.advance();
                Ok(Stmt::Break)
            }
            Some(Token::Continue) => {
                self.advance();
                Ok(Stmt::Continue)
            }
            Some(Token::Let) => {
                self.advance();
                if self.at_pattern() {
                    let pattern = self.parse_pattern()?;
                    let ty = if self.eat(&Token::Colon) { Some(self.parse_type()?) } else { None };
                    self.expect(Token::Eq)?;
                    let value = self.parse_expr(0)?;
                    return Ok(Stmt::LetPat { pattern, ty, value });
                }
                let mutable = self.eat(&Token::Mut);
                let name_span = self.cur_span();
                let name = self.ident()?;
                let ty = if self.eat(&Token::Colon) {
                    Some(self.parse_type()?)
                } else {
                    None
                };
                self.expect(Token::Eq)?;
                let value = self.parse_expr(0)?;
                Ok(Stmt::Let {
                    name: name.into(),
                    name_span,
                    mutable,
                    ty,
                    value,
                })
            }
            Some(Token::Return) => {
                self.advance();
                let e = if self.peek() == Some(&Token::RBrace) || self.peek().is_none() {
                    None
                } else {
                    Some(self.parse_expr(0)?)
                };
                Ok(Stmt::Return(e))
            }
            Some(Token::Defer) => {
                self.advance();
                Ok(Stmt::Defer(self.parse_expr(0)?))
            }
            // `spawn f()` (statement, CSP cooperativo) vs `spawn go f()` (expressão,
            // tarefa paralela M:N). Distingue-se pelo `go` a seguir: se vier, deixa o
            // parser de expressões tratar de `spawn go` (Expr::Go) como statement-expr.
            Some(Token::Spawn)
                if !matches!(self.toks.get(self.pos + 1), Some((Token::Ident(g), _)) if g == "go") =>
            {
                self.advance();
                Ok(Stmt::Spawn(self.parse_expr(0)?))
            }
            _ => {
                let e = self.parse_expr(0)?;
                // Envio para canal: `c <- v`.
                if self.eat(&Token::ChanOp) {
                    let value = self.parse_expr(0)?;
                    return Ok(Stmt::Send { chan: e, value });
                }
                // Atribuição: `nome = valor` ou `objecto.campo = valor`.
                if self.eat(&Token::Eq) {
                    let value = self.parse_expr(0)?;
                    match e {
                        Expr::Ident(name, _) => Ok(Stmt::Assign { name, value }),
                        Expr::Field { base, name } => Ok(Stmt::SetField {
                            object: *base,
                            field: name,
                            value,
                        }),
                        Expr::Index { base, index } => Ok(Stmt::SetIndex {
                            base: *base,
                            index: *index,
                            value,
                        }),
                        Expr::MultiIndex { .. } => Err(self.error(
                            "`t[i, j] = …` does not assign: a Tensor is not changed in place yet (AEP-0047); \
                             build a new one, for example from a list of rows with `linalg.matrix`",
                        )),
                        Expr::Slice { .. } => Err(self.error(
                            "a slice is a new value, not a place: `xs[a..b] = …` does not assign; \
                             set the elements one by one, or build the list again",
                        )),
                        _ => Err(self
                            .error("the left-hand side of '=' must be a name, a field, or an index")),
                    }
                } else if let Some(op) = self.peek().and_then(compound_op) {
                    // Atribuição composta: `lhs op= rhs`. NÃO é desugarada aqui — vira um
                    // `Stmt::CompoundAssign` para o avaliador avaliar o lugar UMA vez (a
                    // desugaring antiga clonava o lugar e avaliava `a[f()]` duas vezes).
                    self.advance();
                    let rhs = self.parse_expr(0)?;
                    match &e {
                        Expr::Ident(..) | Expr::Field { .. } | Expr::Index { .. } => {
                            Ok(Stmt::CompoundAssign { target: e, op, value: rhs })
                        }
                        _ => Err(self.error(
                            "the left-hand side of a compound assignment must be a name, a field, or an index",
                        )),
                    }
                } else {
                    // `var x: int = 1`: um nome solto seguido de `nome =` / `nome :`.
                    // Sem isto, liam-se dois statements (o nome solto e `x = 1`) e, no topo de um
                    // ficheiro com `main`, a linha era descartada com um aviso que não dizia porquê
                    // (AEP-0044, B6). Um nome solto nunca faz nada, por isso é sempre erro aqui, numa
                    // linha ou em duas. A gramática publicada tem a mesma regra.
                    if let Expr::Ident(word, sp) = &e {
                        let next_is_decl = matches!(self.toks.get(self.pos), Some((Token::Ident(_), _)))
                            && matches!(self.toks.get(self.pos + 1), Some((Token::Eq | Token::Colon, _)));
                        if next_is_decl {
                            let name = match self.toks.get(self.pos) {
                                Some((Token::Ident(n), _)) => n.to_string(),
                                _ => String::new(),
                            };
                            let msg = if &**word == "self" {
                                format!("`self` must be followed by `.` here: `self.{name}`")
                            } else {
                                format!(
                                    "`{word}` is not a keyword, and a name alone is not a statement: \
                                     to declare `{name}`, write `let {name} = ...`"
                                )
                            };
                            return Err(self.error_at(sp, &msg));
                        }
                    }
                    Ok(Stmt::Expr(e))
                }
            }
        }
    }

    /// Parseia um programa inteiro: `import`s (ignorados), funções e `type`s.
    pub fn parse_program(&mut self) -> Result<Program, ParseError> {
        let mut prog = Program::default();
        while self.peek().is_some() {
            if self.eat(&Token::Semicolon) {
                continue; // `;` opcional entre declarações de topo (não-op)
            }
            self.parse_item_into(&mut prog)?;
        }
        self.fold_consts(&mut prog)?;
        self.check_pure_file(&prog, None)?;
        Ok(prog)
    }

    /// As constantes dobram-se em literais, menos para o formatter, que reimprime os nomes. Cada `infer` fica
    /// com o método que o tipo declarado do modelo manda.
    fn fold_consts(&self, prog: &mut Program) -> Result<(), ParseError> {
        if self.spelling.is_none() {
            crate::consts::fold(prog)?;
        }
        if self.saw_infer {
            crate::model::resolve_infer(prog);
        }
        Ok(())
    }

    /// Modo script: aceita ficheiros onde as statements de topo-nível (fora de `fn`)
    /// são automaticamente envolvidas num `fn main() { ... }` sintético.
    /// Equivalente ao modo de execução do Python: `python script.py`.
    ///
    /// O parser:
    ///   1. Lê `import`/`type`/`contract`/`enum`/`fn` como declarações normais.
    ///   2. Qualquer outro token é tratado como statement do `main` implícito.
    ///
    /// Se o ficheiro tiver uma `fn main()` explícita, usa-a sem criar o `main` sintético.
    pub fn parse_script(&mut self) -> Result<Program, ParseError> {
        let mut prog = Program::default();
        let mut script_stmts: Vec<Spanned<Stmt>> = Vec::new();
        while self.peek().is_some() {
            if self.eat(&Token::Semicolon) { continue; }

            // Se há doc-comments, verificar o que vem DEPOIS deles antes de decidir.
            // `/// doc` antes de `fn`/`type`/… → declaração normal.
            // `/// doc` antes de `let`/statement  → ignorar o doc-comment silenciosamente
            // (doc comments em statements de topo não têm significado semântico em modo script).
            let is_doc = matches!(self.peek(), Some(Token::DocComment(_)));
            let is_decl_after_doc = if is_doc {
                // Contar quantos doc-comments consecutivos existem e ver o token seguinte
                let mut lookahead = self.pos;
                while lookahead < self.toks.len() {
                    match &self.toks[lookahead].0 {
                        Token::DocComment(_) => { lookahead += 1; }
                        _ => break,
                    }
                }
                // Usa o mesmo predicado que at_decl() para que novos construtos
                // (struct, impl, model, graph, dataset, checkpoint, @) sejam reconhecidos.
                self.is_decl_at(lookahead)
            } else {
                false
            };

            if self.at_decl() || is_decl_after_doc {
                self.parse_item_into(&mut prog)?;
            } else {
                // Doc-comment antes de um statement → consumir silenciosamente
                while matches!(self.peek(), Some(Token::DocComment(_))) {
                    self.advance();
                }
                if self.peek().is_none() { break; }
                // Statement solto → vai para o main sintético
                script_stmts.push(self.parse_spanned_stmt()?);
            }
        }
        self.check_pure_file(&prog, script_stmts.first())?;
        // Se o ficheiro já tem fn main(), não criar um sintético
        let has_main = prog.functions.iter().any(|f| f.name == "main");
        if !script_stmts.is_empty() && !has_main {
            prog.functions.push(Function {
                name: "main".to_string(),
                name_span: 0..0, // sintético: não existe na fonte
                type_params: Vec::new(),
                params: Vec::new(),
                ret: None,
                // Corpo de topo (modo script), sem chavetas: `close_line = 0`. Os
                // comentários finais são despejados ao nível de topo pelo flush final.
                body: std::sync::Arc::new(script_stmts.into()),
                doc: None,
                pure: false,
                annotations: Vec::new(),
            });
            // Não entra em `item_order`: o formatter reimprime o seu corpo ao nível de
            // topo (sem o wrapper `fn main`), guiado por esta flag.
            prog.synthetic_main = true;
        } else {
            prog.loose_stmts = script_stmts;
        }
        self.fold_consts(&mut prog)?;
        Ok(prog)
    }

    /// O token na posição `pos` inicia uma declaração de topo? Fonte única de verdade, usada por
    /// `at_decl()` e pelo lookahead de `parse_script`.
    ///
    /// `model`/`graph`/`dataset`/`checkpoint` só declaram algo quando vem um nome a seguir. PORQUÊ:
    /// também são módulos da stdlib e nomes de variáveis, e num script `checkpoint.save(m, p)?` ou
    /// `model = outro` são statements (davam «expected an identifier»).
    fn is_decl_at(&self, pos: usize) -> bool {
        let tok = |i: usize| self.toks.get(i).map(|(t, _)| t);
        match tok(pos) {
            Some(Token::Model | Token::Graph | Token::Dataset | Token::Checkpoint) => match tok(pos + 1) {
                Some(Token::Ident(_)) => true,
                Some(t) => keyword_as_str(t).is_some(),
                None => false,
            },
            Some(
                Token::Import | Token::Type | Token::Contract | Token::Enum | Token::Fn | Token::Struct | Token::Const
                | Token::Impl | Token::At, // `@annotation` antes de uma declaração
            ) => true,
            _ => false,
        }
    }

    /// O próximo token inicia uma **declaração de topo**? Usado pelo REPL e por `parse_script`.
    pub fn at_decl(&self) -> bool {
        self.is_decl_at(self.pos)
    }

    /// `true` se o `@` seguinte abre a anotação de uma declaração, e não um produto de matrizes. PORQUÊ:
    /// uma função `=> expr` acaba sem `}`, e o `@pure` da que vem a seguir lia-se como `expr @ pure`.
    pub(crate) fn at_annotation(&self) -> bool {
        const NAMES: [&str; 6] = [PURE, "property", "setter", "model", "distributed", "checkpoint"];
        let (Some((_, at)), Some((name, span))) = (self.toks.get(self.pos), self.toks.get(self.pos + 1)) else {
            return false;
        };
        let known = match name {
            Token::Ident(n) => NAMES.contains(&n.as_str()),
            t => keyword_as_str(t).is_some_and(|n| NAMES.contains(&n)),
        };
        let next = self.toks.get(self.pos + 2).map(|(t, _)| t);
        known
            && at.end == span.start
            && matches!(
                next,
                Some(Token::At | Token::Fn | Token::Struct | Token::Model | Token::Dataset | Token::DocComment(_))
            )
    }

    /// Colecta anotações `@nome` antes de uma declaração (zero ou mais). Quem chama decide quais
    /// aceita: aqui só se exige um nome a seguir ao `@`.
    fn collect_annotations(&mut self) -> Result<Vec<String>, ParseError> {
        let mut anns = Vec::new();
        while matches!(self.peek(), Some(Token::At)) {
            let at = self.cur_span();
            self.advance(); // consume '@'
            let name = match self.advance() {
                Some(Token::Ident(s)) => Some(s),
                Some(t) => keyword_as_str(&t).map(|s| s.to_string()),
                None => None,
            };
            match name {
                Some(n) => anns.push(n),
                None => return Err(self.error_at(&at, "E0618: expected an annotation name after `@`")),
            }
        }
        Ok(anns)
    }

    /// Recusa uma anotação que não teria efeito na declaração que vem a seguir. PORQUÊ: `@test` ou
    /// `@ignore` numa `fn` aceitavam-se em silêncio, o teste não corria (ou corria apesar do
    /// `@ignore`), e o `ayize fmt` apagava-as do ficheiro.
    fn check_annotations(&self, anns: &[String], span: &Span) -> Result<(), ParseError> {
        const KNOWN: [&str; 3] = ["model", "distributed", "checkpoint"];
        let Some(first) = anns.first() else { return Ok(()) };
        // O doc-comment pode vir entre a anotação e a declaração.
        let decl = self.toks[self.pos..].iter().map(|(t, _)| t).find(|t| !matches!(t, Token::DocComment(_)));
        match decl {
            Some(Token::Struct | Token::Model | Token::Dataset) => {
                match anns.iter().find(|a| !KNOWN.contains(&a.as_str())) {
                    None => Ok(()),
                    Some(a) => Err(self.error_at(
                        span,
                        &format!("E0618: unknown annotation `@{a}` — the known ones are `@model`, `@distributed` and `@checkpoint`"),
                    )),
                }
            }
            Some(Token::Fn) => {
                if let Some(a) = anns.iter().find(|a| *a != PURE && *a != "serial" && *a != CASE) {
                    return Err(self.error_at(
                        span,
                        &format!(
                            "E0618: annotation `@{a}` has no effect on a function — remove it (a function takes only `@pure`, a test also `@serial`, and a model case also `@model`; `ayize test` runs the functions named `test_*`)"
                        ),
                    ));
                }
                if let Some(a) = anns.iter().enumerate().find_map(|(i, a)| anns[..i].contains(a).then_some(a)) {
                    return Err(self.error_at(span, &format!("E0618: annotation `@{a}` is repeated — write it once")));
                }
                // `@serial`: o ficheiro deste teste não corre ao lado de outros (`ayize test`).
                let name = self.toks[self.pos..].iter().map(|(t, _)| t).skip_while(|t| !matches!(t, Token::Fn)).nth(1);
                let test = matches!(name, Some(Token::Ident(n)) if n.starts_with("test_"));
                let case = anns.iter().any(|a| a == CASE);
                if case && test {
                    return Err(self.error_at(span, "E0618: a function is a test (`test_*`) or a model case (`@model`), not both — rename it"));
                }
                let after = || self.toks[self.pos..].iter().map(|(t, _)| t).skip_while(|t| !matches!(t, Token::Fn));
                if case && !matches!((after().nth(2), after().nth(3)), (Some(Token::LParen), Some(Token::RParen))) {
                    return Err(self.error_at(span, "E0618: a `@model` function takes no parameters — it returns a `ModelCase`"));
                }
                if !test && !case && anns.iter().any(|a| a == "serial") {
                    return Err(self.error_at(span, "E0618: `@serial` only applies to a test (a `fn test_*()` or a `@model fn`) — remove it"));
                }
                Ok(())
            }
            _ => Err(self.error_at(
                span,
                &format!("E0618: annotation `@{first}` is not allowed here — only a `fn`, `struct`, `model` or `dataset` takes annotations"),
            )),
        }
    }

    /// Recusa uma segunda `fn test_x` no mesmo ficheiro. PORQUÊ: a última definição substitui as
    /// outras, e o `ayize test` corria-a uma vez por cada nome: a primeira nunca corria, com `✓`.
    fn check_duplicate_test(&self, prog: &Program, f: &Function) -> Result<(), ParseError> {
        if f.name.starts_with("test_") && prog.functions.iter().any(|g| g.name == f.name) {
            return Err(self.error_at(
                &f.name_span,
                &format!("E0619: test `{}` is defined twice in this file — only the last one would run; rename one", f.name),
            ));
        }
        Ok(())
    }

    /// Lê **uma** declaração de topo e acumula-a em `prog`. (Extraído de
    /// `parse_program` para o REPL poder intercalar declarações e statements.)
    pub fn parse_item_into(&mut self, prog: &mut Program) -> Result<(), ParseError> {
        if self.file_annotation(prog)? {
            return Ok(());
        }
        let start = self.cur_span().start;
        self.members.clear();
        self.parse_item(prog)?;
        prog.item_layout.push(ItemLayout { span: start..self.prev_end(), members: std::mem::take(&mut self.members) });
        Ok(())
    }

    /// `@file:pure`, que só pode ser o primeiro item: mais abaixo parecia valer só para o que vem a seguir.
    fn file_annotation(&mut self, prog: &mut Program) -> Result<bool, ParseError> {
        let tok = |i: usize| self.toks.get(self.pos + i).map(|(t, _)| t);
        let file = matches!((tok(0), tok(1), tok(2)), (Some(Token::At), Some(Token::Ident(f)), Some(Token::Colon)) if f == "file");
        if !file {
            return Ok(false);
        }
        let start = self.cur_span().start;
        let first = self.toks[..self.pos].iter().all(|(t, _)| matches!(t, Token::DocComment(_) | Token::Semicolon));
        self.pos += 3;
        let what = self.advance();
        let span = start..self.prev_end();
        if !matches!(&what, Some(Token::Ident(w)) if w == PURE) {
            return Err(self.error_at(&span, "E0618: unknown file annotation — the only one is `@file:pure`"));
        }
        if !first {
            return Err(self.error_at(&span, "E0618: `@file:pure` must be the first item of the file"));
        }
        prog.file_pure = Some(span);
        Ok(true)
    }

    /// Num ficheiro `@file:pure` só há declarações: o que corre ao arrancar serve para ter efeitos.
    fn check_pure_file(&self, prog: &Program, loose: Option<&Spanned<Stmt>>) -> Result<(), ParseError> {
        if prog.file_pure.is_none() {
            return Ok(());
        }
        let main = prog.functions.iter().find(|f| f.name == "main").map(|f| (&f.name_span, "`main`"));
        match main.or(loose.map(|s| (&s.span, "a statement outside a function"))) {
            Some((at, what)) => Err(self.error_at(
                at,
                &format!("E0618: a `@file:pure` file has only declarations, but this is {what} — move it to the file that imports this one"),
            )),
            None => Ok(()),
        }
    }

    /// Regista o membro que começou no byte `start` e acaba no último token consumido.
    fn end_member(&mut self, start: usize) {
        let end = self.prev_end();
        self.members.push(start..end);
    }

    fn parse_item(&mut self, prog: &mut Program) -> Result<(), ParseError> {
        if self.peek() == Some(&Token::Import) {
            // `import nome`, `import pacote.modulo`, `import nome as alias`.
            let start = self.cur_span().start;
            self.advance();
            let module = self.ident()?;
            while self.eat(&Token::Dot) {
                self.ident()?;
            }
            // `as <alias>` — `as` é um identificador (não é palavra-chave).
            let binding = if matches!(self.peek(), Some(Token::Ident(s)) if s == "as") {
                self.advance();
                self.ident()?
            } else {
                module.clone()
            };
            let span = start..self.prev_end();
            prog.imports.push(Import { module, binding, span });
            prog.item_order.push(ItemRef::Import(prog.imports.len() - 1));
            return Ok(());
        }
        // Anotações @nome antes da declaração (zero ou mais)
        let ann_span = self.cur_span();
        let annotations = self.collect_annotations()?;
        self.check_annotations(&annotations, &ann_span)?;
        // doc-comments precedem uma função, um `type` ou um `contract`.
        let doc = self.collect_doc();
        // Cada braço acrescenta ao vector da sua categoria E regista a posição de fonte
        // em `item_order`, para o formatter poder reemitir na ordem em que foi escrito.
        let order = match self.peek() {
            Some(Token::Type)       => { prog.types.push(self.parse_type_decl(doc)?);                   ItemRef::Type(prog.types.len() - 1) }
            Some(Token::Contract)   => { prog.contracts.push(self.parse_contract(doc)?);                ItemRef::Contract(prog.contracts.len() - 1) }
            Some(Token::Enum)       => { prog.enums.push(self.parse_enum(doc)?);                        ItemRef::Enum(prog.enums.len() - 1) }
            Some(Token::Const)      => { prog.consts.push(self.parse_const(doc)?);                      ItemRef::Const(prog.consts.len() - 1) }
            // ── v0.3: novos construtos ───────────────────────────────────
            Some(Token::Struct)     => { prog.structs.push(self.parse_struct_decl(doc, annotations)?);  ItemRef::Struct(prog.structs.len() - 1) }
            Some(Token::Impl)       => { prog.impl_blocks.push(self.parse_impl_block(doc)?);            ItemRef::Impl(prog.impl_blocks.len() - 1) }
            Some(Token::Model)      => { prog.models.push(self.parse_model_decl(doc, annotations)?);     ItemRef::Model(prog.models.len() - 1) }
            Some(Token::Graph)      => { prog.graphs.push(self.parse_graph_decl(doc)?);                 ItemRef::Graph(prog.graphs.len() - 1) }
            Some(Token::Dataset)    => { prog.datasets.push(self.parse_dataset_decl(doc, annotations)?); ItemRef::Dataset(prog.datasets.len() - 1) }
            Some(Token::Checkpoint) => { prog.checkpoints.push(self.parse_checkpoint_decl(doc)?);       ItemRef::Checkpoint(prog.checkpoints.len() - 1) }
            _                       => {
                let mut f = self.parse_function_with_doc(doc)?;
                f.pure = annotations.iter().any(|a| a == PURE);
                f.annotations = annotations.into_iter().filter(|a| a != PURE).collect();
                self.check_duplicate_test(prog, &f)?;
                prog.functions.push(f);
                ItemRef::Function(prog.functions.len() - 1)
            }
        };
        prog.item_order.push(order);
        Ok(())
    }

    /// `const NOME (: Tipo)? = expressão` (AEP-0048, §2). A expressão só se verifica ao dobrar
    /// (ver `consts.rs`), para o erro dizer o que não é constante.
    fn parse_const(&mut self, doc: Option<String>) -> Result<ConstDecl, ParseError> {
        self.expect(Token::Const)?;
        let name_span = self.cur_span();
        let name = self.ident()?;
        let ty = if self.eat(&Token::Colon) { Some(self.parse_type()?) } else { None };
        self.expect(Token::Eq)?;
        let value = self.parse_expr(0)?;
        Ok(ConstDecl { name, name_span, ty, value, doc })
    }

    /// `enum Nome { Variante, Variante(Tipo, ...), ... }` (vírgula opcional entre variantes).
    fn parse_enum(&mut self, doc: Option<String>) -> Result<EnumDecl, ParseError> {
        self.expect(Token::Enum)?;
        let name_span = self.cur_span();
        let name = self.ident()?;
        let type_params = self.parse_type_params()?;
        self.expect(Token::LBrace)?;
        let mut variants = Vec::new();
        while self.peek() != Some(&Token::RBrace) && self.peek().is_some() {
            let start = self.cur_span().start;
            let vname = self.ident()?;
            let mut fields = Vec::new();
            if self.eat(&Token::LParen) {
                while self.peek() != Some(&Token::RParen) {
                    fields.push(self.parse_type()?);
                    if !self.eat(&Token::Comma) {
                        break;
                    }
                }
                self.expect(Token::RParen)?;
            }
            variants.push(EnumVariant { name: vname, fields });
            self.eat(&Token::Comma); // separador opcional
            self.end_member(start);
        }
        self.expect(Token::RBrace)?;
        Ok(EnumDecl { name, name_span, type_params, variants, doc })
    }

    /// `contract Nome { fn metodo(self, ...) [-> Tipo] ... }` (assinaturas, sem corpo).
    fn parse_contract(&mut self, doc: Option<String>) -> Result<Contract, ParseError> {
        self.expect(Token::Contract)?;
        let name_span = self.cur_span();
        let name = self.ident()?;
        self.expect(Token::LBrace)?;
        let mut methods = Vec::new();
        while self.peek() != Some(&Token::RBrace) && self.peek().is_some() {
            let mdoc = self.collect_doc();
            let start = self.cur_span().start;
            let pure = self.pure_member()?;
            methods.push(MethodSig { pure, ..self.parse_method_sig(mdoc)? });
            self.end_member(start);
        }
        self.expect(Token::RBrace)?;
        Ok(Contract { name, name_span, methods, doc })
    }

    /// Uma assinatura de método: `fn nome(params) [-> Tipo]` — SEM corpo.
    fn parse_method_sig(&mut self, doc: Option<String>) -> Result<MethodSig, ParseError> {
        self.expect(Token::Fn)?;
        let name = self.ident()?;
        self.expect(Token::LParen)?;
        let mut params = Vec::new();
        while self.peek() != Some(&Token::RParen) {
            let pspan = self.cur_span();
            let pname = self.ident()?;
            let ty = if self.eat(&Token::Colon) {
                Some(self.parse_type()?)
            } else {
                None
            };
            params.push(Param { name: pname.into(), name_span: pspan, ty });
            if !self.eat(&Token::Comma) {
                break;
            }
        }
        self.expect(Token::RParen)?;
        let ret = if self.eat(&Token::Arrow) {
            Some(self.parse_type()?)
        } else {
            None
        };
        Ok(MethodSig {
            name,
            params,
            ret,
            doc,
            pure: false,
        })
    }

    /// `@pure` antes de um membro que só aceita essa anotação.
    fn pure_member(&mut self) -> Result<bool, ParseError> {
        let at = self.cur_span();
        let anns = self.collect_annotations()?;
        match anns.as_slice() {
            [] => Ok(false),
            _ if self.peek() != Some(&Token::Fn) => Err(self.error_at(&at, "E0611: `@pure` must be followed by a `fn`")),
            [a] if a == PURE => Ok(true),
            _ => Err(self.error_at(&at, "E0611: a method here accepts only `@pure`")),
        }
    }

    // ── v0.3 parsers ──────────────────────────────────────────────────────────

    /// `struct Nome { campo: Tipo, ... }` — dados puros sem métodos inline.
    fn parse_struct_decl(&mut self, doc: Option<String>, annotations: Vec<String>) -> Result<StructDecl, ParseError> {
        self.expect(Token::Struct)?;
        let name_span = self.cur_span();
        let name = self.ident()?;
        let type_params = self.parse_type_params()?;
        self.expect(Token::LBrace)?;
        let mut fields = Vec::new();
        while self.peek() != Some(&Token::RBrace) && self.peek().is_some() {
            let _ = self.collect_doc();
            let start = self.cur_span().start;
            let fname = self.ident()?;
            // Tipo opcional (tipagem gradual): `campo: Tipo` ou apenas `campo`
            let ty = if self.eat(&Token::Colon) {
                Some(self.parse_type()?)
            } else {
                None
            };
            fields.push(Field { name: fname, ty });
            self.eat(&Token::Comma);
            self.end_member(start);
        }
        self.expect(Token::RBrace)?;
        Ok(StructDecl { name, name_span, type_params, fields, annotations, doc })
    }

    /// Só o módulo que declara um tipo lhe dá métodos (AEP-0075, D4): dois pacotes podiam dar o mesmo.
    fn own_type(&self, ty: &str) -> Result<(), ParseError> {
        match ty.split_once('.') {
            None => Ok(()),
            Some((module, _)) => Err(self.error_prev(&format!(
                "only the module `{module}` can give methods to `{ty}`: write a function that takes the value"
            ))),
        }
    }

    /// `impl [Contrato for] Tipo { fn metodo(self, ...) { ... } }`.
    fn parse_impl_block(&mut self, doc: Option<String>) -> Result<ImplBlock, ParseError> {
        let span = self.cur_span(); // span da keyword `impl` (para o item_line do formatter)
        self.expect(Token::Impl)?;
        // Distinguir `impl Contrato for Tipo` de `impl Tipo { ... }`
        // Estratégia: parsear o primeiro ident; se o próximo for `for`, é um contrato.
        let first = self.contract_name()?;
        // `impl Caixa<T> { .. }` / `impl Show for Caixa<T> { .. }`: os `T` ficam em
        // escopo nos métodos (só nomes aqui; os bounds declaram-se no `struct`).
        let (contract, for_type, type_params) = if self.eat(&Token::For) {
            let ty = self.contract_name()?;
            self.own_type(&ty)?;
            (Some(first), ty, self.parse_type_params()?)
        } else {
            self.own_type(&first)?;
            let tps = self.parse_type_params()?;
            (None, first, tps)
        };
        self.expect(Token::LBrace)?;
        let mut methods = Vec::new();
        let mut kinds = Vec::new();
        while self.peek() != Some(&Token::RBrace) && self.peek().is_some() {
            let mut mdoc = self.collect_doc();
            // `@property` / `@setter` antes do `fn` (o doc-comment pode vir antes ou depois).
            let ann_span = self.cur_span();
            let mut anns = self.collect_annotations()?;
            let written = anns.len();
            anns.retain(|a| a != PURE);
            let pure = written != anns.len();
            if written > anns.len() + 1 {
                return Err(self.error_at(&ann_span, "E0611: `@pure` is written twice"));
            }
            if mdoc.is_none() {
                mdoc = self.collect_doc();
            }
            let kind = match anns.as_slice() {
                [] => MethodKind::Plain,
                [a] if a == "property" => MethodKind::Getter,
                [a] if a == "setter" => MethodKind::Setter,
                [a] => {
                    return Err(self.error_at(
                        &ann_span,
                        &format!(
                            "E0611: unknown annotation `@{a}` on a method — methods accept only `@pure`, `@property` or `@setter`"
                        ),
                    ))
                }
                _ => {
                    return Err(self.error_at(
                        &ann_span,
                        "E0611: a method is either a `@property` or a `@setter`, not both",
                    ))
                }
            };
            if pure && kind == MethodKind::Setter {
                return Err(self.error_at(&ann_span, "E0611: a `@setter` changes the value, so it cannot be `@pure`"));
            }
            if matches!(self.peek(), Some(Token::Fn)) {
                let fn_span = self.cur_span();
                let f = Function { pure, ..self.parse_function_with_doc(mdoc)? };
                let want = match kind {
                    MethodKind::Plain => None,
                    MethodKind::Getter => Some((1, "`@property fn name(self)` takes only `self`")),
                    MethodKind::Setter => Some((2, "`@setter fn name(self, value)` takes `self` and the new value")),
                };
                if let Some((n, msg)) = want {
                    let ok = f.params.len() == n && f.params.first().is_some_and(|p| p.name == "self");
                    if !ok {
                        return Err(self.error_at(&fn_span, &format!("E0611: property `{}`: {msg}", f.name)));
                    }
                }
                self.end_member(fn_span.start);
                methods.push(f);
                kinds.push(kind);
            } else if written > 0 {
                return Err(self.error("E0611: `@pure`/`@property`/`@setter` must be followed by a `fn`"));
            } else {
                // Token inesperado dentro de impl — erro explícito (não silêncio).
                // `impl Foo { let x = 1 }` não é válido: todos os membros devem ser fn.
                return Err(self.error(
                    "unexpected token inside `impl` block — only `fn` declarations are allowed"
                ));
            }
        }
        self.expect(Token::RBrace)?;
        Ok(ImplBlock { contract, for_type, type_params, methods, kinds, doc, span })
    }

    /// `model Nome { campo: expr, ... }` — tipo AI de primeira classe.
    fn parse_model_decl(&mut self, doc: Option<String>, annotations: Vec<String>) -> Result<ModelDecl, ParseError> {
        self.expect(Token::Model)?;
        let name_span = self.cur_span();
        let name = self.ident()?;
        self.expect(Token::LBrace)?;
        let mut fields = Vec::new();
        while self.peek() != Some(&Token::RBrace) && self.peek().is_some() {
            let _ = self.collect_doc();
            let start = self.cur_span().start;
            let fname = self.ident()?;
            self.expect(Token::Colon)?;
            let val = self.parse_expr(0)?;
            fields.push((fname, val));
            self.eat(&Token::Comma);
            self.end_member(start);
        }
        self.expect(Token::RBrace)?;
        Ok(ModelDecl { name, name_span, fields, annotations, doc })
    }

    /// `graph Nome { nó -> nó -> transformação(args) -> nó }`.
    fn parse_graph_decl(&mut self, doc: Option<String>) -> Result<GraphDecl, ParseError> {
        self.expect(Token::Graph)?;
        let name_span = self.cur_span();
        let name = self.ident()?;
        self.expect(Token::LBrace)?;
        let mut nodes: Vec<GraphNode> = Vec::new();
        while self.peek() != Some(&Token::RBrace) && self.peek().is_some() {
            let nname = self.ident()?;
            // args opcionais: `transformacao(32, 64)`
            let args = if self.eat(&Token::LParen) {
                let mut a = Vec::new();
                while self.peek() != Some(&Token::RParen) {
                    a.push(self.parse_expr(0)?);
                    if !self.eat(&Token::Comma) { break; }
                }
                self.expect(Token::RParen)?;
                a
            } else {
                Vec::new()
            };
            nodes.push(GraphNode { name: nname, args });
            // `->` é Arrow token; consumir e continuar
            if !self.eat(&Token::Arrow) { break; }
        }
        self.expect(Token::RBrace)?;
        Ok(GraphDecl { name, name_span, nodes, doc })
    }

    /// `dataset Nome { source: expr, transform: expr, split: expr }`.
    fn parse_dataset_decl(&mut self, doc: Option<String>, annotations: Vec<String>) -> Result<DatasetDecl, ParseError> {
        self.expect(Token::Dataset)?;
        let name_span = self.cur_span();
        let name = self.ident()?;
        self.expect(Token::LBrace)?;
        let mut fields = Vec::new();
        while self.peek() != Some(&Token::RBrace) && self.peek().is_some() {
            let start = self.cur_span().start;
            let fname = self.ident()?;
            self.expect(Token::Colon)?;
            let val = self.parse_expr(0)?;
            fields.push((fname, val));
            self.eat(&Token::Comma);
            self.end_member(start);
        }
        self.expect(Token::RBrace)?;
        Ok(DatasetDecl { name, name_span, fields, annotations, doc })
    }

    /// `checkpoint Nome { model: Expr, path: "...", every: n }`.
    fn parse_checkpoint_decl(&mut self, doc: Option<String>) -> Result<CheckpointDecl, ParseError> {
        self.expect(Token::Checkpoint)?;
        let name_span = self.cur_span();
        let name = self.ident()?;
        self.expect(Token::LBrace)?;
        let mut fields = Vec::new();
        while self.peek() != Some(&Token::RBrace) && self.peek().is_some() {
            let start = self.cur_span().start;
            let fname = self.ident()?;
            self.expect(Token::Colon)?;
            let val = self.parse_expr(0)?;
            fields.push((fname, val));
            self.eat(&Token::Comma);
            self.end_member(start);
        }
        self.expect(Token::RBrace)?;
        Ok(CheckpointDecl { name, name_span, fields, doc })
    }

    /// `type Nome [: C1, C2] { campo: Tipo ... fn metodo(self, ...) {...} ... }`
    fn parse_type_decl(&mut self, doc: Option<String>) -> Result<TypeDecl, ParseError> {
        self.expect(Token::Type)?;
        let name_span = self.cur_span();
        let name = self.ident()?;
        // conformância opcional: `: Contrato1, Contrato2`
        let mut implements = Vec::new();
        if self.eat(&Token::Colon) {
            loop {
                implements.push(self.contract_name()?);
                if !self.eat(&Token::Comma) {
                    break;
                }
            }
        }
        self.expect(Token::LBrace)?;
        let mut fields = Vec::new();
        let mut methods = Vec::new();
        while self.peek() != Some(&Token::RBrace) && self.peek().is_some() {
            let mdoc = self.collect_doc();
            let start = self.cur_span().start;
            let pure = self.pure_member()?;
            if self.peek() == Some(&Token::Fn) {
                methods.push(Function { pure, ..self.parse_function_with_doc(mdoc)? });
            } else {
                // campo: `nome: Tipo` (o tipo é obrigatório nos campos).
                let fname = self.ident()?;
                self.expect(Token::Colon)?;
                let ty = Some(self.parse_type()?);
                fields.push(Field { name: fname, ty });
            }
            self.end_member(start);
        }
        self.expect(Token::RBrace)?;
        Ok(TypeDecl {
            name,
            name_span,
            implements,
            fields,
            methods,
            doc,
        })
    }
}
