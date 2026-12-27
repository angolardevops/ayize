//! Funções e statements via recursive descent.

use crate::ast::*;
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
                    bounds.push(self.ident()?);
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
        let body = self.parse_block()?;
        Ok(Function {
            name,
            name_span,
            type_params,
            params,
            ret,
            body: std::sync::Arc::new(body),
            doc,
        })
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
            self.expect(Token::FatArrow)?;
            let body = if self.peek() == Some(&Token::LBrace) {
                self.parse_block()?
            } else {
                // Braço `p => stmt` sem chavetas: `close_line = 0`. O formatter
                // reimprime-o na forma com chavetas; os leading do braço são emitidos
                // pela sua própria linha, não por este `close_line`.
                vec![self.parse_spanned_stmt()?].into()
            };
            arms.push(MatchArm { pattern, body });
            self.eat(&Token::Comma); // vírgula opcional
        }
        self.expect(Token::RBrace)?;
        Ok(arms)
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

    fn parse_pattern(&mut self) -> Result<Pattern, ParseError> {
        self.enter_nesting()?;
        let r = self.parse_pattern_inner();
        self.depth -= 1;
        r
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
                // PascalCase sem `(` → construtor nulário (`Empty`); senão, binding.
                if name.chars().next().is_some_and(char::is_uppercase) {
                    Ok(Pattern::Ctor(name, Vec::new()))
                } else {
                    Ok(Pattern::Binding(name.into()))
                }
            }
            _ => Err(self.error("expected a pattern (literal, constructor, name, or `_`)")),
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
            Some(Token::Const) => Err(self.error(
                "E0622: `const` is declared at the top level of a module; inside a function, use `let`",
            )),
            Some(Token::If) => self.parse_if(),
            Some(Token::Match) => self.parse_match(),
            Some(Token::Select) => self.parse_select(),
            Some(Token::For) => {
                self.advance();
                // `for x in …` ou `for (a, b, …) in …` (destructuring).
                let vars = if self.eat(&Token::LParen) {
                    let mut vs = vec![self.ident()?];
                    while self.eat(&Token::Comma) {
                        vs.push(self.ident()?);
                    }
                    self.expect(Token::RParen)?;
                    vs
                } else {
                    vec![self.ident()?]
                };
                self.expect(Token::In)?;
                let iter = self.parse_cond_expr()?;
                let body = self.parse_block()?;
                Ok(Stmt::For { vars: vars.into_iter().map(Into::into).collect(), iter, body })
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
                // `let (a, b, ...) = expr` — desempacotamento de tuplo/lista.
                if self.peek() == Some(&Token::LParen) {
                    self.advance(); // consome '('
                    let mut names = Vec::new();
                    while self.peek() != Some(&Token::RParen) {
                        names.push(self.ident()?.into());
                        if !self.eat(&Token::Comma) {
                            break;
                        }
                    }
                    self.expect(Token::RParen)?;
                    if names.len() < 2 {
                        return Err(
                            self.error("destructuring `let (...)` needs at least two names")
                        );
                    }
                    self.expect(Token::Eq)?;
                    let value = self.parse_expr(0)?;
                    return Ok(Stmt::LetTuple { names, value });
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
        Ok(prog)
    }

    /// As constantes dobram-se em literais, menos para o formatter, que reimprime os nomes.
    fn fold_consts(&self, prog: &mut Program) -> Result<(), ParseError> {
        if self.spelling.is_none() {
            crate::consts::fold(prog)?;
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
            Some(Token::Fn) => Err(self.error_at(
                span,
                &format!(
                    "E0618: annotation `@{first}` has no effect on a function — remove it (`ayize test` runs the functions named `test_*`)"
                ),
            )),
            _ => Err(self.error_at(
                span,
                &format!("E0618: annotation `@{first}` is not allowed here — only a `struct`, `model` or `dataset` takes annotations"),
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
        let start = self.cur_span().start;
        self.members.clear();
        self.parse_item(prog)?;
        prog.item_layout.push(ItemLayout { span: start..self.prev_end(), members: std::mem::take(&mut self.members) });
        Ok(())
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
                let f = self.parse_function_with_doc(doc)?;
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
            methods.push(self.parse_method_sig(mdoc)?);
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
        })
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

    /// `impl [Contrato for] Tipo { fn metodo(self, ...) { ... } }`.
    fn parse_impl_block(&mut self, doc: Option<String>) -> Result<ImplBlock, ParseError> {
        let span = self.cur_span(); // span da keyword `impl` (para o item_line do formatter)
        self.expect(Token::Impl)?;
        // Distinguir `impl Contrato for Tipo` de `impl Tipo { ... }`
        // Estratégia: parsear o primeiro ident; se o próximo for `for`, é um contrato.
        let first = self.ident()?;
        // `impl Caixa<T> { .. }` / `impl Show for Caixa<T> { .. }`: os `T` ficam em
        // escopo nos métodos (só nomes aqui; os bounds declaram-se no `struct`).
        let (contract, for_type, type_params) = if self.eat(&Token::For) {
            let ty = self.ident()?;
            (Some(first), ty, self.parse_type_params()?)
        } else {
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
            let anns = self.collect_annotations()?;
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
                            "E0611: unknown annotation `@{a}` on a method — methods accept only `@property` or `@setter`"
                        ),
                    ))
                }
                _ => {
                    return Err(self.error_at(
                        &ann_span,
                        "E0611: a method takes at most one annotation (`@property` or `@setter`)",
                    ))
                }
            };
            if matches!(self.peek(), Some(Token::Fn)) {
                let fn_span = self.cur_span();
                let f = self.parse_function_with_doc(mdoc)?;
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
            } else if kind != MethodKind::Plain {
                return Err(self.error("E0611: `@property`/`@setter` must be followed by a `fn`"));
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
                implements.push(self.ident()?);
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
            if self.peek() == Some(&Token::Fn) {
                methods.push(self.parse_function_with_doc(mdoc)?);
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
