//! Interop **Arrow/Parquet** para o [`Frame`] (feature `parquet`).
//!
//! Converte o `Frame` colunar da Ayize de/para `arrow::RecordBatch` (zero-copy do
//! lado do Arrow) e lê/escreve ficheiros Parquet. É a ponte para o ecossistema de
//! dados (o pedido do McKinney). Só compila com `--features parquet`.

use crate::codes::{err, Code};
use crate::frame::{Cell, Frame};
use std::fs::File;
use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, BooleanArray, Float64Array, Int16Array, Int32Array, Int64Array,
    Float32Array, Int8Array, LargeStringArray, StringArray, TimestampMicrosecondArray,
    TimestampMillisecondArray, TimestampNanosecondArray, TimestampSecondArray, Date32Array, Date64Array,
};
use arrow::datatypes::{DataType, Field, Schema, TimeUnit};
use arrow::record_batch::RecordBatch;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::arrow::ArrowWriter;

fn map_err(e: impl std::fmt::Display) -> String {
    err(Code::E0610, e.to_string())
}

/// Erro de I/O de ficheiro (abrir/criar) — código próprio (E0536), distinto do interop.
fn io_err(e: impl std::fmt::Display) -> String {
    err(Code::E0536, e.to_string())
}

/// Tipo Arrow de uma coluna, varrendo a coluna INTEIRA (não só a 1ª célula) para não
/// perder dados: int+float → Float64 (a via float aceita ints); qualquer não-numérico
/// (ou mistura com bool) → Utf8 (stringifica). Tudo-bool → Boolean; vazia/só-null → Utf8.
fn arrow_type(col: &[Cell]) -> DataType {
    let (mut has_int, mut has_float, mut has_bool, mut has_str, mut has_time) = (false, false, false, false, false);
    for c in col {
        match c {
            Cell::Int(_) => has_int = true,
            Cell::Float(_) => has_float = true,
            Cell::Bool(_) => has_bool = true,
            Cell::Str(_) => has_str = true,
            Cell::Time(_) => has_time = true,
            Cell::Null => {}
        }
    }
    let numeric = has_int || has_float;
    if has_str || (has_bool && numeric) || (has_time && (has_bool || numeric)) {
        DataType::Utf8 // misto/heterogéneo → texto (sem perda)
    } else if has_time {
        DataType::Timestamp(TimeUnit::Nanosecond, Some("UTC".into()))
    } else if has_bool {
        DataType::Boolean
    } else if has_float {
        DataType::Float64 // promove int→float quando há floats (a via float aceita ints)
    } else if has_int {
        DataType::Int64
    } else {
        DataType::Utf8 // vazia ou só-null
    }
}

/// Constrói uma `ArrayRef` Arrow a partir de uma coluna de `Cell` (com nulls).
fn to_array(col: &[Cell], ty: &DataType) -> ArrayRef {
    match ty {
        DataType::Int64 => {
            let v: Vec<Option<i64>> = col
                .iter()
                .map(|c| match c {
                    Cell::Int(i) => Some(*i),
                    _ => None,
                })
                .collect();
            Arc::new(Int64Array::from(v))
        }
        DataType::Float64 => {
            let v: Vec<Option<f64>> = col.iter().map(Cell::as_f64).collect();
            Arc::new(Float64Array::from(v))
        }
        DataType::Boolean => {
            let v: Vec<Option<bool>> = col
                .iter()
                .map(|c| match c {
                    Cell::Bool(b) => Some(*b),
                    _ => None,
                })
                .collect();
            Arc::new(BooleanArray::from(v))
        }
        DataType::Timestamp(..) => {
            let v: Vec<Option<i64>> = col.iter().map(|c| if let Cell::Time(t) = c { Some(*t) } else { None }).collect();
            Arc::new(TimestampNanosecondArray::from(v).with_timezone("UTC"))
        }
        _ => {
            let v: Vec<Option<String>> = col
                .iter()
                .map(|c| match c {
                    Cell::Null => None,
                    Cell::Str(s) => Some(s.clone()),
                    other => Some(other.display()),
                })
                .collect();
            Arc::new(StringArray::from(v))
        }
    }
}

/// `Frame` → `RecordBatch`.
pub fn frame_to_batch(f: &Frame) -> Result<RecordBatch, String> {
    let mut fields = Vec::with_capacity(f.ncols());
    let mut cols: Vec<ArrayRef> = Vec::with_capacity(f.ncols());
    for (name, col) in f.names.iter().zip(&f.cols) {
        let ty = arrow_type(col);
        fields.push(Field::new(name, ty.clone(), true));
        cols.push(to_array(col, &ty));
    }
    RecordBatch::try_new(Arc::new(Schema::new(fields)), cols).map_err(map_err)
}

/// Instantes do Arrow em nanossegundos. Sem fuso contam como UTC, a regra do `datetime`; com fuso, o
/// Arrow já os guarda em UTC. Um que não caiba (antes de 1677, depois de 2262) é um erro.
fn times(a: &ArrayRef, v: impl Fn(usize) -> i64, nanos_each: i64) -> Result<Vec<Cell>, String> {
    (0..a.len())
        .map(|i| {
            if a.is_null(i) {
                return Ok(Cell::Null);
            }
            v(i).checked_mul(nanos_each).map(Cell::Time).ok_or_else(|| {
                err(Code::E0563, format!("parquet: row {i} has a date outside 1677-2262, which datetime cannot hold"))
            })
        })
        .collect()
}

