//! A árvore de sintaxe abstracta (AST) da Ayize.

use crate::name::Name;
pub use ayize_lexer::FloatLit;
use ayize_lexer::Span;
use std::sync::Arc;

/// Um nó com a sua **linha de origem** (1-indexada) no ficheiro fonte. Usado para
/// statements, de modo a que um erro de runtime saiba em que linha aconteceu — a
/// base dos *tracebacks* (ver `ayize-interp`). Linha `0` significa "desconhecida"
/// (ex.: AST construída em testes sem fonte associada).
///
/// `span` é o intervalo de **bytes** do statement na fonte (`0..0` = desconhecido).
/// Os tracebacks continuam a usar `line`; o `span` é a fundação para diagnósticos
/// com contexto+caret (fase 2 do plano de spans).
#[derive(Debug, Clone, PartialEq)]
pub struct Spanned<T> {
    pub line: u32,
    pub span: Span,
    pub node: T,
}

impl<T> Spanned<T> {
    /// Constrói um nó **sem span conhecido** (`0..0`) — para AST sintética
    /// (testes, desugaring em runtime) onde não há fonte associada.
    pub fn no_span(line: u32, node: T) -> Self {
        Spanned { line, span: 0..0, node }
    }
}

/// Um bloco é uma sequência de statements (corpo de função, `if`, `for`, braço de
/// `match`, caso de `select`, corpo de lambda), cada um com a sua linha de origem.
///
/// Além dos statements, o bloco guarda `close_line`: a linha 1-based da chaveta `}`
/// que o fecha. Sem ela, a *trivia* (comentários) só se ancora a statements, e um
/// comentário na última linha de um bloco (antes do `}`) migrava para o construto
/// seguinte — o formatter preservava o TEXTO mas não o ESCOPO. Com `close_line`, o
/// formatter emite dentro do bloco, antes do `}`, os comentários cuja linha é menor.
///
/// `Block` deref-coage para `Vec<Spanned<Stmt>>`, pelo que `.iter()`, `.len()`,
/// indexação, `push`, e `for s in &bloco` continuam a funcionar como antes. A
/// igualdade (`PartialEq`) inclui `close_line`, tal como `Spanned` inclui `line`/`span`
/// — mas os testes comparam por campos, não a AST inteira, e a normalização de spans
/// zera-o para a equivalência estrutural do formatter.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Block {
    pub stmts: Vec<Spanned<Stmt>>,
    /// Linha 1-based do `}` que fecha o bloco. `0` = desconhecido: bloco sem chavetas
    /// explícitas (braço `p => stmt`, `else if`, corpo de `select` sem `{}`) ou AST
    /// sintética (desugaring em runtime, testes com `no_span`).
    pub close_line: u32,
    /// O último statement é o valor do corpo, escrito sem `return` (AEP-0056): o parser guarda-o como um
    /// `Stmt::Return`, e só o formatador precisa de saber a diferença.
    pub tail: bool,
}

impl Block {
    /// Um bloco com a linha do `}` conhecida (a partir do parser).
    pub fn new(stmts: Vec<Spanned<Stmt>>, close_line: u32) -> Self {
        Block { stmts, close_line, tail: false }
    }

    /// Se o valor do bloco, se o der, vem de uma chamada ou de outra expressão que podia lá estar só pelo
    /// efeito. `print` e as asserções não contam: dão `nil` (menos `assert_err`).
    pub(crate) fn ends_in_call(&self) -> bool {
        match self.stmts.last().map(|s| &s.node) {
            Some(Stmt::Expr(Expr::Call { callee, .. })) => {
                !matches!(callee.as_ref(), Expr::Ident(n, _) if matches!(n.as_str(), "print" | "assert" | "assert_eq" | "assert_ne" | "assert_close"))
            }
            Some(Stmt::Expr(e)) => matches!(
                e,
                Expr::Try { .. } | Expr::Recv(_) | Expr::Go(_) | Expr::Spawn(_) | Expr::Train { .. } | Expr::Infer { .. }
            ),
            Some(Stmt::If { then_block, else_block, .. } | Stmt::IfLet { then_block, else_block, .. }) => {
                then_block.ends_in_call() || else_block.as_ref().is_some_and(Block::ends_in_call)
            }
            Some(Stmt::Match { arms, .. }) => arms.iter().any(|a| a.body.ends_in_call()),
            _ => false,
        }
    }

    /// O corpo de uma função de que se espera um valor devolve a sua última expressão, também a dos ramos
    /// de um `if` ou de um `match` que esteja no fim (AEP-0056).
    pub(crate) fn give_last(&mut self) {
        let Some(last) = self.stmts.last_mut() else { return };
        match &mut last.node {
            Stmt::Expr(e) => {
                let e = std::mem::replace(e, Expr::Nil);
                last.node = Stmt::Return(Some(e));
                self.tail = true;
            }
            Stmt::If { then_block, else_block, .. } | Stmt::IfLet { then_block, else_block, .. } => {
                then_block.give_last();
                else_block.iter_mut().for_each(Block::give_last);
            }
            Stmt::Match { arms, .. } => arms.iter_mut().for_each(|a| a.body.give_last()),
            _ => {}
        }
    }
}

