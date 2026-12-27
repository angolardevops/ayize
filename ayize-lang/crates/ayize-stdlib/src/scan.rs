//! Leitura e escrita de tabelas **em lotes** (AEP-0035): `data.scan_*` e `data.sink_*`.
//!
//! PORQUÊ: `data.read_csv`/`read_parquet` carregam o ficheiro inteiro para um `Frame`. Um ficheiro
//! maior do que a RAM não se processa assim. Um *scan* devolve um `Frame` de cada vez (no máximo
//! `batch_rows` linhas), e um *sink* escreve-os à medida que chegam, por isso a memória fica
//! limitada pelo lote e não pelo ficheiro.
//!
//! Este módulo tem o que não depende do Arrow: a expansão de um *glob* (local ou `s3://`), o CSV e a fonte que
//! encadeia vários ficheiros. O Parquet e o Arrow IPC estão no `arrow_io` (feature `parquet`).
//!
//! Escolhas:
//! - **CSV: tipos por lote.** Cada lote infere os tipos das colunas como um `read_csv` desse
//!   pedaço. Para tipos estáveis entre lotes, passa `dtype:` (ou `infer: false`).
//! - **Escrita atómica.** Um sink escreve num ficheiro temporário ao lado do destino e só o renomeia
//!   no fim. Um erro a meio deixa o destino como estava, nunca meio escrito. Num destino `s3://` o
//!   temporário é local e envia-se no fim.

use crate::codes::{err, Code};
use crate::frame::{CsvOptions, Frame};
use crate::s3;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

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

/// Onde está um ficheiro de um scan.
#[derive(Clone, Debug)]
pub enum Loc {
    Local(PathBuf),
    S3(Arc<s3::Client>, s3::S3Url),
}

impl std::fmt::Display for Loc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Loc::Local(p) => write!(f, "{}", p.display()),
            Loc::S3(_, u) => write!(f, "{u}"),
        }
    }
}

impl From<&PathBuf> for Loc {
    fn from(p: &PathBuf) -> Loc {
        Loc::Local(p.clone())
    }
}

impl From<&Loc> for Loc {
    fn from(l: &Loc) -> Loc {
        l.clone()
    }
}

