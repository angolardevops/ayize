//! `Frame` colunar (R7) — um mini-DataFrame para *wrangling* de dados tabulares.
//!
//! Representação **colunar**: colunas nomeadas, do mesmo comprimento, com tipo
//! inferido e suporte a valores em falta (`Null`). É a abstração que faltava
//! (McKinney): em cima dela vivem `select`/`filter`, `group_by`+agregação, `join`
//! e operações vetorizadas por coluna.

use std::collections::HashMap;
use crate::codes::{err, Code};
use crate::json::Json;

/// Uma célula tipada (com `Null` para valor em falta).
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Null,
    Int(i64),
    Float(f64),
    Str(String),
    Bool(bool),
}

impl Cell {
    /// Valor numérico (Int/Float) para agregações; `None` se não for numérico/nulo.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Cell::Int(i) => Some(*i as f64),
            Cell::Float(f) => Some(*f),
            _ => None,
        }
    }
    /// Texto legível (ex.: para nomes de colunas num `pivot`).
    pub fn display(&self) -> String {
        match self {
            Cell::Null => "null".into(),
            Cell::Int(i) => i.to_string(),
            Cell::Float(f) => f.to_string(),
            Cell::Str(s) => s.clone(),
            Cell::Bool(b) => b.to_string(),
        }
    }
    /// Chave estável (string) para agrupar/juntar. Floats INTEGRAIS e finitos dentro
    /// do alcance de i64 canonicalizam para a MESMA chave do Int correspondente
    /// (`i{n}`) — `join`/`group_by`/`pivot` unificam `1` e `1.0` (um CSV que infere
    /// `int` de um lado e `float` do outro volta a casar). `-0.0` normaliza para
    /// `0.0` (passa pelo caminho int → `i0`). `NaN` tem chave própria determinística
    /// (`fNaN`); não-integrais ficam distintos (`f2.5`).
    pub fn key(&self) -> String {
        match self {
            Cell::Null => "\0null".into(),
            Cell::Int(i) => format!("i{i}"),
            Cell::Float(f) => {
                let f = *f;
                // `f < i64::MAX as f64` (= 2^63) exclui exatamente os floats sem
                // representação i64; o maior integral < 2^63 é sempre convertível.
                if f.is_finite() && f.fract() == 0.0 && f >= i64::MIN as f64 && f < i64::MAX as f64
                {
                    format!("i{}", f as i64)
                } else {
                    format!("f{f}")
                }
            }
            Cell::Str(s) => format!("s{s}"),
            Cell::Bool(b) => format!("b{b}"),
        }
    }
}

/// Tipo PERSISTIDO de uma coluna — parte do esquema do `Frame`, fixado na construção e
/// CARREGADO pelas operações (filter/head/shard/select/…). É a correcção real do *footgun*
/// schema-first do `to_tensor()`: uma coluna numérica que um filtro esvazia (ou que fica
/// toda-`Null`) MANTÉM o seu `Int`/`Float` — a largura do tensor segue o esquema, nunca o
/// conteúdo. Precedência de inferência (só usada quando não há esquema a herdar):
/// Null < Bool < Int < Float < Str.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColDtype {
    Null,
    Bool,
    Int,
    Float,
    Str,
}

impl ColDtype {
    /// Parse do nome usado por `cast(dtype)` → o dtype persistido a carimbar. `None`
    /// para nomes desconhecidos (o chamador infere do conteúdo).
    pub fn from_name(name: &str) -> Option<ColDtype> {
        match name {
            "null" => Some(ColDtype::Null),
            "bool" => Some(ColDtype::Bool),
            "int" => Some(ColDtype::Int),
            "float" => Some(ColDtype::Float),
            "string" => Some(ColDtype::Str),
            _ => None,
        }
    }

    /// Nome estável do tipo (o mesmo vocabulário de `cast`/`schema`).
    pub fn as_str(self) -> &'static str {
        match self {
            ColDtype::Null => "null",
            ColDtype::Bool => "bool",
            ColDtype::Int => "int",
            ColDtype::Float => "float",
            ColDtype::Str => "string",
        }
    }

    /// Infere o tipo VARRENDO TODAS as células e promovendo pela precedência
    /// Null < Bool < Int < Float < Str (Str domina — coluna heterogénea é string).
    /// Só se usa em construtores de ORIGEM; as operações herdam o dtype persistido.
    pub fn from_cells(col: &[Cell]) -> ColDtype {
        let mut result = ColDtype::Null;
        for c in col {
            match (c, result) {
                (Cell::Null, _) => {}
                (Cell::Bool(_), ColDtype::Null) => result = ColDtype::Bool,
                (Cell::Int(_), ColDtype::Null | ColDtype::Bool) => result = ColDtype::Int,
                (Cell::Float(_), ColDtype::Null | ColDtype::Bool | ColDtype::Int) => {
                    result = ColDtype::Float
                }
                (Cell::Str(_), _) => return ColDtype::Str, // Str é o tipo mais geral
                _ => {}
            }
        }
        result
    }

    /// Tag de 1 byte para a serialização binária (`to_bytes`).
    fn to_tag(self) -> u8 {
        match self {
            ColDtype::Null => 0,
            ColDtype::Bool => 1,
            ColDtype::Int => 2,
            ColDtype::Float => 3,
            ColDtype::Str => 4,
        }
    }

    /// Inverso de `to_tag`; tag desconhecida → `None` (caller trata como buffer corrupto).
    fn from_tag(tag: u8) -> Option<ColDtype> {
        Some(match tag {
            0 => ColDtype::Null,
            1 => ColDtype::Bool,
            2 => ColDtype::Int,
            3 => ColDtype::Float,
            4 => ColDtype::Str,
            _ => return None,
        })
    }
}

/// Nome do tipo INFERIDO de uma coluna (varre todas as células). Mantido para chamadas que
/// só têm as células à mão; o `Frame` reporta o dtype PERSISTIDO via `schema()`.
pub fn dtype(col: &[Cell]) -> &'static str {
    ColDtype::from_cells(col).as_str()
}

/// Um `Frame`: colunas ordenadas (nome → células), todas do mesmo comprimento, com o tipo
/// de cada coluna PERSISTIDO (`dtypes`) — fixado na construção e carregado pelas operações.
#[derive(Clone, Debug)]
pub struct Frame {
    pub names: Vec<String>,
    pub cols: Vec<Vec<Cell>>,
    /// Tipo persistido de cada coluna (`dtypes[i]` acompanha `names[i]`/`cols[i]`).
    pub dtypes: Vec<ColDtype>,
}

/// Só o campo VAZIO (ou só espaços) é "em falta" por omissão. `NA`/`null`/`None` são
/// dados legítimos (o código ISO de país da Namíbia é `NA`); tokens extra de "em falta"
/// são opt-in via `CsvOptions::na`.
fn is_missing(s: &str, na: &[String]) -> bool {
    let t = s.trim();
    t.is_empty() || na.iter().any(|n| n == t)
}

/// Forma lexical de um inteiro "seguro" de converter: `-?(0|[1-9][0-9]*)`. Recusa `+`
/// inicial e zeros à esquerda (`007`, `0923`, `+244…` são códigos/telefones, não
/// números — convertê-los apagava informação).
fn int_lexeme(t: &str) -> bool {
    let d = t.strip_prefix('-').unwrap_or(t);
    !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()) && (d == "0" || !d.starts_with('0'))
}

/// Forma lexical de um float decimal: `-?(0|[1-9]\d*)?(\.\d*)?([eE][+-]?\d+)?` com pelo
/// menos um dígito na mantissa, sem `+` inicial nem zeros à esquerda na parte inteira.
fn float_lexeme(t: &str) -> bool {
    let d = t.strip_prefix('-').unwrap_or(t);
    let (mant, exp) = match d.find(['e', 'E']) {
        Some(i) => (&d[..i], Some(&d[i + 1..])),
        None => (d, None),
    };
    let (ip, fp) = match mant.find('.') {
        Some(i) => (&mant[..i], Some(&mant[i + 1..])),
        None => (mant, None),
    };
    let digits = |x: &str| x.bytes().all(|b| b.is_ascii_digit());
    let ok_int = digits(ip) && (ip.len() <= 1 || !ip.starts_with('0'));
    let ok_frac = fp.is_none_or(digits);
    let has_digit = !ip.is_empty() || fp.is_some_and(|f| !f.is_empty());
    let ok_exp = exp.is_none_or(|e| {
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        !e.is_empty() && digits(e)
    });
    ok_int && ok_frac && has_digit && ok_exp
}

/// `NaN`/`inf`/`-inf`/`infinity`: aceites numa coluna JÁ numérica, mas não decidem o tipo
/// sozinhos (uma coluna só com o nome "Nan" continua string).
fn float_special(t: &str) -> Option<f64> {
    match t.to_ascii_lowercase().as_str() {
        "nan" | "-nan" => Some(f64::NAN),
        "inf" | "infinity" => Some(f64::INFINITY),
        "-inf" | "-infinity" => Some(f64::NEG_INFINITY),
        _ => None,
    }
}

/// Infere o tipo de uma coluna de strings (do CSV), com as regras conservadoras:
///   - **int** se todos os valores presentes têm a forma `-?(0|[1-9]\d*)` e cabem em i64;
///   - senão **float** se todos são decimais (ou NaN/inf, com ≥ 1 decimal real), o
///     valor é finito, e nenhum inteiro perderia precisão (|n| > 2⁵³);
///   - senão **string** (a coluna INTEIRA, com o texto original).
///
/// Zeros à esquerda (`007`), `+` inicial, inteiros fora de i64 ou acima de 2⁵³ numa coluna
/// float mantêm a coluna como string — nunca uma conversão com perda em silêncio. Só o
/// campo vazio é `Null` (`NA`/`null` são texto), salvo tokens extra em `na`.
pub fn infer_column(raw: &[String]) -> Vec<Cell> {
    infer_column_na(raw, &[])
}

/// `infer_column` com tokens extra de "em falta" (`na`).
pub fn infer_column_na(raw: &[String], na: &[String]) -> Vec<Cell> {
    let present: Vec<&str> = raw.iter().map(|s| s.trim()).filter(|t| !is_missing(t, na)).collect();
    let all_int = !present.is_empty() && present.iter().all(|t| int_lexeme(t) && t.parse::<i64>().is_ok());
    const EXACT: u64 = 1 << 53; // inteiros até 2^53 são exactos em f64
    let all_float = !all_int
        && present.iter().any(|t| float_lexeme(t))
        && present.iter().all(|t| {
            if float_special(t).is_some() {
                return true;
            }
            if !float_lexeme(t) {
                return false;
            }
            match t.parse::<f64>() {
                // inteiro lexical acima de 2^53 perde precisão como float → string.
                Ok(f) if f.is_finite() => {
                    !int_lexeme(t) || t.parse::<i64>().is_ok_and(|i| i.unsigned_abs() <= EXACT)
                }
                _ => false, // 1e999 → inf: perda de informação
            }
        });
    raw.iter()
        .map(|s| {
            let t = s.trim();
            if is_missing(t, na) {
                Cell::Null
            } else if all_int {
                t.parse().map(Cell::Int).unwrap_or_else(|_| Cell::Str(s.clone()))
            } else if all_float {
                float_special(t).or_else(|| t.parse().ok()).map(Cell::Float).unwrap_or_else(|| Cell::Str(s.clone()))
            } else {
                Cell::Str(s.clone())
            }
        })
        .collect()
}

/// Opções de leitura CSV → Frame (`from_csv`/`read_csv`).
#[derive(Clone, Debug, Default)]
pub struct CsvOptions {
    /// Linhas esfarrapadas: preenche/trunca em vez de erro.
    pub lenient: bool,
    /// `false` → todas as colunas sem `dtypes` ficam string (o texto original).
    pub no_infer: bool,
    /// Tipo explícito por coluna (`int`/`float`/`string`/`bool`): sem inferência, e um
    /// valor inconvertível é erro com a linha e o texto.
    pub dtypes: Vec<(String, String)>,
    /// Tokens extra tratados como "em falta" (ex.: `["NA", "null"]`). Por omissão só o
    /// campo vazio.
    pub na: Vec<String>,
}

/// Promove uma coluna de células **já tipadas** para um tipo coerente, SEM
/// stringificar-e-reparsear (os valores chegam tipados de uma query/lista):
///   - só Int (+ Null) → fica Int;
///   - Int + Float (+ Null) → tudo promovido a Float;
///   - só Float / só Bool / só Str → fica como está;
///   - mistura de tipos não-numéricos (ex.: Int+Str, Bool+Str) → tudo para `Str`
///     (coluna heterogénea representada como string, igual a `infer_column`).
///
/// `Null` nunca conta para a decisão de tipo.
pub fn coerce_column(mut col: Vec<Cell>) -> Vec<Cell> {
    let mut has_int = false;
    let mut has_float = false;
    let mut has_bool = false;
    let mut has_str = false;
    for c in &col {
        match c {
            Cell::Int(_) => has_int = true,
            Cell::Float(_) => has_float = true,
            Cell::Bool(_) => has_bool = true,
            Cell::Str(_) => has_str = true,
            Cell::Null => {}
        }
    }
    let numeric_only = (has_int || has_float) && !has_bool && !has_str;
    if numeric_only && has_float && has_int {
        // promove Int → Float (mantém Null).
        for c in &mut col {
            if let Cell::Int(i) = c {
                *c = Cell::Float(*i as f64);
            }
        }
        return col;
    }
    // > 1 família de tipos (e não é o caso numérico puro) → coluna heterogénea: string.
    let families = [has_int || has_float, has_bool, has_str].iter().filter(|&&x| x).count();
    if families > 1 {
        for c in &mut col {
            if *c != Cell::Null {
                *c = Cell::Str(c.display());
            }
        }
    }
    col
}

/// A mensagem de um rank numa troca: `[u8 estado][u32 n][n bytes de `what` ou do erro][Frame]`.
///
/// Um rank que falhou (`Err`) troca na mesma, a dizê-lo: se saísse sem comunicar, os outros esperavam por
/// ele até ao timeout.
fn encode(what: &str, frame: Result<&Frame, &String>) -> Vec<u8> {
    let (state, text, frame) = match frame {
        Ok(f) => (0, what, f.to_bytes()),
        Err(x) => (1, x.as_str(), Vec::new()),
    };
    let mut m = Vec::with_capacity(5 + text.len() + frame.len());
    m.push(state);
    m.extend_from_slice(&(text.len() as u32).to_le_bytes());
    m.extend_from_slice(text.as_bytes());
    m.extend_from_slice(&frame);
    m
}

/// Troca `parts` (uma por rank) e junta o que chegou. `what` descreve a operação, com os argumentos, e tem
/// de ser igual em todos os ranks.
fn exchange<T: crate::transport::Transport + ?Sized>(
    what: &str,
    parts: Result<Vec<Frame>, String>,
    t: &mut T,
) -> Result<Frame, String> {
    let out = match &parts {
        Ok(fs) => fs.iter().map(|f| encode(what, Ok(f))).collect(),
        Err(x) => vec![encode(what, Err(x)); t.world_size()],
    };
    let received = t.all_to_all_bytes(out)?;
    // O erro deste rank é o dele, com o código dele.
    parts?;
    decode(what, &received)
}

/// Junta as mensagens de todos os ranks, por ordem.
fn decode(what: &str, received: &[Vec<u8>]) -> Result<Frame, String> {
    let mut frames: Vec<Frame> = Vec::with_capacity(received.len());
    for (rank, m) in received.iter().enumerate() {
        let bad = || err(Code::E0537, format!("{what}: corrupt message from rank {rank}"));
        let n = u32::from_le_bytes(m.get(1..5).and_then(|b| b.try_into().ok()).ok_or_else(bad)?) as usize;
        let text = m.get(5..).and_then(|b| b.get(..n)).map(String::from_utf8_lossy).ok_or_else(bad)?;
        if m[0] != 0 {
            return Err(err(Code::E0537, format!("{what}: rank {rank} failed: {text}")));
        }
        if text != what {
            return Err(err(Code::E0537, format!("every rank must call the same operation: this one called `{what}`, rank {rank} called `{text}`")));
        }
        frames.push(Frame::from_bytes(&m[5 + n..])?);
    }
    // O dtype de uma coluna só com nulos (ou vazia) não contradiz nenhum outro.
    let mut dtypes = frames.first().map(|f| f.dtypes.clone()).unwrap_or_default();
    for (rank, f) in frames.iter().enumerate() {
        let same = f.names == frames[0].names
            && dtypes.iter_mut().zip(&f.dtypes).all(|(seen, d)| {
                if *seen == ColDtype::Null {
                    *seen = *d;
                }
                *d == ColDtype::Null || d == seen
            });
        if !same {
            return Err(err(
                Code::E0537,
                format!("{what}: ranks have different schemas: rank 0 has {:?}, rank {rank} has {:?}", frames[0].schema(), f.schema()),
            ));
        }
    }
    let mut all = Frame::vconcat(&frames)?;
    all.dtypes = dtypes;
    Ok(all)
}

impl Frame {
    /// Frame vazio (zero colunas, zero linhas). Base para construções incrementais.
    pub fn empty() -> Frame {
        Frame { names: Vec::new(), cols: Vec::new(), dtypes: Vec::new() }
    }

    /// Constrói INFERINDO o dtype de cada coluna do seu conteúdo (sem coerção nem
    /// verificação de comprimento) — o construtor de ORIGEM para quem já tem `names`+`cols`
    /// à mão (Arrow/Parquet, testes). As operações NÃO usam isto: herdam o dtype persistido.
    pub fn new(names: Vec<String>, cols: Vec<Vec<Cell>>) -> Frame {
        let dtypes = cols.iter().map(|c| ColDtype::from_cells(c)).collect();
        Frame { names, cols, dtypes }
    }