/// Extrai uma coluna de `Cell` de uma `ArrayRef` Arrow. Um tipo Arrow não mapeado (Decimal,
/// List, …) é um ERRO — antes virava uma coluna toda-`Null` em SILÊNCIO (o nº de linhas
/// sobrevivia, mas os dados desapareciam sem diagnóstico: corrupção silenciosa — painel McKinney).
fn from_array(a: &ArrayRef) -> Result<Vec<Cell>, String> {
    let n = a.len();
    let null_at = |i: usize| a.is_null(i);
    let cells = if let Some(arr) = a.as_any().downcast_ref::<Int64Array>() {
        (0..n).map(|i| if null_at(i) { Cell::Null } else { Cell::Int(arr.value(i)) }).collect()
    } else if let Some(arr) = a.as_any().downcast_ref::<Float64Array>() {
        (0..n).map(|i| if null_at(i) { Cell::Null } else { Cell::Float(arr.value(i)) }).collect()
    } else if let Some(arr) = a.as_any().downcast_ref::<BooleanArray>() {
        (0..n).map(|i| if null_at(i) { Cell::Null } else { Cell::Bool(arr.value(i)) }).collect()
    } else if let Some(arr) = a.as_any().downcast_ref::<StringArray>() {
        (0..n).map(|i| if null_at(i) { Cell::Null } else { Cell::Str(arr.value(i).to_string()) }).collect()
    // ── Coercions para tipos comuns do mundo real (McKinney review) ───────────
    // Int32/16/8 → Int64 (sem perda: todos os valores Int32 cabem em i64)
    } else if let Some(arr) = a.as_any().downcast_ref::<Int32Array>() {
        (0..n).map(|i| if null_at(i) { Cell::Null } else { Cell::Int(arr.value(i) as i64) }).collect()
    } else if let Some(arr) = a.as_any().downcast_ref::<Int16Array>() {
        (0..n).map(|i| if null_at(i) { Cell::Null } else { Cell::Int(arr.value(i) as i64) }).collect()
    } else if let Some(arr) = a.as_any().downcast_ref::<Int8Array>() {
        (0..n).map(|i| if null_at(i) { Cell::Null } else { Cell::Int(arr.value(i) as i64) }).collect()
    // Float32 → Float64 (pequena perda de precisão, aceitável)
    } else if let Some(arr) = a.as_any().downcast_ref::<Float32Array>() {
        (0..n).map(|i| if null_at(i) { Cell::Null } else { Cell::Float(arr.value(i) as f64) }).collect()
    // LargeUtf8 → Str
    } else if let Some(arr) = a.as_any().downcast_ref::<LargeStringArray>() {
        (0..n).map(|i| if null_at(i) { Cell::Null } else { Cell::Str(arr.value(i).to_string()) }).collect()
    } else if let Some(arr) = a.as_any().downcast_ref::<Date32Array>() {
        times(a, |i| arr.value(i).into(), 86_400_000_000_000)?
    } else if let Some(arr) = a.as_any().downcast_ref::<Date64Array>() {
        times(a, |i| arr.value(i), 1_000_000)?
    } else if let Some(arr) = a.as_any().downcast_ref::<TimestampNanosecondArray>() {
        times(a, |i| arr.value(i), 1)?
    } else if let Some(arr) = a.as_any().downcast_ref::<TimestampMicrosecondArray>() {
        times(a, |i| arr.value(i), 1_000)?
    } else if let Some(arr) = a.as_any().downcast_ref::<TimestampMillisecondArray>() {
        times(a, |i| arr.value(i), 1_000_000)?
    } else if let Some(arr) = a.as_any().downcast_ref::<TimestampSecondArray>() {
        times(a, |i| arr.value(i), 1_000_000_000)?
    } else {
        // Tipo realmente não suportado → retornar Err em vez de silêncio
        return Err(err(Code::E0563,
            format!("parquet: unsupported Arrow column type {:?} — use select() to drop or cast before loading", a.data_type())));
    };
    Ok(cells)
}

/// `RecordBatch` → `Frame`. Erro num tipo de coluna não suportado, nomeando a coluna.
pub fn batch_to_frame(b: &RecordBatch) -> Result<Frame, String> {
    let schema = b.schema();
    let names: Vec<String> = schema.fields().iter().map(|f| f.name().clone()).collect();
    let mut cols = Vec::with_capacity(b.num_columns());
    for (i, name) in names.iter().enumerate() {
        cols.push(from_array(b.column(i)).map_err(|e| format!("{e} (column `{name}`)"))?);
    }
    Ok(Frame::new(names, cols))
}

/// Escreve o `Frame` num ficheiro Parquet.
pub fn write_parquet(f: &Frame, path: &str) -> Result<(), String> {
    let batch = frame_to_batch(f)?;
    let file = File::create(path).map_err(io_err)?;
    let mut writer = ArrowWriter::try_new(file, batch.schema(), None).map_err(map_err)?;
    writer.write(&batch).map_err(map_err)?;
    writer.close().map_err(map_err)?;
    Ok(())
}

/// Lê um `Frame` de um ficheiro Parquet (concatena todos os row-groups). Os nomes das
/// colunas vêm do SCHEMA (não do 1.º batch), por isso um ficheiro vazio (zero row-groups)
/// devolve um frame de 0 linhas com as colunas certas — não um frame 0×0 sem schema.
pub fn read_parquet(path: &str) -> Result<Frame, String> {
    let file = File::open(path).map_err(io_err)?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(file).map_err(map_err)?;
    let schema = builder.schema().clone();
    let names: Vec<String> = schema.fields().iter().map(|f| f.name().clone()).collect();
    let mut cols: Vec<Vec<Cell>> = vec![Vec::new(); names.len()];
    let reader = builder.build().map_err(map_err)?;
    for batch in reader {
        let batch = batch.map_err(map_err)?;
        for (i, col) in cols.iter_mut().enumerate() {
            let cells = from_array(batch.column(i))
                .map_err(|e| format!("{e} (column `{}`)", names[i]))?;
            col.extend(cells);
        }
    }
    Ok(Frame::new(names, cols))
}

