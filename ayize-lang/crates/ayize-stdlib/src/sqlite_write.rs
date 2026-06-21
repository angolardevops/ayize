//! Escrita de ficheiros **SQLite** (AEP-18 fase 3), de raiz e **segura por construção**.
//!
//! Em vez de mutar B-trees *in-place* (a operação propensa a corromper o ficheiro), o
//! *writer* faz: lê toda a BD (via `sqlite::Db`) → aplica a mutação SQL em memória →
//! **serializa um ficheiro SQLite válido novo** → substitui o original **atomicamente**
//! (escreve `.tmp` + `rename`). Assim o pior caso de um bug é um ficheiro malformado
//! (apanhado pelos testes de *round-trip* contra o `sqlite3` real), nunca corrupção a
//! meio da escrita; e uma falha a meio nunca deixa o ficheiro num estado parcial.
//!
//! Suportado: tabelas *rowid* simples (`CREATE TABLE`/`INSERT`/`UPDATE`/`DELETE`/
//! `DROP TABLE`, `WHERE coluna = valor`). Esquemas com índices/views/triggers/
//! `WITHOUT ROWID`/`AUTOINCREMENT` são **recusados** com erro explícito (ver
//! `Db::dump_for_write`) — nunca se perde estrutura em silêncio.

use crate::sqlite::{parse_columns, Cell, Db, TableDump};

const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";
const DEFAULT_PAGE_SIZE: usize = 4096;

// ── codificação de baixo nível (inverso do leitor) ───────────────────────────

/// Escreve um varint do SQLite (big-endian, 7 bits/byte, máx. 9 bytes).
fn put_varint(out: &mut Vec<u8>, v: u64) {
    if v == 0 {
        out.push(0);
        return;
    }
    if v > 0x00ff_ffff_ffff_ffff {
        // precisa dos 9 bytes (o 9.º leva 8 bits).
        let mut bytes = [0u8; 9];
        bytes[8] = (v & 0xff) as u8;
        let mut rest = v >> 8;
        for i in (0..8).rev() {
            bytes[i] = (rest & 0x7f) as u8 | 0x80;
            rest >>= 7;
        }
        out.extend_from_slice(&bytes);
        return;
    }
    let mut buf = [0u8; 9];
    let mut n = 0;
    let mut x = v;
    while x > 0 {
        buf[n] = (x & 0x7f) as u8;
        x >>= 7;
        n += 1;
    }
    // os bytes saem em ordem inversa; o último (menos significativo) sem bit de continuação.
    for i in (0..n).rev() {
        let mut b = buf[i];
        if i != 0 {
            b |= 0x80;
        }
        out.push(b);
    }
}

fn varint_len(v: u64) -> usize {
    let mut tmp = Vec::new();
    put_varint(&mut tmp, v);
    tmp.len()
}

/// Codifica um valor → `(serial_type, corpo)`. Inverso de `read_serial` do leitor.
fn encode_value(c: &Cell) -> (u64, Vec<u8>) {
    match c {
        Cell::Null => (0, Vec::new()),
        Cell::Int(0) => (8, Vec::new()),
        Cell::Int(1) => (9, Vec::new()),
        Cell::Int(n) => {
            let n = *n;
            // escolhe a menor largura com sinal que comporta n.
            let (st, width) = if (-128..=127).contains(&n) {
                (1, 1)
            } else if (-32_768..=32_767).contains(&n) {
                (2, 2)
            } else if (-8_388_608..=8_388_607).contains(&n) {
                (3, 3)
            } else if (-2_147_483_648..=2_147_483_647).contains(&n) {
                (4, 4)
            } else if (-140_737_488_355_328..=140_737_488_355_327).contains(&n) {
                (5, 6)
            } else {
                (6, 8)
            };
            let be = n.to_be_bytes();
            (st, be[8 - width..].to_vec())
        }
        Cell::Float(f) => (7, f.to_be_bytes().to_vec()),
        Cell::Text(s) => (13 + 2 * s.len() as u64, s.as_bytes().to_vec()),
        Cell::Blob(b) => (12 + 2 * b.len() as u64, b.clone()),
    }
}

/// Codifica um registo (linha) → bytes. A coluna `ipk` (alias do rowid) é guardada como
/// NULL (o valor vive no rowid da célula).
fn encode_record(cells: &[Cell], ipk: Option<usize>) -> Vec<u8> {
    let mut serials = Vec::new();
    let mut body = Vec::new();
    for (i, c) in cells.iter().enumerate() {
        if Some(i) == ipk {
            put_varint(&mut serials, 0); // NULL — o valor está no rowid
            continue;
        }
        let (st, bytes) = encode_value(c);
        put_varint(&mut serials, st);
        body.extend_from_slice(&bytes);
    }
    // header_len inclui o próprio varint → resolve por iteração (quase sempre 1 byte).
    let s_len = serials.len();
    let mut hl = s_len + 1;
    while varint_len(hl as u64) + s_len != hl {
        hl = varint_len(hl as u64) + s_len;
    }
    let mut rec = Vec::with_capacity(hl + body.len());
    put_varint(&mut rec, hl as u64);
    rec.extend_from_slice(&serials);
    rec.extend_from_slice(&body);
    rec
}

