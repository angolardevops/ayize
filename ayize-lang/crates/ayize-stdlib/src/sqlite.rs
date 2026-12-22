//! Leitor de ficheiros **SQLite** (formato em disco, sem dependências) — comunicar com
//! uma BD SQLite **sem driver externo**. Implementa o suficiente para **ler** qualquer
//! `.db`/`.sqlite`: cabeçalho, B-trees de tabela (folhas + interiores) e de **índice**
//! (tabelas `WITHOUT ROWID`: folha `0x0a`/interior `0x02`), descodificação de registos
//! (serial types), páginas de *overflow*, e o alias `rowid` de `INTEGER PRIMARY KEY`. A
//! escrita e o motor SQL (incl. `SELECT` rico) vivem em `sqlite_write.rs` (ver AEP-18).
//!
//! Robustez (input não-confiável = superfície de ataque): toda a leitura é *bounds-
//! checked* e devolve `Err`; nunca faz `panic` com um ficheiro corrompido.

/// Uma célula de um registo (o valor de uma coluna numa linha).
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    Null,
    Int(i64),
    Float(f64),
    Text(String),
    Blob(Vec<u8>),
}

pub struct Db {
    bytes: Vec<u8>,
    page_size: usize,
    usable: usize,
    /// Caminho do ficheiro (quando aberto de disco) — necessário para a escrita.
    path: Option<String>,
}

/// Entradas de `sqlite_master`: `(name, (type, rootpage, sql))`.
type MasterRows = Vec<(String, (String, usize, String))>;

/// Dados de uma tabela para reescrita do ficheiro (ver `sqlite_write`): nome, SQL de
/// criação original, colunas, índice da `INTEGER PRIMARY KEY` (alias do rowid) e as
/// linhas com o seu `rowid`. A coluna `ipk`, se existir, guarda o valor = rowid.
#[derive(Clone, PartialEq)]
pub(crate) struct TableDump {
    pub name: String,
    pub sql: String,
    pub columns: Vec<String>,
    pub ipk: Option<usize>,
    /// A tabela foi declarada com `AUTOINCREMENT` (rowid monotónico via `sqlite_sequence`).
    pub autoincrement: bool,
    /// `Some(pk_logical_idx)` se a tabela for `WITHOUT ROWID`: índices lógicos das colunas da
    /// PRIMARY KEY (na ordem da PK). Determina a ordem de armazenamento e a ordenação da
    /// B-tree de índice na escrita. `None` para uma tabela *rowid* normal.
    pub without_rowid_pk: Option<Vec<usize>>,
    /// Por coluna: o `DEFAULT` declarado (aplicado a colunas omitidas num INSERT e a
    /// registos antigos mais curtos — `ALTER TABLE … ADD COLUMN … DEFAULT`).
    pub defaults: Vec<ColDefault>,
    /// Por coluna: declarada `NOT NULL`?
    pub not_null: Vec<bool>,
    /// Para tabelas *rowid*: `(rowid, linha)`. Para `WITHOUT ROWID`: o `i64` é só um índice
    /// sintético (não há rowid); as linhas são reordenadas pela PK na serialização.
    pub rows: Vec<(i64, Vec<Cell>)>,
}

/// Definição de um índice (`CREATE INDEX`/`CREATE UNIQUE INDEX`). A B-tree do índice é
/// **reconstruída de raiz** a cada escrita (derivada das linhas da tabela), por isso só
/// precisamos do SQL de criação, nome, tabela alvo, colunas e o flag UNIQUE.
#[derive(Clone, PartialEq)]
pub(crate) struct IndexDef {
    pub name: String,
    pub table: String,
    pub sql: String,
    pub columns: Vec<String>,
    pub unique: bool,
    /// Índice **implícito** (`sqlite_autoindex_<tabela>_<n>`) criado por uma restrição
    /// `UNIQUE`/`PRIMARY KEY` da tabela: em `sqlite_master` tem `sql` NULL.
    pub auto: bool,
    /// Página raiz no ficheiro de origem (0 se o índice ainda não existe em disco). Serve
    /// para o *writer* verificar que consegue reproduzir o índice EXACTAMENTE.
    pub rootpage: usize,
}

/// O `DEFAULT` de uma coluna, tal como o *writer*/leitor o conseguem materializar.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ColDefault {
    /// Sem `DEFAULT` (ou `DEFAULT NULL`).
    Null,
    /// Literal constante (número, string, blob, TRUE/FALSE).
    Lit(Cell),
    /// Expressão que não avaliamos (`CURRENT_TIMESTAMP`, `(expr)`, …) — o texto original.
    Unsupported(String),
}

/// Linha de `sqlite_master` preservada **verbatim** (triggers/views: rootpage 0, sem
/// B-tree própria). Copiada tal-e-qual na reescrita.
#[derive(Clone, PartialEq)]
pub(crate) struct MasterRow {
    pub typ: String,
    pub name: String,
    pub tbl_name: String,
    pub sql: String,
}

/// Captura completa do esquema para reescrita: tabelas (com linhas), índices, entradas
/// preservadas verbatim (triggers/views) e o estado de `sqlite_sequence` (AUTOINCREMENT).
#[derive(Clone, PartialEq)]
pub(crate) struct SchemaDump {
    pub tables: Vec<TableDump>,
    pub indexes: Vec<IndexDef>,
    pub extra: Vec<MasterRow>,
    /// `(name, seq)` lidos de `sqlite_sequence` (vazio se a tabela não existir).
    pub sequences: Vec<(String, i64)>,
}

/// Metadados por coluna de um `CREATE TABLE`: `(defaults, not_null)`, alinhados com
/// `parse_columns`.
/// Afinidade de tipo de uma coluna (SQLite, "Datatypes In SQLite" §3.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Affinity {
    Integer,
    Text,
    Blob,
    Real,
    Numeric,
}

/// Regras §3.1, pela ordem: contém `INT` → INTEGER; `CHAR`/`CLOB`/`TEXT` → TEXT; `BLOB`
/// ou vazio → BLOB; `REAL`/`FLOA`/`DOUB` → REAL; senão NUMERIC.
pub(crate) fn affinity_of(decl: &str) -> Affinity {
    let t = decl.to_ascii_uppercase();
    if t.contains("INT") {
        Affinity::Integer
    } else if t.contains("CHAR") || t.contains("CLOB") || t.contains("TEXT") {
        Affinity::Text
    } else if t.contains("BLOB") || t.trim().is_empty() {
        Affinity::Blob
    } else if t.contains("REAL") || t.contains("FLOA") || t.contains("DOUB") {
        Affinity::Real
    } else {
        Affinity::Numeric
    }
}

/// Afinidade de cada coluna de um `CREATE TABLE`, pela ordem das colunas.
pub(crate) fn column_affinities(sql: &str) -> Vec<Affinity> {
    column_defs(sql).iter().map(|d| affinity_of(&decl_type(d))).collect()
}

pub(crate) fn column_meta(sql: &str) -> (Vec<ColDefault>, Vec<bool>) {
    let defs = column_defs(sql);
    let defaults = defs.iter().map(|d| parse_default(d)).collect();
    let not_null = defs
        .iter()
        .map(|d| {
            let w = sql_words(d);
            w.windows(2).any(|p| p[0] == "NOT" && p[1] == "NULL")
        })
        .collect();
    (defaults, not_null)
}

struct Table {
    rootpage: usize,
    columns: Vec<String>,
    /// índice da coluna `INTEGER PRIMARY KEY` (alias do rowid), se existir.
    ipk: Option<usize>,
    /// por coluna: tem afinidade REAL (inteiro guardado é lido como float, como o SQLite).
    real: Vec<bool>,
    /// `Some(storage_order)` se a tabela for `WITHOUT ROWID`: a ordem física dos campos no
    /// registo (índice lógico de coluna por cada posição armazenada). O SQLite guarda as
    /// colunas da PRIMARY KEY primeiro (na ordem da PK), depois as restantes pela ordem
    /// declarada. `None` para uma tabela *rowid* normal.
    without_rowid: Option<Vec<usize>>,
    /// `DEFAULT` por coluna (para registos mais curtos — `ADD COLUMN`).
    defaults: Vec<ColDefault>,
}