impl std::ops::Deref for Block {
    type Target = Vec<Spanned<Stmt>>;
    fn deref(&self) -> &Self::Target {
        &self.stmts
    }
}

impl std::ops::DerefMut for Block {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.stmts
    }
}

/// `vec![...]` e outros `Vec<Spanned<Stmt>>` tornam-se `Block` (sem chaveta conhecida)
/// — cobre a AST sintética e os corpos sem `{}` construídos no parser.
impl From<Vec<Spanned<Stmt>>> for Block {
    fn from(stmts: Vec<Spanned<Stmt>>) -> Self {
        Block { stmts, close_line: 0, tail: false }
    }
}

impl FromIterator<Spanned<Stmt>> for Block {
    fn from_iter<I: IntoIterator<Item = Spanned<Stmt>>>(iter: I) -> Self {
        Block { stmts: iter.into_iter().collect(), close_line: 0, tail: false }
    }
}

impl IntoIterator for Block {
    type Item = Spanned<Stmt>;
    type IntoIter = std::vec::IntoIter<Spanned<Stmt>>;
    fn into_iter(self) -> Self::IntoIter {
        self.stmts.into_iter()
    }
}

impl<'a> IntoIterator for &'a Block {
    type Item = &'a Spanned<Stmt>;
    type IntoIter = std::slice::Iter<'a, Spanned<Stmt>>;
    fn into_iter(self) -> Self::IntoIter {
        self.stmts.iter()
    }
}

impl<'a> IntoIterator for &'a mut Block {
    type Item = &'a mut Spanned<Stmt>;
    type IntoIter = std::slice::IterMut<'a, Spanned<Stmt>>;
    fn into_iter(self) -> Self::IntoIter {
        self.stmts.iter_mut()
    }
}

/// Um argumento numa chamada de função — posicional ou com nome (`label: expr`).
///
/// `Named` permite escrever `gpt.model(vocab_size: 4, heads: 2)` em vez de apenas
/// posicional. O avaliador recolhe os args nomeados num `Map` final e passa-o à
/// função nativa; closures Ayize podem também receber args por nome.
#[derive(Debug, Clone, PartialEq)]
pub enum CallArg {
    Positional(Expr),
    Named(String, Expr),
}

impl CallArg {
    /// O inner `Expr`, independentemente de ser posicional ou nomeado.
    pub fn expr(&self) -> &Expr {
        match self {
            CallArg::Positional(e) | CallArg::Named(_, e) => e,
        }
    }
    pub fn into_expr(self) -> Expr {
        match self {
            CallArg::Positional(e) | CallArg::Named(_, e) => e,
        }
    }
}

/// Um componente de `base[a, b..c]` (AEP-0047 §1): uma posição, ou uma fatia num eixo.
#[derive(Debug, Clone, PartialEq)]
pub enum Subscript {
    At(Expr),
    Span {
        start: Option<Box<Expr>>,
        end: Option<Box<Expr>>,
        inclusive: bool,
    },
}

impl Subscript {
    /// As expressões que o componente tem (zero, uma ou duas), por ordem.
    pub fn exprs(&self) -> impl Iterator<Item = &Expr> {
        let (a, b, c) = match self {
            Subscript::At(e) => (Some(e), None, None),
            Subscript::Span { start, end, .. } => (None, start.as_deref(), end.as_deref()),
        };
        a.into_iter().chain(b).chain(c)
    }
}