// ── pager: aloca páginas e junta tudo num ficheiro no fim ────────────────────

struct Pager {
    page_size: usize,
    usable: usize,
    pages: Vec<Vec<u8>>, // índice 0 = página 1 (reservada para o schema)
}
impl Pager {
    fn new(page_size: usize) -> Self {
        Pager { page_size, usable: page_size, pages: vec![Vec::new()] }
    }
    /// Aloca uma página nova (nº ≥ 2) com um *placeholder*.
    fn alloc(&mut self) -> usize {
        self.pages.push(Vec::new());
        self.pages.len()
    }
    fn put(&mut self, pageno: usize, bytes: Vec<u8>) {
        self.pages[pageno - 1] = bytes;
    }
}

/// Monta uma página de **folha de tabela** (`0x0d`) com `hoff` = offset do cabeçalho
/// B-tree (0 normal; 100 na página 1, após o cabeçalho da BD). `Err` se as células não
/// couberem (o chamador garante o *split* para folhas normais).
fn assemble_leaf(page_size: usize, hoff: usize, cells: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    let mut page = vec![0u8; page_size];
    page[hoff] = 0x0d;
    let n = cells.len();
    page[hoff + 3..hoff + 5].copy_from_slice(&(n as u16).to_be_bytes());
    let ptr_end = hoff + 8 + n * 2;
    let mut content = page_size;
    for (i, cell) in cells.iter().enumerate() {
        content -= cell.len();
        if content < ptr_end {
            return Err("sqlite write: row too large / too many rows for one page".to_string());
        }
        page[content..content + cell.len()].copy_from_slice(cell);
        page[hoff + 8 + i * 2..hoff + 8 + i * 2 + 2].copy_from_slice(&(content as u16).to_be_bytes());
    }
    let cca = if content == 65536 { 0 } else { content as u16 };
    page[hoff + 5..hoff + 7].copy_from_slice(&cca.to_be_bytes());
    Ok(page)
}

/// Monta uma página **interior de tabela** (`0x05`) a partir de `group` =
/// `[(child_pageno, max_rowid), …]`: as primeiras `len-1` viram células
/// `(ponteiro filho + key)`; a última é o ponteiro *right-most* no cabeçalho.
fn assemble_interior(page_size: usize, group: &[(usize, i64)]) -> Result<Vec<u8>, String> {
    let mut page = vec![0u8; page_size];
    page[0] = 0x05;
    let ncells = group.len() - 1;
    page[3..5].copy_from_slice(&(ncells as u16).to_be_bytes());
    let right = group[group.len() - 1].0 as u32;
    page[8..12].copy_from_slice(&right.to_be_bytes());
    let ptr_end = 12 + ncells * 2;
    let mut content = page_size;
    for i in 0..ncells {
        let (child, key) = group[i];
        let mut cell = Vec::with_capacity(12);
        cell.extend_from_slice(&(child as u32).to_be_bytes());
        put_varint(&mut cell, key as u64);
        content -= cell.len();
        if content < ptr_end {
            return Err("sqlite write: too many child pointers for one interior page".to_string());
        }
        page[content..content + cell.len()].copy_from_slice(&cell);
        page[12 + i * 2..12 + i * 2 + 2].copy_from_slice(&(content as u16).to_be_bytes());
    }
    let cca = if content == 65536 { 0 } else { content as u16 };
    page[5..7].copy_from_slice(&cca.to_be_bytes());
    Ok(page)
}

/// Constrói a célula de folha de uma linha (`varint(plen)+varint(rowid)+payload`),
/// alocando páginas de *overflow* se o payload não couber localmente. Inverso exato do
/// `read_payload` do leitor.
fn build_leaf_cell(pager: &mut Pager, rowid: i64, record: &[u8]) -> Vec<u8> {
    let u = pager.usable;
    let x = u - 35; // máximo local numa folha de tabela
    let plen = record.len();
    let mut cell = Vec::new();
    put_varint(&mut cell, plen as u64);
    put_varint(&mut cell, rowid as u64);
    if plen <= x {
        cell.extend_from_slice(record);
        return cell;
    }
    // overflow: mesma matemática do leitor para o nº de bytes locais.
    let m = ((u - 12) * 32 / 255) - 23;
    let k = m + (plen - m) % (u - 4);
    let local = if k <= x { k } else { m };
    cell.extend_from_slice(&record[..local]);
    // parte o resto em páginas de overflow encadeadas.
    let rest = &record[local..];
    let chunk = u - 4;
    let n_pages = rest.len().div_ceil(chunk);
    let mut page_nos: Vec<usize> = (0..n_pages).map(|_| pager.alloc()).collect();
    let first = page_nos.first().copied().unwrap_or(0);
    cell.extend_from_slice(&(first as u32).to_be_bytes());
    for i in 0..n_pages {
        let next = page_nos.get(i + 1).copied().unwrap_or(0);
        let start = i * chunk;
        let end = (start + chunk).min(rest.len());
        let mut pg = vec![0u8; pager.page_size];
        pg[0..4].copy_from_slice(&(next as u32).to_be_bytes());
        pg[4..4 + (end - start)].copy_from_slice(&rest[start..end]);
        let no = page_nos[i];
        pager.put(no, pg);
    }
    let _ = &mut page_nos;
    cell
}