/// Os ficheiros de `path`, local ([`expand_glob`]) ou `s3://` (as mesmas regras: curingas só no
/// último componente da chave, ordem alfabética, nenhum objecto é erro).
pub fn expand(path: &str) -> Result<Vec<Loc>, String> {
    if !s3::is_s3(path) {
        return Ok(expand_glob(path)?.into_iter().map(Loc::Local).collect());
    }
    let url = s3::parse_url(path)?;
    let client = Arc::new(s3::Client::from_env()?);
    let (dir, name) = match url.key.rfind('/') {
        Some(i) => url.key.split_at(i + 1),
        None => ("", url.key.as_str()),
    };
    if dir.contains(['*', '?']) {
        return Err(err(
            Code::E0534,
            format!("scan: wildcards are only supported in the file name, not in directories: `{path}`"),
        ));
    }
    let Some(w) = name.find(['*', '?']) else {
        return Ok(vec![Loc::S3(client, url)]);
    };
    let pat: Vec<char> = name.chars().collect();
    let prefix = s3::S3Url { bucket: url.bucket.clone(), key: format!("{dir}{}", &name[..w]) };
    let out: Vec<Loc> = client
        .list(&prefix)?
        .into_iter()
        .filter(|o| {
            o.key.strip_prefix(dir).is_some_and(|n| {
                // Um `/` no resto é um "subdirectório": o `*` não o atravessa, como num glob local.
                !n.is_empty() && !n.contains('/') && wildcard_match(&pat, &n.chars().collect::<Vec<_>>())
            })
        })
        .map(|o| Loc::S3(client.clone(), s3::S3Url { bucket: url.bucket.clone(), key: o.key }))
        .collect();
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

type Opener = Box<dyn FnMut(&Loc) -> Result<Box<dyn FrameSource>, String>>;

/// Encadeia os ficheiros de um glob: abre cada um só quando o anterior acaba.
pub struct MultiFile {
    paths: VecDeque<Loc>,
    cur: Option<Box<dyn FrameSource>>,
    open: Opener,
}

impl MultiFile {
    pub fn new(path: &str, open: Opener) -> Result<MultiFile, String> {
        let paths: VecDeque<Loc> = expand(path)?.into();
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
    records: CsvRecords<BufReader<Box<dyn Read>>>,
    header: Vec<String>,
    opts: CsvOptions,
    columns: Option<Vec<String>>,
    batch_rows: usize,
    done: bool,
}

impl CsvScan {
    pub fn open(
        loc: impl Into<Loc>,
        opts: CsvOptions,
        columns: Option<Vec<String>>,
        batch_rows: usize,
    ) -> Result<CsvScan, String> {
        let loc = loc.into();
        let f: Box<dyn Read> = match &loc {
            Loc::Local(p) => Box::new(
                File::open(p).map_err(|e| err(Code::E0536, format!("scan_csv: could not open '{loc}': {e}")))?,
            ),
            Loc::S3(c, u) => Box::new(s3::S3Object::open(c.clone(), u.clone())?.reader(0)),
        };
        let mut records = CsvRecords::new(BufReader::with_capacity(1 << 16, f));
        let header = match records.next_record()? {
            Some((_, h)) => h,
            None => return Err(err(Code::E0563, format!("scan_csv: '{loc}' is empty (no header row)"))),
        };
        if let Some(cols) = &columns {
            for c in cols {
                if !header.contains(c) {
                    return Err(err(
                        Code::E0533,
                        format!("scan_csv: no column `{c}` in '{loc}' (columns: {})", header.join(", ")),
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
    /// Um destino `s3://`: o temporário é local, e o `commit` envia-o.
    remote: Option<(s3::Client, s3::S3Url)>,
    done: bool,
}

impl TempTarget {
    pub fn create(dest: &str) -> Result<(TempTarget, File), String> {
        if s3::is_s3(dest) {
            return TempTarget::create_remote(dest);
        }
        let dest = PathBuf::from(dest);
        let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let tmp = dest.with_file_name(format!(".{name}.tmp-{}", ayize_target::process_id()));
        let f = File::create(&tmp)
            .map_err(|e| err(Code::E0536, format!("sink: could not create '{}': {e}", dest.display())))?;
        Ok((TempTarget { tmp, dest, remote: None, done: false }, f))
    }

    fn create_remote(dest: &str) -> Result<(TempTarget, File), String> {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let url = s3::parse_url(dest)?;
        s3::need_key(&url)?;
        // As credenciais verificam-se já, não depois de escrever tudo.
        let client = s3::Client::from_env()?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = ayize_target::temp_dir().join(format!("ayize-sink-{}-{nanos}-{n}", ayize_target::process_id()));
        // O directório temporário é partilhado: `create_new` recusa um ficheiro (ou link) já lá posto,
        // e só o dono lê os dados.
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let f = o
            .open(&tmp)
            .map_err(|e| err(Code::E0536, format!("sink: could not create '{}' for '{dest}': {e}", tmp.display())))?;
        Ok((TempTarget { tmp, dest: PathBuf::from(dest), remote: Some((client, url)), done: false }, f))
    }

    pub fn commit(mut self) -> Result<(), String> {
        if let Some((client, url)) = &self.remote {
            client.upload(&self.tmp, url)?;
            return Ok(()); // o `Drop` apaga o temporário
        }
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

// ── where: (AEP-0035 F3) ────────────────────────────────────────────────────────────────────────

/// Uma comparação de um termo de `where:`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Gt,
    Ge,
    Lt,
    Le,
    Eq,
    Ne,
}

impl Op {
    /// `">"`, `">="`, `"<"`, `"<="`, `"=="`, `"!="`.
    pub fn parse(s: &str) -> Option<Op> {
        Some(match s {
            ">" => Op::Gt,
            ">=" => Op::Ge,
            "<" => Op::Lt,
            "<=" => Op::Le,
            "==" => Op::Eq,
            "!=" => Op::Ne,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Op::Gt => ">",
            Op::Ge => ">=",
            Op::Lt => "<",
            Op::Le => "<=",
            Op::Eq => "==",
            Op::Ne => "!=",
        }
    }
}

/// O valor com que uma coluna se compara.
#[derive(Clone, Debug, PartialEq)]
pub enum Bound {
    Int(i64),
    Float(f64),
    Str(String),
    Bool(bool),
}

/// Um termo de `where:`: `column op value`. Vários termos são um E.
#[derive(Clone, Debug, PartialEq)]
pub struct Pred {
    pub column: String,
    pub op: Op,
    pub value: Bound,
}

/// Compara um `i64` com um `f64` sem perder precisão (`i as f64` arredonda acima de 2⁵³, e um
/// arredondamento aqui saltaria um row group que tem linhas que casam). `None` se `f` é NaN.
pub fn cmp_int_float(i: i64, f: f64) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering::*;
    if f.is_nan() {
        return None;
    }
    // 2⁶³ é exacto em f64; i64 está em [-2⁶³, 2⁶³).
    if f >= 9_223_372_036_854_775_808.0 {
        return Some(Less);
    }
    if f < -9_223_372_036_854_775_808.0 {
        return Some(Greater);
    }
    let t = f.trunc();
    let ti = t as i64; // exacto: |t| < 2⁶³ e t é inteiro
    Some(match i.cmp(&ti) {
        Equal => 0.0f64.partial_cmp(&(f - t)).unwrap_or(Equal),
        o => o,
    })
}

/// O mínimo e o máximo de uma coluna num row group, como a estatística os guarda.
#[derive(Clone, Debug, PartialEq)]
pub enum Stat {
    Int(i64),
    Float(f64),
    Bytes(Vec<u8>),
    Bool(bool),
}

fn cmp_stat(s: &Stat, b: &Bound) -> Option<std::cmp::Ordering> {
    match (s, b) {
        (Stat::Int(a), Bound::Int(b)) => Some(a.cmp(b)),
        (Stat::Int(a), Bound::Float(b)) => cmp_int_float(*a, *b),
        (Stat::Float(a), Bound::Int(b)) => cmp_int_float(*b, *a).map(|o| o.reverse()),
        (Stat::Float(a), Bound::Float(b)) => a.partial_cmp(b),
        // A ordem do Parquet para UTF-8 é a dos bytes, a mesma do `str` do Rust.
        (Stat::Bytes(a), Bound::Str(b)) => Some(a.as_slice().cmp(b.as_bytes())),
        (Stat::Bool(a), Bound::Bool(b)) => Some(a.cmp(b)),
        _ => None,
    }
}

/// Pode alguma linha com valores em `[min, max]` satisfazer `op value`? `true` na dúvida
/// (comparação impossível, NaN): saltar só quando é certo que nenhuma linha casa.
pub fn may_match(min: &Stat, max: &Stat, op: Op, value: &Bound) -> bool {
    use std::cmp::Ordering::*;
    let (Some(lo), Some(hi)) = (cmp_stat(min, value), cmp_stat(max, value)) else {
        return true;
    };
    match op {
        Op::Gt => hi == Greater,
        Op::Ge => hi != Less,
        Op::Lt => lo == Less,
        Op::Le => lo != Greater,
        Op::Eq => lo != Greater && hi != Less,
        Op::Ne => !(lo == Equal && hi == Equal),
    }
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

    #[test]
    fn where_salta_so_quando_e_certo() {
        use std::cmp::Ordering::*;
        let (i, f) = (Stat::Int(10), Stat::Int(20));
        assert!(!may_match(&i, &f, Op::Gt, &Bound::Int(20)));
        assert!(may_match(&i, &f, Op::Ge, &Bound::Int(20)));
        assert!(!may_match(&i, &f, Op::Lt, &Bound::Int(10)));
        assert!(may_match(&i, &f, Op::Le, &Bound::Int(10)));
        assert!(!may_match(&i, &f, Op::Eq, &Bound::Float(9.5)));
        assert!(may_match(&i, &f, Op::Eq, &Bound::Float(10.5)));
        assert!(!may_match(&Stat::Int(3), &Stat::Int(3), Op::Ne, &Bound::Int(3)));
        assert!(may_match(&Stat::Float(f64::NAN), &f, Op::Gt, &Bound::Int(100)));
        assert!(!may_match(&Stat::Bytes(b"ana".to_vec()), &Stat::Bytes(b"bia".to_vec()), Op::Eq, &Bound::Str("carla".into())));
        // um tipo que não se compara nunca salta
        assert!(may_match(&i, &f, Op::Gt, &Bound::Str("x".into())));
        // acima de 2^53: i as f64 arredondaria 2^53 + 1 para 2^53 e saltaria por engano
        let big = (1i64 << 53) + 1;
        assert_eq!(cmp_int_float(big, (1u64 << 53) as f64), Some(Greater));
        assert!(may_match(&Stat::Int(0), &Stat::Int(big), Op::Gt, &Bound::Float((1u64 << 53) as f64)));
        assert_eq!(cmp_int_float(3, 3.5), Some(Less));
        assert_eq!(cmp_int_float(-3, -3.5), Some(Greater));
        assert_eq!(cmp_int_float(i64::MAX, 9.3e18), Some(Less));
        assert_eq!(Op::parse(">="), Some(Op::Ge));
        assert_eq!(Op::parse("=>"), None);
    }
}