    /// Constrói CARREGANDO dtypes explícitos (o caminho das operações que preservam o
    /// esquema — filter/head/shard/select/…). Invariante: `dtypes.len() == cols.len()`.
    fn with_dtypes(names: Vec<String>, cols: Vec<Vec<Cell>>, dtypes: Vec<ColDtype>) -> Frame {
        Frame { names, cols, dtypes }
    }

    /// Constrói a partir de **linhas-mapa já tipadas** (cada linha = pares
    /// `nome → Cell`, na ordem de chegada). É a ponte SQL→Frame: o resultado de uma
    /// query (`list[map]`) materializa-se num Frame colunar.
    ///   - O conjunto de colunas = UNIÃO das chaves de todas as linhas, na ordem de
    ///     1ª aparição.
    ///   - Chave em falta numa linha → `Null` nessa coluna.
    ///   - O dtype de cada coluna é inferido dos valores tipados presentes
    ///     (`coerce_column`: int+float → float; mistura → string).
    ///   - Lista vazia → Frame vazio válido (sem pânico).
    pub fn from_rows(rows: Vec<Vec<(String, Cell)>>) -> Frame {
        let mut names: Vec<String> = Vec::new();
        let mut idx: HashMap<String, usize> = HashMap::new();
        // 1ª passagem: descobre a união de colunas (ordem de 1ª aparição).
        for row in &rows {
            for (k, _) in row {
                if !idx.contains_key(k) {
                    idx.insert(k.clone(), names.len());
                    names.push(k.clone());
                }
            }
        }
        // 2ª passagem: preenche cada coluna (chave em falta → Null).
        let mut cols: Vec<Vec<Cell>> = vec![Vec::with_capacity(rows.len()); names.len()];
        for row in &rows {
            let mut seen = vec![false; names.len()];
            for (k, v) in row {
                let ci = idx[k];
                cols[ci].push(v.clone());
                seen[ci] = true;
            }
            for (ci, &s) in seen.iter().enumerate() {
                if !s {
                    cols[ci].push(Cell::Null);
                }
            }
        }
        let cols: Vec<Vec<Cell>> = cols.into_iter().map(coerce_column).collect();
        Frame::new(names, cols)
    }

    /// Constrói a partir de **colunas já tipadas** (`nome → valores`, na ordem dada).
    /// Todas as listas têm de ter o mesmo comprimento (erro claro se não).
    pub fn from_cols(cols: Vec<(String, Vec<Cell>)>) -> Result<Frame, String> {
        if let Some((_, first)) = cols.first() {
            let n = first.len();
            for (name, c) in &cols {
                if c.len() != n {
                    return Err(format!(
                        "{}: column `{name}` has {} rows, expected {n}",
                        Code::E0562.as_str(),
                        c.len()
                    ));
                }
            }
        }
        let names: Vec<String> = cols.iter().map(|(n, _)| n.clone()).collect();
        let cols: Vec<Vec<Cell>> = cols.into_iter().map(|(_, c)| coerce_column(c)).collect();
        Ok(Frame::new(names, cols))
    }

    pub fn nrows(&self) -> usize {
        self.cols.first().map(|c| c.len()).unwrap_or(0)
    }
    pub fn ncols(&self) -> usize {
        self.names.len()
    }
    /// O erro de uma coluna que não existe, com o nome mais parecido ou, sem nenhum, os que há.
    fn no_column(&self, name: &str) -> String {
        const SHOWN: usize = 10;
        let hint = match crate::text::closest(name, self.names.iter().map(String::as_str)) {
            Some(n) => format!("did you mean `{n}`?"),
            None if self.names.is_empty() => "the frame has no columns".to_string(),
            None => {
                let more = if self.names.len() > SHOWN { ", …" } else { "" };
                let shown: Vec<&str> = self.names.iter().take(SHOWN).map(String::as_str).collect();
                format!("the columns are: {}{more}", shown.join(", "))
            }
        };
        err(Code::E0553, format!("no column `{name}` in frame\n  hint: {hint}"))
    }
    pub fn col_idx(&self, name: &str) -> Result<usize, String> {
        self.names
            .iter()
            .position(|n| n == name)
            .ok_or_else(|| self.no_column(name))
    }
    pub fn column(&self, name: &str) -> Result<&Vec<Cell>, String> {
        Ok(&self.cols[self.col_idx(name)?])
    }

    /// Partição por LINHAS para o rank `rank` de `world` (data-parallel; AEP-0023). DELEGA em
    /// `zero::partition` — EXATAMENTE a mesma regra de `dataset.shard` (os primeiros `n % world`
    /// shards levam +1 linha), por isso shardar um Frame de *features* e uma lista de *labels* com
    /// `world` ímpar **alinha** linha-a-linha (antes divergiam quando `n % world != 0` — painel
    /// McKinney). A união dos `world` shards reconstrói o frame (sem sobreposição, sem perda).
    /// Preserva o esquema. Sem comunicação: cada rank fatia o seu frame local.
    pub fn shard(&self, rank: usize, world: usize) -> Result<Frame, String> {
        if world == 0 || rank >= world {
            return Err(crate::codes::err(
                Code::E0534,
                format!("shard: rank {rank} out of range for world {world}"),
            ));
        }
        let (start, len) = crate::zero::partition(self.nrows(), world)[rank];
        let cols = self
            .cols
            .iter()
            .map(|c| c[start..start + len].to_vec())
            .collect::<Vec<_>>();
        // Preserva o esquema: um shard vazio de uma coluna Int/Float MANTÉM o dtype.
        Ok(Frame::with_dtypes(self.names.clone(), cols, self.dtypes.clone()))
    }

    /// Concatena `frames` por LINHAS (todos com o MESMO esquema — nomes/ordem de colunas). É o inverso
    /// de `shard`: `vconcat(&[df.shard(0,w), …, df.shard(w-1,w)]) == df`. Erro de esquema → E0562.
    pub fn vconcat(frames: &[Frame]) -> Result<Frame, String> {
        let Some(first) = frames.first() else {
            return Ok(Frame::empty());
        };
        for f in &frames[1..] {
            if f.names != first.names {
                return Err(err(Code::E0562, "vconcat: frames must share the same schema (column names/order)"));
            }
        }
        let cols = (0..first.names.len())
            .map(|ci| frames.iter().flat_map(|f| f.cols[ci].iter().cloned()).collect())
            .collect();
        // Mesmo esquema em todos → herda o dtype do primeiro (o inverso de `shard`).
        Ok(Frame::with_dtypes(first.names.clone(), cols, first.dtypes.clone()))
    }