/// Constrói a B-tree de uma tabela a partir de `(rowid, record)` ordenados por rowid.
/// Devolve o nº da página raiz. Folhas → (se preciso) níveis interiores, *bottom-up*.
fn build_table_btree(pager: &mut Pager, recs: &[(i64, Vec<u8>)]) -> Result<usize, String> {
    let u = pager.usable;
    let page_size = pager.page_size;
    // 1) empacota as células em folhas.
    let mut leaves: Vec<(usize, i64)> = Vec::new();
    let mut cur: Vec<Vec<u8>> = Vec::new();
    let mut cur_bytes = 0usize;
    let mut cur_max = 0i64;
    let flush = |pager: &mut Pager, cur: &mut Vec<Vec<u8>>, leaves: &mut Vec<(usize, i64)>, max: i64| -> Result<(), String> {
        let no = pager.alloc();
        let page = assemble_leaf(page_size, 0, cur)?;
        pager.put(no, page);
        leaves.push((no, max));
        cur.clear();
        Ok(())
    };
    for (rid, rec) in recs {
        let cell = build_leaf_cell(pager, *rid, rec);
        let need = cur_bytes + cell.len() + 2; // +2 = ponteiro
        if !cur.is_empty() && 8 + need > u {
            flush(pager, &mut cur, &mut leaves, cur_max)?;
            cur_bytes = 0;
        }
        cur_bytes += cell.len() + 2;
        cur_max = *rid;
        cur.push(cell);
    }
    // última folha (também cobre a tabela vazia → uma folha sem células).
    flush(pager, &mut cur, &mut leaves, cur_max)?;

    // 2) níveis interiores até sobrar uma raiz.
    let mut level = leaves;
    while level.len() > 1 {
        let mut parents: Vec<(usize, i64)> = Vec::new();
        let mut idx = 0;
        while idx < level.len() {
            let mut group: Vec<(usize, i64)> = vec![level[idx]];
            idx += 1;
            loop {
                if idx >= level.len() {
                    break;
                }
                // ao adicionar mais um filho, o atual último vira célula.
                let (_c, k) = *group.last().unwrap();
                let cells_bytes: usize =
                    group[..group.len() - 1].iter().map(|(_, kk)| 2 + 4 + varint_len(*kk as u64)).sum();
                let added = 2 + 4 + varint_len(k as u64);
                if 12 + cells_bytes + added > u {
                    break;
                }
                group.push(level[idx]);
                idx += 1;
            }
            let no = pager.alloc();
            let maxkey = group.last().unwrap().1;
            let page = assemble_interior(page_size, &group)?;
            pager.put(no, page);
            parents.push((no, maxkey));
        }
        level = parents;
    }
    Ok(level[0].0)
}

/// Escreve o cabeçalho de 100 bytes da BD em `file[0..100]`.
fn write_db_header(file: &mut [u8], page_size: usize, total_pages: u32) {
    file[0..16].copy_from_slice(SQLITE_HEADER);
    let ps = if page_size == 65536 { 1u16 } else { page_size as u16 };
    file[16..18].copy_from_slice(&ps.to_be_bytes());
    file[18] = 1; // write version (rollback journal)
    file[19] = 1; // read version
    file[20] = 0; // reserved bytes por página
    file[21] = 64; // max embedded payload fraction
    file[22] = 32; // min embedded payload fraction
    file[23] = 32; // leaf payload fraction
    file[24..28].copy_from_slice(&1u32.to_be_bytes()); // file change counter
    file[28..32].copy_from_slice(&total_pages.to_be_bytes()); // tamanho da BD em páginas
    // 32..40: freelist (0)
    file[40..44].copy_from_slice(&1u32.to_be_bytes()); // schema cookie
    file[44..48].copy_from_slice(&4u32.to_be_bytes()); // schema format (4 = moderno)
    // 48..56: page cache / largest root (0)
    file[56..60].copy_from_slice(&1u32.to_be_bytes()); // text encoding = UTF-8
    // 60..92: user version / incr-vacuum / app id / reservado (0)
    file[92..96].copy_from_slice(&1u32.to_be_bytes()); // version-valid-for
    file[96..100].copy_from_slice(&3_045_000u32.to_be_bytes()); // SQLITE_VERSION_NUMBER
}