/// Uma expressão — algo que produz um valor.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Int(i64),
    /// Um literal inteiro acima do maior `int`: só cabe num `u64`, e por isso é um.
    Big(u64),
    /// Um literal como foi escrito, e o valor dele. Só existe para o formatter.
    Spelled(String, Box<Expr>),
    Float(FloatLit),
    Str(String),
    /// `b"..."`: um literal de `bytes`, já com os escapes resolvidos.
    Bytes(Vec<u8>),
    Bool(bool),
    /// O literal `nil` — o valor de um opcional ausente. O seu tipo é `?T`
    /// (Optional de uma variável fresca); nunca unifica com um tipo concreto não-opcional.
    Nil,
    /// Um intervalo de inteiros `start..end` (`inclusive=false`) ou `start..=end`
    /// (`inclusive=true`). Materializa-se numa lista de `int`s; o uso típico é `for i in 0..n`.
    Range {
        start: Box<Expr>,
        end: Box<Expr>,
        inclusive: bool,
    },
    /// Um identificador, com o span (bytes) do token na fonte (`0..0` = sintético).
    Ident(Name, Span),
    Unary {
        op: UnOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<CallArg>,
    },
    /// Função anónima (closure): `fn(params) { ... }` ou `fn(params) => expr`. Captura o
    /// ambiente onde é definida. A forma `=> expr` é açúcar para `{ return expr }`.
    ///
    /// Partilhados (`Arc`), como o [`Function::body`]: avaliar a expressão cria uma closure, e copiar o
    /// corpo de cada vez pagava a árvore inteira.
    Lambda {
        params: Arc<[Name]>,
        /// `None` se não há nenhuma anotação (o caso comum).
        types: Option<Arc<LambdaTypes>>,
        body: Arc<Block>,
        /// Numa `fn nome(…)` local: o que ela tem a mais do que um lambda.
        def: Option<Arc<LocalFn>>,
    },
    Index {
        base: Box<Expr>,
        index: Box<Expr>,
    },
    /// Uma fatia (AEP-0048 §3): `base[a..b]`, `base[a..=b]`, `base[a..]`, `base[..b]` ou
    /// `base[..]`. Um limite omisso é o princípio ou o fim; `..=` tem sempre fim. As formas
    /// abertas só existem dentro de `[]`: num `for`, um intervalo tem os dois limites.
    Slice {
        base: Box<Expr>,
        start: Option<Box<Expr>>,
        end: Option<Box<Expr>>,
        inclusive: bool,
    },
    /// `base[i, a..b, ..]`: mais de um componente, um por eixo (AEP-0047 §1). Só um tensor ou um
    /// `Var` o aceitam; uma lista de listas escreve-se `xs[i][j]`.
    MultiIndex {
        base: Box<Expr>,
        items: Vec<Subscript>,
    },
    /// Literal de lista: `[e1, e2, ...]` (vírgula final opcional).
    List(Vec<Expr>),
    /// Literal de conjunto: `set{e1, e2, ...}` (a keyword `set` desambigua do mapa
    /// `{...}`). Elementos únicos (por igualdade); a ordem é a de inserção.
    SetLit(Vec<Expr>),
    /// Compreensão: `[expr for padrão in iter (if cond)?]`. Avalia `expr` para
    /// cada elemento de `iter` (dos que passam o `cond`, se presente).
    ListComp {
        /// `{k: v for …}` (AEP-0057): `expr` é o par `(k, v)`, e o resultado é um mapa.
        map: bool,
        expr: Box<Expr>,
        pattern: Pattern,
        iter: Box<Expr>,
        cond: Option<Box<Expr>>,
    },
    /// Literal de tuplo: `(e1, e2, ...)` — heterogéneo, tamanho fixo. `()` é o
    /// tuplo vazio; `(e)` é só agrupamento (não um tuplo).
    Tuple(Vec<Expr>),
    /// Literal de mapa: `{k1: v1, k2: v2, ...}` — chaves string, ordem preservada.
    /// `{}` é o mapa vazio. As chaves são expressões que devem avaliar para string.
    Map(Vec<(Expr, Expr)>),
    /// String interpolada `"... ${expr} ..."` — alterna texto literal e
    /// sub-expressões avaliadas e convertidas para texto em runtime.
    Interp(Vec<InterpPart>),
    Field {
        base: Box<Expr>,
        name: String,
    },
    Try {
        expr: Box<Expr>,
    },
    /// Literal de struct: `Nome { campo: valor, ... }`, ou `Nome { ..base, campo: valor }`.
    StructLit {
        name: String,
        /// Os campos que não estão em `fields` vêm deste valor (AEP-0057).
        base: Option<Box<Expr>>,
        fields: Vec<(String, Expr)>,
    },
    /// Cria um canal: `chan()` ou `chan(capacidade)`.
    MakeChan(Option<Box<Expr>>),
    /// Recebe de um canal: `<- c` (bloqueia até haver valor; `nil` se fechado).
    Recv(Box<Expr>),
    /// `if` como expressão: `let x = if c { a } else { b }`. O valor de cada ramo é
    /// o da sua última expressão; sem `else` e condição falsa → `nil`.
    If {
        cond: Box<Expr>,
        then_block: Block,
        else_block: Option<Block>,
    },
    /// `match` como expressão: `let y = match v { p => e, ... }`.
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    /// `spawn go <chamada>` — tarefa paralela (M:N, OS-thread real); devolve uma `Task`.
    /// Açúcar de linguagem que desugara para `parallel.go(fn() => <chamada>)`.
    Go(Box<Expr>),
    /// `spawn f(args)` em posição de expressão (AEP-0030): a tarefa cooperativa do
    /// [`Stmt::Spawn`], mas com um handle (`Task`) para esperar pelo resultado.
    Spawn(Box<Expr>),

    // ── Expressões AI-nativas ─────────────────────────────────────────────────
    //
    // Estas expressões tornam IA um conceito de 1ª classe da linguagem, ao invés de
    // simples chamadas de método de biblioteca. Assim como SQL tem SELECT/INSERT/UPDATE
    // como construtos da linguagem, Ayize tem train/infer/embed.

    /// `train <model> { chave: expr, ... }` — treina um modelo a partir dos pesos que ele tem, ou
    /// dos de `from:` (AEP-0053). As chaves e as suas regras estão em [`crate::train`]. Devolve um
    /// `TrainResult`.
    ///
    /// ```ayize
    /// let r = train m { from: base, method: gpt.lora(rank: 8), data: pares, epochs: 3, lr: 2e-4 }
    /// print(r.final_loss)
    /// ```
    Train {
        model: Box<Expr>,
        config: Vec<(TrainKey, Expr)>,
        /// Span (bytes) da palavra `train` ou `finetune` (`0..0` = sintético).
        word: Span,
        /// Escrito `finetune`, a grafia antiga: o mesmo treino, com o aviso W0030.
        old_word: bool,
    },

    /// `infer <model> on <input>` — corre inferência sobre um input.
    /// Chama `predict` num `Predictor` e `generate` num `Generator` (AEP-0069). Um tipo com os dois é
    /// ambíguo (E0630), a não ser que o tipo declarado do modelo só prometa um.
    ///
    /// Exemplo:
    /// ```ayize
    /// let pred   = infer clf on [1, 2, 2]
    /// let tokens = infer gen on [1, 2, 3]
    /// ```
    Infer {
        model: Box<Expr>,
        input: Box<Expr>,
        /// O método que o tipo declarado de `model` manda chamar, se o houver.
        by: Option<crate::model::Verb>,
    },

    /// `embed <model> on <input>` — extrai um vector de embedding.
    ///
    /// Exemplo:
    /// ```ayize
    /// let vec = embed emb on "Ayize is AI-native"
    /// ```
    Embed {
        model: Box<Expr>,
        input: Box<Expr>,
    },
}

