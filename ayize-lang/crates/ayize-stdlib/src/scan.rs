//! Leitura e escrita de tabelas **em lotes** (AEP-0035): `data.scan_*` e `data.sink_*`.
//!
//! PORQUÊ: `data.read_csv`/`read_parquet` carregam o ficheiro inteiro para um `Frame`. Um ficheiro
//! maior do que a RAM não se processa assim. Um *scan* devolve um `Frame` de cada vez (no máximo
//! `batch_rows` linhas), e um *sink* escreve-os à medida que chegam, por isso a memória fica
//! limitada pelo lote e não pelo ficheiro.
//!
//! Este módulo tem o que não depende do Arrow: a expansão de um *glob* local, o CSV e a fonte que
//! encadeia vários ficheiros. O Parquet e o Arrow IPC estão no `arrow_io` (feature `parquet`).
//!
//! Escolhas:
//! - **CSV: tipos por lote.** Cada lote infere os tipos das colunas como um `read_csv` desse
//!   pedaço. Para tipos estáveis entre lotes, passa `dtype:` (ou `infer: false`).
//! - **Escrita atómica.** Um sink escreve num ficheiro temporário ao lado do destino e só o renomeia
//!   no fim. Um erro a meio deixa o destino como estava, nunca meio escrito.

use crate::codes::{err, Code};
use crate::frame::{CsvOptions, Frame};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

/// Linhas por lote quando o programa não diz.
pub const DEFAULT_BATCH_ROWS: usize = 65_536;

// ── glob ─────────────────────────────────────────────────────────────────────

fn wildcard_match(pat: &[char], name: &[char]) -> bool {
    match (pat.first(), name.first()) {
        (None, None) => true,
        (Some('*'), _) => {
            wildcard_match(&pat[1..], name) || (!name.is_empty() && wildcard_match(pat, &name[1..]))
        }
        (Some('?'), Some(_)) => wildcard_match(&pat[1..], &name[1..]),
        (Some(p), Some(n)) if p == n => wildcard_match(&pat[1..], &name[1..]),
        _ => false,
    }
}

/// Os ficheiros de `path`: o próprio ficheiro, ou, se o nome tiver `*`/`?`, os ficheiros do
/// directório que casam, por ordem alfabética (determinismo). Só o último componente pode ter
/// curingas. Nenhum ficheiro → erro (E0536), nunca um scan vazio em silêncio.
pub fn expand_glob(path: &str) -> Result<Vec<PathBuf>, String> {
    let p = Path::new(path);
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let dir = p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    if dir.to_string_lossy().contains(['*', '?']) {
        return Err(err(
            Code::E0534,
            format!("scan: wildcards are only supported in the file name, not in directories: `{path}`"),
        ));
    }
    if !name.contains(['*', '?']) {
        if !p.is_file() {
            return Err(err(Code::E0536, format!("scan: could not open '{path}': no such file")));
        }
        return Ok(vec![p.to_path_buf()]);
    }
    let pat: Vec<char> = name.chars().collect();
    let rd = std::fs::read_dir(dir)
        .map_err(|e| err(Code::E0536, format!("scan: could not list '{}': {e}", dir.display())))?;
    let mut out: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| e.path().is_file())
        .filter(|e| {
            let n: Vec<char> = e.file_name().to_string_lossy().chars().collect();
            wildcard_match(&pat, &n)
        })
        .map(|e| e.path())
        .collect();
    out.sort();
    if out.is_empty() {
        return Err(err(Code::E0536, format!("scan: no files match `{path}`")));
    }
    Ok(out)
}

// ── fontes de lotes ──────────────────────────────────────────────────────────

/// Uma fonte de lotes: `Ok(None)` quando acabou.
pub trait FrameSource {
    fn next_frame(&mut self) -> Result<Option<Frame>, String>;
}

type Opener = Box<dyn FnMut(&Path) -> Result<Box<dyn FrameSource>, String>>;

/// Encadeia os ficheiros de um glob: abre cada um só quando o anterior acaba.
pub struct MultiFile {
    paths: VecDeque<PathBuf>,
    cur: Option<Box<dyn FrameSource>>,
    open: Opener,
}