/// Serializa um conjunto de tabelas num ficheiro SQLite válido.
fn serialize(page_size: usize, tables: &[TableDump]) -> Result<Vec<u8>, String> {
    let mut pager = Pager::new(page_size);
    // 1) cada tabela → B-tree (páginas ≥ 2); recolhe as linhas do sqlite_master.
    let mut schema_rows: Vec<(i64, Vec<Cell>)> = Vec::new();
    for (i, t) in tables.iter().enumerate() {
        let mut recs: Vec<(i64, Vec<u8>)> =
            t.rows.iter().map(|(rid, cells)| (*rid, encode_record(cells, t.ipk))).collect();
        recs.sort_by_key(|(rid, _)| *rid);
        let root = build_table_btree(&mut pager, &recs)?;
        schema_rows.push((
            (i + 1) as i64,
            vec![
                Cell::Text("table".into()),
                Cell::Text(t.name.clone()),
                Cell::Text(t.name.clone()),
                Cell::Int(root as i64),
                Cell::Text(t.sql.clone()),
            ],
        ));
    }
    // 2) sqlite_master na página 1 (folha única — v1; erro claro se não couber).
    let master_cells: Vec<Vec<u8>> =
        schema_rows.iter().map(|(rid, cells)| build_leaf_cell(&mut pager, *rid, &encode_record(cells, None))).collect();
    let page1 = assemble_leaf(page_size, 100, &master_cells)
        .map_err(|_| "sqlite write: schema (sqlite_master) does not fit one page — too many tables".to_string())?;

    // 3) monta o ficheiro: página 1 (header + schema), depois as páginas 2..N.
    let total_pages = pager.pages.len();
    let mut file = vec![0u8; page_size * total_pages];
    file[..page_size].copy_from_slice(&page1);
    write_db_header(&mut file, page_size, total_pages as u32);
    for (i, pg) in pager.pages.iter().enumerate() {
        if i == 0 {
            continue; // página 1 já escrita
        }
        if pg.len() != page_size {
            return Err(format!("sqlite write: internal: page {} not built", i + 1));
        }
        file[i * page_size..(i + 1) * page_size].copy_from_slice(pg);
    }
    Ok(file)
}

// ── mini-SQL: tokenizer + parser + aplicação ─────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Word(String),
    Str(String),
    Num(String),
    Blob(Vec<u8>),
    Punct(char), // ( ) , ; * =
}

fn tokenize(sql: &str) -> Result<Vec<Tok>, String> {
    let b = sql.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if c == b'-' && i + 1 < b.len() && b[i + 1] == b'-' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'\'' {
            // string literal; '' = aspa escapada. Acumula BYTES crus (preserva UTF-8
            // multibyte) e descodifica como UTF-8 no fim — `b[i] as char` corromperia.
            i += 1;
            let mut s: Vec<u8> = Vec::new();
            loop {
                if i >= b.len() {
                    return Err("sqlite write: unterminated string literal".to_string());
                }
                if b[i] == b'\'' {
                    if i + 1 < b.len() && b[i + 1] == b'\'' {
                        s.push(b'\'');
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    s.push(b[i]);
                    i += 1;
                }
            }
            out.push(Tok::Str(String::from_utf8_lossy(&s).into_owned()));
        } else if (c == b'x' || c == b'X') && i + 1 < b.len() && b[i + 1] == b'\'' {
            // blob literal x'...'
            i += 2;
            let start = i;
            while i < b.len() && b[i] != b'\'' {
                i += 1;
            }
            if i >= b.len() {
                return Err("sqlite write: unterminated blob literal".to_string());
            }
            let hex = &sql[start..i];
            i += 1;
            let bytes = decode_hex(hex)?;
            out.push(Tok::Blob(bytes));
        } else if c == b'"' || c == b'`' || c == b'[' {
            // identificador citado.
            let close = if c == b'[' { b']' } else { c };
            i += 1;
            let start = i;
            while i < b.len() && b[i] != close {
                i += 1;
            }
            if i >= b.len() {
                return Err("sqlite write: unterminated quoted identifier".to_string());
            }
            out.push(Tok::Word(sql[start..i].to_string()));
            i += 1;
        } else if c.is_ascii_digit() || (c == b'-' && i + 1 < b.len() && b[i + 1].is_ascii_digit()) || c == b'+' {
            let start = i;
            i += 1;
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.' || b[i] == b'e' || b[i] == b'E' || b[i] == b'+' || b[i] == b'-') {
                i += 1;
            }
            out.push(Tok::Num(sql[start..i].to_string()));
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            out.push(Tok::Word(sql[start..i].to_string()));
        } else if matches!(c, b'(' | b')' | b',' | b';' | b'*' | b'=' | b'.') {
            out.push(Tok::Punct(c as char));
            i += 1;
        } else {
            return Err(format!("sqlite write: unexpected character `{}` in SQL", c as char));
        }
    }
    Ok(out)
}

