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
    Array, ArrayRef, BooleanArray, Float64Array, Int64Array, StringArray,
};
use arrow::datatypes::{DataType, Field, Schema};
use arrow::record_batch::RecordBatch;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::arrow::ArrowWriter;

fn map_err(e: impl std::fmt::Display) -> String {
    err(Code::E0610, e.to_string())
}

/// Tipo Arrow de uma coluna de `Cell` (pelo tipo inferido; `null`/desconhecido → Utf8).
fn arrow_type(col: &[Cell]) -> DataType {
    match crate::frame::dtype(col) {
        "int" => DataType::Int64,
        "float" => DataType::Float64,
        "bool" => DataType::Boolean,
        _ => DataType::Utf8,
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

/// Extrai uma coluna de `Cell` de uma `ArrayRef` Arrow.
fn from_array(a: &ArrayRef) -> Vec<Cell> {
    let n = a.len();
    let null_at = |i: usize| a.is_null(i);
    if let Some(arr) = a.as_any().downcast_ref::<Int64Array>() {
        (0..n).map(|i| if null_at(i) { Cell::Null } else { Cell::Int(arr.value(i)) }).collect()
    } else if let Some(arr) = a.as_any().downcast_ref::<Float64Array>() {
        (0..n).map(|i| if null_at(i) { Cell::Null } else { Cell::Float(arr.value(i)) }).collect()
    } else if let Some(arr) = a.as_any().downcast_ref::<BooleanArray>() {
        (0..n).map(|i| if null_at(i) { Cell::Null } else { Cell::Bool(arr.value(i)) }).collect()
    } else if let Some(arr) = a.as_any().downcast_ref::<StringArray>() {
        (0..n)
            .map(|i| if null_at(i) { Cell::Null } else { Cell::Str(arr.value(i).to_string()) })
            .collect()
    } else {
        // tipo não suportado → tudo Null (preserva o nº de linhas)
        vec![Cell::Null; n]
    }
}

/// `RecordBatch` → `Frame`.
pub fn batch_to_frame(b: &RecordBatch) -> Frame {
    let schema = b.schema();
    let names = schema.fields().iter().map(|f| f.name().clone()).collect();
    let cols = (0..b.num_columns()).map(|i| from_array(b.column(i))).collect();
    Frame { names, cols }
}

/// Escreve o `Frame` num ficheiro Parquet.
pub fn write_parquet(f: &Frame, path: &str) -> Result<(), String> {
    let batch = frame_to_batch(f)?;
    let file = File::create(path).map_err(map_err)?;
    let mut writer = ArrowWriter::try_new(file, batch.schema(), None).map_err(map_err)?;
    writer.write(&batch).map_err(map_err)?;
    writer.close().map_err(map_err)?;
    Ok(())
}

/// Lê um `Frame` de um ficheiro Parquet (concatena todos os row-groups).
pub fn read_parquet(path: &str) -> Result<Frame, String> {
    let file = File::open(path).map_err(map_err)?;
    let reader = ParquetRecordBatchReaderBuilder::try_new(file).map_err(map_err)?.build().map_err(map_err)?;
    let mut names: Vec<String> = Vec::new();
    let mut cols: Vec<Vec<Cell>> = Vec::new();
    for batch in reader {
        let batch = batch.map_err(map_err)?;
        let f = batch_to_frame(&batch);
        if cols.is_empty() {
            names = f.names;
            cols = f.cols;
        } else {
            for (dst, src) in cols.iter_mut().zip(f.cols) {
                dst.extend(src);
            }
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
}