impl MultiFile {
    pub fn new(path: &str, open: Opener) -> Result<MultiFile, String> {
        let paths: VecDeque<PathBuf> = expand_glob(path)?.into();
        let mut m = MultiFile { paths, cur: None, open };
        // O primeiro ficheiro abre já: um erro de abertura (ficheiro corrompido, coluna que não
        // existe) aparece na chamada a `scan_*`, não no primeiro lote.
        m.advance()?;
        Ok(m)
    }

    fn advance(&mut self) -> Result<bool, String> {
        match self.paths.pop_front() {
            Some(p) => {
                self.cur = Some((self.open)(&p)?);
                Ok(true)
            }
            None => {
                self.cur = None;
                Ok(false)
            }
        }
    }
}

impl FrameSource for MultiFile {
    fn next_frame(&mut self) -> Result<Option<Frame>, String> {
        loop {
            let Some(cur) = self.cur.as_mut() else { return Ok(None) };
            if let Some(f) = cur.next_frame()? {
                return Ok(Some(f));
            }
            if !self.advance()? {
                return Ok(None);
            }
        }
    }
}

/// Fica só com `columns`, por esta ordem. Uma coluna que não existe é erro (E0533), com as que
/// existem.
pub fn project(f: Frame, columns: Option<&[String]>) -> Result<Frame, String> {
    let Some(cols) = columns else { return Ok(f) };
    let mut names = Vec::with_capacity(cols.len());
    let mut data = Vec::with_capacity(cols.len());
    for c in cols {
        let i = f.names.iter().position(|n| n == c).ok_or_else(|| {
            err(
                Code::E0533,
                format!("scan: no column `{c}` (columns: {})", f.names.join(", ")),
            )
        })?;
        names.push(c.clone());
        data.push(f.cols[i].clone());
    }
    Ok(Frame::new(names, data))
}

// ── CSV ──────────────────────────────────────────────────────────────────────

/// Lê registos CSV (RFC 4180) um a um. Um registo pode ocupar várias linhas quando um campo
/// entre aspas tem quebras de linha: junta linhas até as aspas fecharem.
pub struct CsvRecords<R: BufRead> {
    r: R,
    line: usize,
    buf: String,
}

impl<R: BufRead> CsvRecords<R> {
    pub fn new(r: R) -> Self {
        CsvRecords { r, line: 0, buf: String::new() }
    }

    /// O próximo registo, e a linha (1-based) onde começa.
    pub fn next_record(&mut self) -> Result<Option<(usize, Vec<String>)>, String> {
        let mut rec = String::new();
        let start = self.line + 1;
        loop {
            self.buf.clear();
            let n = self
                .r
                .read_line(&mut self.buf)
                .map_err(|e| err(Code::E0536, format!("scan_csv: read error at line {start}: {e}")))?;
            if n == 0 {
                if rec.is_empty() {
                    return Ok(None);
                }
                break; // o parse diz se as aspas ficaram abertas
            }
            self.line += 1;
            rec.push_str(&self.buf);
            // Aspas em número par = o registo fechou (um `""` escapado conta 2).
            if rec.matches('"').count().is_multiple_of(2) {
                break;
            }
        }
        if rec.trim_end_matches(['\n', '\r']).is_empty() {
            return self.next_record(); // linha em branco: o `parse` também as ignora
        }
        let mut rows = crate::csv::parse(&rec).map_err(|e| format!("{e} (record starting at line {start})"))?;
        Ok(rows.pop().map(|r| (start, r)))
    }
}

/// `data.scan_csv`: lotes de no máximo `batch_rows` registos de um ficheiro CSV com cabeçalho.
pub struct CsvScan {
    records: CsvRecords<BufReader<File>>,
    header: Vec<String>,
    opts: CsvOptions,
    columns: Option<Vec<String>>,
    batch_rows: usize,
    done: bool,
}

impl CsvScan {
    pub fn open(
        path: &Path,
        opts: CsvOptions,
        columns: Option<Vec<String>>,
        batch_rows: usize,
    ) -> Result<CsvScan, String> {
        let f = File::open(path)
            .map_err(|e| err(Code::E0536, format!("scan_csv: could not open '{}': {e}", path.display())))?;
        let mut records = CsvRecords::new(BufReader::with_capacity(1 << 16, f));
        let header = match records.next_record()? {
            Some((_, h)) => h,
            None => return Err(err(Code::E0563, format!("scan_csv: '{}' is empty (no header row)", path.display()))),
        };
        if let Some(cols) = &columns {
            for c in cols {
                if !header.contains(c) {
                    return Err(err(
                        Code::E0533,
                        format!("scan_csv: no column `{c}` in '{}' (columns: {})", path.display(), header.join(", ")),
                    ));
                }
            }
        }
        Ok(CsvScan { records, header, opts, columns, batch_rows, done: false })
    }
}