impl Db {
    /// Abre uma BD a partir dos bytes do ficheiro. `Err` se o cabeçalho não for SQLite.
    pub fn open(bytes: Vec<u8>) -> Result<Db, String> {
        if bytes.len() < 100 || &bytes[..16] != b"SQLite format 3\0" {
            return Err("sqlite: não é um ficheiro SQLite válido".to_string());
        }
        let ps = u16::from_be_bytes([bytes[16], bytes[17]]) as usize;
        let page_size = if ps == 1 { 65536 } else { ps };
        if page_size < 512 || !page_size.is_power_of_two() {
            return Err(format!("sqlite: page size inválido ({page_size})"));
        }
        let reserved = bytes[20] as usize;
        let usable = page_size - reserved;
        // Codificação do texto (offset 56): 1 = UTF-8; 2/3 = UTF-16le/be. O leitor só
        // descodifica UTF-8 — antes um ficheiro UTF-16 dava nomes/texto em mojibake (ou
        // "tabela não existe") em vez de um erro claro.
        let enc = u32::from_be_bytes([bytes[56], bytes[57], bytes[58], bytes[59]]);
        match enc {
            0 | 1 => {}
            2 | 3 => {
                return Err(format!(
                    "sqlite: UTF-16{} databases are not supported (only UTF-8); convert it, e.g. `sqlite3 old.db .dump | sqlite3 new.db`",
                    if enc == 2 { "le" } else { "be" }
                ))
            }
            other => return Err(format!("sqlite: invalid text encoding {other} in the database header")),
        }
        Ok(Db { bytes, page_size, usable, path: None })
    }

    /// Associa o caminho do ficheiro (para o `db.exec(...)` de escrita saber onde gravar).
    pub fn with_path(mut self, path: String) -> Self {
        self.path = Some(path);
        self
    }
    /// O caminho associado (se aberto de disco).
    pub fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    /// Nomes das tabelas (de `sqlite_master`), excluindo as internas `sqlite_*`.
    pub fn tables(&self) -> Result<Vec<String>, String> {
        Ok(self.master_full()?.into_iter().filter(|(name, t)| t.0 == "table" && !name.starts_with("sqlite_")).map(|(name, _)| name).collect())
    }

    /// Os nomes das colunas de `table`.
    pub fn columns(&self, table: &str) -> Result<Vec<String>, String> {
        Ok(self.table_def(table)?.columns)
    }

    /// Afinidade de cada coluna de `table` (para comparações à maneira do SQLite).
    pub(crate) fn affinities(&self, table: &str) -> Result<Vec<Affinity>, String> {
        for (name, (typ, _, sql)) in self.master_full()? {
            if typ == "table" && name == table {
                return Ok(column_affinities(&sql));
            }
        }
        Err(format!("sqlite: tabela `{table}` não existe"))
    }

    /// Todas as linhas de `table` (cada linha = vetor de células, por ordem de coluna).
    pub fn rows(&self, table: &str) -> Result<Vec<Vec<Cell>>, String> {
        let def = self.table_def(table)?;
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        if let Some(order) = &def.without_rowid {
            // tabela WITHOUT ROWID: as linhas vivem numa B-tree de índice (folha 0x0a /
            // interior 0x02); o registo guarda todas as colunas em ordem física.
            self.walk_index_rows(def.rootpage, order, &def.columns, &def.real, &def.defaults, &mut out, &mut seen, 0)?;
        } else {
            self.walk_table(def.rootpage, def.ipk, &def.columns, &def.real, &def.defaults, &mut out, &mut seen, 0)?;
        }
        Ok(out)
    }

    /// Tamanho de página do ficheiro (para o *writer* preservar o mesmo).
    pub(crate) fn page_size(&self) -> usize {
        self.page_size
    }

    /// Captura o esquema **completo** para *round-trip* da escrita: tabelas (com linhas),
    /// índices (definições — a B-tree é reconstruída de raiz), triggers/views (preservados
    /// verbatim) e `sqlite_sequence` (AUTOINCREMENT). Lê B-trees de **tabela** (rowid) e de
    /// **índice** (`WITHOUT ROWID`); índices são derivados; triggers/views não têm B-tree.
    /// **Recusa** o que não reproduz fielmente — tabelas internas que não sabe gerar (exceto
    /// `sqlite_sequence`) — para nunca perder estrutura em silêncio.
    pub(crate) fn dump_full(&self) -> Result<SchemaDump, String> {
        let master = self.master_full()?;
        // 1) validação prévia: recusa o que não conseguimos reproduzir.
        for (name, (typ, _root, _sql)) in &master {
            match typ.as_str() {
                "table" => {
                    if name == "sqlite_sequence" {
                        continue; // gerada por nós quando há AUTOINCREMENT
                    }
                    if name.starts_with("sqlite_") {
                        return Err(format!(
                            "sqlite write: internal table `{name}` is not supported"
                        ));
                    }
                }
                "index" | "trigger" | "view" => {}
                other => {
                    return Err(format!(
                        "sqlite write: schema contains an unsupported entry `{other}` (`{name}`)"
                    ));
                }
            }
        }
        // 2) tabelas (com linhas) + sqlite_sequence.
        let mut tables = Vec::new();
        let mut sequences = Vec::new();
        for (name, (typ, rootpage, sql)) in &master {
            if typ != "table" {
                continue;
            }
            if name == "sqlite_sequence" {
                let cols = vec!["name".to_string(), "seq".to_string()];
                let real = vec![false; cols.len()];
                let mut rows = Vec::new();
                let mut seen = std::collections::HashSet::new();
                self.walk_rowid(*rootpage, None, &cols, &real, &[], &mut rows, &mut seen, 0)?;
                for (_rid, r) in rows {
                    let nm = cell_text(r.first());
                    let seq = match r.get(1) {
                        Some(Cell::Int(n)) => *n,
                        _ => 0,
                    };
                    if !nm.is_empty() {
                        sequences.push((nm, seq));
                    }
                }
                continue;
            }
            let (columns, ipk, real) = parse_columns(sql);
            let (defaults, not_null) = column_meta(sql);
            let autoincrement = sql.to_ascii_uppercase().contains("AUTOINCREMENT");
            let mut rows = Vec::new();
            let mut seen = std::collections::HashSet::new();
            let (without_rowid_pk, rows) = if is_without_rowid(sql) {
                // WITHOUT ROWID: lê a B-tree de índice; gera índices sintéticos como "rowid".
                let order = without_rowid_order(sql, &columns);
                let pk = without_rowid_pk_indices(sql, &columns);
                let mut logical_rows = Vec::new();
                self.walk_index_rows(*rootpage, &order, &columns, &real, &defaults, &mut logical_rows, &mut seen, 0)?;
                let keyed: Vec<(i64, Vec<Cell>)> =
                    logical_rows.into_iter().enumerate().map(|(i, r)| (i as i64, r)).collect();
                (Some(pk), keyed)
            } else {
                self.walk_rowid(*rootpage, ipk, &columns, &real, &defaults, &mut rows, &mut seen, 0)?;
                (None, rows)
            };
            tables.push(TableDump { name: name.clone(), sql: sql.clone(), columns, ipk, autoincrement, without_rowid_pk, defaults, not_null, rows });
        }
        // 3) índices. Os criados com `CREATE INDEX` têm `sql`; os IMPLÍCITOS
        //    (`sqlite_autoindex_<t>_<n>`, de restrições UNIQUE/PRIMARY KEY) têm `sql` NULL e
        //    são re-derivados das restrições da tabela. Nunca se largam em silêncio: se a
        //    derivação não bater certo com o que está no ficheiro, é erro (o *writer* recusa).
        let mut indexes = Vec::new();
        let mut extra = Vec::new();
        let mut auto_found: Vec<(String, usize)> = Vec::new();
        for (name, (typ, root, sql)) in &master {
            match typ.as_str() {
                "index" => {
                    if sql.trim().is_empty() {
                        auto_found.push((name.clone(), *root));
                        continue;
                    }
                    let (table, columns, unique) = parse_index_sql(sql);
                    indexes.push(IndexDef {
                        name: name.clone(),
                        table,
                        sql: sql.clone(),
                        columns,
                        unique,
                        auto: false,
                        rootpage: *root,
                    });
                }
                "trigger" | "view" => {
                    extra.push(MasterRow {
                        typ: typ.clone(),
                        name: name.clone(),
                        tbl_name: self.master_tbl_name(name)?,
                        sql: sql.clone(),
                    });
                }
                _ => {}
            }
        }
        // índices implícitos: o esperado (derivado do CREATE TABLE) tem de coincidir, nome a
        // nome, com o que o ficheiro contém.
        let mut expected_names = Vec::new();
        for t in &tables {
            for (ix_name, cols) in derive_autoindexes(&t.name, &t.sql, &t.columns)? {
                let root = auto_found.iter().find(|(n, _)| *n == ix_name).map(|(_, r)| *r).ok_or_else(|| {
                    format!(
                        "sqlite write: implicit index `{ix_name}` expected for table `{}` is missing from the file; refusing to rewrite",
                        t.name
                    )
                })?;
                expected_names.push(ix_name.clone());
                indexes.push(IndexDef {
                    name: ix_name,
                    table: t.name.clone(),
                    sql: String::new(),
                    columns: cols,
                    unique: true,
                    auto: true,
                    rootpage: root,
                });
            }
        }
        if let Some((n, _)) = auto_found.iter().find(|(n, _)| !expected_names.contains(n)) {
            return Err(format!(
                "sqlite write: implicit index `{n}` cannot be reproduced from the table definition; refusing to rewrite"
            ));
        }
        Ok(SchemaDump { tables, indexes, extra, sequences })
    }