/// Um fragmento de uma string interpolada.
#[derive(Debug, Clone, PartialEq)]
pub enum InterpPart {
    /// Texto literal (já sem aspas exteriores).
    Text(String),
    /// Uma sub-expressão `${...}`, avaliada e convertida para texto, com o formato de
    /// `${x:.2f}` se o houver (AEP-0048, §1).
    Expr(Expr, Option<crate::fmtspec::FormatSpec>),
}

/// Operadores binários (precedência definida no parser, não aqui).
#[derive(Debug, Clone, PartialEq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    MatMul,
    Pow,
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    And,
    Or,
    Pipe, // |>
    /// `a in b` — pertença (membership). NÃO é desugarado no parser (era `b.contains(a)`):
    /// é um nó próprio, impresso como `in` pelo formatter e reproduzido no lowering.
    In,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

/// Operadores unários (prefixos).
#[derive(Debug, Clone, PartialEq)]
pub enum UnOp {
    Neg,
    Not,
    /// `~x`: troca todos os bits.
    BitNot,
}

/// Uma chave do bloco `train`, com o span (bytes) para os diagnósticos apontarem a ela.
#[derive(Debug, Clone, PartialEq)]
pub struct TrainKey {
    pub name: String,
    pub span: Span,
}

/// Um statement — uma instrução executável.
#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    Let {
        name: Name,
        /// Span (bytes) do token do nome na fonte (`0..0` = sintético). É o
        /// alvo dos diagnósticos de declaração (E0431/E0434/W0009): o caret
        /// aponta ao identificador, não ao statement inteiro.
        name_span: Span,
        mutable: bool,
        ty: Option<Type>,
        value: Expr,
    },
    /// `let (a, b) = expr`, `let P { x, .. } = expr`: desfaz um valor. O padrão casa sempre (E0624),
    /// mas o tamanho do valor só se confere em runtime. É também como o corpo desfaz um parâmetro ou uma
    /// variável de `for` escritos como padrão ([`crate::pattern::from_pattern`]).
    LetPat {
        pattern: Pattern,
        ty: Option<Type>,
        value: Expr,
    },
    Assign {
        name: Name,
        value: Expr,
    },
    /// `alvo op= valor` — atribuição composta (`x += 1`, `a[i] -= 2`, `p.x *= 3`).
    /// O `target` é um *lugar*: `Expr::Ident`, `Expr::Field` ou `Expr::Index`. Deixou de
    /// ser açúcar no parser (era `alvo = alvo op valor`): é um nó próprio para o avaliador
    /// avaliar o lugar UMA só vez — senão `a[f()] += 1` chamaria `f()` duas vezes. O
    /// compilador reproduz a semântica antiga no lowering.
    CompoundAssign {
        target: Expr,
        op: BinOp,
        value: Expr,
    },
    /// `objecto.campo = valor` — atribuição a um campo de struct.
    SetField {
        object: Expr,
        field: String,
        value: Expr,
    },
    /// `base[indice] = valor` — atribuição a um elemento de lista (por índice) ou a uma
    /// chave de mapa (insere se não existir).
    SetIndex {
        base: Expr,
        index: Expr,
        value: Expr,
    },
    Return(Option<Expr>),
    If {
        cond: Expr,
        then_block: Block,
        else_block: Option<Block>,
    },
    /// `if let nome = expr { ... } [else { ... }]` — desempacotamento seguro de um
    /// opcional (`?T`): o `then_block` corre com `nome` ligado ao valor interno só
    /// quando `expr` não é `nil`. É a ÚNICA forma de usar um opcional (não há null solto).
    IfLet {
        name: Name,
        expr: Expr,
        then_block: Block,
        else_block: Option<Block>,
    },
    /// `for x in it { ... }` ou `for (a, b) in it { ... }` (destructuring de tuplos/pares;
    /// iterar um mapa dá pares `(chave, valor)`).
    For {
        vars: Vec<Name>,
        iter: Expr,
        body: Block,
    },
    /// `while cond { ... }` — repete enquanto a condição for verdadeira.
    While {
        cond: Expr,
        body: Block,
    },
    /// `loop { ... }` — repete para sempre; sai com `break`.
    Loop {
        body: Block,
    },
    /// `break` — sai do ciclo mais interno.
    Break,
    /// `continue` — salta para a próxima iteração do ciclo mais interno.
    Continue,
    /// `match expr { padrão => corpo, ... }` — despacha pelo valor. Os padrões são
    /// literais (`int`/`string`/`bool`), `_` (curinga) ou um nome (liga o valor).
    Match {
        scrutinee: Expr,
        arms: Vec<MatchArm>,
    },
    Defer(Expr),
    Spawn(Expr),
    /// Envia para um canal: `c <- v` (bloqueia se o canal estiver cheio).
    Send {
        chan: Expr,
        value: Expr,
    },
    /// `select { case ...: ... default: ... }` — espera no primeiro canal pronto
    /// (escolha determinista pela ordem de fonte). Com `default`, não bloqueia.
    Select {
        cases: Vec<SelectCase>,
        default: Option<Block>,
    },
    Expr(Expr),
}