    /// Serializa o Frame num formato binário compacto, auto-descritivo e **sem dependências** (o
    /// `Cell` a nível de byte) — o blob que `Transport::all_gather_bytes` troca entre ranks. LE.
    /// Formato: `[u32 ncols]`, depois por coluna
    /// `[u32 nome_len][nome][u8 dtype_tag][u32 nrows][nrows células]` — o `dtype_tag` carrega o
    /// dtype PERSISTIDO (0=Null,1=Bool,2=Int,3=Float,4=Str) para que um shard vazio/todo-nulo
    /// mantenha o tipo através do `all_gather`. Célula = `[u8 tag]` + payload (0=Null, 1=Int i64,
    /// 2=Float f64, 3=Str u32+utf8, 4=Bool u8).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&(self.cols.len() as u32).to_le_bytes());
        for (i, (name, col)) in self.names.iter().zip(&self.cols).enumerate() {
            let nb = name.as_bytes();
            b.extend_from_slice(&(nb.len() as u32).to_le_bytes());
            b.extend_from_slice(nb);
            b.push(self.dtypes[i].to_tag());
            b.extend_from_slice(&(col.len() as u32).to_le_bytes());
            for cell in col {
                match cell {
                    Cell::Null => b.push(0),
                    Cell::Int(i) => {
                        b.push(1);
                        b.extend_from_slice(&i.to_le_bytes());
                    }
                    Cell::Float(f) => {
                        b.push(2);
                        b.extend_from_slice(&f.to_le_bytes());
                    }
                    Cell::Str(s) => {
                        b.push(3);
                        let sb = s.as_bytes();
                        b.extend_from_slice(&(sb.len() as u32).to_le_bytes());
                        b.extend_from_slice(sb);
                    }
                    Cell::Bool(x) => {
                        b.push(4);
                        b.push(*x as u8);
                    }
                }
            }
        }
        b
    }

    /// Inverso de `to_bytes`. Buffer truncado/corrupto → E0537 explícito (nunca falha em silêncio).
    pub fn from_bytes(data: &[u8]) -> Result<Frame, String> {
        let bad = || err(Code::E0537, "frame.from_bytes: truncated or corrupt buffer");
        let mut p = 0usize;
        let take = |p: &mut usize, n: usize| -> Result<&[u8], String> {
            if *p + n > data.len() {
                return Err(bad());
            }
            let s = &data[*p..*p + n];
            *p += n;
            Ok(s)
        };
        let rd_u32 = |p: &mut usize| -> Result<usize, String> {
            Ok(u32::from_le_bytes(take(p, 4)?.try_into().unwrap()) as usize)
        };
        let ncols = rd_u32(&mut p)?;
        // Cap da DICA de capacidade contra o buffer restante: um ncols/nrows forjado
        // (perto de u32::MAX vindo de um blob de transporte corrompido) forçava uma
        // alocação de vários GB → abort do allocator, contra o contrato "nunca falha
        // em silêncio". Cada coluna custa >= 1 byte; cap a data.len() é sempre seguro.
        let cap = |n: usize| n.min(data.len());
        let mut names = Vec::with_capacity(cap(ncols));
        let mut cols = Vec::with_capacity(cap(ncols));
        let mut dtypes = Vec::with_capacity(cap(ncols));
        for _ in 0..ncols {
            let nl = rd_u32(&mut p)?;
            let name = String::from_utf8(take(&mut p, nl)?.to_vec()).map_err(|_| bad())?;
            let dt = ColDtype::from_tag(take(&mut p, 1)?[0]).ok_or_else(bad)?;
            let nrows = rd_u32(&mut p)?;
            let mut col = Vec::with_capacity(nrows.min(data.len() - p));
            for _ in 0..nrows {
                let tag = take(&mut p, 1)?[0];
                let cell = match tag {
                    0 => Cell::Null,
                    1 => Cell::Int(i64::from_le_bytes(take(&mut p, 8)?.try_into().unwrap())),
                    2 => Cell::Float(f64::from_le_bytes(take(&mut p, 8)?.try_into().unwrap())),
                    3 => {
                        let sl = rd_u32(&mut p)?;
                        Cell::Str(String::from_utf8(take(&mut p, sl)?.to_vec()).map_err(|_| bad())?)
                    }
                    4 => Cell::Bool(take(&mut p, 1)?[0] != 0),
                    _ => return Err(bad()),
                };
                col.push(cell);
            }
            names.push(name);
            if cols.first().is_some_and(|c: &Vec<Cell>| c.len() != col.len()) {
                return Err(bad());
            }
            cols.push(col);
            dtypes.push(dt);
        }
        Ok(Frame::with_dtypes(names, cols, dtypes))
    }

    /// **all-gather distribuído** (AEP-0023 f2): cada rank serializa o SEU Frame (tipicamente um shard
    /// de `df.shard`), troca-os por `Transport::all_gather_bytes`, e reconstrói o Frame COMPLETO
    /// concatenando os shards por ORDEM DE RANK — o inverso EXATO de `shard`. Todos os ranks têm de
    /// passar o MESMO esquema (nomes, ordem e tipos de colunas), senão E0537.
    pub fn all_gather<T: crate::transport::Transport>(&self, t: &mut T) -> Result<Frame, String> {
        let what = "all_gather";
        decode(what, &t.all_gather_bytes(&encode(what, Ok(self)))?)
    }

    /// **Shuffle** (AEP-0036): reparte as linhas pelos ranks de modo que todas as que têm a mesma chave
    /// `by` fiquem no mesmo. Um `group_by` ou `join` local por essa chave passa a ser correcto.
    ///
    /// A linha vai para o rank `xxh64(chave) % world`, com a MESMA chave do `group_by` (em que `1` e
    /// `1.0` são iguais): se fosse outra, um grupo podia ficar partido entre ranks. As linhas chegam
    /// por ordem de rank de origem e, dentro de cada um, pela ordem original.
    ///
    /// Todos os ranks têm de chamar com o mesmo `by` e o mesmo esquema. Um erro num deles é erro em
    /// todos.
    pub fn shuffle<T: crate::transport::Transport + ?Sized>(&self, by: &[String], t: &mut T) -> Result<Frame, String> {
        self.shuffle_for(&format!("shuffle by {by:?}"), Ok(()), by, t)
    }

    /// O [`shuffle`](Self::shuffle) de uma operação `what`, cujos argumentos deram `checked` neste rank.
    fn shuffle_for<T: crate::transport::Transport + ?Sized>(
        &self,
        what: &str,
        checked: Result<(), String>,
        by: &[String],
        t: &mut T,
    ) -> Result<Frame, String> {
        let parts = checked.and_then(|()| self.partition_by(by, t.world_size()));
        exchange(what, parts, t)
    }

    /// As linhas de cada rank, pela chave `by`.
    fn partition_by(&self, by: &[String], world: usize) -> Result<Vec<Frame>, String> {
        if by.is_empty() {
            return Err(err(Code::E0533, "shuffle needs at least one key column"));
        }
        let key_idx: Vec<usize> = by.iter().map(|k| self.col_idx(k)).collect::<Result<_, _>>()?;
        let mut rows: Vec<Vec<usize>> = vec![Vec::new(); world];
        for r in 0..self.nrows() {
            let h = crate::hash::xxh64(self.row_key(&key_idx, r).as_bytes(), 0);
            rows[(h % world as u64) as usize].push(r);
        }
        Ok(rows
            .iter()
            .map(|rs| {
                let cols = self.cols.iter().map(|c| rs.iter().map(|&r| c[r].clone()).collect()).collect();
                Frame::with_dtypes(self.names.clone(), cols, self.dtypes.clone())
            })
            .collect())
    }

    /// **Recolha num só rank** (AEP-0036): o `root` fica com as linhas de todos, por ordem de rank; os
    /// outros recebem `None`.
    pub fn gather<T: crate::transport::Transport + ?Sized>(&self, root: usize, t: &mut T) -> Result<Option<Frame>, String> {
        let world = t.world_size();
        let parts = if root < world {
            let empty = self.head(0);
            Ok((0..world).map(|r| if r == root { self.clone() } else { empty.clone() }).collect())
        } else {
            Err(err(Code::E0534, format!("gather: root {root} out of range for world {world}")))
        };
        let got = exchange(&format!("gather to rank {root}"), parts, t)?;
        Ok((t.rank() == root).then_some(got))
    }

    /// `group_by` sobre os dados de todos os ranks: [`shuffle`](Self::shuffle) e o `group_by` local.
    /// Cada grupo fica num só rank.
    pub fn group_by_dist<T: crate::transport::Transport + ?Sized>(
        &self,
        keys: &[String],
        aggs: &[(String, String)],
        t: &mut T,
    ) -> Result<Frame, String> {
        // Sem linhas, a operação local só valida os argumentos: um erro tem de ser de todos os ranks.
        let checked = self.head(0).group_by(keys, aggs).map(drop);
        self.shuffle_for(&format!("group_by {keys:?} with {aggs:?}"), checked, keys, t)?.group_by(keys, aggs)
    }

    /// `join` sobre os dados de todos os ranks: shuffle dos dois lados por `on` e o `join` local.
    pub fn join_dist<T: crate::transport::Transport + ?Sized>(
        &self,
        other: &Frame,
        on: &str,
        how: &str,
        t: &mut T,
    ) -> Result<Frame, String> {
        let by = [on.to_string()];
        let what = format!("{how} join on `{on}`");
        let checked = self.head(0).join(&other.head(0), on, how).map(drop);
        let left = self.shuffle_for(&format!("{what} (left side)"), checked, &by, t)?;
        let right = other.shuffle_for(&format!("{what} (right side)"), Ok(()), &by, t)?;
        left.join(&right, on, how)
    }

    /// Materializa as colunas `cols` (todas numéricas) num `Tensor` 2-D `[nrows, cols.len()]`
    /// row-major — a ponte `df.values` para o mundo numérico/GPU. Erro em coluna inexistente,
    /// não-numérica, ou célula `Null` (uma matriz densa não tem buracos). `cols` vazio → todas as
    /// colunas numéricas, pela ordem do frame.
    pub fn to_tensor(&self, cols: &[String]) -> Result<crate::linalg::Tensor, String> {
        let nrows = self.cols.first().map(|c| c.len()).unwrap_or(0);
        // Resolve as colunas. Vazio = AUTO: seleção pelo dtype PERSISTIDO (int/float), nunca
        // pelo conteúdo. A largura do tensor segue o ESQUEMA fixado na construção e carregado
        // pelas operações — um filtro que esvazia uma coluna Float, ou uma coluna toda-`Null`
        // mas Float, continua a ser selecionada (e um `Null` presente ERRA com a mensagem
        // acionável E0546, em vez de a coluna desaparecer e estreitar o tensor em silêncio).
        // Esta é a correcção REAL do footgun schema-first (antes o dtype era re-inferido do
        // conteúdo por chamada, e uma coluna toda-Null caía para "null" e ficava de fora).
        let auto = cols.is_empty();
        let idxs: Vec<usize> = if auto {
            (0..self.names.len())
                .filter(|&i| matches!(self.dtypes[i], ColDtype::Int | ColDtype::Float))
                .collect()
        } else {
            cols.iter().map(|n| self.col_idx(n)).collect::<Result<_, _>>()?
        };
        let ncols = idxs.len();
        // Sem colunas numéricas (auto) ou frame vazio → tensor VAZIO `[nrows, 0]`, não erro: um
        // `df.filter(...).to_tensor()` que não casa nada é um estado válido de pipeline, não uma falha.
        if ncols == 0 {
            return crate::linalg::Tensor::matrix(nrows, 0, Vec::new());
        }
        let mut data = Vec::with_capacity(nrows * ncols);
        for r in 0..nrows {
            for &ci in &idxs {
                match self.cols[ci][r].as_f64() {
                    Some(x) => data.push(x),
                    // Alcançável nos DOIS caminhos: coluna pedida (explícito) ou coluna
                    // numérica-por-esquema (auto) com um nulo. O conteúdo nunca muda a
                    // largura do tensor — muda o resultado para um erro acionável.
                    None => {
                        return Err(format!(
                            "{}: to_tensor: column `{}` row {r} is null/non-numeric ({}); \
                             drop or fill it first (e.g. dropna/fillna), or omit it from the column list",
                            Code::E0546.as_str(),
                            self.names[ci],
                            self.cols[ci][r].display()
                        ))
                    }
                }
            }
        }
        crate::linalg::Tensor::matrix(nrows, ncols, data)
    }

    /// Constrói um `Frame` a partir de um `Tensor` 2-D `[nrows, ncols]` e `names` (uma por coluna).
    /// O inverso de `to_tensor` — devolve dados numéricos (Float) ao mundo tabular.
    pub fn from_tensor(t: &crate::linalg::Tensor, names: &[String]) -> Result<Frame, String> {
        if t.shape.len() != 2 {
            return Err(err(Code::E0546, "from_tensor: tensor must be 2-D [rows, cols]"));
        }
        let (nrows, ncols) = (t.shape[0], t.shape[1]);
        if names.len() != ncols {
            return Err(format!(
                "{}: from_tensor: {} names for {ncols} columns",
                Code::E0546.as_str(),
                names.len()
            ));
        }
        let mut cols = vec![Vec::with_capacity(nrows); ncols];
        for r in 0..nrows {
            for (c, col) in cols.iter_mut().enumerate() {
                col.push(Cell::Float(t.data[r * ncols + c]));
            }
        }
        // Todas as colunas vêm de um tensor denso → dtype Float (mesmo com 0 linhas).
        Ok(Frame::with_dtypes(names.to_vec(), cols, vec![ColDtype::Float; ncols]))
    }

    /// Constrói a partir das linhas de um CSV (1ª linha = cabeçalho), inferindo tipos.
    /// Modo ESTRITO (default): uma linha de corpo com nº de campos ≠ cabeçalho é um
    /// erro E0563 explícito (um CSV esfarrapado é quase sempre um bug de escrita, não
    /// dados) — usar `from_csv_rows_lenient` para o opt-out documentado.
    pub fn from_csv_rows(rows: Vec<Vec<String>>) -> Result<Frame, String> {
        Self::from_csv_rows_opts(rows, &CsvOptions::default())
    }

    /// Variante LENIENTE (o comportamento pré-v0.3 explícito): campos a menos → `Null`;
    /// campos a mais → truncados. Para dados sujos assumidos como tal.
    pub fn from_csv_rows_lenient(rows: Vec<Vec<String>>) -> Result<Frame, String> {
        Self::from_csv_rows_opts(rows, &CsvOptions { lenient: true, ..CsvOptions::default() })
    }

    /// Implementação partilhada dos dois modos. No erro estrito, `row {n}` é 1-based
    /// em numeração de FICHEIRO (o cabeçalho é a linha 1) — é a linha que o utilizador
    /// vê no editor.
    pub fn from_csv_rows_opts(rows: Vec<Vec<String>>, opts: &CsvOptions) -> Result<Frame, String> {
        let lenient = opts.lenient;
        let mut it = rows.into_iter();
        let header = it.next().ok_or_else(|| err(Code::E0563, "empty CSV (no header row)"))?;
        let body: Vec<Vec<String>> = it.collect();
        let ncols = header.len();
        if !lenient {
            for (i, row) in body.iter().enumerate() {
                if row.len() != ncols {
                    return Err(format!(
                        "{}: row {} has {} fields, header has {ncols} \
                         (use \"lenient\" mode to pad/truncate)",
                        Code::E0563.as_str(),
                        i + 2,
                        row.len()
                    ));
                }
            }
        }
        let mut raw: Vec<Vec<String>> = vec![Vec::with_capacity(body.len()); ncols];
        for row in &body {
            for (c, slot) in raw.iter_mut().enumerate() {
                slot.push(row.get(c).cloned().unwrap_or_default());
            }
        }
        for (name, dt) in &opts.dtypes {
            if !header.contains(name) {
                return Err(format!("{}: dtype given for unknown column `{name}`", Code::E0533.as_str()));
            }
            if !matches!(dt.as_str(), "int" | "float" | "string" | "bool") {
                return Err(format!(
                    "{}: unknown dtype `{dt}` for column `{name}` (use int/float/string/bool)",
                    Code::E0533.as_str()
                ));
            }
        }
        let mut cols: Vec<Vec<Cell>> = Vec::with_capacity(ncols);
        let mut dtypes: Vec<ColDtype> = Vec::with_capacity(ncols);
        for (name, col) in header.iter().zip(&raw) {
            let declared = opts.dtypes.iter().rev().find(|(n, _)| n == name).map(|(_, d)| d.as_str());
            let cells: Vec<Cell> = match declared {
                Some(dt) => {
                    let mut v = Vec::with_capacity(col.len());
                    for (r, s) in col.iter().enumerate() {
                        if is_missing(s, &opts.na) {
                            v.push(Cell::Null);
                        } else if dt == "string" {
                            v.push(Cell::Str(s.clone()));
                        } else {
                            let c = cast_cell(&Cell::Str(s.clone()), dt).ok_or_else(|| {
                                format!(
                                    "{}: row {}: column `{name}` value `{s}` is not a valid {dt}",
                                    Code::E0563.as_str(),
                                    r + 2
                                )
                            })?;
                            v.push(c);
                        }
                    }
                    dtypes.push(ColDtype::from_name(dt).unwrap_or(ColDtype::Str));
                    v
                }
                None if opts.no_infer => {
                    dtypes.push(ColDtype::Str);
                    col.iter().map(|s| if is_missing(s, &opts.na) { Cell::Null } else { Cell::Str(s.clone()) }).collect()
                }
                None => {
                    let v = infer_column_na(col, &opts.na);
                    dtypes.push(ColDtype::from_cells(&v));
                    v
                }
            };
            cols.push(cells);
        }
        Ok(Frame::with_dtypes(header, cols, dtypes))
    }

    /// Esquema: pares `(nome, tipo)`, do dtype PERSISTIDO (não re-inferido do conteúdo).
    pub fn schema(&self) -> Vec<(String, String)> {
        self.names
            .iter()
            .zip(&self.dtypes)
            .map(|(n, d)| (n.clone(), d.as_str().to_string()))
            .collect()
    }

    /// Sub-frame só com as colunas pedidas (na ordem dada). CARREGA o dtype de cada coluna.
    pub fn select(&self, names: &[String]) -> Result<Frame, String> {
        let mut cols = Vec::with_capacity(names.len());
        let mut dtypes = Vec::with_capacity(names.len());
        for n in names {
            let i = self.col_idx(n)?;
            cols.push(self.cols[i].clone());
            dtypes.push(self.dtypes[i]);
        }
        Ok(Frame::with_dtypes(names.to_vec(), cols, dtypes))
    }

    /// Mantém as linhas onde `mask[r]` é verdadeiro.
    pub fn filter(&self, mask: &[bool]) -> Result<Frame, String> {
        if mask.len() != self.nrows() {
            return Err(format!("{}: mask length {} != row count {}", Code::E0562.as_str(),
                mask.len(),
                self.nrows()
            ));
        }
        let cols = self
            .cols
            .iter()
            .map(|c| c.iter().zip(mask).filter(|(_, &m)| m).map(|(v, _)| v.clone()).collect())
            .collect();
        // PRESERVA o esquema: um filtro que esvazia uma coluna Int/Float mantém o dtype.
        Ok(Frame::with_dtypes(self.names.clone(), cols, self.dtypes.clone()))
    }

    /// Primeiras `n` linhas. Preserva o esquema (dtype por coluna).
    pub fn head(&self, n: usize) -> Frame {
        let cols = self.cols.iter().map(|c| c.iter().take(n).cloned().collect()).collect();
        Frame::with_dtypes(self.names.clone(), cols, self.dtypes.clone())
    }

    /// Chave composta de uma linha sobre várias colunas (para group_by multi-chave).
    fn row_key(&self, key_idx: &[usize], r: usize) -> String {
        // Chave composta INJECTIVA: cada componente vem prefixado pelo seu
        // comprimento — sem isto, um Str com bytes 0x01 vindos de um CSV real
        // fazia colidir tuplos de chaves distintos (("p\x01sq","r") ≡ ("p","q\x01sr"))
        // e o group_by fundia grupos em silêncio.
        key_idx
            .iter()
            .map(|&ci| {
                let k = self.cols[ci][r].key();
                format!("{}|{k}", k.len())
            })
            .collect::<Vec<_>>()
            .join("\u{1}")
    }

    /// Recusa uma agregação numérica sobre uma coluna de texto ou de bool (dava `Null` em cada
    /// grupo). Decide pelo dtype e não pelas células: no `group_by_dist` o erro tem de aparecer
    /// na validação, igual em todos os ranks, antes de se trocarem linhas.
    fn check_agg(&self, col: &str, op: &str) -> Result<(), String> {
        match self.dtypes[self.col_idx(col)?] {
            d @ (ColDtype::Str | ColDtype::Bool) if op != "count" => Err(err(
                Code::E0531,
                format!("`{op}` needs a numeric column, but `{col}` is {}{CAST_HINT}", d.as_str()),
            )),
            _ => Ok(()),
        }
    }

    /// `group_by([keys], [(coluna, op)])` — split-apply-combine sobre uma ou mais
    /// colunas-chave. `op` ∈ {sum, mean, min, max, count}. Uma linha por grupo (ordem
    /// de 1ª aparição); colunas-chave + uma coluna por agregação (`op_coluna`).
    pub fn group_by(&self, keys: &[String], aggs: &[(String, String)]) -> Result<Frame, String> {
        if keys.is_empty() {
            return Err(err(Code::E0533, "group_by needs at least one key column"));
        }
        let key_idx: Vec<usize> = keys.iter().map(|k| self.col_idx(k)).collect::<Result<_, _>>()?;
        for (col, op) in aggs {
            self.col_idx(col)?;
            if !is_agg_op(op) {
                return Err(format!("{}: unknown aggregation `{op}` (use {AGG_OPS})", Code::E0533.as_str()));
            }
            self.check_agg(col, op)?;
        }
        let mut order: Vec<String> = Vec::new();
        let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
        for r in 0..self.nrows() {
            let k = self.row_key(&key_idx, r);
            groups.entry(k.clone()).or_insert_with(|| {
                order.push(k.clone());
                Vec::new()
            });
            groups.get_mut(&k).unwrap().push(r);
        }
        let mut out_names: Vec<String> = keys.to_vec();
        let mut out_cols: Vec<Vec<Cell>> = vec![Vec::new(); keys.len()];
        // dtypes de saída: chaves mantêm o SEU dtype; cada agregação tem o dtype da op.
        let mut out_dtypes: Vec<ColDtype> = key_idx.iter().map(|&i| self.dtypes[i]).collect();
        for (col, op) in aggs {
            out_names.push(format!("{op}_{col}"));
            out_cols.push(Vec::new());
            out_dtypes.push(agg_dtype(op));
        }
        for gk in &order {
            let rows = &groups[gk];
            for (ki, &ci) in key_idx.iter().enumerate() {
                out_cols[ki].push(self.cols[ci][rows[0]].clone());
            }
            for (i, (col, op)) in aggs.iter().enumerate() {
                let c = self.column(col)?;
                out_cols[keys.len() + i].push(aggregate(c, rows, op));
            }
        }
        Ok(Frame::with_dtypes(out_names, out_cols, out_dtypes))
    }

    /// Join em `on`. `how` ∈ {"inner", "left", "right", "outer"}. Linhas sem
    /// correspondência ficam com `Null` no lado em falta (não se perdem em left/right/
    /// outer). As colunas da direita (exceto `on`) são acrescentadas; conflitos `_r`.
    pub fn join(&self, other: &Frame, on: &str, how: &str) -> Result<Frame, String> {
        if !matches!(how, "inner" | "left" | "right" | "outer") {
            return Err(format!("{}: unknown join type `{how}` (use inner/left/right/outer)", Code::E0533.as_str()));
        }
        let lk = self.column(on)?;
        let rk = other.column(on)?;
        let r_on = other.col_idx(on)?;
        // Chaves `Null` NUNCA casam (semântica SQL: NULL = NULL é desconhecido) — nem
        // entram no índice nem sondam. Sem isto, k nulos à esquerda × k à direita
        // explodiam num produto cartesiano de linhas sem significado. As linhas com
        // chave nula seguem o destino de "sem correspondência": preservadas com `Null`
        // no outro lado em left/right/outer, omitidas em inner.
        let mut ridx: HashMap<String, Vec<usize>> = HashMap::new();
        for (r, cell) in rk.iter().enumerate() {
            if *cell != Cell::Null {
                ridx.entry(cell.key()).or_default().push(r);
            }
        }
        let r_extra: Vec<usize> = (0..other.ncols()).filter(|&c| c != r_on).collect();
        let mut names = self.names.clone();
        // dtypes: as colunas da esquerda mantêm o seu dtype; as extra da direita o delas
        // (linhas sem match introduzem `Null` nas células, mas o dtype persiste — um Int
        // com nulos de um outer join continua Int).
        let mut dtypes = self.dtypes.clone();
        for &c in &r_extra {
            dtypes.push(other.dtypes[c]);
            let base = &other.names[c];
            // Garante nome ÚNICO (conflito → `_r`, depois `_r2`, `_r3`, …) — nunca
            // duas colunas com o mesmo nome (que `col()` resolveria em silêncio à 1ª).
            let mut cand =
                if names.contains(base) { format!("{base}_r") } else { base.clone() };
            let mut k = 2;
            while names.contains(&cand) {
                cand = format!("{base}_r{k}");
                k += 1;
            }
            names.push(cand);
        }
        let mut cols: Vec<Vec<Cell>> = vec![Vec::new(); names.len()];
        let on_idx = self.col_idx(on)?;
        // Emite uma linha. `lr`=linha esquerda (ou None); `rr`=linha direita (ou None).
        // Pelo menos um é Some. A coluna-chave preenche-se a partir do lado presente.
        let emit = |lr: Option<usize>, rr: Option<usize>, cols: &mut Vec<Vec<Cell>>| {
            for (c, src) in self.cols.iter().enumerate() {
                let cell = match lr {
                    Some(lr) => src[lr].clone(),
                    // sem linha esquerda: a chave vem da direita; resto Null.
                    None if c == on_idx => rr.map(|rr| rk[rr].clone()).unwrap_or(Cell::Null),
                    None => Cell::Null,
                };
                cols[c].push(cell);
            }
            for (j, &c) in r_extra.iter().enumerate() {
                cols[self.ncols() + j]
                    .push(rr.map(|rr| other.cols[c][rr].clone()).unwrap_or(Cell::Null));
            }
        };
        let mut matched_r = vec![false; other.nrows()];
        for (lr, cell) in lk.iter().enumerate() {
            let hit = if *cell == Cell::Null { None } else { ridx.get(&cell.key()) };
            match hit {
                Some(rows) => {
                    for &rr in rows {
                        matched_r[rr] = true;
                        emit(Some(lr), Some(rr), &mut cols);
                    }
                }
                None if matches!(how, "left" | "outer") => emit(Some(lr), None, &mut cols),
                None => {}
            }
        }
        // right/outer: acrescenta as linhas da direita que não casaram.
        if matches!(how, "right" | "outer") {
            for (rr, &m) in matched_r.iter().enumerate() {
                if !m {
                    emit(None, Some(rr), &mut cols);
                }
            }
        }
        Ok(Frame::with_dtypes(names, cols, dtypes))
    }

    /// Devolve um novo Frame com a coluna `name` acrescentada (ou substituída se já
    /// existir). É como se anexa uma série derivada (`df.col("a").add(df.col("b"))`).
    pub fn with_column(&self, name: &str, col: Vec<Cell>) -> Result<Frame, String> {
        self.with_column_typed(name, col, None)
    }

    /// Como `with_column`, mas com uma DICA de dtype (ex.: vinda de `cast("float")`
    /// ou de `frame.col()`). A resolução do dtype persistido é:
    ///   1. a dica explícita (o utilizador declarou a intenção — `cast` carimba-a);
    ///   2. senão, se ESTÁ a substituir uma coluna existente e o conteúdo novo
    ///      infere `Null` (dados todos vazios), PRESERVA o dtype anterior — sem isto,
    ///      um `filter`-a-vazio seguido de `with_column` da MESMA coluna degradava-a
    ///      a Null e o `to_tensor` voltava a estreitar em silêncio (footgun reaberto);
    ///   3. senão, infere do conteúdo.
    pub fn with_column_typed(
        &self,
        name: &str,
        col: Vec<Cell>,
        dtype_hint: Option<ColDtype>,
    ) -> Result<Frame, String> {
        if self.nrows() != 0 && col.len() != self.nrows() {
            return Err(format!("{}: new column has {} rows, frame has {}", Code::E0562.as_str(),
                col.len(),
                self.nrows()
            ));
        }
        let inferred = ColDtype::from_cells(&col);
        let mut f = self.clone();
        match f.col_idx(name) {
            Ok(i) => {
                let dt = dtype_hint.unwrap_or_else(|| {
                    // substituição: conteúdo todo-Null preserva o dtype anterior.
                    if inferred == ColDtype::Null && f.dtypes[i] != ColDtype::Null {
                        f.dtypes[i]
                    } else {
                        inferred
                    }
                });
                f.cols[i] = col;
                f.dtypes[i] = dt;
            }
            Err(_) => {
                f.names.push(name.to_string());
                f.cols.push(col);
                f.dtypes.push(dtype_hint.unwrap_or(inferred));
            }
        }
        Ok(f)
    }

    /// O dtype PERSISTIDO de uma coluna (para a ponte carimbar o Column derivado).
    pub fn dtype_of(&self, name: &str) -> Option<ColDtype> {
        self.col_idx(name).ok().map(|i| self.dtypes[i])
    }

    /// Renomeia uma coluna.
    pub fn rename(&self, old: &str, new: &str) -> Result<Frame, String> {
        let i = self.col_idx(old)?;
        if old != new && self.names.iter().any(|n| n == new) {
            return Err(err(Code::E0534, format!("rename: the frame already has a column `{new}`")));
        }
        let mut f = self.clone();
        f.names[i] = new.to_string();
        Ok(f)
    }

    /// `pivot(index, columns, values, agg)` — long→wide. Uma linha por valor distinto
    /// de `index`, uma coluna por valor distinto de `columns`, célula = `agg` dos
    /// `values` que casam (op ∈ sum/mean/min/max/count). Pares ausentes → `Null`.
    pub fn pivot(&self, index: &str, columns: &str, values: &str, agg: &str) -> Result<Frame, String> {
        let ii = self.col_idx(index)?;
        let ci = self.col_idx(columns)?;
        let vcol = self.column(values)?;
        if !is_agg_op(agg) {
            return Err(format!("{}: unknown aggregation `{agg}` (use {AGG_OPS})", Code::E0533.as_str()));
        }
        self.check_agg(values, agg)?;
        let mut idx_order: Vec<String> = Vec::new();
        let mut col_order: Vec<String> = Vec::new();
        let mut idx_cell: HashMap<String, Cell> = HashMap::new();
        let mut col_cell: HashMap<String, Cell> = HashMap::new();
        let mut groups: HashMap<(String, String), Vec<usize>> = HashMap::new();
        for r in 0..self.nrows() {
            let ik = self.cols[ii][r].key();
            let ck = self.cols[ci][r].key();
            if idx_cell.insert(ik.clone(), self.cols[ii][r].clone()).is_none() {
                idx_order.push(ik.clone());
            }
            if col_cell.insert(ck.clone(), self.cols[ci][r].clone()).is_none() {
                col_order.push(ck.clone());
            }
            groups.entry((ik, ck)).or_default().push(r);
        }
        let mut names = vec![index.to_string()];
        for ck in &col_order {
            names.push(col_cell[ck].display());
        }
        // dtypes: a coluna-índice mantém o seu dtype; as colunas-valor têm o dtype da agregação.
        let mut dtypes = vec![self.dtypes[ii]];
        dtypes.extend(std::iter::repeat_n(agg_dtype(agg), col_order.len()));
        let mut cols: Vec<Vec<Cell>> = vec![Vec::new(); names.len()];
        for ik in &idx_order {
            cols[0].push(idx_cell[ik].clone());
            for (j, ck) in col_order.iter().enumerate() {
                let cell = match groups.get(&(ik.clone(), ck.clone())) {
                    Some(rows) => aggregate(vcol, rows, agg),
                    None => Cell::Null,
                };
                cols[j + 1].push(cell);
            }
        }
        Ok(Frame::with_dtypes(names, cols, dtypes))
    }

    /// Ordena as linhas por uma coluna (`desc` para descendente). Nulos vão para o fim.
    pub fn sort(&self, by: &str, desc: bool) -> Result<Frame, String> {
        let col = self.column(by)?;
        let mut order: Vec<usize> = (0..self.nrows()).collect();
        order.sort_by(|&a, &b| {
            use std::cmp::Ordering;
            // Nulos sempre no fim, independentemente de `desc`.
            match (&col[a], &col[b]) {
                (Cell::Null, Cell::Null) => Ordering::Equal,
                (Cell::Null, _) => Ordering::Greater,
                (_, Cell::Null) => Ordering::Less,
                _ => {
                    let o = cmp_cell(&col[a], &col[b]);
                    if desc {
                        o.reverse()
                    } else {
                        o
                    }
                }
            }
        });
        let cols = self.cols.iter().map(|c| order.iter().map(|&r| c[r].clone()).collect()).collect();
        // Reordenar linhas não muda o esquema.
        Ok(Frame::with_dtypes(self.names.clone(), cols, self.dtypes.clone()))
    }

    /// Substitui `Null` por `fill` em todas as colunas com nulos (ver [`col_fillna`]). Uma coluna com
    /// nulos de outro tipo é um erro: preenchê-la deixava texto numa coluna que o esquema diz `int`.
    pub fn fillna(&self, fill: &Cell) -> Result<Frame, String> {
        let mut f = self.clone();
        for ((name, col), dt) in f.names.iter().zip(&mut f.cols).zip(&mut f.dtypes) {
            if col.contains(&Cell::Null) {
                (*col, *dt) = col_fillna(col, *dt, fill).map_err(|e| {
                    err(Code::E0531, format!("fillna: column `{name}` {e}\n  hint: fill one column at a time: df.with_column(\"{name}\", df.col(\"{name}\").fillna(…))"))
                })?;
            }
        }
        Ok(f)
    }

    /// Remove as linhas que tenham algum `Null`. Preserva o esquema.
    pub fn dropna(&self) -> Frame {
        let keep: Vec<bool> =
            (0..self.nrows()).map(|r| self.cols.iter().all(|c| c[r] != Cell::Null)).collect();
        let cols = self
            .cols
            .iter()
            .map(|c| c.iter().zip(&keep).filter(|(_, &k)| k).map(|(v, _)| v.clone()).collect())
            .collect();
        Frame::with_dtypes(self.names.clone(), cols, self.dtypes.clone())
    }

    /// Serializa para CSV (cabeçalho + linhas), reutilizando `csv::write`. `Null` →
    /// campo vazio. Fecha o lado de exportação quando não há Parquet.
    pub fn to_csv(&self) -> String {
        let mut rows: Vec<Vec<String>> = Vec::with_capacity(self.nrows() + 1);
        rows.push(self.names.clone());
        for r in 0..self.nrows() {
            rows.push(
                self.cols
                    .iter()
                    .map(|c| match &c[r] {
                        Cell::Null => String::new(),
                        other => other.display(),
                    })
                    .collect(),
            );
        }
        crate::csv::write(&rows)
    }

    /// Representação JSON: array de objectos-linha (`nome → valor`), reutilizando
    /// `json::to_string`. Tipos preservados (Int/Float/Bool/Str/Null).
    pub fn to_json(&self) -> String {
        let rows: Vec<Json> = (0..self.nrows())
            .map(|r| {
                Json::Object(
                    self.names
                        .iter()
                        .enumerate()
                        .map(|(c, name)| (name.clone(), cell_to_json(&self.cols[c][r])))
                        .collect(),
                )
            })
            .collect();
        crate::json::to_string(&Json::Array(rows))
    }
}