    /// Os registos (por ordem da B-tree) de um índice em `rootpage` — tal como estão no
    /// ficheiro. Usado pelo *writer* para verificar que reconstrói o índice EXACTAMENTE.
    pub(crate) fn index_records(&self, rootpage: usize) -> Result<Vec<Vec<Cell>>, String> {
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        self.walk_index_raw(rootpage, &mut out, &mut seen, 0)?;
        Ok(out)
    }

    fn walk_index_raw(
        &self, pageno: usize, out: &mut Vec<Vec<Cell>>, seen: &mut std::collections::HashSet<usize>, depth: usize,
    ) -> Result<(), String> {
        if depth > 100_000 || !seen.insert(pageno) {
            return Err("sqlite: B-tree cíclica ou demasiado profunda".to_string());
        }
        let page = self.page(pageno)?;
        let hoff = if pageno == 1 { 100 } else { 0 };
        let ptype = *page.get(hoff).ok_or("sqlite: página truncada")?;
        let ncells = u16::from_be_bytes([page[hoff + 3], page[hoff + 4]]) as usize;
        let rec_at = |start: usize| -> Result<Vec<Cell>, String> {
            let (payload_len, n1) = varint(page, start)?;
            let payload = self.read_index_payload(page, start + n1, payload_len as usize)?;
            decode_record(&payload)
        };
        let ptr = |base: usize, i: usize| -> Result<usize, String> {
            let p = base + i * 2;
            Ok(u16::from_be_bytes([*page.get(p).ok_or("eof")?, *page.get(p + 1).ok_or("eof")?]) as usize)
        };
        match ptype {
            0x0a => {
                for i in 0..ncells {
                    out.push(rec_at(ptr(hoff + 8, i)?)?);
                }
            }
            0x02 => {
                for i in 0..ncells {
                    let off = ptr(hoff + 12, i)?;
                    if off + 4 > page.len() {
                        return Err("sqlite: ponteiro de célula interior fora dos limites".to_string());
                    }
                    let child = u32::from_be_bytes([page[off], page[off + 1], page[off + 2], page[off + 3]]) as usize;
                    self.walk_index_raw(child, out, seen, depth + 1)?;
                    out.push(rec_at(off + 4)?);
                }
                let right = u32::from_be_bytes([page[hoff + 8], page[hoff + 9], page[hoff + 10], page[hoff + 11]]) as usize;
                self.walk_index_raw(right, out, seen, depth + 1)?;
            }
            _ => return Err(format!("sqlite: tipo de página {ptype} não é de índice")),
        }
        Ok(())
    }

    /// Lê o `tbl_name` de uma entrada de `sqlite_master` pelo seu `name`.
    fn master_tbl_name(&self, name: &str) -> Result<String, String> {
        let cols = vec!["type".into(), "name".into(), "tbl_name".into(), "rootpage".into(), "sql".into()];
        let real = vec![false; cols.len()];
        let mut rows = Vec::new();
        let mut seen = std::collections::HashSet::new();
        self.walk_table(1, None, &cols, &real, &[], &mut rows, &mut seen, 0)?;
        for r in rows {
            if cell_text(r.get(1)) == name {
                return Ok(cell_text(r.get(2)));
            }
        }
        Ok(name.to_string())
    }

    /// Como `walk_table`, mas captura o `rowid` de cada linha (para o *writer*).
    #[allow(clippy::too_many_arguments)]
    fn walk_rowid(
        &self, pageno: usize, ipk: Option<usize>, cols: &[String], real: &[bool], defaults: &[ColDefault],
        out: &mut Vec<(i64, Vec<Cell>)>, seen: &mut std::collections::HashSet<usize>, depth: usize,
    ) -> Result<(), String> {
        if depth > 100_000 || !seen.insert(pageno) {
            return Err("sqlite: B-tree cíclica ou demasiado profunda".to_string());
        }
        let page = self.page(pageno)?;
        let hoff = if pageno == 1 { 100 } else { 0 };
        let ptype = *page.get(hoff).ok_or("sqlite: página truncada")?;
        let ncells = u16::from_be_bytes([page[hoff + 3], page[hoff + 4]]) as usize;
        match ptype {
            0x0d => {
                let ptr_base = hoff + 8;
                for i in 0..ncells {
                    let p = ptr_base + i * 2;
                    let off = u16::from_be_bytes([*page.get(p).ok_or("eof")?, *page.get(p + 1).ok_or("eof")?]) as usize;
                    let (_plen, n1) = varint(page, off)?;
                    let (rowid, _n2) = varint(page, off + n1)?;
                    let row = self.leaf_cell(pageno, off, ipk, cols, real, defaults)?;
                    out.push((rowid, row));
                }
            }
            0x05 => {
                let ptr_base = hoff + 12;
                for i in 0..ncells {
                    let p = ptr_base + i * 2;
                    let off = u16::from_be_bytes([*page.get(p).ok_or("eof")?, *page.get(p + 1).ok_or("eof")?]) as usize;
                    if off + 4 > page.len() {
                        return Err("sqlite: ponteiro de célula interior fora dos limites".to_string());
                    }
                    let child = u32::from_be_bytes([page[off], page[off + 1], page[off + 2], page[off + 3]]) as usize;
                    self.walk_rowid(child, ipk, cols, real, defaults, out, seen, depth + 1)?;
                }
                let right = u32::from_be_bytes([page[hoff + 8], page[hoff + 9], page[hoff + 10], page[hoff + 11]]) as usize;
                self.walk_rowid(right, ipk, cols, real, defaults, out, seen, depth + 1)?;
            }
            _ => return Err(format!("sqlite: tipo de página {ptype} não suportado")),
        }
        Ok(())
    }

    /// Percorre a B-tree de **índice** que armazena as linhas de uma tabela `WITHOUT ROWID`
    /// (folha `0x0a` / interior `0x02`). Cada célula (folha **e** divisor interior, que numa
    /// B-tree de índice é um registo real) é um registo completo da linha em ordem física;
    /// `order[posição_física] = índice_lógico` reordena os campos de volta à ordem declarada.
    #[allow(clippy::too_many_arguments)]
    fn walk_index_rows(
        &self, pageno: usize, order: &[usize], cols: &[String], real: &[bool], defaults: &[ColDefault],
        out: &mut Vec<Vec<Cell>>, seen: &mut std::collections::HashSet<usize>, depth: usize,
    ) -> Result<(), String> {
        if depth > 100_000 || !seen.insert(pageno) {
            return Err("sqlite: B-tree cíclica ou demasiado profunda".to_string());
        }
        let page = self.page(pageno)?;
        let hoff = if pageno == 1 { 100 } else { 0 };
        let ptype = *page.get(hoff).ok_or("sqlite: página truncada")?;
        let ncells = u16::from_be_bytes([page[hoff + 3], page[hoff + 4]]) as usize;
        match ptype {
            0x0a => {
                let ptr_base = hoff + 8;
                for i in 0..ncells {
                    let p = ptr_base + i * 2;
                    let off = u16::from_be_bytes([*page.get(p).ok_or("eof")?, *page.get(p + 1).ok_or("eof")?]) as usize;
                    let row = self.index_cell_row(pageno, off, order, cols, real, defaults)?;
                    out.push(row);
                }
            }
            0x02 => {
                let ptr_base = hoff + 12;
                for i in 0..ncells {
                    let p = ptr_base + i * 2;
                    let off = u16::from_be_bytes([*page.get(p).ok_or("eof")?, *page.get(p + 1).ok_or("eof")?]) as usize;
                    if off + 4 > page.len() {
                        return Err("sqlite: ponteiro de célula interior fora dos limites".to_string());
                    }
                    let child = u32::from_be_bytes([page[off], page[off + 1], page[off + 2], page[off + 3]]) as usize;
                    self.walk_index_rows(child, order, cols, real, defaults, out, seen, depth + 1)?;
                    // a célula interior de índice carrega TAMBÉM um registo (o divisor
                    // promovido é uma linha real numa B-tree de índice) → descodifica-o.
                    let row = self.index_cell_row(pageno, off + 4, order, cols, real, defaults)?;
                    out.push(row);
                }
                let right = u32::from_be_bytes([page[hoff + 8], page[hoff + 9], page[hoff + 10], page[hoff + 11]]) as usize;
                self.walk_index_rows(right, order, cols, real, defaults, out, seen, depth + 1)?;
            }
            _ => return Err(format!("sqlite: tipo de página {ptype} não suportado para WITHOUT ROWID")),
        }
        Ok(())
    }