/// Um caso de `select`: uma operação de canal e o corpo a correr se for escolhida.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectCase {
    pub op: SelectOp,
    pub body: Block,
}

/// A operação de um caso de `select`.
#[derive(Debug, Clone, PartialEq)]
pub enum SelectOp {
    /// `case v = <- c:` (liga `v`) ou `case <- c:` (descarta).
    Recv { var: Option<Name>, chan: Expr },
    /// `case c <- x:`.
    Send { chan: Expr, value: Expr },
}

/// Um braço de `match`: um padrão e o corpo a executar quando ele casa.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchArm {
    pub pattern: Pattern,
    /// `if` depois do padrão: avaliada com os nomes dele.
    pub guard: Option<Expr>,
    pub body: Block,
}

/// Um padrão de `match`.
#[derive(Debug, Clone, PartialEq)]
pub enum Pattern {
    Int(i64),
    Str(String),
    Bool(bool),
    /// `_` — casa com qualquer valor, sem ligar nada.
    Wildcard,
    /// Um nome — casa com qualquer valor e **liga-o** a esse nome no corpo do braço.
    Binding(Name),
    /// Padrão de construtor: `Ok(x)`, `Err(e)`, ou uma variante de `enum`
    /// (`Circle(r)`, `Empty`). Casa pela identidade do construtor e liga os campos.
    Ctor(String, Vec<Pattern>),
    Nil,
    /// `(p, q)`: um tuplo com este número de elementos.
    Tuple(Vec<Pattern>),
    /// `[p, ..r, q]`. `rest`: `None` sem `..`; `Some(None)` é `..`; `Some(Some(r))` liga uma lista nova.
    List { before: Vec<Pattern>, rest: Option<Option<Name>>, after: Vec<Pattern> },
    /// `P { x, y: p, .. }`: cada campo com o seu padrão, e se há `..`.
    Struct { name: String, fields: Vec<(String, Pattern)>, rest: bool },
    /// `p | q`: pelo menos dois.
    Or(Vec<Pattern>),
}

/// Uma dimensão de um tensor na anotação de tipo: simbólica (`s`, `d`, `k` — uma
/// variável ao nível de tipo) ou literal (`512`, `2`). Permite ao type-checker
/// validar `[s,d] @ [d,k] -> [s,k]` e apanhar *shape mismatch* em compile time.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Dim {
    Named(String),
    Lit(usize),
}

/// Uma anotação de tipo na sintaxe (resolvida no type-checker).
#[derive(Debug, Clone, PartialEq)]
pub enum Type {
    Named(String),
    /// Um nome com argumentos de tipo: `Result<int, string>`, `Caixa<T>`, `Talvez<int>`.
    /// Os argumentos são guardados (o formatter reimprime-os) mas, como os genéricos são
    /// apagados, as verificações tratam-no como o `Named` do nome — os argumentos ainda
    /// não são verificados.
    Applied(String, Vec<Type>),
    /// `tensor<T>` ou `tensor<T>[d1, d2, ...]`. A forma (`shape`) é opcional
    /// (gradual): vazia = não especificada, comporta-se como um tensor sem forma.
    Tensor(Box<Type>, Vec<Dim>),
    Chan(Box<Type>),
    List(Box<Type>),
    Set(Box<Type>),
    Optional(Box<Type>),
    /// `(A, B)`; vazio é `()`, o tipo de quem não devolve valor.
    Tuple(Vec<Type>),
    /// `fn(A, B) -> R`; `None` é o mesmo que `-> ()`.
    Func(Vec<Type>, Option<Box<Type>>),
    Dyn,
}

impl Type {
    /// `()`: não há valor.
    pub fn is_unit(&self) -> bool {
        matches!(self, Type::Tuple(ts) if ts.is_empty())
    }
}