impl FrameSource for CsvScan {
    fn next_frame(&mut self) -> Result<Option<Frame>, String> {
        if self.done {
            return Ok(None);
        }
        let mut rows = Vec::with_capacity(self.batch_rows.min(DEFAULT_BATCH_ROWS) + 1);
        rows.push(self.header.clone());
        let mut first_line = 0;
        while rows.len() <= self.batch_rows {
            match self.records.next_record()? {
                Some((line, r)) => {
                    if first_line == 0 {
                        first_line = line;
                    }
                    rows.push(r);
                }
                None => {
                    self.done = true;
                    break;
                }
            }
        }
        if rows.len() == 1 {
            return Ok(None);
        }
        // O `from_csv_rows_opts` conta as linhas a partir do lote: diz onde o lote começa.
        let f = Frame::from_csv_rows_opts(rows, &self.opts)
            .map_err(|e| format!("{e} (in the batch starting at line {first_line})"))?;
        project(f, self.columns.as_deref()).map(Some)
    }
}

// ── sinks ────────────────────────────────────────────────────────────────────

/// O ficheiro temporário de um sink: ao lado do destino (mesmo sistema de ficheiros, para o
/// `rename` ser atómico), removido se o sink não chegar ao fim.
pub struct TempTarget {
    tmp: PathBuf,
    dest: PathBuf,
    done: bool,
}

impl TempTarget {
    pub fn create(dest: &str) -> Result<(TempTarget, File), String> {
        let dest = PathBuf::from(dest);
        let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let tmp = dest.with_file_name(format!(".{name}.tmp-{}", std::process::id()));
        let f = File::create(&tmp)
            .map_err(|e| err(Code::E0536, format!("sink: could not create '{}': {e}", dest.display())))?;
        Ok((TempTarget { tmp, dest, done: false }, f))
    }

    pub fn commit(mut self) -> Result<(), String> {
        std::fs::rename(&self.tmp, &self.dest)
            .map_err(|e| err(Code::E0536, format!("sink: could not write '{}': {e}", self.dest.display())))?;
        self.done = true;
        Ok(())
    }
}

impl Drop for TempTarget {
    fn drop(&mut self) {
        if !self.done {
            let _ = std::fs::remove_file(&self.tmp);
        }
    }
}

/// `data.sink_csv`: escreve lotes com as mesmas colunas num CSV, à medida que chegam.
pub struct CsvSink {
    target: Option<TempTarget>,
    w: BufWriter<File>,
    names: Option<Vec<String>>,
    batch: usize,
    rows: u64,
}

impl CsvSink {
    pub fn create(path: &str) -> Result<CsvSink, String> {
        let (target, f) = TempTarget::create(path)?;
        Ok(CsvSink { target: Some(target), w: BufWriter::new(f), names: None, batch: 0, rows: 0 })
    }

    pub fn write(&mut self, f: &Frame) -> Result<(), String> {
        self.batch += 1;
        match &self.names {
            None => {
                self.w.write_all(crate::csv::write(std::slice::from_ref(&f.names)).as_bytes()).map_err(io)?;
                self.names = Some(f.names.clone());
            }
            Some(n) if *n != f.names => {
                return Err(err(
                    Code::E0562,
                    format!(
                        "sink_csv: batch {} has columns [{}], the first batch had [{}]",
                        self.batch,
                        f.names.join(", "),
                        n.join(", ")
                    ),
                ))
            }
            Some(_) => {}
        }
        let mut rows = Vec::with_capacity(f.nrows());
        for r in 0..f.nrows() {
            // a mesma célula que o `Frame::to_csv` escreve: null → campo vazio.
            rows.push(
                f.cols
                    .iter()
                    .map(|c| match &c[r] {
                        crate::frame::Cell::Null => String::new(),
                        other => other.display(),
                    })
                    .collect::<Vec<_>>(),
            );
        }
        self.w.write_all(crate::csv::write(&rows).as_bytes()).map_err(io)?;
        self.rows += f.nrows() as u64;
        Ok(())
    }