    /// Descodifica uma célula de índice (`varint(payload_len)[+ rowid? não] + payload`) numa
    /// linha lógica. `start` aponta para o varint do comprimento (já depois do ponteiro de
    /// filho, nas interiores). Reordena os campos físicos pela ordem declarada via `order`.
    fn index_cell_row(
        &self, pageno: usize, start: usize, order: &[usize], cols: &[String], real: &[bool], defaults: &[ColDefault],
    ) -> Result<Vec<Cell>, String> {
        let page = self.page(pageno)?;
        let (payload_len, n1) = varint(page, start)?;
        let payload = self.read_index_payload(page, start + n1, payload_len as usize)?;
        let stored = decode_record(&payload)?;
        if stored.len() > cols.len() {
            return Err(format!(
                "sqlite: record has {} fields but the table declares {} columns (column list not understood)",
                stored.len(),
                cols.len()
            ));
        }
        // reordena: stored[posição_física] → cells[índice_lógico]. Campos em falta (registo
        // mais curto — `ADD COLUMN`) recebem o `DEFAULT` da coluna, como no SQLite.
        let mut cells = vec![Cell::Null; cols.len()];
        for (phys, &logical) in order.iter().enumerate() {
            if logical >= cells.len() {
                continue;
            }
            match stored.get(phys) {
                Some(v) => cells[logical] = v.clone(),
                None => cells[logical] = default_for_missing(defaults, logical, &cols[logical])?,
            }
        }
        for (i, c) in cells.iter_mut().enumerate() {
            if real.get(i).copied().unwrap_or(false) {
                if let Cell::Int(n) = c {
                    *c = Cell::Float(*n as f64);
                }
            }
        }
        Ok(cells)
    }

    /// O tamanho do payload vem de um varint do ficheiro: um valor forjado (ou negativo,
    /// lido como `usize`) pedia uma alocação de exabytes. Todo o payload tem de caber no
    /// próprio ficheiro, por isso maior do que ele é corrupção (achado pelo cargo-fuzz).
    fn check_payload_total(&self, total: usize) -> Result<(), String> {
        if total > self.bytes.len() {
            return Err(format!(
                "sqlite: payload declara {total} bytes, mais do que o ficheiro ({} bytes) — ficheiro corrompido",
                self.bytes.len()
            ));
        }
        Ok(())
    }

    /// Lê `total` bytes de payload de uma **folha/célula de índice**, seguindo overflow. A
    /// matemática do máximo local difere da folha de tabela: `X = (u-12)*64/255 - 23`.
    fn read_index_payload(&self, page: &[u8], start: usize, total: usize) -> Result<Vec<u8>, String> {
        let u = self.usable;
        let x = (u - 12) * 64 / 255 - 23; // máximo local numa página de índice
        if total <= x {
            let end = start.checked_add(total).filter(|&e| e <= page.len()).ok_or("sqlite: payload truncado")?;
            return Ok(page[start..end].to_vec());
        }
        let m = (u - 12) * 32 / 255 - 23;
        let k = m + (total - m) % (u - 4);
        let local = if k <= x { k } else { m };
        self.check_payload_total(total)?;
        let mut data = Vec::with_capacity(total);
        let end = start.checked_add(local).filter(|&e| e + 4 <= page.len()).ok_or("sqlite: overflow truncado")?;
        data.extend_from_slice(&page[start..end]);
        let mut next = u32::from_be_bytes([page[end], page[end + 1], page[end + 2], page[end + 3]]) as usize;
        let mut guard = 0;
        while next != 0 && data.len() < total {
            guard += 1;
            if guard > 1_000_000 {
                return Err("sqlite: cadeia de overflow demasiado longa".to_string());
            }
            let opg = self.page(next)?;
            next = u32::from_be_bytes([opg[0], opg[1], opg[2], opg[3]]) as usize;
            let take = (total - data.len()).min(u - 4);
            let avail = opg.len().min(4 + take);
            data.extend_from_slice(&opg[4..avail]);
        }
        if data.len() < total {
            return Err(format!("sqlite: cadeia de overflow acaba antes do fim do payload ({} de {total} bytes)", data.len()));
        }
        data.truncate(total);
        Ok(data)
    }

    // ── interno ──────────────────────────────────────────────────────────────

    fn table_def(&self, table: &str) -> Result<Table, String> {
        for (name, (typ, rootpage, sql)) in self.master_full()? {
            if typ == "table" && name == table {
                let (columns, ipk, real) = parse_columns(&sql);
                let (defaults, _not_null) = column_meta(&sql);
                let without_rowid = if is_without_rowid(&sql) {
                    Some(without_rowid_order(&sql, &columns))
                } else {
                    None
                };
                return Ok(Table { rootpage, columns, ipk, real, without_rowid, defaults });
            }
        }
        Err(format!("sqlite: tabela `{table}` não existe"))
    }

    /// Lê `sqlite_master` (B-tree na página 1): por entrada, `(name, (type, rootpage, sql))`.
    fn master_full(&self) -> Result<MasterRows, String> {
        let cols = vec!["type".into(), "name".into(), "tbl_name".into(), "rootpage".into(), "sql".into()];
        let real = vec![false; cols.len()];
        let mut rows = Vec::new();
        let mut seen = std::collections::HashSet::new();
        self.walk_table(1, None, &cols, &real, &[], &mut rows, &mut seen, 0)?;
        let mut out = Vec::new();
        for r in rows {
            let typ = cell_text(r.first());
            let name = cell_text(r.get(1));
            let rootpage = match r.get(3) {
                Some(Cell::Int(n)) => *n as usize,
                _ => 0,
            };
            let sql = cell_text(r.get(4));
            out.push((name, (typ, rootpage, sql)));
        }
        Ok(out)
    }

    fn page(&self, n: usize) -> Result<&[u8], String> {
        if n == 0 {
            return Err("sqlite: página 0 inválida".to_string());
        }
        let start = (n - 1).checked_mul(self.page_size).ok_or("sqlite: nº de página fora dos limites")?;
        let end = start.checked_add(self.page_size).filter(|&e| e <= self.bytes.len()).ok_or("sqlite: página fora dos limites")?;
        Ok(&self.bytes[start..end])
    }