/// Um parâmetro de TIPO de uma declaração genérica: `T` ou `T: Contrato + Outro` em
/// `fn f<T: Show>(..)`, `struct Caixa<T>`, `enum Opcao<T>` ou `impl Caixa<T>`.
///
/// Os tipos são APAGADOS em runtime (o interpretador não monomorfiza): uma anotação
/// `x: T` verifica só os `bounds` (os contratos, estruturalmente), e sem bounds aceita
/// tudo. O typeck verifica, nas chamadas directas, que os argumentos ligados ao mesmo
/// `T` são consistentes entre si e com o retorno.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeParam {
    pub name: String,
    /// Contratos que o tipo tem de satisfazer (`T: A + B` → `["A", "B"]`).
    pub bounds: Vec<String>,
    /// Span (bytes) do nome na fonte.
    pub span: Span,
}

/// Um parâmetro de função (nome + tipo opcional).
#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: Name,
    /// Span (bytes) do token do nome na fonte (`0..0` = desconhecido).
    pub name_span: Span,
    pub ty: Option<Type>,
}

/// Uma `fn` declarada dentro de outra (AEP-0056): o `let` de um lambda que se vê a si próprio.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalFn {
    pub name: Name,
    pub type_params: Vec<TypeParam>,
    /// Os spans dos nomes dos parâmetros.
    pub params: Vec<Span>,
    /// `@pure` (AEP-0058).
    pub pure: bool,
}

impl Param {
    /// O receptor de um método: `self`, ou `_self` quando o corpo não o usa. Não leva tipo.
    pub fn is_self(&self) -> bool {
        matches!(self.name.as_str(), "self" | "_self")
    }
}

/// As anotações de um lambda: `fn(x: int, y) -> string => …`.
#[derive(Debug, Clone, PartialEq)]
pub struct LambdaTypes {
    /// Um por parâmetro.
    pub params: Vec<Option<Type>>,
    pub ret: Option<Type>,
}

/// Um campo de um `type` (struct): nome + tipo opcional.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub name: String,
    pub ty: Option<Type>,
}

/// Uma declaração `type Nome [: Contrato, ...] { campos... métodos... }` — um struct
/// com métodos. `implements` lista os contratos que se declara satisfazer (opcional);
/// a composição (não herança) far-se-á por *embedding* mais tarde.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeDecl {
    pub name: String,
    /// Span (bytes) do token do nome na fonte (`0..0` = desconhecido).
    pub name_span: Span,
    pub implements: Vec<String>,
    pub fields: Vec<Field>,
    pub methods: Vec<Function>,
    pub doc: Option<String>,
}

/// A assinatura de um método de contrato (sem corpo).
#[derive(Debug, Clone, PartialEq)]
pub struct MethodSig {
    pub name: String,
    pub params: Vec<Param>,
    pub ret: Option<Type>,
    pub doc: Option<String>,
    /// `@pure`: só um método também `@pure` a satisfaz.
    pub pure: bool,
}

/// Um `contract Nome { fn metodo(self, ...) -> Ret ... }` — uma interface estrutural
/// (estilo Go): um `type` satisfá-lo se tiver os métodos certos, sem o declarar.
#[derive(Debug, Clone, PartialEq)]
pub struct Contract {
    pub name: String,
    /// Span (bytes) do token do nome na fonte (`0..0` = desconhecido).
    pub name_span: Span,
    pub methods: Vec<MethodSig>,
    pub doc: Option<String>,
}

// ── Evolução v0.3: struct/impl/model/graph/dataset ──────────────────────────

/// `struct Nome { campo: Tipo, ... }` — dados puros, sem métodos inline.
/// Os métodos chegam por `impl Contract for Nome { ... }` ou `impl Nome { ... }`.
#[derive(Debug, Clone, PartialEq)]
pub struct StructDecl {
    pub name: String,
    /// Span (bytes) do token do nome na fonte (`0..0` = desconhecido).
    pub name_span: Span,
    /// Parâmetros de tipo (`struct Caixa<T>`); vazio se não for genérico.
    pub type_params: Vec<TypeParam>,
    pub fields: Vec<Field>,
    pub annotations: Vec<String>,
    pub doc: Option<String>,
}

/// `impl [Contrato for] Tipo { fn metodo(self, ...) { ... } }` — implementação
/// separada. A variante sem contrato adiciona métodos livres ao tipo.
#[derive(Debug, Clone, PartialEq)]
pub struct ImplBlock {
    /// Contrato a implementar, ou `None` para um bloco `impl Tipo { }` simples.
    pub contract: Option<String>,
    /// Tipo que recebe os métodos.
    pub for_type: String,
    /// Parâmetros de tipo em escopo nos métodos (`impl Caixa<T> { .. }`).
    pub type_params: Vec<TypeParam>,
    pub methods: Vec<Function>,
    /// O papel de cada método (mesmo comprimento e ordem que `methods`): um método
    /// normal, ou o getter/setter de uma propriedade (`@property` / `@setter`).
    pub kinds: Vec<MethodKind>,
    pub doc: Option<String>,
    /// Span (bytes) da keyword `impl` (`0..0` = desconhecido/sintético). Ao contrário
    /// dos outros itens de topo, um `impl` não tem `name_span` (não tem nome); este span
    /// dá ao formatter a linha do item, para ancorar os comentários *leading* que o
    /// precedem — sem ele, migrariam para o bloco seguinte (escopo perdido).
    pub span: Span,
}