fn decode_hex(s: &str) -> Result<Vec<u8>, String> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) {
        return Err("sqlite write: blob literal needs an even number of hex digits".to_string());
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let b = s.as_bytes();
    let hv = |c: u8| -> Result<u8, String> {
        match c {
            b'0'..=b'9' => Ok(c - b'0'),
            b'a'..=b'f' => Ok(c - b'a' + 10),
            b'A'..=b'F' => Ok(c - b'A' + 10),
            _ => Err("sqlite write: invalid hex digit in blob literal".to_string()),
        }
    };
    for pair in b.chunks_exact(2) {
        out.push((hv(pair[0])? << 4) | hv(pair[1])?);
    }
    Ok(out)
}

/// Cursor simples sobre os tokens.
struct P {
    t: Vec<Tok>,
    i: usize,
}
impl P {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }
    fn next(&mut self) -> Option<Tok> {
        let v = self.t.get(self.i).cloned();
        if v.is_some() {
            self.i += 1;
        }
        v
    }
    fn eat_kw(&mut self, kw: &str) -> bool {
        if let Some(Tok::Word(w)) = self.peek() {
            if w.eq_ignore_ascii_case(kw) {
                self.i += 1;
                return true;
            }
        }
        false
    }
    fn expect_kw(&mut self, kw: &str) -> Result<(), String> {
        if self.eat_kw(kw) {
            Ok(())
        } else {
            Err(format!("sqlite write: expected `{kw}`"))
        }
    }
    fn expect_punct(&mut self, c: char) -> Result<(), String> {
        if matches!(self.peek(), Some(Tok::Punct(p)) if *p == c) {
            self.i += 1;
            Ok(())
        } else {
            Err(format!("sqlite write: expected `{c}`"))
        }
    }
    fn ident(&mut self) -> Result<String, String> {
        match self.next() {
            Some(Tok::Word(w)) => Ok(w),
            _ => Err("sqlite write: expected an identifier".to_string()),
        }
    }
    fn value(&mut self) -> Result<Cell, String> {
        match self.next() {
            Some(Tok::Str(s)) => Ok(Cell::Text(s)),
            Some(Tok::Blob(b)) => Ok(Cell::Blob(b)),
            Some(Tok::Word(w)) if w.eq_ignore_ascii_case("null") => Ok(Cell::Null),
            Some(Tok::Num(n)) => {
                if let Ok(i) = n.parse::<i64>() {
                    Ok(Cell::Int(i))
                } else if let Ok(f) = n.parse::<f64>() {
                    Ok(Cell::Float(f))
                } else {
                    Err(format!("sqlite write: invalid numeric literal `{n}`"))
                }
            }
            other => Err(format!("sqlite write: expected a value, got {other:?}")),
        }
    }
}

/// Aplica uma sequência de statements às tabelas (em memória). Devolve linhas afetadas.
fn apply_sql(tables: &mut Vec<TableDump>, sql: &str) -> Result<u64, String> {
    let toks = tokenize(sql)?;
    let mut p = P { t: toks, i: 0 };
    let mut affected = 0u64;
    while p.peek().is_some() {
        // ignora `;` vazios
        if matches!(p.peek(), Some(Tok::Punct(';'))) {
            p.i += 1;
            continue;
        }
        affected += apply_one(tables, &mut p)?;
        // consome o `;` terminador, se houver.
        if matches!(p.peek(), Some(Tok::Punct(';'))) {
            p.i += 1;
        }
    }
    Ok(affected)
}

fn find_table<'a>(tables: &'a mut [TableDump], name: &str) -> Result<&'a mut TableDump, String> {
    tables
        .iter_mut()
        .find(|t| t.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| format!("sqlite write: no such table `{name}`"))
}

fn col_index(t: &TableDump, name: &str) -> Result<usize, String> {
    t.columns
        .iter()
        .position(|c| c.eq_ignore_ascii_case(name))
        .ok_or_else(|| format!("sqlite write: table `{}` has no column `{name}`", t.name))
}

fn max_rowid(t: &TableDump) -> i64 {
    t.rows.iter().map(|(r, _)| *r).max().unwrap_or(0)
}

/// `WHERE coluna = valor` por parsear (suporta a pseudo-coluna `rowid`).
type WhereClause = Option<(String, Cell)>;

fn parse_where(p: &mut P) -> Result<WhereClause, String> {
    if !p.eat_kw("where") {
        return Ok(None);
    }
    let col = p.ident()?;
    p.expect_punct('=')?;
    let val = p.value()?;
    Ok(Some((col, val)))
}

/// `WHERE` já resolvido contra o esquema da tabela (sem precisar de `&TableDump` no loop).
enum WhereResolved {
    All,
    Never,
    Rowid(i64),
    Col(usize, Cell),
}

fn resolve_where(t: &TableDump, wc: &WhereClause) -> Result<WhereResolved, String> {
    match wc {
        None => Ok(WhereResolved::All),
        Some((col, val)) if col.eq_ignore_ascii_case("rowid") => match val {
            Cell::Int(n) => Ok(WhereResolved::Rowid(*n)),
            _ => Ok(WhereResolved::Never), // rowid só compara com inteiro
        },
        Some((col, val)) => Ok(WhereResolved::Col(col_index(t, col)?, val.clone())),
    }
}