    /// Percorre a B-tree de uma tabela (recursiva), acumulando as linhas das folhas.
    /// `seen` evita ciclos (ficheiro malicioso). `depth` limita a profundidade.
    #[allow(clippy::too_many_arguments)]
    fn walk_table(
        &self, pageno: usize, ipk: Option<usize>, cols: &[String], real: &[bool], defaults: &[ColDefault],
        out: &mut Vec<Vec<Cell>>, seen: &mut std::collections::HashSet<usize>, depth: usize,
    ) -> Result<(), String> {
        if depth > 100_000 || !seen.insert(pageno) {
            return Err("sqlite: B-tree cíclica ou demasiado profunda".to_string());
        }
        let page = self.page(pageno)?;
        // Na página 1, o cabeçalho da B-tree começa no offset 100.
        let hoff = if pageno == 1 { 100 } else { 0 };
        let ptype = *page.get(hoff).ok_or("sqlite: página truncada")?;
        let ncells = u16::from_be_bytes([page[hoff + 3], page[hoff + 4]]) as usize;
        match ptype {
            0x0d => {
                // folha de tabela: header de 8 bytes; ponteiros de célula a seguir.
                let ptr_base = hoff + 8;
                for i in 0..ncells {
                    let p = ptr_base + i * 2;
                    let off = u16::from_be_bytes([*page.get(p).ok_or("eof")?, *page.get(p + 1).ok_or("eof")?]) as usize;
                    let row = self.leaf_cell(pageno, off, ipk, cols, real, defaults)?;
                    out.push(row);
                }
            }
            0x05 => {
                // interior de tabela: header de 12 bytes; right-most pointer em hoff+8.
                let ptr_base = hoff + 12;
                for i in 0..ncells {
                    let p = ptr_base + i * 2;
                    let off = u16::from_be_bytes([*page.get(p).ok_or("eof")?, *page.get(p + 1).ok_or("eof")?]) as usize;
                    if off + 4 > page.len() {
                        return Err("sqlite: ponteiro de célula interior fora dos limites".to_string());
                    }
                    let child = u32::from_be_bytes([page[off], page[off + 1], page[off + 2], page[off + 3]]) as usize;
                    self.walk_table(child, ipk, cols, real, defaults, out, seen, depth + 1)?;
                }
                let right = u32::from_be_bytes([page[hoff + 8], page[hoff + 9], page[hoff + 10], page[hoff + 11]]) as usize;
                self.walk_table(right, ipk, cols, real, defaults, out, seen, depth + 1)?;
            }
            _ => return Err(format!("sqlite: tipo de página {ptype} não suportado (índices/overflow não são tabelas)")),
        }
        Ok(())
    }

    /// Descodifica uma célula de folha de tabela na posição `off` da página `pageno`.
    fn leaf_cell(
        &self, pageno: usize, off: usize, ipk: Option<usize>, cols: &[String], real: &[bool], defaults: &[ColDefault],
    ) -> Result<Vec<Cell>, String> {
        let page = self.page(pageno)?;
        let mut p = off;
        let (payload_len, n1) = varint(page, p)?;
        p += n1;
        let (rowid, n2) = varint(page, p)?;
        p += n2;
        let payload = self.read_payload(page, p, payload_len as usize)?;
        let mut cells = decode_record(&payload)?;
        if !cols.is_empty() && cells.len() > cols.len() {
            return Err(format!(
                "sqlite: record has {} fields but the table declares {} columns (column list not understood)",
                cells.len(),
                cols.len()
            ));
        }
        // registos mais curtos (`ALTER TABLE … ADD COLUMN`): as colunas em falta valem o
        // seu `DEFAULT` (semântica do SQLite) — nunca NULL em silêncio.
        let have = cells.len();
        for (i, col) in cols.iter().enumerate().skip(have) {
            cells.push(default_for_missing(defaults, i, col)?);
        }
        // alias rowid: a coluna INTEGER PRIMARY KEY guarda NULL no registo → usa o rowid.
        if let Some(i) = ipk {
            if matches!(cells.get(i), Some(Cell::Null)) {
                cells[i] = Cell::Int(rowid);
            }
        }
        // normaliza o nº de células ao nº de colunas (registos curtos → NULL).
        cells.resize(cols.len().max(cells.len()), Cell::Null);
        // afinidade REAL: o SQLite guarda 3.0 como inteiro e lê-o como float — replica.
        for (i, c) in cells.iter_mut().enumerate() {
            if real.get(i).copied().unwrap_or(false) {
                if let Cell::Int(n) = c {
                    *c = Cell::Float(*n as f64);
                }
            }
        }
        Ok(cells)
    }

    /// Lê `total` bytes de payload, seguindo a cadeia de *overflow* se necessário.
    fn read_payload(&self, page: &[u8], start: usize, total: usize) -> Result<Vec<u8>, String> {
        let u = self.usable;
        let x = u - 35; // máximo local numa folha de tabela
        if total <= x {
            let end = start.checked_add(total).filter(|&e| e <= page.len()).ok_or("sqlite: payload truncado")?;
            return Ok(page[start..end].to_vec());
        }
        let m = ((u - 12) * 32 / 255) - 23;
        let k = m + (total - m) % (u - 4);
        let local = if k <= x { k } else { m };
        self.check_payload_total(total)?;
        let mut data = Vec::with_capacity(total);
        let end = start.checked_add(local).filter(|&e| e + 4 <= page.len()).ok_or("sqlite: overflow truncado")?;
        data.extend_from_slice(&page[start..end]);
        // ponteiro p/ a 1ª página de overflow (4 bytes a seguir à parte local).
        let mut next = u32::from_be_bytes([page[end], page[end + 1], page[end + 2], page[end + 3]]) as usize;
        let mut guard = 0;
        while next != 0 && data.len() < total {
            guard += 1;
            if guard > 1_000_000 {
                return Err("sqlite: cadeia de overflow demasiado longa".to_string());
            }
            let opg = self.page(next)?;
            next = u32::from_be_bytes([opg[0], opg[1], opg[2], opg[3]]) as usize;
            let take = (total - data.len()).min(u - 4);
            let avail = opg.len().min(4 + take);
            data.extend_from_slice(&opg[4..avail]);
        }
        if data.len() < total {
            return Err(format!("sqlite: cadeia de overflow acaba antes do fim do payload ({} de {total} bytes)", data.len()));
        }
        data.truncate(total);
        Ok(data)
    }
}

/// Lê um varint do SQLite (big-endian, até 9 bytes). Devolve (valor, nº de bytes).
fn varint(b: &[u8], pos: usize) -> Result<(i64, usize), String> {
    let mut result: u64 = 0;
    for i in 0..9 {
        let byte = *b.get(pos + i).ok_or("sqlite: varint truncado")?;
        if i == 8 {
            result = (result << 8) | byte as u64;
            return Ok((result as i64, 9));
        }
        result = (result << 7) | (byte & 0x7f) as u64;
        if byte & 0x80 == 0 {
            return Ok((result as i64, i + 1));
        }
    }
    Ok((result as i64, 9))
}

/// Descodifica um registo SQLite (header de serial types + corpo) em células.
fn decode_record(rec: &[u8]) -> Result<Vec<Cell>, String> {
    let (header_len, n) = varint(rec, 0)?;
    let header_len = header_len as usize;
    if header_len > rec.len() {
        return Err("sqlite: header de registo inválido".to_string());
    }
    let mut serials = Vec::new();
    let mut p = n;
    while p < header_len {
        let (st, sn) = varint(rec, p)?;
        serials.push(st as u64);
        p += sn;
    }
    let mut body = header_len;
    let mut cells = Vec::with_capacity(serials.len());
    for st in serials {
        let (cell, size) = read_serial(st, rec, body)?;
        cells.push(cell);
        body += size;
    }
    Ok(cells)
}

/// Lê um valor pelo seu *serial type*. Devolve (célula, nº de bytes consumidos no corpo).
fn read_serial(st: u64, rec: &[u8], pos: usize) -> Result<(Cell, usize), String> {
    let int_be = |n: usize| -> Result<i64, String> {
        let end = pos.checked_add(n).filter(|&e| e <= rec.len()).ok_or("sqlite: valor truncado")?;
        let mut v: i64 = 0;
        for &byte in &rec[pos..end] {
            v = (v << 8) | byte as i64;
        }
        // extensão de sinal para inteiros com bit alto a 1.
        let bits = n * 8;
        if bits < 64 && v & (1 << (bits - 1)) != 0 {
            v -= 1 << bits;
        }
        Ok(v)
    };
    Ok(match st {
        0 => (Cell::Null, 0),
        1 => (Cell::Int(int_be(1)?), 1),
        2 => (Cell::Int(int_be(2)?), 2),
        3 => (Cell::Int(int_be(3)?), 3),
        4 => (Cell::Int(int_be(4)?), 4),
        5 => (Cell::Int(int_be(6)?), 6),
        6 => (Cell::Int(int_be(8)?), 8),
        7 => {
            let end = pos.checked_add(8).filter(|&e| e <= rec.len()).ok_or("sqlite: float truncado")?;
            let mut a = [0u8; 8];
            a.copy_from_slice(&rec[pos..end]);
            (Cell::Float(f64::from_be_bytes(a)), 8)
        }
        8 => (Cell::Int(0), 0),
        9 => (Cell::Int(1), 0),
        n if n >= 12 && n % 2 == 0 => {
            let len = ((n - 12) / 2) as usize;
            let end = pos.checked_add(len).filter(|&e| e <= rec.len()).ok_or("sqlite: blob truncado")?;
            (Cell::Blob(rec[pos..end].to_vec()), len)
        }
        n if n >= 13 => {
            let len = ((n - 13) / 2) as usize;
            let end = pos.checked_add(len).filter(|&e| e <= rec.len()).ok_or("sqlite: texto truncado")?;
            (Cell::Text(String::from_utf8_lossy(&rec[pos..end]).into_owned()), len)
        }
        _ => return Err(format!("sqlite: serial type reservado {st}")),
    })
}