/// O papel de um método de `impl`. Uma propriedade lê-se e escreve-se como um campo
/// (`c.area`, `c.area = v`) mas é calculada por um método: `@property fn area(self)` é o
/// getter e `@setter fn area(self, v)` o setter opcional (sem ele, é só de leitura).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodKind {
    Plain,
    Getter,
    Setter,
}

impl ImplBlock {
    /// O papel do método `i` (`Plain` se `kinds` não o cobrir: AST sintética).
    pub fn kind(&self, i: usize) -> MethodKind {
        self.kinds.get(i).copied().unwrap_or(MethodKind::Plain)
    }

    /// Só os métodos normais (os que se chamam com `x.m(...)`), sem getters/setters.
    pub fn plain_methods(&self) -> impl Iterator<Item = &Function> {
        self.methods.iter().enumerate().filter(|(i, _)| self.kind(*i) == MethodKind::Plain).map(|(_, m)| m)
    }
}

/// `model Nome { campo: valor, ... }`: uma configuração com nome, e só isso. Não gera `train`, `predict`
/// nem `save`; um modelo é um `struct` com os métodos dos contratos (AEP-0069).
#[derive(Debug, Clone, PartialEq)]
pub struct ModelDecl {
    pub name: String,
    /// Span (bytes) do token do nome na fonte (`0..0` = desconhecido).
    pub name_span: Span,
    /// Campos de configuração (vocab_size, hidden_size, layers, …).
    pub fields: Vec<(String, Expr)>,
    pub annotations: Vec<String>,
    pub doc: Option<String>,
}

/// `graph Nome { nó -> nó -> transformação(...) -> nó }` — grafo computacional.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphDecl {
    pub name: String,
    /// Span (bytes) do token do nome na fonte (`0..0` = desconhecido).
    pub name_span: Span,
    /// Sequência de nomes de nós/transformações (a semântica de `->` é pipeline).
    pub nodes: Vec<GraphNode>,
    pub doc: Option<String>,
}

/// Um nó no grafo computacional.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphNode {
    pub name: String,
    pub args: Vec<Expr>,
}

/// `dataset Nome { source: "...", transform: f, split: 0.8 }` — dataset AI.
#[derive(Debug, Clone, PartialEq)]
pub struct DatasetDecl {
    pub name: String,
    /// Span (bytes) do token do nome na fonte (`0..0` = desconhecido).
    pub name_span: Span,
    pub fields: Vec<(String, Expr)>,
    pub annotations: Vec<String>,
    pub doc: Option<String>,
}

/// `checkpoint Nome { model: GPT, path: "...", every: 1000 }`.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckpointDecl {
    pub name: String,
    /// Span (bytes) do token do nome na fonte (`0..0` = desconhecido).
    pub name_span: Span,
    pub fields: Vec<(String, Expr)>,
    pub doc: Option<String>,
}

/// Um `import módulo [as alias]` de topo.
#[derive(Debug, Clone, PartialEq)]
pub struct Import {
    /// Módulo a carregar (`import log` → `"log"`; o primeiro segmento de um
    /// caminho com pontos: `import a.b` → `"a"`).
    pub module: String,
    /// Nome a que o módulo fica ligado no scope. Sem `as`, é o próprio módulo.
    pub binding: String,
    /// Span (bytes) do statement `import ...` completo (`0..0` = desconhecido).
    pub span: Span,
}

/// Uma referência a um item de topo, com o índice no vector da respectiva categoria.
/// A `Program` mantém-nas em `item_order` para preservar a **ordem de fonte** dos itens
/// (que os vectores por-categoria, sozinhos, perdiam) — a base de um formatter lossless.
#[derive(Debug, Clone, PartialEq)]
pub enum ItemRef {
    Import(usize),
    Function(usize),
    Type(usize),
    Contract(usize),
    Enum(usize),
    Struct(usize),
    Impl(usize),
    Model(usize),
    Graph(usize),
    Dataset(usize),
    Checkpoint(usize),
    Const(usize),
}

/// Onde um item de topo está na fonte. PORQUÊ fora das declarações: só o formatter precisa disto, para
/// deixar cada comentário junto do campo, método ou item a que pertence.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ItemLayout {
    /// Do primeiro token do item (uma anotação, se a houver) ao último.
    pub span: Span,
    /// Os membros entre chavetas (campos, variantes, métodos), pela ordem de fonte.
    pub members: Vec<Span>,
}

