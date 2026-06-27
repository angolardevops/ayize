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
    Ok(Frame { names, cols })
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
    Ok(Frame { names, cols })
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
        let f = Frame {
            names: vec!["c".into()],
            cols: vec![vec![Cell::Int(1), Cell::Float(2.5)]],
        };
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
        let f = Frame { names: vec!["a".into(), "b".into()], cols: vec![vec![], vec![]] };
        let path = std::env::temp_dir().join("ayize_empty.parquet");
        let p = path.to_str().unwrap();
        write_parquet(&f, p).unwrap();
        let g = read_parquet(p).unwrap();
        assert_eq!(g.names, vec!["a", "b"]);
        assert_eq!(g.nrows(), 0);
        let _ = std::fs::remove_file(p);
    }
}