fn cell_text(c: Option<&Cell>) -> String {
    match c {
        Some(Cell::Text(s)) => s.clone(),
        _ => String::new(),
    }
}

/// Extrai os nomes de coluna e a coluna `INTEGER PRIMARY KEY` (alias do rowid) de um
/// `CREATE TABLE`. Parser deliberadamente simples (cobre o caso comum).
pub(crate) fn parse_columns(sql: &str) -> (Vec<String>, Option<usize>, Vec<bool>) {
    let mut cols = Vec::new();
    let mut real = Vec::new();
    let mut ipk = None;
    for def in column_defs(sql) {
        let name = unquote_ident(def.split_whitespace().next().unwrap_or(""));
        let ty = decl_type(&def);
        let w = sql_words(&def);
        // alias do rowid: tipo declarado EXACTAMENTE `INTEGER` + `PRIMARY KEY` na coluna, e
        // sem `DESC` (`INTEGER PRIMARY KEY DESC` NÃO é alias — peculiaridade do SQLite).
        if ty == "INTEGER" && has_seq(&w, &["PRIMARY", "KEY"]) && !w.iter().any(|x| x == "DESC") {
            ipk = Some(cols.len());
        }
        // afinidade REAL (regras do SQLite, sobre o TIPO declarado): contém REAL/FLOA/DOUB
        // e não contém INT (INT tem precedência → afinidade INTEGER).
        let is_real = (ty.contains("REAL") || ty.contains("FLOA") || ty.contains("DOUB")) && !ty.contains("INT");
        real.push(is_real);
        cols.push(name);
    }
    // `PRIMARY KEY(col)` ao nível da tabela sobre uma única coluna `INTEGER` também é alias.
    if ipk.is_none() {
        for part in table_constraints(sql) {
            let w = sql_words(&part);
            if w.first().map(|x| x == "PRIMARY").unwrap_or(false) {
                let pk = paren_cols(&part);
                if pk.len() == 1 {
                    if let Some(i) = cols.iter().position(|c| c.eq_ignore_ascii_case(&pk[0])) {
                        if decl_type(&column_defs(sql)[i]) == "INTEGER" {
                            ipk = Some(i);
                        }
                    }
                }
            }
        }
    }
    if is_without_rowid(sql) {
        ipk = None; // WITHOUT ROWID não tem rowid → não há alias
    }
    (cols, ipk, real)
}