fn row_matches(wr: &WhereResolved, rowid: i64, row: &[Cell]) -> bool {
    match wr {
        WhereResolved::All => true,
        WhereResolved::Never => false,
        WhereResolved::Rowid(n) => rowid == *n,
        WhereResolved::Col(i, v) => row.get(*i) == Some(v),
    }
}

fn apply_one(tables: &mut Vec<TableDump>, p: &mut P) -> Result<u64, String> {
    if p.eat_kw("create") {
        p.expect_kw("table")?;
        let if_not_exists = p.eat_kw("if") && {
            p.expect_kw("not")?;
            p.expect_kw("exists")?;
            true
        };
        let start = p.i;
        let name = p.ident()?;
        if tables.iter().any(|t| t.name.eq_ignore_ascii_case(&name)) {
            if if_not_exists {
                // salta o resto do statement (até ; ou fim) e não faz nada.
                skip_to_semicolon(p);
                return Ok(0);
            }
            return Err(format!("sqlite write: table `{name}` already exists"));
        }
        // captura o texto do `(...)` para reconstruir o SQL (e dar ao parse_columns).
        p.expect_punct('(')?;
        let mut depth = 1;
        while depth > 0 {
            match p.next() {
                Some(Tok::Punct('(')) => depth += 1,
                Some(Tok::Punct(')')) => depth -= 1,
                Some(_) => {}
                None => return Err("sqlite write: unterminated CREATE TABLE".to_string()),
            }
        }
        let create_sql = render_tokens(&p.t[start..p.i]);
        let full_sql = format!("CREATE TABLE {create_sql}");
        let (columns, ipk, _real) = parse_columns(&full_sql);
        if columns.is_empty() {
            return Err("sqlite write: CREATE TABLE needs at least one column".to_string());
        }
        tables.push(TableDump { name, sql: full_sql, columns, ipk, rows: Vec::new() });
        Ok(0)
    } else if p.eat_kw("drop") {
        p.expect_kw("table")?;
        let _ = p.eat_kw("if") && {
            let _ = p.expect_kw("exists");
            true
        };
        let name = p.ident()?;
        let before = tables.len();
        tables.retain(|t| !t.name.eq_ignore_ascii_case(&name));
        Ok((before - tables.len()) as u64)
    } else if p.eat_kw("insert") {
        p.expect_kw("into")?;
        let name = p.ident()?;
        // colunas explícitas?
        let mut explicit: Option<Vec<String>> = None;
        if matches!(p.peek(), Some(Tok::Punct('('))) {
            p.i += 1;
            let mut cols = Vec::new();
            loop {
                cols.push(p.ident()?);
                match p.next() {
                    Some(Tok::Punct(',')) => continue,
                    Some(Tok::Punct(')')) => break,
                    _ => return Err("sqlite write: malformed column list".to_string()),
                }
            }
            explicit = Some(cols);
        }
        p.expect_kw("values")?;
        let t = find_table(tables, &name)?;
        let ncols = t.columns.len();
        let mut count = 0;
        loop {
            p.expect_punct('(')?;
            let mut vals = Vec::new();
            loop {
                vals.push(p.value()?);
                match p.next() {
                    Some(Tok::Punct(',')) => continue,
                    Some(Tok::Punct(')')) => break,
                    _ => return Err("sqlite write: malformed VALUES tuple".to_string()),
                }
            }
            // monta a linha completa.
            let mut row = vec![Cell::Null; ncols];
            match &explicit {
                None => {
                    if vals.len() != ncols {
                        return Err(format!("sqlite write: table `{}` has {ncols} columns but {} values supplied", t.name, vals.len()));
                    }
                    row = vals;
                }
                Some(cols) => {
                    if cols.len() != vals.len() {
                        return Err("sqlite write: column count does not match value count".to_string());
                    }
                    for (cn, v) in cols.iter().zip(vals) {
                        let idx = col_index(t, cn)?;
                        row[idx] = v;
                    }
                }
            }
            // determina o rowid.
            let rowid = match t.ipk.and_then(|i| row.get(i)) {
                Some(Cell::Int(n)) => *n,
                _ => max_rowid(t) + 1,
            };
            if let Some(i) = t.ipk {
                row[i] = Cell::Int(rowid); // a coluna ipk reflete o rowid
            }
            t.rows.push((rowid, row));
            count += 1;
            if matches!(p.peek(), Some(Tok::Punct(','))) {
                p.i += 1;
                continue;
            }
            break;
        }
        Ok(count)
    } else if p.eat_kw("delete") {
        p.expect_kw("from")?;
        let name = p.ident()?;
        let wc = parse_where(p)?;
        let t = find_table(tables, &name)?;
        let wr = resolve_where(t, &wc)?;
        let before = t.rows.len();
        t.rows.retain(|(rid, row)| !row_matches(&wr, *rid, row));
        Ok((before - t.rows.len()) as u64)
    } else if p.eat_kw("update") {
        let name = p.ident()?;
        p.expect_kw("set")?;
        let mut sets: Vec<(String, Cell)> = Vec::new();
        loop {
            let col = p.ident()?;
            p.expect_punct('=')?;
            let val = p.value()?;
            sets.push((col, val));
            if matches!(p.peek(), Some(Tok::Punct(','))) {
                p.i += 1;
                continue;
            }
            break;
        }
        let wc = parse_where(p)?;
        let t = find_table(tables, &name)?;
        let wr = resolve_where(t, &wc)?;
        // pré-resolve índices das colunas a atualizar.
        let mut set_idx = Vec::new();
        for (c, v) in &sets {
            set_idx.push((col_index(t, c)?, v.clone()));
        }
        let ipk = t.ipk;
        let mut count = 0;
        for (rid, row) in t.rows.iter_mut() {
            if row_matches(&wr, *rid, row) {
                for (i, v) in &set_idx {
                    row[*i] = v.clone();
                }
                if let Some(ip) = ipk {
                    if let Some(Cell::Int(n)) = row.get(ip) {
                        *rid = *n; // atualizar a coluna ipk muda o rowid
                    }
                }
                count += 1;
            }
        }
        Ok(count)
    } else {
        Err(format!("sqlite write: unsupported statement (starts with {:?})", p.peek()))
    }
}