/// Converte uma `Cell` para o `Json` correspondente (preserva o tipo).
fn cell_to_json(c: &Cell) -> Json {
    match c {
        Cell::Null => Json::Null,
        Cell::Int(i) => Json::Int(*i),
        Cell::Float(f) => Json::Num(*f),
        Cell::Str(s) => Json::Str(s.clone()),
        Cell::Bool(b) => Json::Bool(*b),
    }
}

/// Ordem total entre células (numérico entre si, string entre si; `Null` por último).
fn cmp_cell(a: &Cell, b: &Cell) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (Cell::Null, Cell::Null) => Ordering::Equal,
        (Cell::Null, _) => Ordering::Greater, // nulos no fim
        (_, Cell::Null) => Ordering::Less,
        _ => match (a.as_f64(), b.as_f64()) {
            // ordem TOTAL: NaN depois dos números (antes de Null), como o pandas;
            // `partial_cmp→Equal` tornava o sort inconsistente.
            (Some(x), Some(y)) => match (x.is_nan(), y.is_nan()) {
                (false, false) => x.total_cmp(&y),
                (a, b) => a.cmp(&b),
            },
            _ => match (a, b) {
                (Cell::Str(x), Cell::Str(y)) => x.cmp(y),
                _ => Ordering::Equal,
            },
        },
    }
}

const CAST_HINT: &str = "\n  hint: convert it first with .cast(\"float\")";

/// O erro de uma célula com o tipo errado para `what`, com a linha e o valor.
fn bad_cell(what: &str, needs: &str, r: usize, c: &Cell, hint: &str) -> String {
    err(Code::E0531, format!("{what} needs {needs}, but row {r} is {} `{}`{hint}", kind(c), c.display()))
}

/// O nome do tipo de uma célula, como no `schema()`.
fn kind(c: &Cell) -> &'static str {
    ColDtype::from_cells(std::slice::from_ref(c)).as_str()
}

/// O número de uma célula; `None` se for `Null`. Texto e bool são um erro, e não um `Null`.
fn num(what: &str, r: usize, c: &Cell) -> Result<Option<f64>, String> {
    match c {
        Cell::Null => Ok(None),
        _ => c.as_f64().map(Some).ok_or_else(|| bad_cell(what, "numbers", r, c, CAST_HINT)),
    }
}

/// O segundo operando de uma operação sobre uma coluna.
#[derive(Clone, Copy)]
pub enum Rhs<'a> {
    Col(&'a [Cell]),
    Scalar(&'a Cell),
}

/// Aplica `f(linha, a, b)` a cada par de células. Comprimentos diferentes → E0562.
fn zip_with(a: &[Cell], b: Rhs, f: impl Fn(usize, &Cell, &Cell) -> Result<Cell, String>) -> Result<Vec<Cell>, String> {
    match b {
        Rhs::Col(b) => {
            len_check(a, b)?;
            a.iter().zip(b).enumerate().map(|(r, (x, y))| f(r, x, y)).collect()
        }
        Rhs::Scalar(y) => a.iter().enumerate().map(|(r, x)| f(r, x, y)).collect(),
    }
}

/// Aritmética elemento-a-elemento. `Null` propaga; texto ou bool → E0531.
pub fn col_arith(a: &[Cell], what: &str, b: Rhs, f: impl Fn(f64, f64) -> f64) -> Result<Vec<Cell>, String> {
    zip_with(a, b, |r, x, y| {
        Ok(match (num(what, r, x)?, num(what, r, y)?) {
            (Some(p), Some(q)) => Cell::Float(f(p, q)),
            _ => Cell::Null,
        })
    })
}

/// Comparação elemento-a-elemento, `op` ∈ gt/lt/ge/le/eq/ne: a MESMA para `Column` e `Lazy`.
/// Números comparam-se entre si (`20 == 20.0`) e o resto só com o mesmo tipo. `Null` propaga: não se
/// sabe se um valor em falta é maior do que 5. Por isso o negado de um filtro também não o traz.
/// Comparar com o próprio `nil` daria tudo nulo, e é um erro que aponta para `isnull()`.
pub fn col_cmp(a: &[Cell], op: &str, b: Rhs) -> Result<Vec<Cell>, String> {
    use std::cmp::Ordering::{self, *};
    let test: fn(Option<Ordering>) -> bool = match op {
        "eq" => |o| o == Some(Equal),
        "ne" => |o| o != Some(Equal),
        "gt" => |o| o == Some(Greater),
        "lt" => |o| o == Some(Less),
        "ge" => |o| matches!(o, Some(Greater | Equal)),
        "le" => |o| matches!(o, Some(Less | Equal)),
        _ => return Err(err(Code::E0534, format!("unknown comparison `{op}` (use gt/lt/ge/le/eq/ne)"))),
    };
    if matches!(b, Rhs::Scalar(Cell::Null)) {
        return Err(err(Code::E0531, format!("{op}: comparing with nil is never true\n  hint: use .isnull() or .notnull()")));
    }
    zip_with(a, b, |r, x, y| {
        let ord = match (x, y) {
            (Cell::Null, _) | (_, Cell::Null) => return Ok(Cell::Null),
            (Cell::Str(p), Cell::Str(q)) => Some(p.cmp(q)),
            (Cell::Bool(p), Cell::Bool(q)) if matches!(op, "eq" | "ne") => Some(p.cmp(q)),
            _ => match (x.as_f64(), y.as_f64()) {
                (Some(p), Some(q)) => p.partial_cmp(&q), // NaN: `None`, como no IEEE-754
                _ => {
                    return Err(err(
                        Code::E0531,
                        format!(
                            "{op}: row {r} compares {} `{}` with {} `{}`\n  hint: convert the column first with .cast(…)",
                            kind(x), x.display(), kind(y), y.display()
                        ),
                    ))
                }
            },
        };
        Ok(Cell::Bool(test(ord)))
    })
}

/// A máscara de um `filter`: fica a linha `true`; `false` e `Null` saem. Outro tipo → E0531.
pub fn col_mask(col: &[Cell]) -> Result<Vec<bool>, String> {
    col.iter().enumerate().map(|(r, c)| Ok(cell_bool("filter", r, c)? == Some(true))).collect()
}

/// Preenche os `Null` de uma coluna, e diz o dtype que ela passa a ter. O tipo tem de ser o da
/// coluna; um `float` numa coluna `int` promove-a. O erro não traz código nem nome: é de quem chama.
pub fn col_fillna(col: &[Cell], dt: ColDtype, fill: &Cell) -> Result<(Vec<Cell>, ColDtype), String> {
    let to = ColDtype::from_cells(std::slice::from_ref(fill));
    let dt = match (dt, to) {
        (_, ColDtype::Null) => return Err("cannot be filled with nil".into()),
        (a, b) if a == b => a,
        (ColDtype::Null, b) => b,
        (ColDtype::Int, ColDtype::Float) | (ColDtype::Float, ColDtype::Int) => ColDtype::Float,
        (a, b) => return Err(format!("is {}, and cannot be filled with {} `{}`", a.as_str(), b.as_str(), fill.display())),
    };
    let out = col.iter().map(|c| if *c == Cell::Null { fill } else { c }.clone());
    Ok((coerce_column(out.collect()), dt))
}

// ── Column API (lógica pura de células; a ponte em modules.rs só marshala) ──────

/// O bool de uma célula; `None` se for `Null` (o «desconhecido» da lógica de Kleene). Outro tipo → E0531.
fn cell_bool(what: &str, r: usize, c: &Cell) -> Result<Option<bool>, String> {
    match c {
        Cell::Null => Ok(None),
        Cell::Bool(b) => Ok(Some(*b)),
        _ => Err(bad_cell(what, "booleans", r, c, "\n  hint: build the mask with a comparison, like .gt(0)")),
    }
}

/// Erro E0562 de comprimento (o MESMO estilo do caminho aritmético da ponte).
fn len_check(a: &[Cell], b: &[Cell]) -> Result<(), String> {
    if a.len() != b.len() {
        return Err(format!(
            "{}: column length mismatch: {} vs {}",
            Code::E0562.as_str(),
            a.len(),
            b.len()
        ));
    }
    Ok(())
}

/// AND elemento-a-elemento com semântica de KLEENE (lógica de 3 valores): `Null` é
/// "desconhecido" — `Null AND false = false` (o resultado não depende do desconhecido),
/// `Null AND true = Null`. Célula não-Bool → E0531.
pub fn col_and(a: &[Cell], b: &[Cell]) -> Result<Vec<Cell>, String> {
    zip_with(a, Rhs::Col(b), |r, x, y| {
        Ok(match (cell_bool("and", r, x)?, cell_bool("and", r, y)?) {
            (Some(false), _) | (_, Some(false)) => Cell::Bool(false),
            (Some(true), Some(true)) => Cell::Bool(true),
            _ => Cell::Null,
        })
    })
}

/// OR elemento-a-elemento com semântica de Kleene: `Null OR true = true`,
/// `Null OR false = Null`. Célula não-Bool → E0531.
pub fn col_or(a: &[Cell], b: &[Cell]) -> Result<Vec<Cell>, String> {
    zip_with(a, Rhs::Col(b), |r, x, y| {
        Ok(match (cell_bool("or", r, x)?, cell_bool("or", r, y)?) {
            (Some(true), _) | (_, Some(true)) => Cell::Bool(true),
            (Some(false), Some(false)) => Cell::Bool(false),
            _ => Cell::Null,
        })
    })
}

/// NOT elemento-a-elemento (Kleene): `!Null = Null`; não-Bool → E0531.
pub fn col_not(a: &[Cell]) -> Result<Vec<Cell>, String> {
    a.iter().enumerate().map(|(r, x)| Ok(cell_bool("not", r, x)?.map_or(Cell::Null, |b| Cell::Bool(!b)))).collect()
}

/// `isnull()` — TOTAL: toda a célula produz um Bool (nunca `Null`), por isso a máscara
/// resultante nunca precisa de tratamento de nulos.
pub fn col_isnull(a: &[Cell]) -> Vec<Cell> {
    a.iter().map(|c| Cell::Bool(*c == Cell::Null)).collect()
}

/// `notnull()` — o complemento total de `isnull()`.
pub fn col_notnull(a: &[Cell]) -> Vec<Cell> {
    a.iter().map(|c| Cell::Bool(*c != Cell::Null)).collect()
}

/// Converte UMA célula para `dtype` ("int"/"float"/"string"/"bool"). `None` =
/// inconvertível (→ `Null` em modo leniente; erro em modo estrito). `Null` converte
/// sempre para `Null`. Regras:
///   - int: float só se INTEGRAL e dentro do alcance de i64 (senão inconvertível —
///     inclui overflow); string via parse; bool → 0/1.
///   - float: int/bool promovem; string via parse.
///   - string: `display()` da célula.
///   - bool: string aceita true/false/yes/no/1/0 (case-insensitive); 0/1 numéricos.
pub fn cast_cell(c: &Cell, dtype: &str) -> Option<Cell> {
    match (c, dtype) {
        (Cell::Null, _) => Some(Cell::Null),
        (Cell::Int(i), "int") => Some(Cell::Int(*i)),
        (Cell::Float(f), "int") => {
            if f.is_finite() && f.fract() == 0.0 && *f >= i64::MIN as f64 && *f < i64::MAX as f64 {
                Some(Cell::Int(*f as i64))
            } else {
                None // não-integral, não-finito ou fora do alcance de i64
            }
        }
        (Cell::Str(s), "int") => s.trim().parse::<i64>().ok().map(Cell::Int),
        (Cell::Bool(b), "int") => Some(Cell::Int(*b as i64)),
        (Cell::Int(i), "float") => Some(Cell::Float(*i as f64)),
        (Cell::Float(f), "float") => Some(Cell::Float(*f)),
        (Cell::Str(s), "float") => s.trim().parse::<f64>().ok().map(Cell::Float),
        (Cell::Bool(b), "float") => Some(Cell::Float(if *b { 1.0 } else { 0.0 })),
        (_, "string") => Some(Cell::Str(c.display())),
        (Cell::Bool(b), "bool") => Some(Cell::Bool(*b)),
        (Cell::Str(s), "bool") => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "1" => Some(Cell::Bool(true)),
            "false" | "no" | "0" => Some(Cell::Bool(false)),
            _ => None,
        },
        (Cell::Int(0), "bool") => Some(Cell::Bool(false)),
        (Cell::Int(1), "bool") => Some(Cell::Bool(true)),
        (Cell::Float(f), "bool") if *f == 0.0 => Some(Cell::Bool(false)),
        (Cell::Float(f), "bool") if *f == 1.0 => Some(Cell::Bool(true)),
        _ => None,
    }
}