/// Divide `inner` pelas vírgulas de topo, ignorando as que estão entre parênteses ou
/// dentro de literais/identificadores citados (`'…'`, `"…"`, `` `…` ``, `[…]`).
fn split_top(inner: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    let mut quote: Option<char> = None;
    for (i, ch) in inner.char_indices() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' | '`' => quote = Some(ch),
            '[' => quote = Some(']'),
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(inner[start..i].trim().to_string());
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(inner[start..].trim().to_string());
    parts
}

/// O corpo entre o primeiro `(` e o último `)` de um `CREATE TABLE`.
fn create_body(sql: &str) -> Option<&str> {
    let open = sql.find('(')?;
    let close = sql.rfind(')').filter(|&c| c > open)?;
    Some(&sql[open + 1..close])
}

fn is_table_constraint(def: &str) -> bool {
    let upper = def.trim_start().to_ascii_uppercase();
    ["PRIMARY", "FOREIGN", "UNIQUE", "CHECK", "CONSTRAINT"]
        .iter()
        .any(|k| upper.starts_with(k) && upper[k.len()..].chars().next().map(|c| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(true))
}

/// As definições de COLUNA (texto cru) de um `CREATE TABLE`, pela ordem declarada.
pub(crate) fn column_defs(sql: &str) -> Vec<String> {
    match create_body(sql) {
        Some(b) => split_top(b)
            .into_iter()
            .filter(|d| !d.is_empty() && !is_table_constraint(d))
            .filter(|d| !unquote_ident(d.split_whitespace().next().unwrap_or("")).is_empty())
            .collect(),
        None => Vec::new(),
    }
}

/// As restrições ao nível da TABELA (`PRIMARY KEY(…)`, `UNIQUE(…)`, `CHECK`, `FOREIGN KEY`),
/// já sem o prefixo `CONSTRAINT nome`.
pub(crate) fn table_constraints(sql: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(b) = create_body(sql) {
        for d in split_top(b) {
            if !is_table_constraint(&d) {
                continue;
            }
            let upper = d.to_ascii_uppercase();
            if upper.starts_with("CONSTRAINT") {
                // salta `CONSTRAINT` e o nome.
                let rest = d["CONSTRAINT".len()..].trim_start();
                let after_name = rest.split_once(char::is_whitespace).map(|(_, r)| r).unwrap_or("");
                out.push(after_name.trim().to_string());
            } else {
                out.push(d);
            }
        }
    }
    out
}

/// As palavras (MAIÚSCULAS) de um troço de SQL, fora de literais e identificadores citados.
pub(crate) fn sql_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in s.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' {
            cur.push(ch.to_ascii_uppercase());
            continue;
        }
        if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        match ch {
            '\'' | '"' | '`' => quote = Some(ch),
            '[' => quote = Some(']'),
            _ => {}
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn has_seq(words: &[String], seq: &[&str]) -> bool {
    words.windows(seq.len()).any(|w| w.iter().zip(seq).all(|(a, b)| a == b))
}

/// O tipo declarado de uma coluna (palavras entre o nome e a primeira restrição), em
/// MAIÚSCULAS e separado por espaços (`"INTEGER"`, `"VARCHAR 10"`, …).
pub(crate) fn decl_type(def: &str) -> String {
    const STOP: &[&str] = &[
        "CONSTRAINT", "PRIMARY", "NOT", "NULL", "UNIQUE", "CHECK", "DEFAULT", "COLLATE", "REFERENCES", "GENERATED", "AS",
    ];
    let quoted_name = def.trim_start().starts_with(['"', '`', '[', '\'']);
    let w = sql_words(def);
    let skip = if quoted_name { 0 } else { 1 };
    w.iter().skip(skip).take_while(|x| !STOP.contains(&x.as_str())).cloned().collect::<Vec<_>>().join(" ")
}

/// Os nomes das colunas dentro do primeiro `(…)` de uma restrição (`UNIQUE(a, b)`).
fn paren_cols(part: &str) -> Vec<String> {
    match (part.find('('), part.rfind(')')) {
        (Some(o), Some(c)) if c > o => part[o + 1..c]
            .split(',')
            .map(|p| unquote_ident(p.split_whitespace().next().unwrap_or("")))
            .filter(|s| !s.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

/// O `DEFAULT` de uma definição de coluna. Só constantes literais são materializáveis.
pub(crate) fn parse_default(def: &str) -> ColDefault {
    // localiza a palavra DEFAULT fora de literais.
    let chars: Vec<char> = def.chars().collect();
    let mut i = 0;
    let mut quote: Option<char> = None;
    let mut at = None;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match c {
            '\'' | '"' | '`' => quote = Some(c),
            '[' => quote = Some(']'),
            _ => {}
        }
        let boundary_before = i == 0 || !(chars[i - 1].is_ascii_alphanumeric() || chars[i - 1] == '_');
        if boundary_before && i + 7 <= chars.len() {
            let word: String = chars[i..i + 7].iter().collect();
            let boundary_after = chars.get(i + 7).map(|c| !(c.is_ascii_alphanumeric() || *c == '_')).unwrap_or(true);
            if word.eq_ignore_ascii_case("DEFAULT") && boundary_after {
                at = Some(i + 7);
                break;
            }
        }
        i += 1;
    }
    let Some(mut j) = at else { return ColDefault::Null };
    while j < chars.len() && chars[j].is_whitespace() {
        j += 1;
    }
    let rest: String = chars[j..].iter().collect();
    let unsupported = || ColDefault::Unsupported(rest.split_whitespace().next().unwrap_or("").to_string());
    match chars.get(j) {
        Some('\'') => {
            let mut s = String::new();
            let mut k = j + 1;
            while k < chars.len() {
                if chars[k] == '\'' {
                    if chars.get(k + 1) == Some(&'\'') {
                        s.push('\'');
                        k += 2;
                        continue;
                    }
                    return ColDefault::Lit(Cell::Text(s));
                }
                s.push(chars[k]);
                k += 1;
            }
            unsupported()
        }
        Some(c) if *c == '+' || *c == '-' || c.is_ascii_digit() || *c == '.' => {
            let mut k = j;
            let mut neg = false;
            if chars[k] == '+' || chars[k] == '-' {
                neg = chars[k] == '-';
                k += 1;
                while k < chars.len() && chars[k].is_whitespace() {
                    k += 1;
                }
            }
            let mut num = String::new();
            while k < chars.len() && (chars[k].is_ascii_alphanumeric() || chars[k] == '.' || ((chars[k] == '+' || chars[k] == '-') && matches!(num.chars().last(), Some('e' | 'E')))) {
                num.push(chars[k]);
                k += 1;
            }
            let signed = if neg { format!("-{num}") } else { num.clone() };
            if !num.contains(['.', 'e', 'E', 'x', 'X']) {
                if let Ok(n) = signed.parse::<i64>() {
                    return ColDefault::Lit(Cell::Int(n));
                }
            }
            if num.contains(['x', 'X']) {
                return unsupported();
            }
            match signed.parse::<f64>() {
                Ok(f) if f.is_finite() => ColDefault::Lit(Cell::Float(f)),
                _ => unsupported(),
            }
        }
        Some(c) if c.is_ascii_alphabetic() => {
            let word: String = chars[j..].iter().take_while(|c| c.is_ascii_alphanumeric() || **c == '_').collect();
            let up = word.to_ascii_uppercase();
            match up.as_str() {
                "NULL" => ColDefault::Null,
                "TRUE" => ColDefault::Lit(Cell::Int(1)),
                "FALSE" => ColDefault::Lit(Cell::Int(0)),
                "X" if chars.get(j + 1) == Some(&'\'') => {
                    let hex: String = chars[j + 2..].iter().take_while(|c| **c != '\'').collect();
                    if !hex.len().is_multiple_of(2) {
                        return unsupported();
                    }
                    let mut b = Vec::new();
                    for k in (0..hex.len()).step_by(2) {
                        match hex.get(k..k + 2).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                            Some(v) => b.push(v),
                            None => return unsupported(),
                        }
                    }
                    ColDefault::Lit(Cell::Blob(b))
                }
                _ => unsupported(),
            }
        }
        _ => unsupported(),
    }
}

/// O valor de uma coluna AUSENTE num registo antigo (mais curto): o seu `DEFAULT`.
pub(crate) fn default_for_missing(defaults: &[ColDefault], i: usize, col: &str) -> Result<Cell, String> {
    match defaults.get(i) {
        None | Some(ColDefault::Null) => Ok(Cell::Null),
        Some(ColDefault::Lit(c)) => Ok(c.clone()),
        Some(ColDefault::Unsupported(t)) => Err(format!(
            "sqlite: column `{col}` is absent from an older record and its DEFAULT `{t}` is not a constant this reader can evaluate"
        )),
    }
}

/// Os índices IMPLÍCITOS que o SQLite cria para as restrições `PRIMARY KEY` (não-alias) e
/// `UNIQUE` de uma tabela *rowid*: `(nome, colunas)` pela ordem de criação
/// (`sqlite_autoindex_<tabela>_<n>`); restrições com as mesmas colunas partilham um índice.
/// `Err` para casos que não reproduzimos (UNIQUE em tabelas `WITHOUT ROWID`).
pub(crate) fn derive_autoindexes(table: &str, sql: &str, columns: &[String]) -> Result<Vec<(String, Vec<String>)>, String> {
    let wr = is_without_rowid(sql);
    let mut lists: Vec<Vec<String>> = Vec::new();
    let add = |cols: Vec<String>, lists: &mut Vec<Vec<String>>| {
        let same = |a: &Vec<String>| a.len() == cols.len() && a.iter().zip(&cols).all(|(x, y)| x.eq_ignore_ascii_case(y));
        if !lists.iter().any(same) {
            lists.push(cols);
        }
    };
    let defs = column_defs(sql);
    // 1) restrições de coluna, pela ordem textual.
    for def in &defs {
        let name = unquote_ident(def.split_whitespace().next().unwrap_or(""));
        let w = sql_words(def);
        let mut events: Vec<(usize, bool)> = Vec::new(); // (posição, é_pk)
        for (i, x) in w.iter().enumerate() {
            if x == "PRIMARY" && w.get(i + 1).map(|k| k == "KEY").unwrap_or(false) {
                events.push((i, true));
            } else if x == "UNIQUE" {
                events.push((i, false));
            }
        }
        for (_, is_pk) in events {
            if is_pk {
                let alias = decl_type(def) == "INTEGER" && !w.iter().any(|x| x == "DESC");
                if wr || alias {
                    continue; // PK de WITHOUT ROWID é a própria tabela; alias usa o rowid
                }
            } else if wr {
                return Err(format!("sqlite write: UNIQUE constraints on WITHOUT ROWID table `{table}` are not supported"));
            }
            add(vec![name.clone()], &mut lists);
        }
    }
    // 2) restrições de tabela.
    for part in table_constraints(sql) {
        let w = sql_words(&part);
        let kind = w.first().map(String::as_str).unwrap_or("");
        if kind != "PRIMARY" && kind != "UNIQUE" {
            continue;
        }
        let cols = paren_cols(&part);
        if kind == "PRIMARY" {
            if wr {
                continue;
            }
            if cols.len() == 1 {
                if let Some(i) = columns.iter().position(|c| c.eq_ignore_ascii_case(&cols[0])) {
                    if defs.get(i).map(|d| decl_type(d) == "INTEGER").unwrap_or(false) {
                        continue; // alias do rowid
                    }
                }
            }
        } else if wr {
            return Err(format!("sqlite write: UNIQUE constraints on WITHOUT ROWID table `{table}` are not supported"));
        }
        add(cols, &mut lists);
    }
    let mut out = Vec::new();
    for (i, cols) in lists.into_iter().enumerate() {
        for c in &cols {
            if !columns.iter().any(|tc| tc.eq_ignore_ascii_case(c)) {
                return Err(format!("sqlite write: constraint on table `{table}` references unknown column `{c}`"));
            }
        }
        out.push((format!("sqlite_autoindex_{table}_{}", i + 1), cols));
    }
    Ok(out)
}

/// Verdadeiro se o `CREATE TABLE` declarar `WITHOUT ROWID` (após o `)` de fecho).
pub(crate) fn is_without_rowid(sql: &str) -> bool {
    sql.to_ascii_uppercase().replace([' ', '\n', '\t', '\r'], "").contains("WITHOUTROWID")
}

/// Separa o corpo entre o `(` de topo e o `)` correspondente em partes (vírgulas de topo).
fn top_level_parts(sql: &str) -> Vec<String> {
    match create_body(sql) {
        Some(b) => split_top(b),
        None => Vec::new(),
    }
}

fn unquote_ident(s: &str) -> String {
    s.trim().trim_matches(|c| c == '"' || c == '`' || c == '[' || c == ']' || c == '\'').to_string()
}

/// Nomes das colunas da PRIMARY KEY (na ordem da PK) de um `CREATE TABLE`. Cobre PK ao nível
/// da coluna (`col TYPE PRIMARY KEY`) e ao nível da tabela (`PRIMARY KEY(c1, c2)`).
pub(crate) fn parse_pk_columns(sql: &str) -> Vec<String> {
    let parts = top_level_parts(sql);
    // 1) PRIMARY KEY ao nível da tabela tem prioridade quando presente.
    for def in &parts {
        let upper = def.to_ascii_uppercase();
        if upper.starts_with("PRIMARY KEY") || upper.starts_with("PRIMARY  KEY") {
            if let (Some(o), Some(c)) = (def.find('('), def.rfind(')')) {
                if c > o {
                    return def[o + 1..c]
                        .split(',')
                        .map(|p| unquote_ident(p.split_whitespace().next().unwrap_or("")))
                        .filter(|s| !s.is_empty())
                        .collect();
                }
            }
        }
    }
    // 2) senão, a coluna com `PRIMARY KEY` inline.
    for def in &parts {
        let upper = def.to_ascii_uppercase();
        if upper.starts_with("FOREIGN KEY") || upper.starts_with("UNIQUE") || upper.starts_with("CHECK")
            || upper.starts_with("CONSTRAINT")
        {
            continue;
        }
        if upper.contains("PRIMARY KEY") {
            let name = unquote_ident(def.split_whitespace().next().unwrap_or(""));
            if !name.is_empty() {
                return vec![name];
            }
        }
    }
    Vec::new()
}

/// Índices lógicos (posição na `columns`) das colunas da PRIMARY KEY, na ordem da PK.
pub(crate) fn without_rowid_pk_indices(sql: &str, columns: &[String]) -> Vec<usize> {
    parse_pk_columns(sql)
        .iter()
        .filter_map(|pk| columns.iter().position(|c| c.eq_ignore_ascii_case(pk)))
        .collect()
}

/// Ordem física dos campos no registo de uma tabela `WITHOUT ROWID`: colunas da PK primeiro
/// (na ordem da PK), depois as restantes pela ordem declarada. Devolve, por posição física,
/// o índice lógico da coluna. Se a PK não for reconhecida, mantém a ordem declarada.
pub(crate) fn without_rowid_order(sql: &str, columns: &[String]) -> Vec<usize> {
    let pk = without_rowid_pk_indices(sql, columns);
    if pk.is_empty() {
        return (0..columns.len()).collect();
    }
    let mut order = pk.clone();
    for i in 0..columns.len() {
        if !pk.contains(&i) {
            order.push(i);
        }
    }
    order
}

/// Extrai `(tabela, colunas, unique)` de um `CREATE [UNIQUE] INDEX nome ON tabela (cols)`.
/// Parser deliberadamente simples (cobre o caso comum, igual ao `parse_columns`).
pub(crate) fn parse_index_sql(sql: &str) -> (String, Vec<String>, bool) {
    let upper = sql.to_ascii_uppercase();
    let unique = upper.contains("UNIQUE");
    // tabela: o token logo após " ON ".
    let table = match upper.find(" ON ") {
        Some(i) => {
            let rest = &sql[i + 4..];
            let rest = rest.trim_start();
            let end = rest.find(|c: char| c.is_whitespace() || c == '(').unwrap_or(rest.len());
            rest[..end].trim_matches(|c| c == '"' || c == '`' || c == '[' || c == ']' || c == '\'').to_string()
        }
        None => String::new(),
    };
    // colunas: dentro do primeiro `(...)`.
    let cols = match (sql.find('('), sql.rfind(')')) {
        (Some(o), Some(c)) if c > o => {
            let inner = &sql[o + 1..c];
            inner
                .split(',')
                .map(|p| {
                    // ignora qualificadores tipo ASC/DESC/COLLATE.
                    let tok = p.split_whitespace().next().unwrap_or("");
                    tok.trim_matches(|c| c == '"' || c == '`' || c == '[' || c == ']' || c == '\'').to_string()
                })
                .filter(|s| !s.is_empty())
                .collect()
        }
        _ => Vec::new(),
    };
    (table, cols, unique)
}

#[cfg(test)]
mod tests {
    #[test]
    fn audit_utf16_e_recusado_com_erro_claro() {
        let mut b = vec![0u8; 512];
        b[..16].copy_from_slice(b"SQLite format 3\0");
        b[16] = 2; // page size 512
        for (enc, tag) in [(2u8, "UTF-16le"), (3, "UTF-16be")] {
            b[59] = enc;
            let e = Db::open(b.clone()).err().unwrap();
            assert!(e.contains(tag) && e.contains("not supported"), "{e}");
        }
        b[59] = 9;
        assert!(Db::open(b.clone()).err().unwrap().contains("invalid text encoding"));
        let p = std::env::temp_dir().join(format!("ayize_utf16_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&p);
        if let Ok(o) = std::process::Command::new("sqlite3").arg(&p).arg("PRAGMA encoding='UTF-16le'; CREATE TABLE t(x); INSERT INTO t VALUES ('é');").output() {
            if o.status.success() {
                let e = Db::open(std::fs::read(&p).unwrap()).err().unwrap();
                assert!(e.contains("UTF-16le"), "{e}");
            }
        }
        let _ = std::fs::remove_file(&p);
    }

    use super::*;

    fn db() -> Db {
        let bytes = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/sqlite/test.db")).unwrap();
        Db::open(bytes).unwrap()
    }

    #[test]
    fn le_tabelas_colunas_e_linhas_iguais_ao_sqlite3() {
        let d = db();
        let mut tabs = d.tables().unwrap();
        tabs.sort();
        assert_eq!(tabs, vec!["notes", "users"]);
        assert_eq!(d.columns("users").unwrap(), vec!["id", "name", "age", "score", "data"]);

        let rows = d.rows("users").unwrap();
        assert_eq!(rows.len(), 4);
        // alias rowid (id INTEGER PRIMARY KEY), texto unicode, real, blob, NULLs.
        assert_eq!(rows[0], vec![Cell::Int(1), Cell::Text("alice".into()), Cell::Int(30), Cell::Float(9.5), Cell::Blob(vec![1, 2])]);
        assert_eq!(rows[1], vec![Cell::Int(2), Cell::Text("bob".into()), Cell::Int(25), Cell::Float(7.25), Cell::Null]);
        assert_eq!(rows[2], vec![Cell::Int(3), Cell::Text("cécile".into()), Cell::Int(41), Cell::Null, Cell::Blob(b"xyz".to_vec())]);
        assert_eq!(rows[3], vec![Cell::Int(4), Cell::Text("dave".into()), Cell::Null, Cell::Float(3.0), Cell::Blob(vec![])]);
    }

    #[test]
    fn le_overflow() {
        // a linha de `notes` tem 5000 chars → força páginas de overflow.
        let rows = db().rows("notes").unwrap();
        assert_eq!(rows.len(), 1);
        match &rows[0][1] {
            Cell::Text(s) => {
                assert_eq!(s.len(), 5000);
                assert!(s.chars().all(|c| c == 'x'));
            }
            other => panic!("esperado texto, veio {other:?}"),
        }
    }

    #[test]
    fn payload_gigante_forjado_e_erro_nao_alocacao() {
        // Regressão (cargo-fuzz, alvo `sqlite`): o varint do tamanho do payload de uma célula
        // valia ~5e18 e o leitor fazia `Vec::with_capacity` disso — abort por alocação, que
        // nem o `catch_unwind` apanha. Agora é `Err` com a causa.
        let bytes = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/sqlite/fuzz-huge-payload.db")).unwrap();
        let db = Db::open(bytes).expect("o cabeçalho do input é válido");
        let err = db.tables().expect_err("payload maior que o ficheiro tem de ser erro");
        assert!(err.contains("payload"), "{err}");
    }

    #[test]
    fn ficheiro_invalido_e_corrompido_nao_entram_em_panico() {
        assert!(Db::open(b"not a sqlite file".to_vec()).is_err());
        assert!(Db::open(vec![0u8; 50]).is_err());
        // fuzz: trunca e corrompe a BD válida — nunca pânico (Ok/Err apenas).
        let valid = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/sqlite/test.db")).unwrap();
        for i in (100..valid.len()).step_by(37) {
            if let Ok(d) = Db::open(valid[..i].to_vec()) {
                let _ = d.tables();
                let _ = d.rows("users");
                let _ = d.rows("notes");
            }
        }
        let mut seed: u64 = 0xC0FFEE;
        for _ in 0..3000 {
            let mut b = valid.clone();
            for _ in 0..20 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let idx = (seed >> 20) as usize % b.len();
                b[idx] = (seed >> 8) as u8;
            }
            if let Ok(d) = Db::open(b) {
                let _ = d.tables();
                let _ = d.rows("users");
                let _ = d.rows("notes");
            }
        }
    }
}
