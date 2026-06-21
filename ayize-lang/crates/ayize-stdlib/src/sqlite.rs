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

    /// Todas as linhas de `table` (cada linha = vetor de células, por ordem de coluna).
    pub fn rows(&self, table: &str) -> Result<Vec<Vec<Cell>>, String> {
        let def = self.table_def(table)?;
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        if let Some(order) = &def.without_rowid {
            // tabela WITHOUT ROWID: as linhas vivem numa B-tree de índice (folha 0x0a /
            // interior 0x02); o registo guarda todas as colunas em ordem física.
            self.walk_index_rows(def.rootpage, order, &def.columns, &def.real, &mut out, &mut seen, 0)?;
        } else {
            self.walk_table(def.rootpage, def.ipk, &def.columns, &def.real, &mut out, &mut seen, 0)?;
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
                self.walk_rowid(*rootpage, None, &cols, &real, &mut rows, &mut seen, 0)?;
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
            let autoincrement = sql.to_ascii_uppercase().contains("AUTOINCREMENT");
            let mut rows = Vec::new();
            let mut seen = std::collections::HashSet::new();
            let (without_rowid_pk, rows) = if is_without_rowid(sql) {
                // WITHOUT ROWID: lê a B-tree de índice; gera índices sintéticos como "rowid".
                let order = without_rowid_order(sql, &columns);
                let pk = without_rowid_pk_indices(sql, &columns);
                let mut logical_rows = Vec::new();
                self.walk_index_rows(*rootpage, &order, &columns, &real, &mut logical_rows, &mut seen, 0)?;
                let keyed: Vec<(i64, Vec<Cell>)> =
                    logical_rows.into_iter().enumerate().map(|(i, r)| (i as i64, r)).collect();
                (Some(pk), keyed)
            } else {
                self.walk_rowid(*rootpage, ipk, &columns, &real, &mut rows, &mut seen, 0)?;
                (None, rows)
            };
            tables.push(TableDump { name: name.clone(), sql: sql.clone(), columns, ipk, autoincrement, without_rowid_pk, rows });
        }
        // 3) índices (só auto-criados pelo utilizador via CREATE INDEX têm `sql`; os
        //    implícitos de UNIQUE/PRIMARY KEY têm `sql` vazio — esses são reconstruídos
        //    a partir das restrições da tabela, fora deste captador).
        let mut indexes = Vec::new();
        let mut extra = Vec::new();
        for (name, (typ, _root, sql)) in &master {
            match typ.as_str() {
                "index" => {
                    if sql.trim().is_empty() {
                        // índice implícito (UNIQUE/PRIMARY KEY na tabela) — sem SQL próprio.
                        // Não o capturamos aqui; é re-derivado das restrições da tabela.
                        continue;
                    }
                    let (table, columns, unique) = parse_index_sql(sql);
                    indexes.push(IndexDef { name: name.clone(), table, sql: sql.clone(), columns, unique });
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
        Ok(SchemaDump { tables, indexes, extra, sequences })
    }

    /// Lê o `tbl_name` de uma entrada de `sqlite_master` pelo seu `name`.
    fn master_tbl_name(&self, name: &str) -> Result<String, String> {
        let cols = vec!["type".into(), "name".into(), "tbl_name".into(), "rootpage".into(), "sql".into()];
        let real = vec![false; cols.len()];
        let mut rows = Vec::new();
        let mut seen = std::collections::HashSet::new();
        self.walk_table(1, None, &cols, &real, &mut rows, &mut seen, 0)?;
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
        &self, pageno: usize, ipk: Option<usize>, cols: &[String], real: &[bool],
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
                    let row = self.leaf_cell(pageno, off, ipk, cols, real)?;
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
                    self.walk_rowid(child, ipk, cols, real, out, seen, depth + 1)?;
                }
                let right = u32::from_be_bytes([page[hoff + 8], page[hoff + 9], page[hoff + 10], page[hoff + 11]]) as usize;
                self.walk_rowid(right, ipk, cols, real, out, seen, depth + 1)?;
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
        &self, pageno: usize, order: &[usize], cols: &[String], real: &[bool],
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
                    let row = self.index_cell_row(pageno, off, order, cols, real)?;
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
                    self.walk_index_rows(child, order, cols, real, out, seen, depth + 1)?;
                    // a célula interior de índice carrega TAMBÉM um registo (o divisor
                    // promovido é uma linha real numa B-tree de índice) → descodifica-o.
                    let row = self.index_cell_row(pageno, off + 4, order, cols, real)?;
                    out.push(row);
                }
                let right = u32::from_be_bytes([page[hoff + 8], page[hoff + 9], page[hoff + 10], page[hoff + 11]]) as usize;
                self.walk_index_rows(right, order, cols, real, out, seen, depth + 1)?;
            }
            _ => return Err(format!("sqlite: tipo de página {ptype} não suportado para WITHOUT ROWID")),
        }
        Ok(())
    }

    /// Descodifica uma célula de índice (`varint(payload_len)[+ rowid? não] + payload`) numa
    /// linha lógica. `start` aponta para o varint do comprimento (já depois do ponteiro de
    /// filho, nas interiores). Reordena os campos físicos pela ordem declarada via `order`.
    fn index_cell_row(&self, pageno: usize, start: usize, order: &[usize], cols: &[String], real: &[bool]) -> Result<Vec<Cell>, String> {
        let page = self.page(pageno)?;
        let (payload_len, n1) = varint(page, start)?;
        let payload = self.read_index_payload(page, start + n1, payload_len as usize)?;
        let stored = decode_record(&payload)?;
        // reordena: stored[posição_física] → cells[índice_lógico].
        let mut cells = vec![Cell::Null; cols.len()];
        for (phys, &logical) in order.iter().enumerate() {
            if let Some(v) = stored.get(phys) {
                if logical < cells.len() {
                    cells[logical] = v.clone();
                }
            }
        }
        // registos mais curtos do que o esperado → restantes ficam NULL (já inicializado).
        for (i, c) in cells.iter_mut().enumerate() {
            if real.get(i).copied().unwrap_or(false) {
                if let Cell::Int(n) = c {
                    *c = Cell::Float(*n as f64);
                }
            }
        }
        Ok(cells)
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
        data.truncate(total);
        Ok(data)
    }

    // ── interno ──────────────────────────────────────────────────────────────

    fn table_def(&self, table: &str) -> Result<Table, String> {
        for (name, (typ, rootpage, sql)) in self.master_full()? {
            if typ == "table" && name == table {
                let (columns, ipk, real) = parse_columns(&sql);
                let without_rowid = if is_without_rowid(&sql) {
                    Some(without_rowid_order(&sql, &columns))
                } else {
                    None
                };
                return Ok(Table { rootpage, columns, ipk, real, without_rowid });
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
        self.walk_table(1, None, &cols, &real, &mut rows, &mut seen, 0)?;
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
        &self, pageno: usize, ipk: Option<usize>, cols: &[String], real: &[bool],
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
                    let row = self.leaf_cell(pageno, off, ipk, cols, real)?;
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
                    self.walk_table(child, ipk, cols, real, out, seen, depth + 1)?;
                }
                let right = u32::from_be_bytes([page[hoff + 8], page[hoff + 9], page[hoff + 10], page[hoff + 11]]) as usize;
                self.walk_table(right, ipk, cols, real, out, seen, depth + 1)?;
            }
            _ => return Err(format!("sqlite: tipo de página {ptype} não suportado (índices/overflow não são tabelas)")),
        }
        Ok(())
    }

    /// Descodifica uma célula de folha de tabela na posição `off` da página `pageno`.
    fn leaf_cell(&self, pageno: usize, off: usize, ipk: Option<usize>, cols: &[String], real: &[bool]) -> Result<Vec<Cell>, String> {
        let page = self.page(pageno)?;
        let mut p = off;
        let (payload_len, n1) = varint(page, p)?;
        p += n1;
        let (rowid, n2) = varint(page, p)?;
        p += n2;
        let payload = self.read_payload(page, p, payload_len as usize)?;
        let mut cells = decode_record(&payload)?;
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
    let open = match sql.find('(') {
        Some(i) => i,
        None => return (Vec::new(), None, Vec::new()),
    };
    let close = sql.rfind(')').unwrap_or(sql.len());
    let inner = &sql[open + 1..close];
    let mut cols = Vec::new();
    let mut real = Vec::new();
    let mut ipk = None;
    // separa por vírgulas de topo (ignora as dentro de parênteses).
    let mut depth = 0;
    let mut start = 0;
    let mut parts: Vec<&str> = Vec::new();
    for (i, ch) in inner.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&inner[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&inner[start..]);
    for def in parts {
        let def = def.trim();
        let upper = def.to_ascii_uppercase();
        // ignora restrições de tabela (PRIMARY KEY(...), FOREIGN KEY, UNIQUE, CHECK, CONSTRAINT).
        if upper.starts_with("PRIMARY KEY") || upper.starts_with("FOREIGN KEY") || upper.starts_with("UNIQUE")
            || upper.starts_with("CHECK") || upper.starts_with("CONSTRAINT")
        {
            continue;
        }
        let name = def.split_whitespace().next().unwrap_or("").trim_matches(|c| c == '"' || c == '`' || c == '[' || c == ']' || c == '\'');
        if name.is_empty() {
            continue;
        }
        if upper.contains("INTEGER PRIMARY KEY") {
            ipk = Some(cols.len());
        }
        // afinidade REAL (SQLite): tipo contém REAL/FLOA/DOUB e NÃO é INTEGER PRIMARY KEY.
        let is_real = (upper.contains("REAL") || upper.contains("FLOA") || upper.contains("DOUB"))
            && !upper.contains("INTEGER PRIMARY KEY");
        real.push(is_real);
        cols.push(name.to_string());
    }
    (cols, ipk, real)
}

/// Verdadeiro se o `CREATE TABLE` declarar `WITHOUT ROWID` (após o `)` de fecho).
pub(crate) fn is_without_rowid(sql: &str) -> bool {
    sql.to_ascii_uppercase().replace([' ', '\n', '\t', '\r'], "").contains("WITHOUTROWID")
}

/// Separa o corpo entre o `(` de topo e o `)` correspondente em partes (vírgulas de topo).
fn top_level_parts(sql: &str) -> Vec<String> {
    let open = match sql.find('(') {
        Some(i) => i,
        None => return Vec::new(),
    };
    let close = sql.rfind(')').unwrap_or(sql.len());
    let inner = &sql[open + 1..close];
    let mut parts = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    for (i, ch) in inner.char_indices() {
        match ch {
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