fn skip_to_semicolon(p: &mut P) {
    while let Some(tok) = p.peek() {
        if matches!(tok, Tok::Punct(';')) {
            break;
        }
        p.i += 1;
    }
}

/// Reproduz o texto SQL a partir dos tokens (para guardar no sqlite_master).
fn render_tokens(toks: &[Tok]) -> String {
    let mut s = String::new();
    for (i, t) in toks.iter().enumerate() {
        let piece = match t {
            Tok::Word(w) => w.clone(),
            Tok::Num(n) => n.clone(),
            Tok::Str(x) => format!("'{}'", x.replace('\'', "''")),
            Tok::Blob(b) => format!("x'{}'", b.iter().map(|x| format!("{x:02x}")).collect::<String>()),
            Tok::Punct(c) => c.to_string(),
        };
        if i > 0 && !matches!(t, Tok::Punct(')') | Tok::Punct(',')) && !matches!(toks[i - 1], Tok::Punct('(')) {
            s.push(' ');
        }
        s.push_str(&piece);
    }
    s
}

// ── entrada pública ──────────────────────────────────────────────────────────

/// Executa `sql` (`CREATE`/`INSERT`/`UPDATE`/`DELETE`/`DROP`) sobre o ficheiro SQLite em
/// `path`, reescrevendo-o atomicamente. Cria o ficheiro se não existir. Devolve o nº de
/// linhas afetadas. Esquemas não suportados (índices/views/…) → erro explícito.
pub fn exec(path: &str, sql: &str) -> Result<u64, String> {
    let (mut tables, page_size) = if std::path::Path::new(path).exists() {
        let bytes = std::fs::read(path).map_err(|e| format!("sqlite write: could not read '{path}': {e}"))?;
        let db = Db::open(bytes)?;
        let ps = db.page_size();
        (db.dump_for_write()?, ps)
    } else {
        (Vec::new(), DEFAULT_PAGE_SIZE)
    };
    let affected = apply_sql(&mut tables, sql)?;
    let file = serialize(page_size, &tables)?;
    atomic_write(path, &file)?;
    Ok(affected)
}