/// Um programa completo: imports + funções de topo + tipos + contratos.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Program {
    /// Módulos importados, pela ordem de fonte.
    pub imports: Vec<Import>,
    pub functions: Vec<Function>,
    pub types: Vec<TypeDecl>,
    pub contracts: Vec<Contract>,
    pub enums: Vec<EnumDecl>,
    // ── v0.3 ──
    pub structs: Vec<StructDecl>,
    pub impl_blocks: Vec<ImplBlock>,
    pub models: Vec<ModelDecl>,
    pub graphs: Vec<GraphDecl>,
    pub datasets: Vec<DatasetDecl>,
    pub checkpoints: Vec<CheckpointDecl>,
    /// `const N = 3` (AEP-0048, §2). Fora do formatter, o `value` já vem dobrado num literal
    /// e cada uso do nome foi trocado por ele (ver `consts.rs`).
    pub consts: Vec<ConstDecl>,
    /// A ordem de origem dos itens de topo (índices nas categorias acima). Vazio quando
    /// a AST é construída sem passar pelo parser (testes com `Default`). O formatter
    /// percorre-a para reemitir os itens na ordem em que foram escritos.
    pub item_order: Vec<ItemRef>,
    /// A posição de cada item de `item_order` (mesmo comprimento e ordem).
    pub item_layout: Vec<ItemLayout>,
    /// `true` quando o `main` foi criado sinteticamente pelo modo script (statements de
    /// topo sem `fn main()`). O formatter reimprime o corpo desse `main` ao nível de topo
    /// (sem o envolver em `fn main() { ... }` que a fonte não tinha).
    pub synthetic_main: bool,
    /// Os statements de topo de um ficheiro que também tem `fn main()`. Não correm; guardam-se para o
    /// formatter não os apagar do ficheiro.
    pub loose_stmts: Vec<Spanned<Stmt>>,
    /// O span de `@file:pure`, se o ficheiro o tiver (AEP-0058).
    pub file_pure: Option<Span>,
}

impl Program {
    /// `true` se `f`, declarada neste programa, promete ser pura.
    pub fn is_pure(&self, f: &Function) -> bool {
        f.pure || self.file_pure.is_some()
    }
}

/// `const NOME (: Tipo)? = expressão-constante`, só ao nível de topo (AEP-0048, §2).
#[derive(Debug, Clone, PartialEq)]
pub struct ConstDecl {
    pub name: String,
    pub name_span: Span,
    pub ty: Option<Type>,
    pub value: Expr,
    pub doc: Option<String>,
}

/// Declaração de um `enum` (tipo-soma): `enum Shape { Circle(float), Empty }`.
#[derive(Debug, Clone, PartialEq)]
pub struct EnumDecl {
    pub name: String,
    /// Span (bytes) do token do nome na fonte (`0..0` = desconhecido).
    pub name_span: Span,
    /// Parâmetros de tipo (`enum Opcao<T>`); vazio se não for genérico.
    pub type_params: Vec<TypeParam>,
    pub variants: Vec<EnumVariant>,
    pub doc: Option<String>,
}

/// Uma variante de `enum`: um nome e os tipos dos seus campos (vazio = nulária).
#[derive(Debug, Clone, PartialEq)]
pub struct EnumVariant {
    pub name: String,
    pub fields: Vec<Type>,
}

/// Uma função: nome, parâmetros, retorno opcional, corpo e doc-comment.
///
/// A Ayize não tem `async`/`await`: a concorrência é CSP (goroutines com `spawn`
/// e canais `chan<T>`), à la Go. Uma função é só uma função, sem "cor" — não há o
/// problema *what-color-is-your-function* do modelo async.
///
/// `doc` guarda o doc-comment (`///`) que precede a função — cidadão de primeira
/// classe da AST, consultável por tooling (LSP, `ayize doc`) e por agentes LLM.
#[derive(Debug, Clone, PartialEq)]
pub struct Function {
    pub name: String,
    /// Span (bytes) do token do nome na fonte (`0..0` = desconhecido/sintético).
    pub name_span: Span,
    /// Parâmetros de tipo (`fn f<T: Show>(..)`); vazio se não for genérica.
    pub type_params: Vec<TypeParam>,
    pub params: Vec<Param>,
    pub ret: Option<Type>,
    /// Partilhado (`Arc`): cada tarefa `spawn` constrói o seu env a partir do mesmo
    /// `Program`, e as closures das funções de topo apontam todas para este corpo, em vez
    /// de cada tarefa copiar a árvore (AEP-0029).
    pub body: Arc<Block>,
    pub doc: Option<String>,
    /// `@pure`, escrito nesta função. Num ficheiro `@file:pure` são todas puras sem o ter: usar
    /// [`Program::is_pure`].
    pub pure: bool,
    /// As outras anotações: só `@serial`, e só num teste (`fn test_*`).
    pub annotations: Vec<String>,
}

/// O interior de um literal `"..."` que dá este texto (o inverso do parser).
pub fn escape_str(s: &str) -> String {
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

/// O interior de um literal `b"..."` que dá estes bytes (o inverso do parser).
pub fn escape_bytes(b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len());
    for &c in b {
        match c {
            b'\n' => out.push_str("\\n"),
            b'\t' => out.push_str("\\t"),
            b'\r' => out.push_str("\\r"),
            b'\\' => out.push_str("\\\\"),
            b'"' => out.push_str("\\\""),
            0x20..=0x7e => out.push(c as char),
            _ => out.push_str(&format!("\\x{c:02x}")),
        }
    }
    out
}