/// `cast(dtype[, strict])` sobre a coluna inteira. Estrito (o default de `Column.cast`): a
/// PRIMEIRA célula não-nula inconvertível é E0563 com a linha e o texto ofensivo. Com
/// `strict: false`, essa célula passa a `Null`. Dtype desconhecido → E0533.
pub fn col_cast(col: &[Cell], dtype: &str, strict: bool) -> Result<Vec<Cell>, String> {
    if !matches!(dtype, "int" | "float" | "string" | "bool") {
        return Err(format!(
            "{}: cast: unknown dtype `{dtype}` (use int/float/string/bool)",
            Code::E0533.as_str()
        ));
    }
    let mut out = Vec::with_capacity(col.len());
    for (r, c) in col.iter().enumerate() {
        match cast_cell(c, dtype) {
            Some(cell) => out.push(cell),
            None if strict => {
                return Err(format!(
                    "{}: cast(\"{dtype}\"): row {r} cannot be cast: `{}`\n  hint: use strict: false to turn such values into null",
                    Code::E0563.as_str(),
                    c.display()
                ))
            }
            None => out.push(Cell::Null),
        }
    }
    Ok(out)
}

/// Aplica `f` a cada célula `Str`; `Null` propaga e outro tipo → E0531.
fn map_str(col: &[Cell], what: &str, f: impl Fn(&str) -> Cell) -> Result<Vec<Cell>, String> {
    col.iter()
        .enumerate()
        .map(|(r, c)| match c {
            Cell::Str(s) => Ok(f(s)),
            Cell::Null => Ok(Cell::Null),
            _ => Err(bad_cell(what, "strings", r, c, "\n  hint: convert it first with .cast(\"string\")")),
        })
        .collect()
}

/// `str_contains(sub)` → Column de Bool (`Null` propaga).
pub fn col_str_contains(col: &[Cell], sub: &str) -> Result<Vec<Cell>, String> {
    map_str(col, "str_contains", |s| Cell::Bool(s.contains(sub)))
}

/// `str_lower()` — minúsculas (Unicode-aware).
pub fn col_str_lower(col: &[Cell]) -> Result<Vec<Cell>, String> {
    map_str(col, "str_lower", |s| Cell::Str(s.to_lowercase()))
}

/// `str_upper()` — maiúsculas (Unicode-aware).
pub fn col_str_upper(col: &[Cell]) -> Result<Vec<Cell>, String> {
    map_str(col, "str_upper", |s| Cell::Str(s.to_uppercase()))
}

/// `str_strip()` — remove whitespace nas pontas.
pub fn col_str_strip(col: &[Cell]) -> Result<Vec<Cell>, String> {
    map_str(col, "str_strip", |s| Cell::Str(s.trim().to_string()))
}

/// `str_replace(from, to)` — substituição LITERAL de todas as ocorrências (não regex).
pub fn col_str_replace(col: &[Cell], from: &str, to: &str) -> Result<Vec<Cell>, String> {
    map_str(col, "str_replace", |s| Cell::Str(s.replace(from, to)))
}

/// `str_split_get(sep, i)` — parte por `sep` e devolve a parte `i` (índice além das
/// partes → `Null`). Separador vazio → E0534 (não há partição bem definida).
pub fn col_str_split_get(col: &[Cell], sep: &str, i: usize) -> Result<Vec<Cell>, String> {
    if sep.is_empty() {
        return Err(err(Code::E0534, "str_split_get: separator must not be empty"));
    }
    map_str(col, "str_split_get", |s| {
        s.split(sep).nth(i).map(|p| Cell::Str(p.to_string())).unwrap_or(Cell::Null)
    })
}

/// Extrai as células numéricas não-nulas como `f64` — o MESMO filtro `as_f64` de
/// `aggregate` (skip-Null coerente entre stats de coluna e group_by/pivot).
pub fn col_numeric(col: &[Cell]) -> Vec<f64> {
    // NaN conta como "em falta" no Frame (skipna do pandas), como o Null — o módulo
    // `stats` sobre listas, esse, propaga NaN (como o numpy).
    col.iter().filter_map(Cell::as_f64).filter(|x| !x.is_nan()).collect()
}

/// Garante que `what` só vê números e nulos: uma coluna de texto dava `nil`, como uma vazia.
pub fn check_numeric(col: &[Cell], what: &str) -> Result<(), String> {
    col.iter().enumerate().try_for_each(|(r, c)| num(what, r, c).map(drop))
}

/// Mediana skip-Null (kernel de `stats`). `None` = zero células numéricas.
pub fn col_median(col: &[Cell]) -> Option<f64> {
    crate::stats::median(&col_numeric(col))
}

/// Desvio-padrão skip-Null (`sample = true` → ÷N-1, o default; `None` se sem pontos
/// suficientes).
pub fn col_std(col: &[Cell], sample: bool) -> Option<f64> {
    crate::stats::std(&col_numeric(col), sample)
}

/// Variância skip-Null (`sample = true` → ÷N-1, o default).
pub fn col_var(col: &[Cell], sample: bool) -> Option<f64> {
    crate::stats::variance(&col_numeric(col), sample)
}

/// Quantil skip-Null (interpolação linear R-7 de `stats`). `q` fora de [0,1] → E0534;
/// `Ok(None)` = zero células numéricas.
pub fn col_quantile(col: &[Cell], q: f64) -> Result<Option<f64>, String> {
    check_numeric(col, "quantile")?;
    if !(0.0..=1.0).contains(&q) {
        return Err(err(Code::E0534, format!("quantile: q must be in [0, 1], got {q}")));
    }
    Ok(crate::stats::quantile(&col_numeric(col), q))
}

/// O lado direito de uma expressão `with_column` lazy: outra coluna (por nome) ou um
/// escalar. Diferido (resolvido em `collect` contra o frame intermédio).
#[derive(Clone)]
pub enum WcArg {
    Col(String),
    Scalar(Cell),
}

/// Uma operação adiada de um `Lazy` (frontend lazy estilo Polars). `Filter` e
/// `WithColumn` guardam uma **expressão por nome de coluna** (não dados pré-calculados),
/// para serem avaliados em `collect` contra o frame INTERMÉDIO — correto mesmo depois de
/// `sort`/`head`/`group_by` (ao contrário de uma máscara/coluna capturada da origem).
#[derive(Clone)]
pub enum LazyOp {
    Select(Vec<String>),
    /// `coluna op valor` (op ∈ gt/lt/ge/le/eq/ne) → predicado adiado.
    Filter { col: String, op: String, val: Cell },
    GroupBy(Vec<String>, Vec<(String, String)>),
    Sort(String, bool),
    Head(usize),
    Dropna,
    Fillna(Cell),
    Rename(String, String),
    /// `nome = esquerda op direita` (op ∈ +/-/*//) → coluna derivada adiada.
    WithColumn { name: String, left: String, op: String, right: WcArg },
}

/// Coluna derivada `esquerda op direita` (as regras de [`col_arith`]).
fn derive(f: &Frame, left: &str, op: &str, right: &WcArg) -> Result<Vec<Cell>, String> {
    let lc = f.column(left)?;
    let opf: fn(f64, f64) -> f64 = match op {
        "+" => |a, b| a + b,
        "-" => |a, b| a - b,
        "*" => |a, b| a * b,
        "/" => |a, b| a / b,
        _ => return Err(format!("E0533: unknown with_column op `{op}` (use + - * /)")),
    };
    let right = match right {
        WcArg::Col(r) => Rhs::Col(f.column(r)?),
        WcArg::Scalar(s) => Rhs::Scalar(s),
    };
    col_arith(lc, op, right, opf)
}

/// Frame **lazy**: acumula transformações e só as executa em `collect()`. A fonte é
/// partilhada por `Rc` (encadear não copia o frame), e `filter`/`with_column` são
/// expressões adiadas resolvidas contra o intermédio — composição correta.
#[derive(Clone)]
pub struct Lazy {
    pub frame: std::rc::Rc<Frame>,
    pub ops: Vec<LazyOp>,
}

impl Lazy {
    /// Cria um `Lazy` a partir de um frame (a fonte passa a ser partilhada por `Rc`).
    pub fn new(frame: Frame) -> Lazy {
        Lazy { frame: std::rc::Rc::new(frame), ops: Vec::new() }
    }

    /// Acrescenta uma operação (devolve um novo `Lazy` — encadeável; só bumpa o `Rc`).
    pub fn with(&self, op: LazyOp) -> Lazy {
        let mut ops = self.ops.clone();
        ops.push(op);
        Lazy { frame: std::rc::Rc::clone(&self.frame), ops }
    }

    /// Materializa: aplica as operações por ordem. `filter`/`with_column` avaliam a sua
    /// expressão contra o frame INTERMÉDIO (não a origem) — correto após sort/head/etc.
    pub fn collect(&self) -> Result<Frame, String> {
        let mut f = (*self.frame).clone();
        for op in &self.ops {
            f = match op {
                LazyOp::Select(c) => f.select(c)?,
                LazyOp::Filter { col, op, val } => {
                    let mask = col_cmp(f.column(col)?, op, Rhs::Scalar(val))?;
                    f.filter(&col_mask(&mask)?)?
                }
                LazyOp::GroupBy(k, a) => f.group_by(k, a)?,
                LazyOp::Sort(b, d) => f.sort(b, *d)?,
                LazyOp::Head(n) => f.head(*n),
                LazyOp::Dropna => f.dropna(),
                LazyOp::Fillna(c) => f.fillna(c)?,
                LazyOp::Rename(o, n) => f.rename(o, n)?,
                LazyOp::WithColumn { name, left, op, right } => {
                    let col = derive(&f, left, op, right)?;
                    f.with_column(name, col)?
                }
            };
        }
        Ok(f)
    }
}

/// A lista canónica de agregações (para mensagens de erro consistentes).
const AGG_OPS: &str = "sum/mean/min/max/count/median/std/var";

/// `op` é uma agregação válida? (`std`/`var` são AMOSTRAIS, ÷N-1 — o mesmo default de
/// `Column::std`/`Column::var`.)
fn is_agg_op(op: &str) -> bool {
    matches!(op, "sum" | "mean" | "min" | "max" | "count" | "median" | "std" | "var")
}

/// Dtype PERSISTIDO da coluna produzida por uma agregação — COERENTE com as células que
/// `aggregate` emite: `count` conta linhas (`Int`); todas as outras devolvem `Cell::Float`
/// (`sum`/`min`/`max`/`mean`/`median`/`std`/`var`), por isso o dtype é `Float`. (O kernel não
/// preserva `Int` em `sum`/`min`/`max` — mudá-lo estreitaria a coerência célula↔dtype e
/// alteraria resultados já fixados; o dtype segue a realidade das células.) `op` inválida
/// nunca chega aqui (validada a montante) → cai em `Float`.
fn agg_dtype(op: &str) -> ColDtype {
    match op {
        "count" => ColDtype::Int,
        _ => ColDtype::Float,
    }
}

/// Agrega as linhas `rows` de uma coluna segundo `op`. Nulos são SEMPRE saltados
/// (skip-Null); grupo sem células numéricas → `Null` (e `std`/`var` amostrais com < 2
/// pontos → `Null`, não NaN).
fn aggregate(col: &[Cell], rows: &[usize], op: &str) -> Cell {
    if op == "count" {
        return Cell::Int(rows.iter().filter(|&&r| col[r] != Cell::Null).count() as i64);
    }
    let nums: Vec<f64> = rows.iter().filter_map(|&r| col[r].as_f64()).filter(|x| !x.is_nan()).collect();
    if nums.is_empty() {
        return Cell::Null;
    }
    let v = match op {
        "sum" => nums.iter().sum(),
        "mean" => nums.iter().sum::<f64>() / nums.len() as f64,
        "min" => nums.iter().copied().fold(f64::INFINITY, f64::min),
        "max" => nums.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        "median" => match crate::stats::median(&nums) {
            Some(v) => v,
            None => return Cell::Null,
        },
        "std" => match crate::stats::std(&nums, true) {
            Some(v) => v,
            None => return Cell::Null,
        },
        "var" => match crate::stats::variance(&nums, true) {
            Some(v) => v,
            None => return Cell::Null,
        },
        _ => return Cell::Null,
    };
    Cell::Float(v)
}