// ── Em lotes (AEP-0035): `data.scan_parquet`/`scan_ipc` e `data.sink_parquet` ──────────────────

use crate::scan::{project, FrameSource, Loc, TempTarget};
use std::path::Path;

/// A fonte de lotes de um ficheiro Parquet ou Arrow IPC: puxa um `RecordBatch` de cada vez e
/// corta-o em lotes de no máximo `batch_rows` linhas.
pub struct ArrowScan {
    reader: Box<dyn Iterator<Item = Result<RecordBatch, arrow::error::ArrowError>>>,
    pending: Option<(RecordBatch, usize)>,
    batch_rows: usize,
    columns: Option<Vec<String>>,
    path: String,
    batch: usize,
}

impl FrameSource for ArrowScan {
    fn next_frame(&mut self) -> Result<Option<Frame>, String> {
        loop {
            if let Some((b, off)) = self.pending.take() {
                if off < b.num_rows() {
                    let len = (b.num_rows() - off).min(self.batch_rows);
                    let part = b.slice(off, len);
                    if off + len < b.num_rows() {
                        self.pending = Some((b, off + len));
                    }
                    self.batch += 1;
                    let f = batch_to_frame(&part)?;
                    return project(f, self.columns.as_deref()).map(Some);
                }
            }
            match self.reader.next() {
                None => return Ok(None),
                Some(Ok(b)) => self.pending = Some((b, 0)),
                Some(Err(e)) => {
                    return Err(err(
                        Code::E0610,
                        format!("scan: '{}' failed after batch {}: {e}", self.path, self.batch),
                    ))
                }
            }
        }
    }
}

/// As posições de `columns` no esquema, ou um erro com as colunas que existem.
fn column_indices(schema: &Schema, columns: &[String], path: &Path) -> Result<Vec<usize>, String> {
    let names: Vec<&str> = schema.fields().iter().map(|f| f.name().as_str()).collect();
    let mut idx = Vec::with_capacity(columns.len());
    for c in columns {
        match names.iter().position(|n| n == c) {
            Some(i) => idx.push(i),
            None => {
                return Err(err(
                    Code::E0533,
                    format!("scan: no column `{c}` in '{}' (columns: {})", path.display(), names.join(", ")),
                ))
            }
        }
    }
    idx.sort_unstable();
    idx.dedup();
    Ok(idx)
}

/// Abre um Parquet para ler em lotes. Só as `columns` pedidas são descodificadas (projecção nas
/// colunas do ficheiro), e cada lote tem no máximo `batch_rows` linhas. Os row groups cujas
/// estatísticas min/max mostram que nenhuma linha satisfaz `preds` (o `where:`) não são lidos;
/// as linhas dos que se lêem não são filtradas.
pub fn open_parquet_scan(
    loc: impl Into<Loc>,
    columns: Option<Vec<String>>,
    batch_rows: usize,
    preds: &[crate::scan::Pred],
) -> Result<ArrowScan, String> {
    let loc = loc.into();
    let label = loc.to_string();
    match &loc {
        Loc::Local(p) => {
            let file = File::open(p).map_err(|e| io_err(format!("scan_parquet: '{label}': {e}")))?;
            parquet_scan_from(file, &label, columns, batch_rows, preds)
        }
        Loc::S3(c, u) => {
            let obj = crate::s3::S3Object::open(c.clone(), u.clone())?;
            parquet_scan_from(S3Chunks::open(obj)?, &label, columns, batch_rows, preds)
        }
    }
    .map(|(s, _)| s)
}

/// Bytes por pedido dentro de um *column chunk* remoto.
const S3_WINDOW: u64 = 4 * 1024 * 1024;

/// Um Parquet no S3. O leitor do `parquet` pede cada página em separado (o cabeçalho e depois os
/// dados), o que seria um pedido HTTP por página. Aqui cada *column chunk* em leitura tem uma
/// janela de até [`S3_WINDOW`] bytes, que nunca passa do fim do *chunk*: não se lê uma coluna nem
/// um row group que não foram pedidos, e a memória é uma janela por coluna.
#[derive(Clone)]
struct S3Chunks {
    obj: crate::s3::S3Object,
    /// `(início, fim)` de cada column chunk do ficheiro, por ordem.
    ranges: Arc<Vec<(u64, u64)>>,
    /// As janelas, pela posição do chunk em `ranges`: `(início, bytes)`.
    windows: Arc<std::sync::Mutex<std::collections::HashMap<usize, (u64, bytes::Bytes)>>>,
}

impl S3Chunks {
    fn open(obj: crate::s3::S3Object) -> Result<S3Chunks, String> {
        let mut s = S3Chunks { obj, ranges: Arc::default(), windows: Arc::default() };
        let meta = parquet::file::metadata::ParquetMetaDataReader::new()
            .parse_and_finish(&s)
            .map_err(|e| map_err(format!("scan_parquet: '{}': {e}", s.obj.url)))?;
        let mut r: Vec<(u64, u64)> = meta
            .row_groups()
            .iter()
            .flat_map(|g| g.columns())
            .map(|c| {
                let (start, len) = c.byte_range();
                (start, start.saturating_add(len))
            })
            .collect();
        r.sort_unstable();
        s.ranges = Arc::new(r);
        Ok(s)
    }

