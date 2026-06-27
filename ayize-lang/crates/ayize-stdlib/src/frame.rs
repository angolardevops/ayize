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
    /// Chave estável (string) para agrupar/juntar.
    pub fn key(&self) -> String {
        match self {
            Cell::Null => "\0null".into(),
            Cell::Int(i) => format!("i{i}"),
            Cell::Float(f) => format!("f{f}"),
            Cell::Str(s) => format!("s{s}"),
            Cell::Bool(b) => format!("b{b}"),
        }
    }
}

/// Nome do tipo de uma coluna (o tipo da 1ª célula não-nula; `null` se vazia).
/// Inferência do tipo de coluna: varre TODAS as células (não apenas a primeira não-nula)
/// e promove segundo o precedência: Null < Bool < Int < Float < Str.
/// Antes varria só a 1ª célula, o que reportava 'int' para colunas mistas Int+Float.
pub fn dtype(col: &[Cell]) -> &'static str {
    let mut result = "null";
    for c in col {
        match (c, result) {
            (Cell::Null, _) => {}
            (Cell::Bool(_), "null") => result = "bool",
            (Cell::Int(_), "null" | "bool") => result = "int",
            (Cell::Float(_), "null" | "bool" | "int") => result = "float",
            (Cell::Str(_), _) => return "string", // Str é o tipo mais geral
            _ => {}
        }
    }
    result
}

/// Um `Frame`: colunas ordenadas (nome → células), todas do mesmo comprimento.
#[derive(Clone, Debug)]
pub struct Frame {
    pub names: Vec<String>,
    pub cols: Vec<Vec<Cell>>,
}

fn is_null_token(s: &str) -> bool {
    let t = s.trim();
    t.is_empty()
        || t.eq_ignore_ascii_case("na")
        || t.eq_ignore_ascii_case("nan")
        || t.eq_ignore_ascii_case("null")
}