/// Agrega uma coluna inteira (para `frame.sum("col")` etc.).
pub fn agg_column(col: &[Cell], op: &str) -> Result<Cell, String> {
    let all: Vec<usize> = (0..col.len()).collect();
    if is_agg_op(op) {
        if op != "count" {
            check_numeric(col, op)?;
        }
        Ok(aggregate(col, &all, op))
    } else {
        Err(format!("{}: unknown aggregation `{op}` (use {AGG_OPS})", Code::E0533.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_column_preserva_dtype_ao_substituir_coluna_toda_null() {
        // filter-a-vazio + with_column da MESMA coluna: o conteúdo infere Null,
        // mas o dtype persistido (Float) tem de sobreviver — senão o to_tensor
        // voltava a estreitar em silêncio (footgun reaberto, ronda 4 McKinney).
        let f = Frame::from_cols(vec![
            ("a".into(), vec![Cell::Int(1), Cell::Int(2)]),
            ("b".into(), vec![Cell::Float(1.5), Cell::Float(2.5)]),
        ]).unwrap();
        let vazio = f.filter(&[false, false]).unwrap();
        assert_eq!(vazio.dtype_of("b"), Some(ColDtype::Float));
        let colb = vazio.column("b").unwrap().clone();
        let f2 = vazio.with_column("b", colb).unwrap();
        assert_eq!(f2.dtype_of("b"), Some(ColDtype::Float), "dtype tem de sobreviver ao re-attach");
        // to_tensor auto selecciona b (Float) → largura estável [0, 2].
        assert_eq!(f2.to_tensor(&[]).unwrap().shape, vec![0, 2]);
    }

    #[test]
    fn with_column_typed_carimba_o_dtype_da_dica() {
        // cast("float") sobre dados todos-Null → dica Float carimbada, mesmo com
        // conteúdo Null (a coluna participa no to_tensor e erra em vez de sumir).
        let f = Frame::from_cols(vec![("x".into(), vec![Cell::Str("n/a".into())])]).unwrap();
        let casted = col_cast(f.column("x").unwrap(), "float", false).unwrap();
        let f2 = f.with_column_typed("x", casted, Some(ColDtype::Float)).unwrap();
        assert_eq!(f2.dtype_of("x"), Some(ColDtype::Float));
    }

    #[test]
    fn group_by_multichave_nao_colide_com_bytes_de_controlo() {
        // ("p\u{1}sq", "r") e ("p", "q\u{1}sr") têm de ser grupos DISTINTOS —
        // sem o length-prefix, as chaves compostas colidiam e o group_by fundia
        // grupos em silêncio (dados hostis/binários entram por read_csv).
        let f = Frame::from_cols(vec![
            ("a".into(), vec![Cell::Str("p\u{1}sq".into()), Cell::Str("p".into())]),
            ("b".into(), vec![Cell::Str("r".into()), Cell::Str("q\u{1}sr".into())]),
            ("v".into(), vec![Cell::Int(5), Cell::Int(6)]),
        ]).unwrap();
        let g = f.group_by(&["a".into(), "b".into()], &[("v".into(), "sum".into())]).unwrap();
        assert_eq!(g.nrows(), 2, "grupos distintos não podem fundir: {g:?}");
    }

    #[test]
    fn to_tensor_e_from_tensor_round_trip() {
        // df numérico → Tensor [n, c] row-major → df de volta.
        let f = Frame::new(
            vec!["a".into(), "b".into(), "name".into()],
            vec![
                vec![Cell::Int(1), Cell::Int(3)],
                vec![Cell::Float(2.0), Cell::Float(4.0)],
                vec![Cell::Str("x".into()), Cell::Str("y".into())],
            ],
        );
        let t = f.to_tensor(&["a".into(), "b".into()]).unwrap();
        assert_eq!(t.shape, vec![2, 2]);
        assert_eq!(t.data, vec![1.0, 2.0, 3.0, 4.0]); // row-major
        // colunas vazias → todas as numéricas (a, b), exclui a string.
        let t2 = f.to_tensor(&[]).unwrap();
        assert_eq!(t2.shape, vec![2, 2]);
        // coluna não-numérica → erro claro (sem buracos numa matriz densa).
        assert!(f.to_tensor(&["name".into()]).is_err());
        // round-trip de volta.
        let g = Frame::from_tensor(&t, &["a".into(), "b".into()]).unwrap();
        assert_eq!(g.names, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(g.cols[0], vec![Cell::Float(1.0), Cell::Float(3.0)]);
    }

    fn frame() -> Frame {
        // categoria,preco
        let rows = vec![
            vec!["cat".to_string(), "preco".to_string()],
            vec!["a".to_string(), "10".to_string()],
            vec!["b".to_string(), "20".to_string()],
            vec!["a".to_string(), "30".to_string()],
            vec!["b".to_string(), "".to_string()], // nulo
        ];
        Frame::from_csv_rows(rows).unwrap()
    }

    #[test]
    fn inferencia_e_nulos() {
        let f = frame();
        assert_eq!(f.nrows(), 4);
        assert_eq!(f.schema(), vec![("cat".into(), "string".into()), ("preco".into(), "int".into())]);
        assert_eq!(f.column("preco").unwrap()[3], Cell::Null);
    }

    #[test]
    fn group_by_mean() {
        let f = frame();
        let g = f.group_by(&["cat".into()], &[("preco".into(), "mean".into())]).unwrap();
        // a: (10+30)/2 = 20 ; b: 20 (o nulo é ignorado)
        assert_eq!(g.names, vec!["cat".to_string(), "mean_preco".to_string()]);
        assert_eq!(g.column("cat").unwrap()[0], Cell::Str("a".into()));
        assert_eq!(g.column("mean_preco").unwrap()[0], Cell::Float(20.0));
        assert_eq!(g.column("mean_preco").unwrap()[1], Cell::Float(20.0));
    }

    #[test]
    fn filter_e_select() {
        let f = frame();
        let mask: Vec<bool> = f.column("cat").unwrap().iter().map(|c| *c == Cell::Str("a".into())).collect();
        let only_a = f.filter(&mask).unwrap();
        assert_eq!(only_a.nrows(), 2);
        let sel = f.select(&["preco".to_string()]).unwrap();
        assert_eq!(sel.ncols(), 1);
    }

    #[test]
    fn join_inner() {
        let left = frame();
        let right = Frame::from_csv_rows(vec![
            vec!["cat".to_string(), "regiao".to_string()],
            vec!["a".to_string(), "norte".to_string()],
            vec!["b".to_string(), "sul".to_string()],
        ])
        .unwrap();
        let j = left.join(&right, "cat", "inner").unwrap();
        assert_eq!(j.nrows(), 4); // cada linha esquerda casa 1 direita
        assert!(j.names.contains(&"regiao".to_string()));
    }

    #[test]
    fn agg_count_ignora_nulos() {
        let f = frame();
        assert_eq!(agg_column(f.column("preco").unwrap(), "count").unwrap(), Cell::Int(3));
    }

    #[test]
    fn left_join_preserva_linhas_sem_match() {
        let left = frame(); // cats: a,b,a,b
        let right = Frame::from_csv_rows(vec![
            vec!["cat".to_string(), "regiao".to_string()],
            vec!["a".to_string(), "norte".to_string()],
        ])
        .unwrap();
        let j = left.join(&right, "cat", "left").unwrap();
        assert_eq!(j.nrows(), 4); // nenhuma linha esquerda se perde
        // as linhas 'b' ficam com regiao = Null
        let reg = j.column("regiao").unwrap();
        assert_eq!(reg[1], Cell::Null);
    }

    #[test]
    fn group_by_multi_chave() {
        let f = Frame::from_csv_rows(vec![
            vec!["a".to_string(), "b".to_string(), "v".to_string()],
            vec!["x".to_string(), "p".to_string(), "1".to_string()],
            vec!["x".to_string(), "p".to_string(), "3".to_string()],
            vec!["x".to_string(), "q".to_string(), "10".to_string()],
        ])
        .unwrap();
        let g = f.group_by(&["a".into(), "b".into()], &[("v".into(), "sum".into())]).unwrap();
        assert_eq!(g.nrows(), 2); // (x,p) e (x,q)
        assert_eq!(g.column("sum_v").unwrap()[0], Cell::Float(4.0));
    }

    #[test]
    fn with_column_rename_e_outer_join() {
        let f = frame();
        let derived: Vec<Cell> = f.column("preco").unwrap().clone();
        let f2 = f.with_column("preco2", derived).unwrap().rename("cat", "categoria").unwrap();
        assert_eq!(f2.names, vec!["categoria", "preco", "preco2"]);
        // outer join: chaves só à esquerda e só à direita aparecem ambas.
        let l = Frame::from_csv_rows(vec![
            vec!["k".into(), "v".into()],
            vec!["a".into(), "1".into()],
            vec!["b".into(), "2".into()],
        ])
        .unwrap();
        let r = Frame::from_csv_rows(vec![
            vec!["k".into(), "w".into()],
            vec!["b".into(), "20".into()],
            vec!["c".into(), "30".into()],
        ])
        .unwrap();
        let oj = l.join(&r, "k", "outer").unwrap();
        assert_eq!(oj.nrows(), 3); // a, b, c
        assert_eq!(oj.column("w").unwrap()[0], Cell::Null); // 'a' não tem w
        assert_eq!(oj.column("v").unwrap()[2], Cell::Null); // 'c' não tem v
    }

    #[test]
    fn lazy_difere_e_materializa() {
        let f = frame(); // cat: a,b,a,b ; preco: 10,20,30,null
        // lazy: filtra preço>=20 e ordena desc — só corre no collect.
        let lz = Lazy::new(f.clone())
            .with(LazyOp::Filter { col: "preco".into(), op: "ge".into(), val: Cell::Int(20) })
            .with(LazyOp::Sort("preco".into(), true));
        let out = lz.collect().unwrap();
        assert_eq!(out.nrows(), 2); // 20 e 30 (10 fora, null fora)
        assert_eq!(out.column("preco").unwrap()[0], Cell::Int(30)); // desc
    }

    #[test]
    fn lazy_filter_apos_sort_e_correto() {
        // Regressão do bug: o predicado é avaliado contra o INTERMÉDIO, por isso
        // sort→filter dá o resultado certo (e não linhas desalinhadas da origem).
        let f = frame(); // preco: 10,20,30,null
        let out = Lazy::new(f.clone())
            .with(LazyOp::Sort("preco".into(), true)) // 30,20,10,null
            .with(LazyOp::Filter { col: "preco".into(), op: "ge".into(), val: Cell::Int(20) })
            .collect()
            .unwrap();
        assert_eq!(out.nrows(), 2);
        assert_eq!(out.column("preco").unwrap()[0], Cell::Int(30));
        assert_eq!(out.column("preco").unwrap()[1], Cell::Int(20));
    }

    #[test]
    fn lazy_filter_apos_head_nao_rebenta() {
        // Antes: máscara da origem (4) aplicada a head(2) → erro de comprimento.
        // Agora: o predicado avalia contra o head(2). 30,20 ficam; ambos >=20.
        let f = frame();
        let out = Lazy::new(f.clone())
            .with(LazyOp::Sort("preco".into(), true)) // 30,20,10,null
            .with(LazyOp::Head(2)) // 30,20
            .with(LazyOp::Filter { col: "preco".into(), op: "ge".into(), val: Cell::Int(25) })
            .collect()
            .unwrap();
        assert_eq!(out.nrows(), 1); // só 30 >= 25
        assert_eq!(out.column("preco").unwrap()[0], Cell::Int(30));
    }

    #[test]
    fn lazy_with_column_derivada() {
        let f = frame(); // preco: 10,20,30,null
        let out = Lazy::new(f.clone())
            .with(LazyOp::WithColumn {
                name: "dobro".into(),
                left: "preco".into(),
                op: "*".into(),
                right: WcArg::Scalar(Cell::Int(2)),
            })
            .collect()
            .unwrap();
        assert_eq!(out.column("dobro").unwrap()[0], Cell::Float(20.0));
        assert_eq!(out.column("dobro").unwrap()[3], Cell::Null); // null * 2 = null
    }

    #[test]
    fn pivot_long_para_wide() {
        let f = Frame::from_csv_rows(vec![
            vec!["reg".into(), "prod".into(), "v".into()],
            vec!["n".into(), "a".into(), "10".into()],
            vec!["n".into(), "b".into(), "20".into()],
            vec!["s".into(), "a".into(), "30".into()],
            vec!["n".into(), "a".into(), "5".into()],
        ])
        .unwrap();
        let p = f.pivot("reg", "prod", "v", "sum").unwrap();
        assert_eq!(p.names, vec!["reg", "a", "b"]);
        assert_eq!(p.column("a").unwrap()[0], Cell::Float(15.0)); // n: 10+5
        assert_eq!(p.column("b").unwrap()[1], Cell::Null); // s não tem b
    }

    #[test]
    fn sort_e_fillna_e_dropna() {
        let f = frame(); // preco: 10,20,30,null
        let s = f.sort("preco", true).unwrap(); // desc, null no fim
        assert_eq!(s.column("preco").unwrap()[0], Cell::Int(30));
        assert_eq!(s.column("preco").unwrap()[3], Cell::Null);
        let e = f.fillna(&Cell::Str("x".into())).unwrap_err(); // texto numa coluna int
        assert!(e.contains("E0531") && e.contains("`preco` is int"), "{e}");
        let filled = f.fillna(&Cell::Int(0)).unwrap();
        assert_eq!(filled.column("preco").unwrap()[3], Cell::Int(0));
        assert_eq!(f.dropna().nrows(), 3);
    }

    fn row(pairs: &[(&str, Cell)]) -> Vec<(String, Cell)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    #[test]
    fn from_rows_ragged_falta_chave_da_null() {
        // 2ª linha não tem `b`; 3ª não tem `a` → união {a,b} na ordem de 1ª aparição.
        let f = Frame::from_rows(vec![
            row(&[("a", Cell::Int(1)), ("b", Cell::Int(10))]),
            row(&[("a", Cell::Int(2))]),
            row(&[("b", Cell::Int(30))]),
        ]);
        assert_eq!(f.names, vec!["a", "b"]);
        assert_eq!(f.nrows(), 3);
        assert_eq!(f.column("b").unwrap()[1], Cell::Null); // chave em falta
        assert_eq!(f.column("a").unwrap()[2], Cell::Null);
    }

    #[test]
    fn from_rows_promove_int_e_float() {
        let f = Frame::from_rows(vec![
            row(&[("x", Cell::Int(1))]),
            row(&[("x", Cell::Float(2.5))]),
            row(&[("x", Cell::Int(3))]),
        ]);
        assert_eq!(f.schema(), vec![("x".into(), "float".into())]);
        assert_eq!(f.column("x").unwrap()[0], Cell::Float(1.0)); // Int promovido
        assert_eq!(f.column("x").unwrap()[2], Cell::Float(3.0));
    }

    #[test]
    fn from_rows_mistura_vira_string() {
        let f = Frame::from_rows(vec![
            row(&[("x", Cell::Int(1))]),
            row(&[("x", Cell::Str("hi".into()))]),
        ]);
        assert_eq!(f.schema(), vec![("x".into(), "string".into())]);
        assert_eq!(f.column("x").unwrap()[0], Cell::Str("1".into()));
    }

    #[test]
    fn from_rows_vazio_da_frame_vazio() {
        let f = Frame::from_rows(vec![]);
        assert_eq!(f.nrows(), 0);
        assert_eq!(f.ncols(), 0);
    }

    #[test]
    fn from_cols_comprimento_diferente_erro() {
        let r = Frame::from_cols(vec![
            ("a".into(), vec![Cell::Int(1), Cell::Int(2)]),
            ("b".into(), vec![Cell::Int(1)]),
        ]);
        assert!(r.is_err());
        assert!(r.unwrap_err().contains("E0562"));
    }

    #[test]
    fn round_trip_from_rows_to_rows_preserva() {
        let f = Frame::from_rows(vec![
            row(&[("cat", Cell::Str("a".into())), ("v", Cell::Int(1))]),
            row(&[("cat", Cell::Str("b".into())), ("v", Cell::Int(2))]),
        ]);
        // reconstrói os pares-linha como faz a ponte e re-materializa.
        let rebuilt: Vec<Vec<(String, Cell)>> = (0..f.nrows())
            .map(|r| f.names.iter().enumerate().map(|(c, n)| (n.clone(), f.cols[c][r].clone())).collect())
            .collect();
        let f2 = Frame::from_rows(rebuilt);
        assert_eq!(f.names, f2.names);
        assert_eq!(f.cols, f2.cols);
    }

    #[test]
    fn to_csv_e_to_json_basico() {
        let f = Frame::from_cols(vec![
            ("a".into(), vec![Cell::Int(1), Cell::Null]),
            ("b".into(), vec![Cell::Str("x".into()), Cell::Str("y".into())]),
        ])
        .unwrap();
        assert_eq!(f.to_csv(), "a,b\n1,x\n,y\n");
        assert_eq!(f.to_json(), r#"[{"a":1,"b":"x"},{"a":null,"b":"y"}]"#);
    }

    /// SCHEMA-FIRST (painel McKinney, ronda 2): `to_tensor()` (auto) seleciona por DTYPE
    /// (int/float) — a largura do tensor depende do ESQUEMA, nunca do conteúdo. Uma coluna
    /// numérica com nulos é selecionada e ERRA com a mesma mensagem acionável (E0546 +
    /// dropna/fillna) do caminho explícito, em vez de desaparecer em silêncio.
    #[test]
    fn to_tensor_auto_seleciona_por_dtype_e_erra_em_nulos() {
        let f = Frame::from_cols(vec![
            ("n".into(), vec![Cell::Int(1), Cell::Int(2), Cell::Int(3)]),
            ("x".into(), vec![Cell::Float(1.0), Cell::Null, Cell::Float(3.0)]),
            ("cat".into(), vec![Cell::Str("a".into()), Cell::Str("b".into()), Cell::Str("c".into())]),
        ])
        .unwrap();
        // `x` tem dtype float → selecionada → o nulo ERRA (nunca muda a largura).
        let e = f.to_tensor(&[]).expect_err("nulo numa coluna numérica deve errar");
        assert!(e.contains("E0546") && e.contains("dropna"), "erro acionável: {e}");
        // Depois de dropna, a auto-seleção dá as DUAS colunas numéricas (cat fica fora).
        let t = f.dropna().to_tensor(&[]).unwrap();
        assert_eq!(t.shape, vec![2, 2]); // linhas sem nulo × {n, x}
        assert_eq!(t.data, vec![1.0, 1.0, 3.0, 3.0]);
    }

    /// REGRESSÃO (painel McKinney): um frame sem colunas numéricas (ou pós-filtro vazio) devolve um
    /// tensor VAZIO `[nrows, 0]`, não um erro — composabilidade de pipeline.
    #[test]
    fn to_tensor_sem_colunas_numericas_da_tensor_vazio() {
        let f = Frame::from_cols(vec![(
            "cat".into(),
            vec![Cell::Str("a".into()), Cell::Str("b".into())],
        )])
        .unwrap();
        let t = f.to_tensor(&[]).expect("sem numéricas → tensor vazio, não erro");
        assert_eq!(t.shape, vec![2, 0]);
        assert!(t.data.is_empty());
    }

    /// O caminho EXPLÍCITO mantém o erro acionável (o utilizador pediu uma coluna com nulo).
    #[test]
    fn to_tensor_explicito_erra_em_nulo_com_dica() {
        let f = Frame::from_cols(vec![("x".into(), vec![Cell::Float(1.0), Cell::Null])]).unwrap();
        let e = f.to_tensor(&["x".into()]).expect_err("coluna explícita com nulo deve errar");
        assert!(e.contains("E0546") && e.contains("dropna"), "erro deve dar dica: {e}");
    }

    /// AEP-0023: `shard(rank, world)` particiona por linhas em blocos contíguos; a UNIÃO dos shards
    /// reconstrói o frame (sem sobreposição, sem perda), preservando o esquema.
    #[test]
    fn shard_particiona_sem_perda_nem_sobreposicao() {
        let f = Frame::from_cols(vec![
            ("a".into(), (0..10).map(Cell::Int).collect()),
            ("b".into(), (0..10).map(|i| Cell::Int(i * 10)).collect()),
        ])
        .unwrap();
        let world = 3;
        let mut total = 0;
        let mut reunido: Vec<i64> = Vec::new();
        for rank in 0..world {
            let s = f.shard(rank, world).unwrap();
            assert_eq!(s.names, f.names, "esquema preservado");
            total += s.nrows();
            for c in &s.cols[0] {
                if let Cell::Int(n) = c {
                    reunido.push(*n);
                }
            }
        }
        assert_eq!(total, 10, "a soma das linhas dos shards = nrows original");
        assert_eq!(reunido, (0..10).collect::<Vec<_>>(), "união ordenada = coluna original");
        assert!(f.shard(3, 3).is_err(), "rank fora de alcance → erro");
        // REGRESSÃO (painel McKinney): n=10 NÃO divisível por 3 → os shards têm de ALINHAR com
        // `zero::partition`/`dataset.shard` (primeiros `rem` levam +1), senão features↔labels
        // desalinham no data-parallel. partition(10,3) = [(0,4),(4,7),(7,10)].
        let parts = crate::zero::partition(10, 3);
        for (rank, &(start, len)) in parts.iter().enumerate() {
            let s = f.shard(rank, 3).unwrap();
            assert_eq!(s.nrows(), len, "shard {rank} len == partition len");
            if let Cell::Int(first) = s.cols[0][0] {
                assert_eq!(first as usize, start, "shard {rank} começa na linha de partition");
            }
        }
    }

    #[test]
    fn to_from_bytes_roundtrip_todos_os_tipos() {
        // Serialização cobre os 5 tipos de célula (incl. Null, Str com utf8 multibyte) e dá round-trip.
        let f = Frame::from_cols(vec![
            ("i".into(), vec![Cell::Int(-7), Cell::Null, Cell::Int(42)]),
            ("f".into(), vec![Cell::Float(1.5), Cell::Float(-0.0), Cell::Null]),
            ("s".into(), vec![Cell::Str("ção".into()), Cell::Str(String::new()), Cell::Str("x".into())]),
            ("b".into(), vec![Cell::Bool(true), Cell::Bool(false), Cell::Null]),
        ])
        .unwrap();
        let back = Frame::from_bytes(&f.to_bytes()).unwrap();
        assert_eq!(back.names, f.names);
        assert_eq!(back.cols, f.cols);
        // buffer truncado → erro explícito, não pânico nem frame parcial.
        let bytes = f.to_bytes();
        assert!(Frame::from_bytes(&bytes[..bytes.len() - 3]).is_err(), "truncado → Err");
        // Colunas de comprimentos diferentes: aceites, rebentavam na operação seguinte.
        let mut uneven = 2u32.to_le_bytes().to_vec();
        for rows in [2u32, 0] {
            uneven.extend_from_slice(&1u32.to_le_bytes());
            uneven.extend_from_slice(&[b'a' + rows as u8, 0]);
            uneven.extend_from_slice(&rows.to_le_bytes());
            uneven.extend(vec![0u8; rows as usize]);
        }
        assert!(Frame::from_bytes(&uneven).is_err());
    }

    #[test]
    fn vconcat_e_o_inverso_de_shard() {
        // vconcat(shard(0..world)) reconstrói o frame original — o contrato de `all_gather`.
        let f = Frame::from_cols(vec![
            ("a".into(), (0..10).map(Cell::Int).collect()),
            ("lbl".into(), (0..10).map(|i| Cell::Str(format!("r{i}"))).collect()),
        ])
        .unwrap();
        let shards: Vec<Frame> = (0..3).map(|r| f.shard(r, 3).unwrap()).collect();
        let reunido = Frame::vconcat(&shards).unwrap();
        assert_eq!(reunido.names, f.names);
        assert_eq!(reunido.cols, f.cols, "vconcat(shards) == frame original");
        // esquema divergente → erro.
        let outro = Frame::from_cols(vec![("z".into(), vec![Cell::Int(0)])]).unwrap();
        assert!(Frame::vconcat(&[f.clone(), outro]).is_err(), "esquemas diferentes → Err");
    }

    #[test]
    fn all_gather_world1_devolve_self() {
        // Com 1 rank (transporte trivial), all_gather == o próprio frame.
        let f = Frame::from_cols(vec![("a".into(), vec![Cell::Int(1), Cell::Int(2)])]).unwrap();
        let mut t = crate::transport::SingleRank;
        let g = f.all_gather(&mut t).unwrap();
        assert_eq!(g.cols, f.cols);
    }

    // ── Column API (Track C) ─────────────────────────────────────────────────

    /// A TABELA DE VERDADE completa de Kleene para and/or/not (Null = desconhecido).
    #[test]
    fn kleene_and_or_not_tabela_completa() {
        let t = Cell::Bool(true);
        let f = Cell::Bool(false);
        let n = Cell::Null;
        let vals = [t.clone(), f.clone(), n.clone()];
        // and: false domina; true ∧ true = true; resto Null.
        let esperado_and = [
            [t.clone(), f.clone(), n.clone()], // true ∧ {t,f,n}
            [f.clone(), f.clone(), f.clone()], // false ∧ {t,f,n}
            [n.clone(), f.clone(), n.clone()], // null ∧ {t,f,n}
        ];
        // or: true domina; false ∨ false = false; resto Null.
        let esperado_or = [
            [t.clone(), t.clone(), t.clone()],
            [t.clone(), f.clone(), n.clone()],
            [t.clone(), n.clone(), n.clone()],
        ];
        for (i, a) in vals.iter().enumerate() {
            for (j, b) in vals.iter().enumerate() {
                let and = col_and(std::slice::from_ref(a), std::slice::from_ref(b)).unwrap();
                assert_eq!(and[0], esperado_and[i][j], "{a:?} AND {b:?}");
                let or = col_or(std::slice::from_ref(a), std::slice::from_ref(b)).unwrap();
                assert_eq!(or[0], esperado_or[i][j], "{a:?} OR {b:?}");
            }
        }
        // not: !t=f, !f=t, !null=null.
        assert_eq!(col_not(&[t, f, n]).unwrap(), vec![Cell::Bool(false), Cell::Bool(true), Cell::Null]);
        // uma célula que não é bool é erro, mesmo quando o outro lado já decidia o resultado.
        for e in [
            col_not(&[Cell::Int(1)]).unwrap_err(),
            col_and(&[Cell::Int(1)], &[Cell::Bool(false)]).unwrap_err(),
            col_or(&[Cell::Bool(true)], &[Cell::Int(1)]).unwrap_err(),
            col_mask(&[Cell::Null, Cell::Int(1)]).unwrap_err(),
        ] {
            assert!(e.contains("E0531") && e.contains("int `1`"), "{e}");
        }
        // comprimentos diferentes → E0562.
        let e = col_and(&[Cell::Bool(true)], &[]).unwrap_err();
        assert!(e.contains("E0562"), "{e}");
    }

    #[test]
    fn isnull_notnull_sao_totais() {
        let c = [Cell::Int(1), Cell::Null, Cell::Str("x".into())];
        assert_eq!(col_isnull(&c), vec![Cell::Bool(false), Cell::Bool(true), Cell::Bool(false)]);
        assert_eq!(col_notnull(&c), vec![Cell::Bool(true), Cell::Bool(false), Cell::Bool(true)]);
    }

    #[test]
    fn cast_leniente_e_estrito() {
        // float: string parseável converte; lixo → Null; Null → Null.
        let c = [Cell::Str("1234".into()), Cell::Str("n/a".into()), Cell::Null, Cell::Int(2)];
        assert_eq!(col_cast(&c, "float", false).unwrap(), vec![
            Cell::Float(1234.0),
            Cell::Null,
            Cell::Null,
            Cell::Float(2.0),
        ]);
        // estrito: a primeira célula não-nula inconvertível nomeia linha e texto.
        let e = col_cast(&c, "float", true).unwrap_err();
        assert!(e.contains("E0563") && e.contains("row 1") && e.contains("n/a"), "{e}");
        // int: float só se integral; overflow de i64 → Null (leniente).
        let c2 = [Cell::Float(3.0), Cell::Float(3.7), Cell::Float(1e300), Cell::Float(f64::NAN)];
        assert_eq!(col_cast(&c2, "int", false).unwrap(), vec![
            Cell::Int(3),
            Cell::Null,
            Cell::Null,
            Cell::Null,
        ]);
        // bool: yes/no/1/0/true/false case-insensitive.
        let c3 = [
            Cell::Str("YES".into()),
            Cell::Str("no".into()),
            Cell::Str("True".into()),
            Cell::Str("0".into()),
            Cell::Str("talvez".into()),
            Cell::Int(1),
        ];
        assert_eq!(col_cast(&c3, "bool", false).unwrap(), vec![
            Cell::Bool(true),
            Cell::Bool(false),
            Cell::Bool(true),
            Cell::Bool(false),
            Cell::Null,
            Cell::Bool(true),
        ]);
        // string: total (menos Null, que fica Null).
        assert_eq!(col_cast(&[Cell::Int(7), Cell::Null], "string", true).unwrap(), vec![
            Cell::Str("7".into()),
            Cell::Null,
        ]);
        // dtype desconhecido → E0533.
        let e = col_cast(&c, "data", false).unwrap_err();
        assert!(e.contains("E0533"), "{e}");
    }

    #[test]
    fn string_ops_null_safe() {
        let c = [Cell::Str(" $1,234 ".into()), Cell::Null];
        // strip → replace → replace: a cadeia de limpeza clássica.
        let limpo = col_str_strip(&c).and_then(|c| col_str_replace(&c, "$", "")).and_then(|c| col_str_replace(&c, ",", "")).unwrap();
        assert_eq!(limpo, vec![Cell::Str("1234".into()), Cell::Null]);
        assert_eq!(col_cast(&limpo, "float", true).unwrap()[0], Cell::Float(1234.0));
        assert_eq!(col_str_contains(&c, "$").unwrap(), vec![Cell::Bool(true), Cell::Null]);
        assert_eq!(col_str_upper(&[Cell::Str("ab".into())]).unwrap(), vec![Cell::Str("AB".into())]);
        assert_eq!(col_str_lower(&[Cell::Str("AB".into())]).unwrap(), vec![Cell::Str("ab".into())]);
        assert!(col_str_upper(&[Cell::Int(5)]).unwrap_err().contains("E0531"));
        // split_get: índice além das partes → Null; sep vazio → E0534.
        let s = [Cell::Str("a-b".into())];
        assert_eq!(col_str_split_get(&s, "-", 1).unwrap()[0], Cell::Str("b".into()));
        assert_eq!(col_str_split_get(&s, "-", 9).unwrap()[0], Cell::Null);
        assert!(col_str_split_get(&s, "", 0).unwrap_err().contains("E0534"));
    }

    #[test]
    fn stats_de_coluna_saltam_nulos() {
        let c = [Cell::Int(1000), Cell::Int(2000), Cell::Null, Cell::Int(3000)];
        assert_eq!(col_median(&c), Some(2000.0));
        assert_eq!(col_std(&c, true), Some(1000.0)); // amostral de {1000,2000,3000}
        assert_eq!(col_var(&c, true), Some(1_000_000.0));
        assert_eq!(col_quantile(&c, 0.5).unwrap(), Some(2000.0));
        // q fora de [0,1] → E0534; zero células numéricas → None (a ponte dá Nil).
        assert!(col_quantile(&c, 1.5).unwrap_err().contains("E0534"));
        assert_eq!(col_median(&[Cell::Null, Cell::Str("x".into())]), None);
    }

    #[test]
    fn group_by_median_std_var_saltam_nulos_por_grupo() {
        let f = Frame::from_csv_rows(vec![
            vec!["dept".into(), "salary".into()],
            vec!["eng".into(), "1000".into()],
            vec!["eng".into(), "2000".into()],
            vec!["ops".into(), "".into()], // grupo ops: só nulos
            vec!["eng".into(), "3000".into()],
        ])
        .unwrap();
        let g = f
            .group_by(&["dept".into()], &[
                ("salary".into(), "median".into()),
                ("salary".into(), "std".into()),
                ("salary".into(), "var".into()),
            ])
            .unwrap();
        assert_eq!(g.column("median_salary").unwrap()[0], Cell::Float(2000.0));
        assert_eq!(g.column("std_salary").unwrap()[0], Cell::Float(1000.0));
        assert_eq!(g.column("var_salary").unwrap()[0], Cell::Float(1_000_000.0));
        // grupo sem células numéricas → Null (não NaN, não erro).
        assert_eq!(g.column("median_salary").unwrap()[1], Cell::Null);
        // op desconhecida continua a errar, agora com a lista completa.
        let e = f.group_by(&["dept".into()], &[("salary".into(), "mode".into())]).unwrap_err();
        assert!(e.contains("median/std/var"), "{e}");
        // pivot aceita as novas ops.
        let p = f.pivot("dept", "dept", "salary", "median").unwrap();
        assert_eq!(p.column("eng").unwrap()[0], Cell::Float(2000.0));
    }

    /// Canonicalização de `Cell::key()`: int e float integral partilham a chave.
    #[test]
    fn key_unifica_int_e_float_integral() {
        assert_eq!(Cell::Int(1).key(), Cell::Float(1.0).key());
        assert_eq!(Cell::Float(-0.0).key(), Cell::Int(0).key()); // -0.0 normaliza
        assert_ne!(Cell::Float(2.5).key(), Cell::Int(2).key()); // não-integral distinto
        assert_eq!(Cell::Float(f64::NAN).key(), Cell::Float(f64::NAN).key()); // determinística
        assert_ne!(Cell::Float(f64::NAN).key(), Cell::Float(1.0).key());
        // fora do alcance de i64 → chave float (sem truncagem enganosa).
        assert!(Cell::Float(1e300).key().starts_with('f'));
    }

    /// join int-vs-float: CSVs que inferem `int` de um lado e `float` do outro casam.
    #[test]
    fn join_unifica_chaves_int_e_float() {
        let l = Frame::from_cols(vec![
            ("k".into(), vec![Cell::Int(1), Cell::Int(2)]),
            ("v".into(), vec![Cell::Int(10), Cell::Int(20)]),
        ])
        .unwrap();
        let r = Frame::from_cols(vec![
            ("k".into(), vec![Cell::Float(1.0), Cell::Float(3.0)]),
            ("w".into(), vec![Cell::Int(100), Cell::Int(300)]),
        ])
        .unwrap();
        let j = l.join(&r, "k", "inner").unwrap();
        assert_eq!(j.nrows(), 1); // só k=1 casa (1 == 1.0)
        assert_eq!(j.column("w").unwrap()[0], Cell::Int(100));
    }

    /// group_by funde 1 e 1.0 num só grupo (mesma canonicalização do join).
    #[test]
    fn group_by_funde_int_e_float_integral() {
        let f = Frame::new(
            vec!["k".into(), "v".into()],
            vec![
                vec![Cell::Int(1), Cell::Float(1.0), Cell::Float(2.5)],
                vec![Cell::Int(10), Cell::Int(20), Cell::Int(30)],
            ],
        );
        let g = f.group_by(&["k".into()], &[("v".into(), "sum".into())]).unwrap();
        assert_eq!(g.nrows(), 2); // {1, 1.0} fundidos; 2.5 à parte
        assert_eq!(g.column("sum_v").unwrap()[0], Cell::Float(30.0));
    }

    /// Chaves `Null` NUNCA casam num join (sem produto cartesiano k×k de nulos).
    #[test]
    fn join_chaves_null_nunca_casam() {
        let l = Frame::from_cols(vec![
            ("k".into(), vec![Cell::Null, Cell::Null, Cell::Int(1)]),
            ("v".into(), vec![Cell::Int(1), Cell::Int(2), Cell::Int(3)]),
        ])
        .unwrap();
        let r = Frame::from_cols(vec![
            ("k".into(), vec![Cell::Null, Cell::Int(1)]),
            ("w".into(), vec![Cell::Int(10), Cell::Int(20)]),
        ])
        .unwrap();
        // inner: só k=1 casa — os 2×1 nulos NÃO produzem linhas.
        assert_eq!(l.join(&r, "k", "inner").unwrap().nrows(), 1);
        // left: as linhas de chave nula preservam-se com Null no outro lado.
        let lj = l.join(&r, "k", "left").unwrap();
        assert_eq!(lj.nrows(), 3);
        assert_eq!(lj.column("w").unwrap()[0], Cell::Null);
        // outer: 3 da esquerda + a linha nula da direita não-casada.
        assert_eq!(l.join(&r, "k", "outer").unwrap().nrows(), 4);
    }

    #[test]
    fn comparacao_propaga_nulos_e_recusa_tipos_diferentes() {
        let c = [Cell::Int(1), Cell::Null, Cell::Float(f64::NAN)];
        let um = Cell::Int(1);
        let b = Cell::Bool;
        assert_eq!(col_cmp(&c, "ge", Rhs::Scalar(&um)).unwrap(), vec![b(true), Cell::Null, b(false)]);
        assert_eq!(col_cmp(&c, "ne", Rhs::Scalar(&um)).unwrap(), vec![b(false), Cell::Null, b(true)]);
        assert_eq!(col_cmp(&c[..2], "eq", Rhs::Col(&c[..2])).unwrap(), vec![b(true), Cell::Null]);
        assert_eq!(col_mask(&[b(true), Cell::Null, b(false)]).unwrap(), vec![true, false, false]);
        let texto = Cell::Str("1".into());
        assert!(col_cmp(&c, "eq", Rhs::Scalar(&texto)).unwrap_err().contains("E0531"));
        assert!(col_cmp(&[b(true)], "gt", Rhs::Scalar(&b(false))).unwrap_err().contains("E0531"));
        assert!(col_cmp(&c, "eq", Rhs::Scalar(&Cell::Null)).unwrap_err().contains("isnull"));
        assert!(col_cmp(&c, ">", Rhs::Scalar(&um)).unwrap_err().contains("E0534"));
        assert!(col_cmp(&c, "eq", Rhs::Col(&c[..1])).unwrap_err().contains("E0562"));
    }

    #[test]
    fn aritmetica_propaga_nulos_e_recusa_texto() {
        let f = |a, b| a * b;
        let dois = Cell::Int(2);
        assert_eq!(col_arith(&[dois.clone(), Cell::Null], "mul", Rhs::Scalar(&dois), f).unwrap(), vec![Cell::Float(4.0), Cell::Null]);
        for c in [Cell::Str("a".into()), Cell::Bool(true)] {
            assert!(col_arith(&[c], "mul", Rhs::Scalar(&dois), f).unwrap_err().contains("E0531"));
        }
    }

    #[test]
    fn fillna_diz_o_dtype_novo() {
        let c = [Cell::Int(1), Cell::Null];
        assert_eq!(col_fillna(&c, ColDtype::Int, &Cell::Float(0.5)).unwrap(), (vec![Cell::Float(1.0), Cell::Float(0.5)], ColDtype::Float));
        assert_eq!(col_fillna(&[Cell::Null], ColDtype::Null, &Cell::Bool(true)).unwrap().1, ColDtype::Bool);
        // uma coluna sem nulos não impede o fillna das outras
        let f = Frame::from_cols(vec![("t".into(), vec![Cell::Str("a".into()); 2]), ("n".into(), c.to_vec())]).unwrap();
        assert_eq!(f.fillna(&Cell::Int(0)).unwrap().column("n").unwrap()[1], Cell::Int(0));
    }

    #[test]
    fn coluna_inexistente_sugere_a_mais_parecida() {
        let f = Frame::from_cols(vec![("qtd".into(), vec![Cell::Int(1)]), ("preco".into(), vec![Cell::Int(2)])]).unwrap();
        for (errado, certo) in [("qtdd", "did you mean `qtd`?"), ("PRECO", "did you mean `preco`?"), ("perco", "did you mean `preco`?"), ("loja", "the columns are: qtd, preco")] {
            let e = f.col_idx(errado).unwrap_err();
            assert!(e.contains("E0553") && e.contains(certo), "{e}");
        }
        assert!(f.rename("qtd", "preco").unwrap_err().contains("E0534"));
        assert_eq!(f.rename("qtd", "qtd").unwrap().names, ["qtd", "preco"]);
    }

    #[test]
    fn agregar_texto_e_erro_mesmo_sem_linhas() {
        // sem linhas também: é assim que o group_by_dist valida em todos os ranks.
        let f = Frame::from_cols(vec![("k".into(), vec![Cell::Int(1)]), ("t".into(), vec![Cell::Str("a".into())])]).unwrap().head(0);
        let e = f.group_by(&["k".into()], &[("t".into(), "mean".into())]).unwrap_err();
        assert!(e.contains("E0531") && e.contains("`t` is string"), "{e}");
        assert!(f.pivot("k", "k", "t", "sum").unwrap_err().contains("E0531"));
        assert!(f.group_by(&["k".into()], &[("t".into(), "count".into())]).is_ok());
    }

    /// eq/ne unificam pares numéricos (Int(20) == Float(20.0)) no lazy.
    #[test]
    fn lazy_eq_unifica_numericos() {
        let f = Frame::new(
            vec!["x".into()],
            vec![vec![Cell::Int(20), Cell::Float(20.0), Cell::Int(3)]],
        );
        let out = Lazy::new(f)
            .with(LazyOp::Filter { col: "x".into(), op: "eq".into(), val: Cell::Float(20.0) })
            .collect()
            .unwrap();
        assert_eq!(out.nrows(), 2); // eager e lazy concordam: 20 e 20.0
    }

    /// CSV esfarrapado: estrito (default) erra com linha 1-based de FICHEIRO; leniente
    /// preenche com Null E trunca extras.
    #[test]
    fn from_csv_rows_estrito_e_leniente() {
        let rows = || {
            vec![
                vec!["a".to_string(), "b".to_string()],
                vec!["1".to_string(), "2".to_string()],
                vec!["3".to_string()],                                     // curta
                vec!["4".to_string(), "5".to_string(), "6".to_string()], // longa
            ]
        };
        let e = Frame::from_csv_rows(rows()).unwrap_err();
        assert!(
            e.contains("E0563") && e.contains("row 3") && e.contains("has 1 fields") && e.contains("header has 2"),
            "{e}"
        );
        assert!(e.contains("lenient"), "o erro nomeia o opt-out: {e}");
        let f = Frame::from_csv_rows_lenient(rows()).unwrap();
        assert_eq!(f.nrows(), 3);
        assert_eq!(f.column("b").unwrap()[1], Cell::Null); // curta → Null
        assert_eq!(f.ncols(), 2); // longa → truncada ao cabeçalho
    }

    // ── DTYPES PERSISTIDOS (painel McKinney — a correcção real do footgun) ────────

    /// Uma coluna TODA-`Null` mas com dtype `Float` (produzida por um left join sem matches)
    /// é MANTIDA na auto-seleção do `to_tensor()` — a largura segue o esquema, não o conteúdo
    /// — e os `Null` ERRAM com a dica acionável E0546 (antes: dtype re-inferido do conteúdo
    /// dava "null" e a coluna sumia, estreitando o tensor em silêncio).
    #[test]
    fn dtype_persistido_coluna_toda_null_float_mantem_se_e_erra() {
        let left = Frame::from_cols(vec![
            ("k".into(), vec![Cell::Int(1), Cell::Int(2)]),
            ("m".into(), vec![Cell::Float(0.1), Cell::Float(0.2)]),
        ])
        .unwrap();
        // right tem uma coluna float `w`, mas nenhuma chave casa → `w` fica TODA-Null no left join.
        let right = Frame::from_cols(vec![
            ("k".into(), vec![Cell::Int(99)]),
            ("w".into(), vec![Cell::Float(9.0)]),
        ])
        .unwrap();
        let j = left.join(&right, "k", "left").unwrap();
        assert_eq!(j.nrows(), 2);
        // `w` é float PERSISTIDO apesar de todas as células serem Null.
        assert_eq!(j.column("w").unwrap(), &vec![Cell::Null, Cell::Null]);
        assert_eq!(j.schema().iter().find(|(n, _)| n == "w").unwrap().1, "float");
        // AUTO to_tensor: `w` (float) É selecionada → o Null ERRA (nunca desaparece).
        let e = j.to_tensor(&[]).expect_err("coluna float toda-Null deve errar, não sumir");
        assert!(e.contains("E0546") && e.contains("dropna") && e.contains('w'), "erro acionável: {e}");
    }

    /// filter que ESVAZIA uma coluna Float mantém o dtype → `to_tensor()` explícito e auto
    /// dão a MESMA largura de antes do filtro (o tensor é `[0, ncols]`, nunca `[0, 0]`).
    #[test]
    fn dtype_persistido_filter_para_vazio_mantem_largura() {
        let f = Frame::from_cols(vec![
            ("a".into(), vec![Cell::Int(1), Cell::Int(2)]),
            ("b".into(), vec![Cell::Float(1.5), Cell::Float(2.5)]),
        ])
        .unwrap();
        // filtro que não casa nenhuma linha.
        let vazio = f.filter(&[false, false]).unwrap();
        assert_eq!(vazio.nrows(), 0);
        // esquema preservado: a e b continuam int/float mesmo sem linhas.
        assert_eq!(vazio.schema(), vec![
            ("a".into(), "int".into()),
            ("b".into(), "float".into()),
        ]);
        // AUTO to_tensor: selecção por esquema → 2 colunas, 0 linhas (largura estável).
        let t = vazio.to_tensor(&[]).unwrap();
        assert_eq!(t.shape, vec![0, 2], "largura segue o esquema, não o conteúdo vazio");
        // Explícito: idem.
        let t2 = vazio.to_tensor(&["a".into(), "b".into()]).unwrap();
        assert_eq!(t2.shape, vec![0, 2]);
    }

    /// shard vazio (rank sem linhas quando world > nrows) PRESERVA o esquema — features e
    /// labels continuam a alinhar em largura no data-parallel.
    #[test]
    fn dtype_persistido_shard_vazio_preserva_esquema() {
        let f = Frame::from_cols(vec![
            ("a".into(), vec![Cell::Int(1)]),
            ("b".into(), vec![Cell::Float(1.0)]),
        ])
        .unwrap();
        // world=3 > nrows=1 → rank 2 fica vazio.
        let s = f.shard(2, 3).unwrap();
        assert_eq!(s.nrows(), 0);
        assert_eq!(s.schema(), vec![
            ("a".into(), "int".into()),
            ("b".into(), "float".into()),
        ]);
        assert_eq!(s.to_tensor(&[]).unwrap().shape, vec![0, 2]);
    }

    /// select carrega o dtype de cada coluna escolhida (na ordem pedida).
    #[test]
    fn dtype_persistido_select_carrega() {
        let f = Frame::from_cols(vec![
            ("a".into(), vec![Cell::Int(1)]),
            ("b".into(), vec![Cell::Float(1.0)]),
            ("c".into(), vec![Cell::Str("x".into())]),
        ])
        .unwrap();
        let s = f.select(&["c".into(), "a".into()]).unwrap();
        assert_eq!(s.schema(), vec![
            ("c".into(), "string".into()),
            ("a".into(), "int".into()),
        ]);
    }

    /// cast (via with_column) MUDA o dtype persistido da coluna.
    #[test]
    fn dtype_persistido_cast_muda_dtype() {
        let f = Frame::from_cols(vec![("v".into(), vec![Cell::Str("1".into()), Cell::Str("2".into())])])
            .unwrap();
        assert_eq!(f.schema()[0].1, "string");
        let asint = col_cast(f.column("v").unwrap(), "int", false).unwrap();
        let g = f.with_column("v", asint).unwrap();
        assert_eq!(g.schema()[0].1, "int", "cast redefine o dtype persistido");
    }

    /// group_by: chaves mantêm o SEU dtype; agg `count`→int, `sum`/`mean`→float (coerente
    /// com as células que o kernel emite).
    #[test]
    fn dtype_persistido_group_by_agg_dtypes() {
        let f = Frame::from_cols(vec![
            ("cat".into(), vec![Cell::Str("a".into()), Cell::Str("a".into()), Cell::Str("b".into())]),
            ("v".into(), vec![Cell::Int(1), Cell::Int(2), Cell::Int(3)]),
        ])
        .unwrap();
        let g = f
            .group_by(&["cat".into()], &[("v".into(), "sum".into()), ("v".into(), "count".into())])
            .unwrap();
        assert_eq!(g.schema(), vec![
            ("cat".into(), "string".into()),
            ("sum_v".into(), "float".into()),
            ("count_v".into(), "int".into()),
        ]);
    }

    /// join carrega os dtypes dos DOIS lados (esquerda + extra da direita).
    #[test]
    fn dtype_persistido_join_carrega_ambos_os_lados() {
        let l = Frame::from_cols(vec![
            ("k".into(), vec![Cell::Int(1), Cell::Int(2)]),
            ("v".into(), vec![Cell::Float(1.5), Cell::Float(2.5)]),
        ])
        .unwrap();
        let r = Frame::from_cols(vec![
            ("k".into(), vec![Cell::Int(1)]),
            ("w".into(), vec![Cell::Str("x".into())]),
        ])
        .unwrap();
        let j = l.join(&r, "k", "left").unwrap();
        // k:int (esquerda), v:float (esquerda), w:string (direita) — mesmo com nulos do left join.
        assert_eq!(j.schema(), vec![
            ("k".into(), "int".into()),
            ("v".into(), "float".into()),
            ("w".into(), "string".into()),
        ]);
    }

    /// to_bytes/from_bytes carregam o dtype persistido (all_gather de um shard vazio/todo-nulo
    /// não perde o tipo).
    #[test]
    fn dtype_persistido_sobrevive_serializacao() {
        let f = Frame::from_cols(vec![
            ("a".into(), vec![Cell::Int(1), Cell::Int(2)]),
            ("b".into(), vec![Cell::Float(1.0), Cell::Float(2.0)]),
        ])
        .unwrap();
        // esvazia via filter (mantém dtype), serializa, e o dtype tem de voltar intacto.
        let vazio = f.filter(&[false, false]).unwrap();
        let back = Frame::from_bytes(&vazio.to_bytes()).unwrap();
        assert_eq!(back.schema(), vazio.schema());
        assert_eq!(back.to_tensor(&[]).unwrap().shape, vec![0, 2]);
    }
}

#[cfg(test)]
mod audit_csv_tests {
    use super::*;

    fn col(vals: &[&str]) -> Vec<Cell> {
        infer_column(&vals.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }
    fn strs(vals: &[&str]) -> Vec<Cell> {
        vals.iter().map(|s| if s.is_empty() { Cell::Null } else { Cell::Str(s.to_string()) }).collect()
    }

    #[test]
    fn audit_inferencia_sem_perda() {
        // antes: 007 → 7, +244923000000 → int, 0923 → 923.
        assert_eq!(col(&["007", "12"]), strs(&["007", "12"]));
        assert_eq!(col(&["+244923000000", "1"]), strs(&["+244923000000", "1"]));
        assert_eq!(col(&["0923", "0.5"]), strs(&["0923", "0.5"]));
        // antes: viravam floats arredondados (12345678901234567168.0, 9007199254740992.0).
        assert_eq!(col(&["12345678901234567890", "1"]), strs(&["12345678901234567890", "1"]));
        assert_eq!(col(&["9007199254740993", "1.5"]), strs(&["9007199254740993", "1.5"]));
        assert_eq!(col(&["1e999", "1.5"]), strs(&["1e999", "1.5"]));
        // continua a inferir o que é seguro
        assert_eq!(col(&["0", "-3", "42", ""]), vec![Cell::Int(0), Cell::Int(-3), Cell::Int(42), Cell::Null]);
        assert_eq!(col(&["0.5", "1", "-2e3", ".25"]), vec![Cell::Float(0.5), Cell::Float(1.0), Cell::Float(-2000.0), Cell::Float(0.25)]);
        assert_eq!(col(&["9007199254740993", "1"]), vec![Cell::Int(9007199254740993), Cell::Int(1)]);
        // NaN aceite numa coluna numérica, mas um nome "Nan" sozinho continua string
        assert!(matches!(col(&["1.5", "NaN"])[1], Cell::Float(f) if f.is_nan()));
        assert_eq!(col(&["Nan", "Inf"]), strs(&["Nan", "Inf"]));
    }

    #[test]
    fn audit_nan_no_frame_e_skipna() {
        let c = vec![Cell::Float(f64::NAN), Cell::Float(1.0), Cell::Float(3.0), Cell::Null];
        assert_eq!(agg_column(&c, "max").unwrap(), Cell::Float(3.0));
        assert_eq!(agg_column(&c, "mean").unwrap(), Cell::Float(2.0));
        assert_eq!(col_median(&c), Some(2.0));
        let mut v = c.clone();
        v.sort_by(cmp_cell);
        assert_eq!(v[0], Cell::Float(1.0));
        assert!(matches!(v[2], Cell::Float(f) if f.is_nan()));
        assert_eq!(v[3], Cell::Null);
    }

    #[test]
    fn audit_na_e_null_sao_texto() {
        // antes: NA (Namíbia) e null viravam Null.
        assert_eq!(col(&["AO", "NA", "null", ""]), strs(&["AO", "NA", "null", ""]));
        let na = vec!["NA".to_string()];
        let v = infer_column_na(&["1".into(), "NA".into()], &na);
        assert_eq!(v, vec![Cell::Int(1), Cell::Null]);
    }

    #[test]
    fn audit_opcoes_infer_e_dtype() {
        let rows = || vec![
            vec!["id".to_string(), "zip".to_string(), "n".to_string()],
            vec!["1".into(), "0101".into(), "3".into()],
            vec!["2".into(), "".into(), "4".into()],
        ];
        let f = Frame::from_csv_rows_opts(rows(), &CsvOptions { no_infer: true, ..Default::default() }).unwrap();
        assert_eq!(f.cols[0], strs(&["1", "2"]));
        assert_eq!(f.schema()[0].1, "string");
        let o = CsvOptions { dtypes: vec![("n".into(), "float".into()), ("id".into(), "string".into())], ..Default::default() };
        let f = Frame::from_csv_rows_opts(rows(), &o).unwrap();
        assert_eq!(f.cols[0], strs(&["1", "2"]));
        assert_eq!(f.cols[1], strs(&["0101", ""]));
        assert_eq!(f.cols[2], vec![Cell::Float(3.0), Cell::Float(4.0)]);
        let o = CsvOptions { dtypes: vec![("zip".into(), "bool".into())], ..Default::default() };
        assert!(Frame::from_csv_rows_opts(rows(), &o).unwrap_err().contains("row 2"));
        let o = CsvOptions { dtypes: vec![("nope".into(), "int".into())], ..Default::default() };
        assert!(Frame::from_csv_rows_opts(rows(), &o).unwrap_err().contains("unknown column"));
        let o = CsvOptions { dtypes: vec![("n".into(), "decimal".into())], ..Default::default() };
        assert!(Frame::from_csv_rows_opts(rows(), &o).unwrap_err().contains("unknown dtype"));
    }
}