    /// No máximo `want` bytes a partir de `start`; menos, só quando a janela ou o chunk acabam.
    fn at(&self, start: u64, want: usize) -> Result<bytes::Bytes, String> {
        let i = self.ranges.partition_point(|(s, _)| *s <= start);
        let Some(i) = i.checked_sub(1).filter(|i| start < self.ranges[*i].1) else {
            // Fora dos dados (o footer): pede-se exactamente isso.
            let n = (want as u64).min(self.obj.len.saturating_sub(start)) as usize;
            return self.obj.get_range(start, n).map(Into::into);
        };
        let end = self.ranges[i].1.min(self.obj.len);
        let mut ws = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        let hit = ws.get(&i).is_some_and(|(s, b)| start >= *s && start < *s + b.len() as u64);
        if !hit {
            let n = (end.saturating_sub(start)).min(S3_WINDOW.max(want as u64)) as usize;
            ws.insert(i, (start, self.obj.get_range(start, n)?.into()));
        }
        let Some((s, b)) = ws.get(&i) else { return Ok(bytes::Bytes::new()) };
        let off = (start - s) as usize;
        let out = b.slice(off..b.len().min(off + want));
        if start + out.len() as u64 >= end {
            ws.remove(&i); // o chunk acabou: liberta a janela
        }
        Ok(out)
    }
}

impl parquet::file::reader::Length for S3Chunks {
    fn len(&self) -> u64 {
        self.obj.len
    }
}

struct S3ChunkRead {
    src: S3Chunks,
    pos: u64,
}

impl std::io::Read for S3ChunkRead {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() || self.pos >= self.src.obj.len {
            return Ok(0);
        }
        let b = self.src.at(self.pos, buf.len()).map_err(std::io::Error::other)?;
        buf[..b.len()].copy_from_slice(&b);
        self.pos += b.len() as u64;
        Ok(b.len())
    }
}

impl parquet::file::reader::ChunkReader for S3Chunks {
    type T = S3ChunkRead;

    fn get_read(&self, start: u64) -> parquet::errors::Result<S3ChunkRead> {
        Ok(S3ChunkRead { src: self.clone(), pos: start })
    }

    fn get_bytes(&self, start: u64, length: usize) -> parquet::errors::Result<bytes::Bytes> {
        let ext = |e: String| parquet::errors::ParquetError::General(e);
        if length == 0 {
            return Ok(bytes::Bytes::new());
        }
        let first = self.at(start, length).map_err(ext)?;
        if first.len() == length {
            return Ok(first);
        }
        let mut out = first.to_vec();
        while out.len() < length {
            let b = self.at(start + out.len() as u64, length - out.len()).map_err(ext)?;
            if b.is_empty() {
                return Err(parquet::errors::ParquetError::EOF(format!(
                    "expected {length} bytes at {start}, the object has {}",
                    self.obj.len
                )));
            }
            out.extend_from_slice(&b);
        }
        Ok(out.into())
    }
}

/// Quantos row groups um `scan_parquet` lê, de quantos.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowGroups {
    pub read: usize,
    pub total: usize,
}

/// [`open_parquet_scan`] sobre qualquer fonte de bytes do Parquet (um `File`, ou nos testes um
/// leitor que conta os bytes pedidos).
pub fn parquet_scan_from<R: parquet::file::reader::ChunkReader + 'static>(
    reader: R,
    label: &str,
    columns: Option<Vec<String>>,
    batch_rows: usize,
    preds: &[crate::scan::Pred],
) -> Result<(ArrowScan, RowGroups), String> {
    let mut builder = ParquetRecordBatchReaderBuilder::try_new(reader)
        .map_err(|e| map_err(format!("scan_parquet: '{label}': {e}")))?;
    let path = Path::new(label);
    if let Some(cols) = &columns {
        let idx = column_indices(builder.schema(), cols, path)?;
        let mask = parquet::arrow::ProjectionMask::roots(builder.parquet_schema(), idx);
        builder = builder.with_projection(mask);
    }
    let total = builder.metadata().num_row_groups();
    let mut read = total;
    if !preds.is_empty() {
        let leaves = pred_leaves(builder.schema(), builder.parquet_schema(), preds, label)?;
        let keep: Vec<usize> = builder
            .metadata()
            .row_groups()
            .iter()
            .enumerate()
            .filter(|(_, rg)| {
                leaves.iter().all(|(leaf, p)| match rg.column(*leaf).statistics() {
                    Some(st) => match min_max(st) {
                        Some((lo, hi)) => crate::scan::may_match(&lo, &hi, p.op, &p.value),
                        None => true,
                    },
                    None => true,
                })
            })
            .map(|(i, _)| i)
            .collect();
        read = keep.len();
        builder = builder.with_row_groups(keep);
    }
    let reader = builder.with_batch_size(batch_rows).build().map_err(map_err)?;
    Ok((
        ArrowScan {
            reader: Box::new(reader),
            pending: None,
            batch_rows,
            columns,
            path: label.to_string(),
            batch: 0,
        },
        RowGroups { read, total },
    ))
}