/// Infere o tipo de uma coluna de strings (do CSV): tudo-int → int; senão tudo-float
/// → float; senão string. `""`/`NA`/`NaN`/`null` → `Null`. Falhas de parse não
/// derrubam a linha — caem em string (tipagem por coluna, robusta a dados sujos).
pub fn infer_column(raw: &[String]) -> Vec<Cell> {
    let non_null: Vec<&String> = raw.iter().filter(|s| !is_null_token(s)).collect();
    let all_int = !non_null.is_empty() && non_null.iter().all(|s| s.trim().parse::<i64>().is_ok());
    let all_float =
        !non_null.is_empty() && non_null.iter().all(|s| s.trim().parse::<f64>().is_ok());
    raw.iter()
        .map(|s| {
            if is_null_token(s) {
                Cell::Null
            } else if all_int {
                Cell::Int(s.trim().parse().unwrap())
            } else if all_float {
                Cell::Float(s.trim().parse().unwrap())
            } else {
                Cell::Str(s.clone())
            }
        })
        .collect()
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

impl Frame {
    /// Frame vazio (zero colunas, zero linhas). Base para construções incrementais.
    pub fn empty() -> Frame {
        Frame { names: Vec::new(), cols: Vec::new() }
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
        let cols = cols.into_iter().map(coerce_column).collect();
        Frame { names, cols }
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
        let names = cols.iter().map(|(n, _)| n.clone()).collect();
        let cols = cols.into_iter().map(|(_, c)| coerce_column(c)).collect();
        Ok(Frame { names, cols })
    }

    pub fn nrows(&self) -> usize {
        self.cols.first().map(|c| c.len()).unwrap_or(0)
    }
    pub fn ncols(&self) -> usize {
        self.names.len()
    }
    pub fn col_idx(&self, name: &str) -> Result<usize, String> {
        self.names
            .iter()
            .position(|n| n == name)
            .ok_or_else(|| format!("{}: no column `{name}` in frame", Code::E0553.as_str()))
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
        Ok(Frame { names: self.names.clone(), cols })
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
        Ok(Frame { names: first.names.clone(), cols })
    }

    /// Serializa o Frame num formato binário compacto, auto-descritivo e **sem dependências** (o
    /// `Cell` a nível de byte) — o blob que `Transport::all_gather_bytes` troca entre ranks. LE.
    /// Formato: `[u32 ncols]`, depois por coluna `[u32 nome_len][nome][u32 nrows][nrows células]`,
    /// célula = `[u8 tag]` + payload (0=Null, 1=Int i64, 2=Float f64, 3=Str u32+utf8, 4=Bool u8).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&(self.cols.len() as u32).to_le_bytes());
        for (name, col) in self.names.iter().zip(&self.cols) {
            let nb = name.as_bytes();
            b.extend_from_slice(&(nb.len() as u32).to_le_bytes());
            b.extend_from_slice(nb);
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
        let mut names = Vec::with_capacity(ncols);
        let mut cols = Vec::with_capacity(ncols);
        for _ in 0..ncols {
            let nl = rd_u32(&mut p)?;
            let name = String::from_utf8(take(&mut p, nl)?.to_vec()).map_err(|_| bad())?;
            let nrows = rd_u32(&mut p)?;
            let mut col = Vec::with_capacity(nrows);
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
            cols.push(col);
        }
        Ok(Frame { names, cols })
    }

    /// **all-gather distribuído** (AEP-0023 f2): cada rank serializa o SEU Frame (tipicamente um shard
    /// de `df.shard`), troca-os por `Transport::all_gather_bytes`, e reconstrói o Frame COMPLETO
    /// concatenando os shards por ORDEM DE RANK — o inverso EXATO de `shard`. Todos os ranks têm de
    /// passar o MESMO esquema (nomes/ordem de colunas), senão E0562.
    pub fn all_gather<T: crate::transport::Transport>(&self, t: &mut T) -> Result<Frame, String> {
        let blobs = t.all_gather_bytes(&self.to_bytes())?;
        let frames = blobs
            .iter()
            .map(|b| Frame::from_bytes(b))
            .collect::<Result<Vec<_>, _>>()?;
        Frame::vconcat(&frames)
    }

    /// Materializa as colunas `cols` (todas numéricas) num `Tensor` 2-D `[nrows, cols.len()]`
    /// row-major — a ponte `df.values` para o mundo numérico/GPU. Erro em coluna inexistente,
    /// não-numérica, ou célula `Null` (uma matriz densa não tem buracos). `cols` vazio → todas as
    /// colunas numéricas, pela ordem do frame.
    pub fn to_tensor(&self, cols: &[String]) -> Result<crate::linalg::Tensor, String> {
        let nrows = self.cols.first().map(|c| c.len()).unwrap_or(0);
        // Resolve as colunas. Vazio = AUTO: só as colunas DENSAMENTE numéricas (todas as células
        // numéricas e não-nulas) — espelha `select_dtypes` do pandas. Antes, a auto-seleção usava
        // `dtype` (que olha só a 1.ª célula não-nula), por isso uma coluna numérica-mas-anulável era
        // escolhida e depois `as_f64` falhava no nulo → `df.to_tensor()` rebentava no caso comum
        // (dados reais têm nulos). Agora a auto-seleção é coerente com a materialização (painel McKinney).
        let auto = cols.is_empty();
        let idxs: Vec<usize> = if auto {
            (0..self.names.len()).filter(|&i| self.column_is_dense_numeric(i)).collect()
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
                    // Só alcançável no caminho EXPLÍCITO (o auto já filtrou colunas densas): o
                    // utilizador pediu uma coluna com um nulo/não-numérico. Erro acionável.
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

    /// Uma coluna é DENSAMENTE numérica se TODAS as células são numéricas e não-nulas (`as_f64`
    /// dá `Some`) e há pelo menos uma célula (uma coluna vazia não conta como numérica). É o
    /// predicado de elegibilidade da auto-seleção do `to_tensor` — coerente com a materialização.
    fn column_is_dense_numeric(&self, i: usize) -> bool {
        let col = &self.cols[i];
        !col.is_empty() && col.iter().all(|c| c.as_f64().is_some())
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
        Ok(Frame { names: names.to_vec(), cols })
    }

    /// Constrói a partir das linhas de um CSV (1ª linha = cabeçalho), inferindo tipos.
    pub fn from_csv_rows(rows: Vec<Vec<String>>) -> Result<Frame, String> {
        let mut it = rows.into_iter();
        let header = it.next().ok_or_else(|| err(Code::E0563, "empty CSV (no header row)"))?;
        let body: Vec<Vec<String>> = it.collect();
        let ncols = header.len();
        let mut raw: Vec<Vec<String>> = vec![Vec::with_capacity(body.len()); ncols];
        for row in &body {
            for (c, slot) in raw.iter_mut().enumerate() {
                slot.push(row.get(c).cloned().unwrap_or_default());
            }
        }
        let cols = raw.iter().map(|c| infer_column(c)).collect();
        Ok(Frame { names: header, cols })
    }

    /// Esquema: pares `(nome, tipo)`.
    pub fn schema(&self) -> Vec<(String, String)> {
        self.names
            .iter()
            .zip(&self.cols)
            .map(|(n, c)| (n.clone(), dtype(c).to_string()))
            .collect()
    }

    /// Sub-frame só com as colunas pedidas (na ordem dada).
    pub fn select(&self, names: &[String]) -> Result<Frame, String> {
        let mut cols = Vec::with_capacity(names.len());
        for n in names {
            cols.push(self.cols[self.col_idx(n)?].clone());
        }
        Ok(Frame { names: names.to_vec(), cols })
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
        Ok(Frame { names: self.names.clone(), cols })
    }

    /// Primeiras `n` linhas.
    pub fn head(&self, n: usize) -> Frame {
        let cols = self.cols.iter().map(|c| c.iter().take(n).cloned().collect()).collect();
        Frame { names: self.names.clone(), cols }
    }

    /// Chave composta de uma linha sobre várias colunas (para group_by multi-chave).
    fn row_key(&self, key_idx: &[usize], r: usize) -> String {
        key_idx.iter().map(|&ci| self.cols[ci][r].key()).collect::<Vec<_>>().join("\u{1}")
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
            if !matches!(op.as_str(), "sum" | "mean" | "min" | "max" | "count") {
                return Err(format!("{}: unknown aggregation `{op}` (use sum/mean/min/max/count)", Code::E0533.as_str()));
            }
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
        for (col, op) in aggs {
            out_names.push(format!("{op}_{col}"));
            out_cols.push(Vec::new());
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
        Ok(Frame { names: out_names, cols: out_cols })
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
        let mut ridx: HashMap<String, Vec<usize>> = HashMap::new();
        for (r, cell) in rk.iter().enumerate() {
            ridx.entry(cell.key()).or_default().push(r);
        }
        let r_extra: Vec<usize> = (0..other.ncols()).filter(|&c| c != r_on).collect();
        let mut names = self.names.clone();
        for &c in &r_extra {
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
            match ridx.get(&cell.key()) {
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
        Ok(Frame { names, cols })
    }

    /// Devolve um novo Frame com a coluna `name` acrescentada (ou substituída se já
    /// existir). É como se anexa uma série derivada (`df.col("a").add(df.col("b"))`).
    pub fn with_column(&self, name: &str, col: Vec<Cell>) -> Result<Frame, String> {
        if self.nrows() != 0 && col.len() != self.nrows() {
            return Err(format!("{}: new column has {} rows, frame has {}", Code::E0562.as_str(),
                col.len(),
                self.nrows()
            ));
        }
        let mut f = self.clone();
        match f.col_idx(name) {
            Ok(i) => f.cols[i] = col,
            Err(_) => {
                f.names.push(name.to_string());
                f.cols.push(col);
            }
        }
        Ok(f)
    }

    /// Renomeia uma coluna.
    pub fn rename(&self, old: &str, new: &str) -> Result<Frame, String> {
        let i = self.col_idx(old)?;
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
        if !matches!(agg, "sum" | "mean" | "min" | "max" | "count") {
            return Err(format!("{}: unknown aggregation `{agg}` (use sum/mean/min/max/count)", Code::E0533.as_str()));
        }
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
        Ok(Frame { names, cols })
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
        Ok(Frame { names: self.names.clone(), cols })
    }

    /// Substitui `Null` por `fill` em todas as colunas.
    pub fn fillna(&self, fill: Cell) -> Frame {
        let cols = self
            .cols
            .iter()
            .map(|c| c.iter().map(|x| if *x == Cell::Null { fill.clone() } else { x.clone() }).collect())
            .collect();
        Frame { names: self.names.clone(), cols }
    }

    /// Remove as linhas que tenham algum `Null`.
    pub fn dropna(&self) -> Frame {
        let keep: Vec<bool> =
            (0..self.nrows()).map(|r| self.cols.iter().all(|c| c[r] != Cell::Null)).collect();
        let cols = self
            .cols
            .iter()
            .map(|c| c.iter().zip(&keep).filter(|(_, &k)| k).map(|(v, _)| v.clone()).collect())
            .collect();
        Frame { names: self.names.clone(), cols }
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
            (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
            _ => match (a, b) {
                (Cell::Str(x), Cell::Str(y)) => x.cmp(y),
                _ => Ordering::Equal,
            },
        },
    }
}

/// Operação elemento-a-elemento entre duas colunas (mesmo comprimento). Não-numérico
/// ou comprimentos diferentes → `Null` nessa posição.
pub fn col_ewise(a: &[Cell], b: &[Cell], f: impl Fn(f64, f64) -> f64) -> Vec<Cell> {
    a.iter()
        .zip(b)
        .map(|(x, y)| match (x.as_f64(), y.as_f64()) {
            (Some(p), Some(q)) => Cell::Float(f(p, q)),
            _ => Cell::Null,
        })
        .collect()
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

/// Predicado de uma célula contra um valor (mesma semântica do `Column::gt/...`: nulos
/// e tipos incomparáveis → `false`).
fn pred(cell: &Cell, op: &str, val: &Cell) -> bool {
    use std::cmp::Ordering;
    match op {
        "eq" => cell == val,
        "ne" => cell != val,
        _ => {
            let ord = match (cell.as_f64(), val.as_f64()) {
                (Some(a), Some(b)) => a.partial_cmp(&b),
                _ => match (cell, val) {
                    (Cell::Str(a), Cell::Str(b)) => Some(a.cmp(b)),
                    _ => None,
                },
            };
            match ord {
                Some(Ordering::Greater) => matches!(op, "gt" | "ge"),
                Some(Ordering::Less) => matches!(op, "lt" | "le"),
                Some(Ordering::Equal) => matches!(op, "ge" | "le"),
                None => false,
            }
        }
    }
}

/// Coluna derivada `esquerda op direita` (aritmética; não-numérico → `Null`).
fn derive(f: &Frame, left: &str, op: &str, right: &WcArg) -> Result<Vec<Cell>, String> {
    let lc = f.column(left)?;
    let opf: fn(f64, f64) -> f64 = match op {
        "+" => |a, b| a + b,
        "-" => |a, b| a - b,
        "*" => |a, b| a * b,
        "/" => |a, b| a / b,
        _ => return Err(format!("E0533: unknown with_column op `{op}` (use + - * /)")),
    };
    match right {
        WcArg::Col(r) => Ok(col_ewise(lc, f.column(r)?, opf)),
        WcArg::Scalar(s) => {
            let sv = s.as_f64();
            Ok(lc.iter()
                .map(|c| match (c.as_f64(), sv) {
                    (Some(a), Some(b)) => Cell::Float(opf(a, b)),
                    _ => Cell::Null,
                })
                .collect())
        }
    }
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
                    let mask: Vec<bool> = f.column(col)?.iter().map(|c| pred(c, op, val)).collect();
                    f.filter(&mask)?
                }
                LazyOp::GroupBy(k, a) => f.group_by(k, a)?,
                LazyOp::Sort(b, d) => f.sort(b, *d)?,
                LazyOp::Head(n) => f.head(*n),
                LazyOp::Dropna => f.dropna(),
                LazyOp::Fillna(c) => f.fillna(c.clone()),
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

/// Agrega as linhas `rows` de uma coluna segundo `op`.
fn aggregate(col: &[Cell], rows: &[usize], op: &str) -> Cell {
    if op == "count" {
        return Cell::Int(rows.iter().filter(|&&r| col[r] != Cell::Null).count() as i64);
    }
    let nums: Vec<f64> = rows.iter().filter_map(|&r| col[r].as_f64()).collect();
    if nums.is_empty() {
        return Cell::Null;
    }
    let v = match op {
        "sum" => nums.iter().sum(),
        "mean" => nums.iter().sum::<f64>() / nums.len() as f64,
        "min" => nums.iter().copied().fold(f64::INFINITY, f64::min),
        "max" => nums.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        _ => return Cell::Null,
    };
    Cell::Float(v)
}

/// Agrega uma coluna inteira (para `frame.sum("col")` etc.).
pub fn agg_column(col: &[Cell], op: &str) -> Result<Cell, String> {
    let all: Vec<usize> = (0..col.len()).collect();
    match op {
        "sum" | "mean" | "min" | "max" | "count" => Ok(aggregate(col, &all, op)),
        _ => Err(format!("{}: unknown aggregation `{op}`", Code::E0533.as_str())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_tensor_e_from_tensor_round_trip() {
        // df numérico → Tensor [n, c] row-major → df de volta.
        let f = Frame {
            names: vec!["a".into(), "b".into(), "name".into()],
            cols: vec![
                vec![Cell::Int(1), Cell::Int(3)],
                vec![Cell::Float(2.0), Cell::Float(4.0)],
                vec![Cell::Str("x".into()), Cell::Str("y".into())],
            ],
        };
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
        let filled = f.fillna(Cell::Int(0));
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

    /// REGRESSÃO (painel McKinney): `to_tensor()` (auto) só pega colunas DENSAMENTE numéricas, por
    /// isso uma coluna numérica-ANULÁVEL é ignorada em vez de rebentar; o resultado é sempre
    /// materializável. A coluna densa `n` entra; `x` (tem null) e `cat` (texto) ficam de fora.
    #[test]
    fn to_tensor_auto_ignora_colunas_anulaveis_e_nao_numericas() {
        let f = Frame::from_cols(vec![
            ("n".into(), vec![Cell::Int(1), Cell::Int(2), Cell::Int(3)]),
            ("x".into(), vec![Cell::Float(1.0), Cell::Null, Cell::Float(3.0)]),
            ("cat".into(), vec![Cell::Str("a".into()), Cell::Str("b".into()), Cell::Str("c".into())]),
        ])
        .unwrap();
        let t = f.to_tensor(&[]).expect("auto to_tensor deve ter sucesso, ignorando x/cat");
        assert_eq!(t.shape, vec![3, 1]); // só `n`
        assert_eq!(t.data, vec![1.0, 2.0, 3.0]);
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
        for rank in 0..3 {
            let (start, len) = parts[rank];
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
}