fn atomic_write(path: &str, data: &[u8]) -> Result<(), String> {
    let tmp = format!("{path}.ayize-tmp");
    std::fs::write(&tmp, data).map_err(|e| format!("sqlite write: could not write temp file: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("sqlite write: could not replace '{path}': {e}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_round_trip() {
        for v in [0u64, 1, 127, 128, 255, 16383, 16384, 1 << 20, 1 << 40, u32::MAX as u64] {
            let mut out = Vec::new();
            put_varint(&mut out, v);
            assert_eq!(out.len(), varint_len(v));
        }
    }

    #[test]
    fn encode_value_serial_types() {
        assert_eq!(encode_value(&Cell::Null), (0, vec![]));
        assert_eq!(encode_value(&Cell::Int(0)), (8, vec![]));
        assert_eq!(encode_value(&Cell::Int(1)), (9, vec![]));
        assert_eq!(encode_value(&Cell::Int(127)).0, 1);
        assert_eq!(encode_value(&Cell::Int(128)).0, 2);
        assert_eq!(encode_value(&Cell::Int(-1)), (1, vec![0xff]));
        assert_eq!(encode_value(&Cell::Text("hi".into())), (13 + 4, b"hi".to_vec()));
        assert_eq!(encode_value(&Cell::Blob(vec![1, 2])), (12 + 4, vec![1, 2]));
        assert_eq!(encode_value(&Cell::Float(1.5)).0, 7);
    }

    #[test]
    fn round_trip_via_reader() {
        // serializa uma BD e relê-a com o próprio leitor (oráculo independente: Python).
        let t = TableDump {
            name: "users".into(),
            sql: "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT, age INT)".into(),
            columns: vec!["id".into(), "name".into(), "age".into()],
            ipk: Some(0),
            rows: vec![
                (1, vec![Cell::Int(1), Cell::Text("Ana".into()), Cell::Int(30)]),
                (2, vec![Cell::Int(2), Cell::Text("Bruno".into()), Cell::Null]),
            ],
        };
        let file = serialize(4096, &[t]).unwrap();
        let db = Db::open(file).unwrap();
        assert_eq!(db.tables().unwrap(), vec!["users".to_string()]);
        let rows = db.rows("users").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][1], Cell::Text("Ana".into()));
        assert_eq!(rows[1][2], Cell::Null);
    }

    #[test]
    fn many_rows_force_multi_page() {
        // 5000 linhas → várias folhas + interiores; o leitor tem de as devolver todas.
        let rows: Vec<(i64, Vec<Cell>)> =
            (1..=5000).map(|i| (i, vec![Cell::Int(i), Cell::Text(format!("row-{i}"))])).collect();
        let t = TableDump {
            name: "big".into(),
            sql: "CREATE TABLE big (id INTEGER PRIMARY KEY, label TEXT)".into(),
            columns: vec!["id".into(), "label".into()],
            ipk: Some(0),
            rows,
        };
        let file = serialize(4096, &[t]).unwrap();
        let db = Db::open(file).unwrap();
        let got = db.rows("big").unwrap();
        assert_eq!(got.len(), 5000);
        assert_eq!(got[4999][1], Cell::Text("row-5000".into()));
    }

    #[test]
    fn overflow_large_text() {
        let big = "z".repeat(20_000);
        let t = TableDump {
            name: "docs".into(),
            sql: "CREATE TABLE docs (id INTEGER PRIMARY KEY, body TEXT)".into(),
            columns: vec!["id".into(), "body".into()],
            ipk: Some(0),
            rows: vec![(1, vec![Cell::Int(1), Cell::Text(big.clone())])],
        };
        let file = serialize(4096, &[t]).unwrap();
        let db = Db::open(file).unwrap();
        assert_eq!(db.rows("docs").unwrap()[0][1], Cell::Text(big));
    }

    /// Validação cruzada contra o `sqlite3` do Python (o oráculo). Só corre se
    /// `AYIZE_SQLITE_PY` estiver definida (CI sem python ignora-o): escreve uma BD via
    /// `exec` e confirma `PRAGMA integrity_check = ok` + conteúdo (incl. unicode).
    #[test]
    fn integration_python_sqlite3() {
        if std::env::var("AYIZE_SQLITE_PY").is_err() {
            return;
        }
        let dir = std::env::temp_dir().join("ayize_sqlite_write_it");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("t.db");
        let p = path.to_str().unwrap();
        let _ = std::fs::remove_file(&path);
        exec(p, "CREATE TABLE u (id INTEGER PRIMARY KEY, name TEXT, v REAL)").unwrap();
        exec(p, "INSERT INTO u (name, v) VALUES ('Ana', 1.5), ('Cátia', 2.5)").unwrap();
        exec(p, "UPDATE u SET v = 9.9 WHERE name = 'Ana'").unwrap();
        let code = "import sqlite3,sys\n\
                    c=sqlite3.connect(sys.argv[1])\n\
                    assert c.execute('PRAGMA integrity_check').fetchone()[0]=='ok'\n\
                    assert c.execute('SELECT name,v FROM u ORDER BY id').fetchall()==[('Ana',9.9),('Cátia',2.5)]\n\
                    print('OK')";
        let out = std::process::Command::new("python3").arg("-c").arg(code).arg(p).output().expect("run python3");
        assert!(out.status.success(), "python validation failed: {}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn sql_create_insert_update_delete() {
        let mut tables = Vec::new();
        apply_sql(&mut tables, "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, active INT)").unwrap();
        let n = apply_sql(&mut tables, "INSERT INTO t (name, active) VALUES ('a', 1), ('b', 0)").unwrap();
        assert_eq!(n, 2);
        assert_eq!(tables[0].rows.len(), 2);
        assert_eq!(tables[0].rows[0].0, 1); // rowid auto
        let n = apply_sql(&mut tables, "UPDATE t SET active = 1 WHERE name = 'b'").unwrap();
        assert_eq!(n, 1);
        let n = apply_sql(&mut tables, "DELETE FROM t WHERE id = 1").unwrap();
        assert_eq!(n, 1);
        assert_eq!(tables[0].rows.len(), 1);
        assert_eq!(tables[0].rows[0].1[1], Cell::Text("b".into()));
    }
}