/// A folha do esquema Parquet de cada termo do `where:`, depois de verificar que a coluna existe e
/// que o tipo dela se compara com o valor (um `where` sobre um nome errado ou com um tipo que nunca
/// casa é um engano do programa, não um filtro que não salta nada).
fn pred_leaves<'a>(
    schema: &Schema,
    pq: &parquet::schema::types::SchemaDescriptor,
    preds: &'a [crate::scan::Pred],
    label: &str,
) -> Result<Vec<(usize, &'a crate::scan::Pred)>, String> {
    use crate::scan::Bound;
    let mut out = Vec::with_capacity(preds.len());
    for p in preds {
        let field = schema.field_with_name(&p.column).map_err(|_| {
            let names: Vec<&str> = schema.fields().iter().map(|f| f.name().as_str()).collect();
            err(
                Code::E0533,
                format!("scan_parquet where: no column `{}` in '{label}' (columns: {})", p.column, names.join(", ")),
            )
        })?;
        let dt = field.data_type();
        let numeric = matches!(
            dt,
            DataType::Int8
                | DataType::Int16
                | DataType::Int32
                | DataType::Int64
                | DataType::UInt8
                | DataType::UInt16
                | DataType::Float32
                | DataType::Float64
        );
        let text = matches!(dt, DataType::Utf8 | DataType::LargeUtf8);
        let ok = match &p.value {
            Bound::Int(_) | Bound::Float(_) => numeric,
            Bound::Str(_) => text,
            Bound::Bool(_) => matches!(dt, DataType::Boolean),
        };
        if !ok {
            let what = match &p.value {
                Bound::Int(_) => "an int",
                Bound::Float(_) => "a float",
                Bound::Str(_) => "a string",
                Bound::Bool(_) => "a bool",
            };
            return Err(err(
                Code::E0562,
                format!(
                    "scan_parquet where: column `{}` is {dt}, it cannot be compared with {what} ({} {})",
                    p.column,
                    p.op.as_str(),
                    bound_text(&p.value)
                ),
            ));
        }
        let leaf = pq
            .columns()
            .iter()
            .position(|c| c.path().parts() == [p.column.as_str()])
            .ok_or_else(|| err(Code::E0562, format!("scan_parquet where: column `{}` is nested", p.column)))?;
        out.push((leaf, p));
    }
    Ok(out)
}

fn bound_text(b: &crate::scan::Bound) -> String {
    use crate::scan::Bound;
    match b {
        Bound::Int(i) => i.to_string(),
        Bound::Float(f) => f.to_string(),
        Bound::Str(s) => format!("{s:?}"),
        Bound::Bool(b) => b.to_string(),
    }
}

/// O mínimo e o máximo de uma estatística, se existem e se a ordem é conhecida.
fn min_max(st: &parquet::file::statistics::Statistics) -> Option<(crate::scan::Stat, crate::scan::Stat)> {
    use crate::scan::Stat;
    use parquet::file::statistics::Statistics as S;
    // Estatísticas no formato antigo podem ter sido ordenadas com sinal (texto, inteiros sem
    // sinal): sem a certeza da ordem, não se salta.
    if st.is_min_max_deprecated() {
        return None;
    }
    Some(match st {
        S::Boolean(v) => (Stat::Bool(*v.min_opt()?), Stat::Bool(*v.max_opt()?)),
        S::Int32(v) => (Stat::Int(*v.min_opt()? as i64), Stat::Int(*v.max_opt()? as i64)),
        S::Int64(v) => (Stat::Int(*v.min_opt()?), Stat::Int(*v.max_opt()?)),
        S::Float(v) => (Stat::Float(*v.min_opt()? as f64), Stat::Float(*v.max_opt()? as f64)),
        S::Double(v) => (Stat::Float(*v.min_opt()?), Stat::Float(*v.max_opt()?)),
        S::ByteArray(v) => (Stat::Bytes(v.min_opt()?.data().to_vec()), Stat::Bytes(v.max_opt()?.data().to_vec())),
        _ => return None,
    })
}

/// Abre um ficheiro Arrow IPC (formato *file*, o `.arrow`/`.feather` v2) para ler em lotes.
pub fn open_ipc_scan(
    loc: impl Into<Loc>,
    columns: Option<Vec<String>>,
    batch_rows: usize,
) -> Result<ArrowScan, String> {
    match &loc.into() {
        Loc::Local(p) => ipc_scan(
            || File::open(p).map_err(|e| io_err(format!("scan_ipc: '{}': {e}", p.display()))),
            p,
            columns,
            batch_rows,
        ),
        Loc::S3(c, u) => {
            let obj = crate::s3::S3Object::open(c.clone(), u.clone())?;
            ipc_scan(|| Ok(obj.reader(0)), Path::new(&u.to_string()), columns, batch_rows)
        }
    }
}

fn ipc_scan<R: std::io::Read + std::io::Seek + 'static>(
    open: impl Fn() -> Result<R, String>,
    path: &Path,
    columns: Option<Vec<String>>,
    batch_rows: usize,
) -> Result<ArrowScan, String> {
    let file = open()?;
    let probe = arrow::ipc::reader::FileReader::try_new_buffered(file, None)
        .map_err(|e| map_err(format!("scan_ipc: '{}': {e}", path.display())))?;
    let projection = match &columns {
        Some(cols) => Some(column_indices(&probe.schema(), cols, path)?),
        None => None,
    };
    drop(probe);
    let file = open()?;
    let reader = arrow::ipc::reader::FileReader::try_new_buffered(file, projection)
        .map_err(|e| map_err(format!("scan_ipc: '{}': {e}", path.display())))?;
    Ok(ArrowScan {
        reader: Box::new(reader),
        pending: None,
        batch_rows,
        columns,
        path: path.display().to_string(),
        batch: 0,
    })
}

/// Escreve um `Frame` num ficheiro Arrow IPC (formato *file*). Usado nos testes e na doc.
pub fn write_ipc(f: &Frame, path: &str) -> Result<(), String> {
    let batch = frame_to_batch(f)?;
    let file = File::create(path).map_err(io_err)?;
    let mut w = arrow::ipc::writer::FileWriter::try_new(file, &batch.schema()).map_err(map_err)?;
    w.write(&batch).map_err(map_err)?;
    w.finish().map_err(map_err)?;
    Ok(())
}