    /// Fecha e publica o ficheiro. Devolve o número de linhas escritas.
    pub fn finish(mut self) -> Result<u64, String> {
        self.w.flush().map_err(io)?;
        if let Some(t) = self.target.take() {
            t.commit()?;
        }
        Ok(self.rows)
    }
}

fn io(e: std::io::Error) -> String {
    err(Code::E0536, format!("sink: write error: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Cell;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ayize_scan_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn glob_ordena_e_so_no_nome() {
        let d = scratch("glob");
        for n in ["b.csv", "a.csv", "c.txt"] {
            std::fs::write(d.join(n), "x\n1\n").unwrap();
        }
        let got = expand_glob(d.join("*.csv").to_str().unwrap()).unwrap();
        assert_eq!(got, vec![d.join("a.csv"), d.join("b.csv")]);
        assert!(expand_glob(d.join("*.parquet").to_str().unwrap()).unwrap_err().contains("no files match"));
        assert!(expand_glob(d.join("*/x.csv").to_str().unwrap()).unwrap_err().contains("only supported in the file name"));
        assert!(expand_glob(d.join("nada.csv").to_str().unwrap()).unwrap_err().contains("E0536"));
    }

    #[test]
    fn registos_csv_com_quebras_dentro_de_aspas() {
        let text = "a,b\n1,\"x\ny\"\n\n2,\"q\"\"z\"\n";
        let mut r = CsvRecords::new(text.as_bytes());
        assert_eq!(r.next_record().unwrap(), Some((1, vec!["a".into(), "b".into()])));
        assert_eq!(r.next_record().unwrap(), Some((2, vec!["1".into(), "x\ny".into()])));
        assert_eq!(r.next_record().unwrap(), Some((5, vec!["2".into(), "q\"z".into()])));
        assert_eq!(r.next_record().unwrap(), None);
    }

    #[test]
    fn scan_csv_em_lotes_e_sink_de_volta() {
        let d = scratch("csv");
        let src = d.join("in.csv");
        let mut text = String::from("id,nome\n");
        for i in 0..10 {
            text.push_str(&format!("{i},\"n,{i}\"\n"));
        }
        std::fs::write(&src, &text).unwrap();
        let mut s = CsvScan::open(&src, CsvOptions::default(), None, 4).unwrap();
        let out = d.join("out.csv");
        let mut sink = CsvSink::create(out.to_str().unwrap()).unwrap();
        let mut sizes = Vec::new();
        while let Some(f) = s.next_frame().unwrap() {
            sizes.push(f.nrows());
            assert_eq!(f.cols[0][0], Cell::Int(sizes.iter().sum::<usize>() as i64 - f.nrows() as i64));
            sink.write(&f).unwrap();
        }
        assert_eq!(sizes, vec![4, 4, 2]);
        assert_eq!(sink.finish().unwrap(), 10);
        assert_eq!(std::fs::read_to_string(&out).unwrap(), text);
    }

    #[test]
    fn sink_com_colunas_diferentes_falha_e_nao_deixa_o_ficheiro() {
        let d = scratch("diverge");
        let out = d.join("out.csv");
        let mut sink = CsvSink::create(out.to_str().unwrap()).unwrap();
        sink.write(&Frame::new(vec!["a".into()], vec![vec![Cell::Int(1)]])).unwrap();
        let e = sink.write(&Frame::new(vec!["b".into()], vec![vec![Cell::Int(2)]])).unwrap_err();
        assert!(e.contains("batch 2 has columns [b]"), "{e}");
        drop(sink);
        assert!(!out.exists());
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 0, "the temp file is removed");
    }

    #[test]
    fn colunas_pedidas_e_desconhecidas() {
        let d = scratch("cols");
        let src = d.join("in.csv");
        std::fs::write(&src, "a,b,c\n1,2,3\n").unwrap();
        let mut s = CsvScan::open(&src, CsvOptions::default(), Some(vec!["c".into(), "a".into()]), 10).unwrap();
        let f = s.next_frame().unwrap().unwrap();
        assert_eq!(f.names, vec!["c", "a"]);
        let e = CsvScan::open(&src, CsvOptions::default(), Some(vec!["z".into()]), 10).err().unwrap();
        assert!(e.contains("no column `z`") && e.contains("a, b, c"), "{e}");
    }
}
