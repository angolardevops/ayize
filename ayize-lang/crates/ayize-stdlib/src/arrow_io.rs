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
    TimestampMillisecondArray, TimestampSecondArray, Date32Array, Date64Array,
};
use arrow::datatypes::{DataType, Field, Schema};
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
    let (mut has_int, mut has_float, mut has_bool, mut has_str) = (false, false, false, false);
    for c in col {
        match c {
            Cell::Int(_) => has_int = true,
            Cell::Float(_) => has_float = true,
            Cell::Bool(_) => has_bool = true,
            Cell::Str(_) => has_str = true,
            Cell::Null => {}
        }
    }
    let numeric = has_int || has_float;
    if has_str || (has_bool && numeric) {
        DataType::Utf8 // misto/heterogéneo → texto (sem perda)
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

/// Converte dias desde 1970-01-01 para "YYYY-MM-DD" sem dependências externas.
fn days_to_iso_date(days: i64) -> String {
    // Algoritmo de Richards para converter julian day number em data civil.
    let jdn = days + 2_440_588; // offset para Julian Day Number
    let a = jdn + 32044;
    let b = (4 * a + 3) / 146097;
    let c = a - (146097 * b) / 4;
    let d = (4 * c + 3) / 1461;
    let e = c - (1461 * d) / 4;
    let m = (5 * e + 2) / 153;
    let day   = e - (153 * m + 2) / 5 + 1;
    let month = m + 3 - 12 * (m / 10);
    let year  = 100 * b + d - 4800 + m / 10;
    format!("{year:04}-{month:02}-{day:02}")
}

/// Converte microssegundos desde epoch UTC para "YYYY-MM-DDTHH:MM:SS".
fn epoch_micros_to_iso(micros: i64) -> String {
    let secs  = micros / 1_000_000;
    let days  = secs.div_euclid(86_400);
    let rem   = secs.rem_euclid(86_400) as u64;
    let h = rem / 3600;
    let m = (rem % 3600) / 60;
    let s = rem % 60;
    format!("{}T{h:02}:{m:02}:{s:02}", days_to_iso_date(days))
}

/// Extrai uma coluna de `Cell` de uma `ArrayRef` Arrow. Um tipo Arrow não mapeado (Date/Timestamp/
/// Decimal/List/…) é um ERRO — antes virava uma coluna toda-`Null` em SILÊNCIO (o nº de linhas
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
    // Date32 → "YYYY-MM-DD" (dias desde 1970-01-01)
    } else if let Some(arr) = a.as_any().downcast_ref::<Date32Array>() {
        (0..n).map(|i| if null_at(i) { Cell::Null } else {
            let days = arr.value(i) as i64;
            Cell::Str(days_to_iso_date(days))
        }).collect()
    // Date64 → "YYYY-MM-DD" (milissegundos desde epoch)
    } else if let Some(arr) = a.as_any().downcast_ref::<Date64Array>() {
        (0..n).map(|i| if null_at(i) { Cell::Null } else {
            let days = arr.value(i) / 86_400_000;
            Cell::Str(days_to_iso_date(days))
        }).collect()
    // Timestamp/micro → "YYYY-MM-DDTHH:MM:SS"
    } else if let Some(arr) = a.as_any().downcast_ref::<TimestampMicrosecondArray>() {
        (0..n).map(|i| if null_at(i) { Cell::Null } else {
            Cell::Str(epoch_micros_to_iso(arr.value(i)))
        }).collect()
    } else if let Some(arr) = a.as_any().downcast_ref::<TimestampMillisecondArray>() {
        (0..n).map(|i| if null_at(i) { Cell::Null } else {
            Cell::Str(epoch_micros_to_iso(arr.value(i) * 1_000))
        }).collect()
    } else if let Some(arr) = a.as_any().downcast_ref::<TimestampSecondArray>() {
        (0..n).map(|i| if null_at(i) { Cell::Null } else {
            Cell::Str(epoch_micros_to_iso(arr.value(i) * 1_000_000))
        }).collect()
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

use crate::scan::{project, FrameSource, TempTarget};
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
/// colunas do ficheiro), e cada lote tem no máximo `batch_rows` linhas.
pub fn open_parquet_scan(
    path: &Path,
    columns: Option<Vec<String>>,
    batch_rows: usize,
) -> Result<ArrowScan, String> {
    let file = File::open(path).map_err(|e| io_err(format!("scan_parquet: '{}': {e}", path.display())))?;
    let mut builder = ParquetRecordBatchReaderBuilder::try_new(file)
        .map_err(|e| map_err(format!("scan_parquet: '{}': {e}", path.display())))?;
    if let Some(cols) = &columns {
        let idx = column_indices(builder.schema(), cols, path)?;
        let mask = parquet::arrow::ProjectionMask::roots(builder.parquet_schema(), idx);
        builder = builder.with_projection(mask);
    }
    let reader = builder.with_batch_size(batch_rows).build().map_err(map_err)?;
    Ok(ArrowScan {
        reader: Box::new(reader),
        pending: None,
        batch_rows,
        columns,
        path: path.display().to_string(),
        batch: 0,
    })
}

/// Abre um ficheiro Arrow IPC (formato *file*, o `.arrow`/`.feather` v2) para ler em lotes.
pub fn open_ipc_scan(
    path: &Path,
    columns: Option<Vec<String>>,
    batch_rows: usize,
) -> Result<ArrowScan, String> {
    let file = File::open(path).map_err(|e| io_err(format!("scan_ipc: '{}': {e}", path.display())))?;
    let probe = arrow::ipc::reader::FileReader::try_new_buffered(file, None)
        .map_err(|e| map_err(format!("scan_ipc: '{}': {e}", path.display())))?;
    let projection = match &columns {
        Some(cols) => Some(column_indices(&probe.schema(), cols, path)?),
        None => None,
    };
    drop(probe);
    let file = File::open(path).map_err(|e| io_err(format!("scan_ipc: '{}': {e}", path.display())))?;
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
        let mut s = open_parquet_scan(&p, Some(vec!["v".into()]), 4).unwrap();
        let mut sizes = Vec::new();
        let mut sum = 0.0;
        while let Some(f) = s.next_frame().unwrap() {
            assert_eq!(f.names, vec!["v"]);
            sizes.push(f.nrows());
            sum += f.cols[0].iter().filter_map(Cell::as_f64).sum::<f64>();
        }
        assert_eq!(sizes, vec![4, 4, 2]);
        assert_eq!(sum, 22.5);
        let e = open_parquet_scan(&p, Some(vec!["x".into()]), 4).err().unwrap();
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
}