/// Um lote cabe na coluna do esquema `target` sem perder dados? Os casos aceites: o mesmo tipo,
/// uma coluna só com nulls, int numa coluna float (como o `read_parquet` promove), e qualquer coisa
/// numa coluna de texto (escrita como texto, sem perda).
fn fits(target: &DataType, col: &[Cell]) -> bool {
    let own = arrow_type(col);
    own == *target
        || col.iter().all(|c| matches!(c, Cell::Null))
        || (*target == DataType::Float64 && own == DataType::Int64)
        || *target == DataType::Utf8
}

/// `data.sink_parquet`: escreve lotes com o mesmo esquema num Parquet, à medida que chegam. O
/// esquema vem do primeiro lote.
pub struct ParquetSink {
    target: Option<TempTarget>,
    file: Option<File>,
    writer: Option<ArrowWriter<File>>,
    schema: Option<Arc<Schema>>,
    row_group_rows: usize,
    batch: usize,
    rows: u64,
}

impl ParquetSink {
    pub fn create(path: &str, row_group_rows: usize) -> Result<ParquetSink, String> {
        let (target, file) = TempTarget::create(path)?;
        Ok(ParquetSink {
            target: Some(target),
            file: Some(file),
            writer: None,
            schema: None,
            row_group_rows,
            batch: 0,
            rows: 0,
        })
    }

    pub fn write(&mut self, f: &Frame) -> Result<(), String> {
        self.batch += 1;
        let batch = match &self.schema {
            None => {
                let b = frame_to_batch(f)?;
                let props = parquet::file::properties::WriterProperties::builder()
                    .set_max_row_group_row_count(Some(self.row_group_rows))
                    .build();
                let file = self.file.take().ok_or_else(|| map_err("sink_parquet: already closed"))?;
                self.writer = Some(ArrowWriter::try_new(file, b.schema(), Some(props)).map_err(map_err)?);
                self.schema = Some(b.schema());
                b
            }
            Some(schema) => {
                let names: Vec<&String> = schema.fields().iter().map(|x| x.name()).collect();
                if names.len() != f.names.len() || names.iter().zip(&f.names).any(|(a, b)| *a != b) {
                    return Err(err(
                        Code::E0562,
                        format!(
                            "sink_parquet: batch {} has columns [{}], the first batch had [{}]",
                            self.batch,
                            f.names.join(", "),
                            names.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
                        ),
                    ));
                }
                let mut cols = Vec::with_capacity(f.ncols());
                for (field, col) in schema.fields().iter().zip(&f.cols) {
                    if !fits(field.data_type(), col) {
                        return Err(err(
                            Code::E0562,
                            format!(
                                "sink_parquet: in batch {}, column `{}` is {:?} but the first batch made it {:?} \
                                 — fix its type for every batch (e.g. scan_csv(..., dtype: {{\"{}\": \"float\"}}))",
                                self.batch,
                                field.name(),
                                arrow_type(col),
                                field.data_type(),
                                field.name()
                            ),
                        ));
                    }
                    cols.push(to_array(col, field.data_type()));
                }
                RecordBatch::try_new(schema.clone(), cols).map_err(map_err)?
            }
        };
        self.writer
            .as_mut()
            .ok_or_else(|| map_err("sink_parquet: already closed"))?
            .write(&batch)
            .map_err(map_err)?;
        self.rows += f.nrows() as u64;
        Ok(())
    }

    /// Fecha e publica o ficheiro. Devolve o número de linhas escritas. Sem nenhum lote não há
    /// esquema para escrever: erro, e o destino fica como estava.
    pub fn finish(mut self) -> Result<u64, String> {
        let w = self.writer.take().ok_or_else(|| {
            err(Code::E0546, "sink_parquet: the iterator produced no batches, so there is no schema to write")
        })?;
        w.close().map_err(map_err)?;
        if let Some(t) = self.target.take() {
            t.commit()?;
        }
        Ok(self.rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_parquet() {
        let f = Frame::from_csv_rows(vec![
            vec!["n".into(), "x".into(), "ok".into()],
            vec!["1".into(), "1.5".into(), "true".into()],
            vec!["2".into(), "".into(), "false".into()], // x tem null
        ])
        .unwrap();
        let path = std::env::temp_dir().join("ayize_rt.parquet");
        let p = path.to_str().unwrap();
        write_parquet(&f, p).unwrap();
        let g = read_parquet(p).unwrap();
        assert_eq!(g.names, vec!["n", "x", "ok"]);
        assert_eq!(g.nrows(), 2);
        assert_eq!(g.column("n").unwrap()[0], Cell::Int(1)); // int preservado
        assert_eq!(g.column("x").unwrap()[1], Cell::Null); // null preservado
        assert_eq!(g.column("ok").unwrap()[0], Cell::Str("true".into())); // CSV infere string
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn coluna_heterogenea_int_float_nao_perde_dados() {
        // Regressão: uma coluna [Int(1), Float(2.5)] (1ª célula Int) era escrita como
        // Int64 e o 2.5 caía para null. Agora arrow_type varre tudo → Float64 (sem perda).
        let f = Frame::new(vec!["c".into()], vec![vec![Cell::Int(1), Cell::Float(2.5)]]);
        let path = std::env::temp_dir().join("ayize_het.parquet");
        let p = path.to_str().unwrap();
        write_parquet(&f, p).unwrap();
        let g = read_parquet(p).unwrap();
        assert_eq!(g.column("c").unwrap()[0], Cell::Float(1.0));
        assert_eq!(g.column("c").unwrap()[1], Cell::Float(2.5)); // preservado!
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn datas_do_arrow_sao_datetime() {
        // 2024-01-05 10:30, na unidade de cada tipo; um nulo a seguir.
        let s = 1_704_450_600i64;
        let day = 19_727i32;
        let want = |t: i64| vec![Cell::Time(t), Cell::Null];
        let cases: Vec<(ArrayRef, i64)> = vec![
            (Arc::new(TimestampSecondArray::from(vec![Some(s), None])), s * 1_000_000_000),
            (Arc::new(TimestampMillisecondArray::from(vec![Some(s * 1000 + 5), None])), s * 1_000_000_000 + 5_000_000),
            (Arc::new(TimestampMicrosecondArray::from(vec![Some(s * 1_000_000 + 5), None])), s * 1_000_000_000 + 5_000),
            (Arc::new(TimestampNanosecondArray::from(vec![Some(-1), None]).with_timezone("Europe/Lisbon")), -1),
            (Arc::new(Date32Array::from(vec![Some(day), None])), day as i64 * 86_400_000_000_000),
            (Arc::new(Date64Array::from(vec![Some(day as i64 * 86_400_000), None])), day as i64 * 86_400_000_000_000),
        ];
        for (a, t) in cases {
            assert_eq!(from_array(&a).unwrap(), want(t), "{:?}", a.data_type());
        }
        // O ano 9999, que muitas bases de dados usam como «sem fim», não cabe em nanossegundos.
        let fim: ArrayRef = Arc::new(Date32Array::from(vec![2_932_896]));
        assert!(from_array(&fim).unwrap_err().contains("1677-2262"));

        let f = Frame::new(vec!["dia".into()], vec![want(s * 1_000_000_000 + 7)]);
        let path = std::env::temp_dir().join(format!("ayize_datas_{}.parquet", std::process::id()));
        let p = path.to_str().unwrap();
        write_parquet(&f, p).unwrap();
        let g = read_parquet(p).unwrap();
        assert_eq!((g.schema(), &g.cols), (f.schema(), &f.cols));
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn parquet_vazio_mantem_colunas() {
        // Ficheiro com schema mas 0 linhas → frame de 0 linhas COM as colunas, não 0×0.
        let f = Frame::new(vec!["a".into(), "b".into()], vec![vec![], vec![]]);
        let path = std::env::temp_dir().join("ayize_empty.parquet");
        let p = path.to_str().unwrap();
        write_parquet(&f, p).unwrap();
        let g = read_parquet(p).unwrap();
        assert_eq!(g.names, vec!["a", "b"]);
        assert_eq!(g.nrows(), 0);
        let _ = std::fs::remove_file(p);
    }

    fn grande(n: i64) -> Frame {
        Frame::new(
            vec!["id".into(), "v".into()],
            vec![(0..n).map(Cell::Int).collect(), (0..n).map(|i| Cell::Float(i as f64 / 2.0)).collect()],
        )
    }

    #[test]
    fn scan_parquet_em_lotes_com_colunas() {
        let d = std::env::temp_dir().join(format!("ayize_scanpq_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("a.parquet");
        write_parquet(&grande(10), p.to_str().unwrap()).unwrap();
        let mut s = open_parquet_scan(&p, Some(vec!["v".into()]), 4, &[]).unwrap();
        let mut sizes = Vec::new();
        let mut sum = 0.0;
        while let Some(f) = s.next_frame().unwrap() {
            assert_eq!(f.names, vec!["v"]);
            sizes.push(f.nrows());
            sum += f.cols[0].iter().filter_map(Cell::as_f64).sum::<f64>();
        }
        assert_eq!(sizes, vec![4, 4, 2]);
        assert_eq!(sum, 22.5);
        let e = open_parquet_scan(&p, Some(vec!["x".into()]), 4, &[]).err().unwrap();
        assert!(e.contains("no column `x`") && e.contains("id, v"), "{e}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn scan_ipc_corta_os_lotes() {
        let d = std::env::temp_dir().join(format!("ayize_scanipc_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("a.arrow");
        write_ipc(&grande(7), p.to_str().unwrap()).unwrap();
        let mut s = open_ipc_scan(&p, Some(vec!["id".into()]), 3).unwrap();
        let mut got = Vec::new();
        while let Some(f) = s.next_frame().unwrap() {
            got.push(f.nrows());
            assert_eq!(f.names, vec!["id"]);
        }
        assert_eq!(got, vec![3, 3, 1]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn sink_parquet_ida_e_volta_e_tipos_que_divergem() {
        let d = std::env::temp_dir().join(format!("ayize_sinkpq_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("o.parquet");
        let mut sink = ParquetSink::create(p.to_str().unwrap(), 3).unwrap();
        sink.write(&grande(5)).unwrap();
        // int numa coluna float é aceite; a coluna `id` só com nulls também.
        sink.write(&Frame::new(
            vec!["id".into(), "v".into()],
            vec![vec![Cell::Null], vec![Cell::Int(7)]],
        ))
        .unwrap();
        assert_eq!(sink.finish().unwrap(), 6);
        // row_group_rows = 3: 6 linhas → 2 row groups.
        let meta = ParquetRecordBatchReaderBuilder::try_new(File::open(&p).unwrap()).unwrap();
        assert_eq!(meta.metadata().num_row_groups(), 2);
        let g = read_parquet(p.to_str().unwrap()).unwrap();
        assert_eq!(g.nrows(), 6);
        assert_eq!(g.column("v").unwrap()[5], Cell::Float(7.0));
        assert_eq!(g.column("id").unwrap()[5], Cell::Null);

        let q = d.join("bad.parquet");
        let mut sink = ParquetSink::create(q.to_str().unwrap(), 3).unwrap();
        sink.write(&grande(2)).unwrap();
        let e = sink
            .write(&Frame::new(vec!["id".into(), "v".into()], vec![vec![Cell::Float(1.5)], vec![Cell::Float(1.0)]]))
            .unwrap_err();
        assert!(e.contains("column `id` is Float64") && e.contains("Int64"), "{e}");
        drop(sink);
        assert!(!q.exists(), "a failed sink leaves no file");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Um `ChunkReader` que conta os bytes que o leitor de Parquet lhe pede.
    struct Contador {
        file: File,
        lidos: Arc<std::sync::atomic::AtomicU64>,
    }

    struct Leitura<R> {
        inner: R,
        lidos: Arc<std::sync::atomic::AtomicU64>,
    }

    impl<R: std::io::Read> std::io::Read for Leitura<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.lidos.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
            Ok(n)
        }
    }

    impl parquet::file::reader::Length for Contador {
        fn len(&self) -> u64 {
            self.file.len()
        }
    }

    impl parquet::file::reader::ChunkReader for Contador {
        type T = Leitura<std::io::BufReader<File>>;
        fn get_read(&self, start: u64) -> parquet::errors::Result<Self::T> {
            Ok(Leitura { inner: self.file.get_read(start)?, lidos: self.lidos.clone() })
        }
        fn get_bytes(&self, start: u64, length: usize) -> parquet::errors::Result<bytes::Bytes> {
            let b = self.file.get_bytes(start, length)?;
            self.lidos.fetch_add(b.len() as u64, std::sync::atomic::Ordering::Relaxed);
            Ok(b)
        }
    }

    #[test]
    fn where_que_exclui_90_por_cento_le_no_maximo_15_por_cento_dos_bytes() {
        use crate::scan::{Bound, Op, Pred};
        let p = std::env::temp_dir().join(format!("ayize_where_bytes_{}.parquet", std::process::id()));
        // 10 row groups de 1000 linhas; `id` cresce, por isso cada row group tem um intervalo próprio.
        let mut sink = ParquetSink::create(p.to_str().unwrap(), 1000).unwrap();
        for g in 0..10i64 {
            let ids: Vec<Cell> = (g * 1000..(g + 1) * 1000).map(Cell::Int).collect();
            let txt: Vec<Cell> = (g * 1000..(g + 1) * 1000).map(|i| Cell::Str(format!("linha {i:08} {}", i * 7919 % 10007))).collect();
            let f = Frame::from_cols(vec![("id".into(), ids), ("t".into(), txt)]).unwrap();
            sink.write(&f).unwrap();
        }
        sink.finish().unwrap();
        let tamanho = std::fs::metadata(&p).unwrap().len();

        let ler = |preds: &[Pred]| {
            let lidos = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let c = Contador { file: File::open(&p).unwrap(), lidos: lidos.clone() };
            let (mut s, rg) = parquet_scan_from(c, "t.parquet", None, 4096, preds).unwrap();
            let mut linhas = 0;
            let mut menor = i64::MAX;
            while let Some(f) = s.next_frame().unwrap() {
                linhas += f.nrows();
                if let Some(Cell::Int(i)) = f.column("id").unwrap().first() {
                    menor = menor.min(*i);
                }
            }
            (linhas, menor, rg, lidos.load(std::sync::atomic::Ordering::Relaxed))
        };

        let (linhas, _, rg, todos) = ler(&[]);
        assert_eq!((linhas, rg.read, rg.total), (10_000, 10, 10));
        assert!(todos >= tamanho * 9 / 10, "sem where lê o ficheiro: {todos} de {tamanho}");

        let w = [Pred { column: "id".into(), op: Op::Ge, value: Bound::Int(9000) }];
        let (linhas, menor, rg, bytes) = ler(&w);
        assert_eq!((linhas, menor, rg.read), (1000, 9000, 1));
        assert!(bytes * 100 <= tamanho * 15, "where leu {bytes} de {tamanho} bytes");
        eprintln!("where id >= 9000: {bytes} de {tamanho} bytes ({:.1} %); sem where: {todos}", bytes as f64 * 100.0 / tamanho as f64);

        // dois termos são um E; um Float compara-se com uma coluna int.
        let w = [
            Pred { column: "id".into(), op: Op::Gt, value: Bound::Float(2999.5) },
            Pred { column: "id".into(), op: Op::Lt, value: Bound::Int(5000) },
        ];
        assert_eq!(ler(&w).2.read, 2);
        // == e != ; texto
        assert_eq!(ler(&[Pred { column: "id".into(), op: Op::Eq, value: Bound::Int(4321) }]).2.read, 1);
        assert_eq!(ler(&[Pred { column: "id".into(), op: Op::Ne, value: Bound::Int(4321) }]).2.read, 10);
        assert_eq!(ler(&[Pred { column: "t".into(), op: Op::Lt, value: Bound::Str("linha 00002000".into()) }]).2.read, 2);

        let erro = |w: Pred| {
            let c = Contador { file: File::open(&p).unwrap(), lidos: Arc::new(0.into()) };
            parquet_scan_from(c, "t.parquet", None, 10, &[w]).err().unwrap()
        };
        let e = erro(Pred { column: "nada".into(), op: Op::Gt, value: Bound::Int(0) });
        assert!(e.contains("no column `nada`") && e.contains("id, t"), "{e}");
        let e = erro(Pred { column: "t".into(), op: Op::Gt, value: Bound::Int(0) });
        assert!(e.contains("column `t` is Utf8, it cannot be compared with an int (> 0)"), "{e}");
        let _ = std::fs::remove_file(&p);
    }
}
