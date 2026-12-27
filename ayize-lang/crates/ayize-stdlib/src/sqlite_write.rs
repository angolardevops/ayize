//! Escrita de ficheiros **SQLite** (AEP-18 fase 3), de raiz e **segura por construção**.
//!
//! Em vez de mutar B-trees *in-place* (a operação propensa a corromper o ficheiro), o
//! *writer* faz: lê toda a BD (via `sqlite::Db`) → aplica a mutação SQL em memória →
//! **serializa um ficheiro SQLite válido novo** → substitui o original de forma **durável
//! e atómica** (`atomic_write`: temp único + `fsync` do ficheiro antes do `rename` +
//! `fsync` do diretório). Garantias: (a) um *bug* no serializador dá no pior caso um
//! ficheiro malformado (apanhado pelos testes de *round-trip* contra o `sqlite3` real),
//! não corrupção a meio; (b) uma **falha de energia/crash** não troca uma BD boa por uma
//! truncada — ou se vê a versão antiga inteira, ou a nova inteira; (c) escritores
//! **concorrentes** ao mesmo ficheiro não colidem no temporário (são *last-writer-wins*
//! ao nível dos dados, mas o ficheiro fica sempre num estado válido).
//!
//! Suportado: tabelas *rowid* simples (`CREATE TABLE`/`INSERT`/`UPDATE`/`DELETE`/
//! `DROP TABLE`/`DROP INDEX`, `WHERE` rico), **AUTOINCREMENT** (via `sqlite_sequence`,
//! rowid monotónico), **índices** (`CREATE [UNIQUE] INDEX` — B-trees reconstruídas de
//! raiz a cada escrita, com `UNIQUE` aplicado em INSERT/UPDATE), **tabelas `WITHOUT ROWID`**
//! (armazenadas na B-tree de índice da PRIMARY KEY, ordenadas/únicas pela PK) e a
//! **preservação** de triggers/views (copiados verbatim, rootpage 0). O `SELECT` (em
//! memória) é rico: agregações, `GROUP BY`/`HAVING`, `JOIN` e `ORDER BY` multi-coluna.

use crate::sqlite::{column_affinities, column_meta, derive_autoindexes, Affinity, parse_columns, sql_words, Cell, ColDefault, Db, IndexDef, SchemaDump, TableDump};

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
        // o SQLite nunca guarda NaN: converte-o em NULL (igual aqui).
        Cell::Float(f) if f.is_nan() => (0, Vec::new()),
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
    /// `reserved` = bytes no fim de cada página reservados a extensões (cabeçalho byte 20);
    /// o espaço útil (`usable`) é `page_size - reserved` e fica a zeros.
    fn new(page_size: usize, reserved: usize) -> Self {
        Pager { page_size, usable: page_size - reserved, pages: vec![Vec::new()] }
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
fn assemble_leaf(page_size: usize, usable: usize, hoff: usize, cells: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    let mut page = vec![0u8; page_size];
    page[hoff] = 0x0d;
    let n = cells.len();
    page[hoff + 3..hoff + 5].copy_from_slice(&(n as u16).to_be_bytes());
    let ptr_end = hoff + 8 + n * 2;
    let mut content = usable; // as células acabam antes da zona reservada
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
fn assemble_interior(page_size: usize, usable: usize, group: &[(usize, i64)]) -> Result<Vec<u8>, String> {
    let mut page = vec![0u8; page_size];
    page[0] = 0x05;
    let ncells = group.len() - 1;
    page[3..5].copy_from_slice(&(ncells as u16).to_be_bytes());
    let right = group[group.len() - 1].0 as u32;
    page[8..12].copy_from_slice(&right.to_be_bytes());
    let ptr_end = 12 + ncells * 2;
    let mut content = usable; // as células acabam antes da zona reservada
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
        let page = assemble_leaf(page_size, u, 0, cur)?;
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
            let page = assemble_interior(page_size, u, &group)?;
            pager.put(no, page);
            parents.push((no, maxkey));
        }
        level = parents;
    }
    Ok(level[0].0)
}

// ── índices: ordenação de chaves + B-tree de índice ──────────────────────────
//
// A B-tree de um índice é **derivada por completo** das linhas da tabela + a definição
// `CREATE INDEX` — por isso é reconstruída de raiz a cada escrita (nunca lemos páginas de
// índice). Cada entrada é um registo `(valores_indexados..., rowid)`, ordenado pela ordem
// de chave do SQLite (collation BINARY; NULLs primeiro). Folha = `0x0a`, interior = `0x02`.

/// Classe de ordenação do SQLite: NULL < números < texto < blobs.
fn cell_class(c: &Cell) -> u8 {
    match c {
        Cell::Null => 0,
        Cell::Int(_) | Cell::Float(_) => 1,
        Cell::Text(_) => 2,
        Cell::Blob(_) => 3,
    }
}

/// Compara um inteiro com um float EXACTAMENTE (sem arredondar o i64 para f64 — acima de
/// 2^53 isso trocaria a ordem de valores vizinhos).
fn cmp_int_float(i: i64, f: f64) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    if f.is_nan() {
        return Greater;
    }
    if f >= 9_223_372_036_854_775_808.0 {
        return Less;
    }
    if f < -9_223_372_036_854_775_808.0 {
        return Greater;
    }
    let t = f.trunc();
    let ti = t as i64;
    match i.cmp(&ti) {
        Equal => {
            let frac = f - t;
            if frac > 0.0 {
                Less
            } else if frac < 0.0 {
                Greater
            } else {
                Equal
            }
        }
        o => o,
    }
}

/// Ordem total de duas células, igual à collation BINARY do SQLite.
fn cmp_index_cell(a: &Cell, b: &Cell) -> std::cmp::Ordering {
    use std::cmp::Ordering::Equal;
    let (ka, kb) = (cell_class(a), cell_class(b));
    if ka != kb {
        return ka.cmp(&kb);
    }
    match (a, b) {
        (Cell::Int(x), Cell::Int(y)) => x.cmp(y),
        (Cell::Float(x), Cell::Float(y)) => x.partial_cmp(y).unwrap_or(Equal),
        (Cell::Int(x), Cell::Float(y)) => cmp_int_float(*x, *y),
        (Cell::Float(x), Cell::Int(y)) => cmp_int_float(*y, *x).reverse(),
        (Cell::Text(x), Cell::Text(y)) => x.as_bytes().cmp(y.as_bytes()),
        (Cell::Blob(x), Cell::Blob(y)) => x.cmp(y),
        _ => Equal,
    }
}

/// Ordem de chave de índice: compara as colunas e, em empate, o rowid (último valor do
/// registo). Garante uma ordem total estável e igual à do SQLite.
fn cmp_index_key(a: &[Cell], b: &[Cell], rowid_a: i64, rowid_b: i64) -> std::cmp::Ordering {
    for (x, y) in a.iter().zip(b.iter()) {
        let o = cmp_index_cell(x, y);
        if o != std::cmp::Ordering::Equal {
            return o;
        }
    }
    rowid_a.cmp(&rowid_b)
}

/// Constrói a célula de **folha de índice** (`varint(payload_len)+payload`, com overflow
/// se grande). Não há campo rowid separado — o rowid é o último valor do registo.
fn build_index_leaf_cell(pager: &mut Pager, record: &[u8]) -> Vec<u8> {
    let u = pager.usable;
    // máximo local numa folha de índice (igual a uma página interior): X = (u-12)*64/255 - 23.
    let x = (u - 12) * 64 / 255 - 23;
    let plen = record.len();
    let mut cell = Vec::new();
    put_varint(&mut cell, plen as u64);
    if plen <= x {
        cell.extend_from_slice(record);
        return cell;
    }
    let m = (u - 12) * 32 / 255 - 23;
    let k = m + (plen - m) % (u - 4);
    let local = if k <= x { k } else { m };
    cell.extend_from_slice(&record[..local]);
    let rest = &record[local..];
    let chunk = u - 4;
    let n_pages = rest.len().div_ceil(chunk);
    let page_nos: Vec<usize> = (0..n_pages).map(|_| pager.alloc()).collect();
    let first = page_nos.first().copied().unwrap_or(0);
    cell.extend_from_slice(&(first as u32).to_be_bytes());
    for i in 0..n_pages {
        let next = page_nos.get(i + 1).copied().unwrap_or(0);
        let start = i * chunk;
        let end = (start + chunk).min(rest.len());
        let mut pg = vec![0u8; pager.page_size];
        pg[0..4].copy_from_slice(&(next as u32).to_be_bytes());
        pg[4..4 + (end - start)].copy_from_slice(&rest[start..end]);
        pager.put(page_nos[i], pg);
    }
    cell
}

/// Monta uma página de **folha de índice** (`0x0a`); cabeçalho de 8 bytes como `0x0d`.
fn assemble_index_leaf(page_size: usize, usable: usize, cells: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    let mut page = vec![0u8; page_size];
    page[0] = 0x0a;
    let n = cells.len();
    page[3..5].copy_from_slice(&(n as u16).to_be_bytes());
    let ptr_end = 8 + n * 2;
    let mut content = usable; // as células acabam antes da zona reservada
    for (i, cell) in cells.iter().enumerate() {
        content -= cell.len();
        if content < ptr_end {
            return Err("sqlite write: index entry too large for one page".to_string());
        }
        page[content..content + cell.len()].copy_from_slice(cell);
        page[8 + i * 2..8 + i * 2 + 2].copy_from_slice(&(content as u16).to_be_bytes());
    }
    let cca = if content == 65536 { 0 } else { content as u16 };
    page[5..7].copy_from_slice(&cca.to_be_bytes());
    Ok(page)
}

/// Monta uma página **interior de índice** (`0x02`): cabeçalho de 12 bytes; cada célula é
/// `4-byte filho + varint(payload_len) + payload` (o payload é a chave que separa filhos);
/// o ponteiro right-most fica no cabeçalho. `group = [(child, divider_record_opt)…]`: o
/// último item é só o right-most (sem registo divisor).
fn assemble_index_interior(page_size: usize, usable: usize, group: &[(usize, Option<Vec<u8>>)]) -> Result<Vec<u8>, String> {
    let mut page = vec![0u8; page_size];
    page[0] = 0x02;
    let ncells = group.len() - 1;
    page[3..5].copy_from_slice(&(ncells as u16).to_be_bytes());
    let right = group[group.len() - 1].0 as u32;
    page[8..12].copy_from_slice(&right.to_be_bytes());
    let ptr_end = 12 + ncells * 2;
    let mut content = usable; // as células acabam antes da zona reservada
    for (i, (child, divider)) in group[..ncells].iter().enumerate() {
        let rec = divider.as_ref().ok_or("sqlite write: internal: interior index cell missing divider")?;
        let mut cell = Vec::with_capacity(4 + rec.len());
        cell.extend_from_slice(&(*child as u32).to_be_bytes());
        put_varint(&mut cell, rec.len() as u64);
        cell.extend_from_slice(rec);
        content -= cell.len();
        if content < ptr_end {
            return Err("sqlite write: too many child pointers for one interior index page".to_string());
        }
        page[content..content + cell.len()].copy_from_slice(&cell);
        page[12 + i * 2..12 + i * 2 + 2].copy_from_slice(&(content as u16).to_be_bytes());
    }
    let cca = if content == 65536 { 0 } else { content as u16 };
    page[5..7].copy_from_slice(&cca.to_be_bytes());
    Ok(page)
}

/// Um nó de um nível da B-tree de índice em construção: a página do filho e, se não for o
/// **último** filho do seu pai, o registo divisor que SQLite **promove** (sobe ao pai e
/// NÃO fica em nenhuma folha — a B-tree de índice é uma B-tree verdadeira: cada chave
/// aparece uma única vez, ao contrário da B+tree de tabela onde a chave interior é só o
/// rowid duplicado).
struct IxNode {
    page: usize,
    /// Registo divisor que separa este filho do seguinte (promovido para o pai). `None`
    /// no último filho de cada nível.
    divider: Option<Vec<u8>>,
}

/// Constrói a B-tree de um índice a partir de registos já ordenados pela ordem de chave.
/// Cada `recs[i]` é o registo completo já codificado (valores + rowid). Devolve a raiz.
///
/// B-tree verdadeira (não B+tree): ao encher uma folha, o **próximo** registo é *promovido*
/// como divisor (vai para a página interior, fora das folhas) e a folha seguinte recomeça.
/// Assim cada chave fica exatamente uma vez (senão o SQLite acusa "wrong # of entries").
fn build_index_btree(pager: &mut Pager, recs: &[Vec<u8>]) -> Result<usize, String> {
    let u = pager.usable;
    let page_size = pager.page_size;
    // 1) empacota em folhas, promovendo um registo divisor entre folhas consecutivas.
    let mut leaves: Vec<IxNode> = Vec::new();
    let mut cur_cells: Vec<Vec<u8>> = Vec::new();
    let mut cur_bytes = 0usize;
    let flush_leaf = |pager: &mut Pager,
                      cur_cells: &mut Vec<Vec<u8>>,
                      cur_bytes: &mut usize,
                      leaves: &mut Vec<IxNode>,
                      divider: Option<Vec<u8>>|
     -> Result<(), String> {
        let no = pager.alloc();
        let page = assemble_index_leaf(page_size, u, cur_cells)?;
        pager.put(no, page);
        leaves.push(IxNode { page: no, divider });
        cur_cells.clear();
        *cur_bytes = 0;
        Ok(())
    };
    let mut i = 0;
    while i < recs.len() {
        let rec = &recs[i];
        let cell = build_index_leaf_cell(pager, rec);
        let need = cur_bytes + cell.len() + 2;
        if !cur_cells.is_empty() && 8 + need > u {
            // a folha atual está cheia: PROMOVE este registo como divisor (não entra na
            // folha) e fecha a folha; a próxima folha começa no registo seguinte.
            flush_leaf(&mut *pager, &mut cur_cells, &mut cur_bytes, &mut leaves, Some(rec.clone()))?;
            i += 1;
            continue;
        }
        cur_bytes += cell.len() + 2;
        cur_cells.push(cell);
        i += 1;
    }
    // última folha (também cobre o índice vazio → uma folha sem células). Sem divisor.
    flush_leaf(&mut *pager, &mut cur_cells, &mut cur_bytes, &mut leaves, None)?;

    // 2) níveis interiores até sobrar a raiz. Cada página interior consome um grupo de
    //    nós: os divisores (de todos menos o último do grupo) viram células; o divisor do
    //    último nó do grupo é PROMOVIDO ao pai (ou `None` se for o último nó do nível).
    let mut level = leaves;
    while level.len() > 1 {
        let mut parents: Vec<IxNode> = Vec::new();
        let mut idx = 0;
        while idx < level.len() {
            let mut group: Vec<(usize, Option<Vec<u8>>)> = Vec::new();
            let mut bytes = 0usize;
            // acumula nós no grupo enquanto couberem (a página interior precisa do
            // divisor de cada filho exceto o right-most → conta-se quando se adiciona o seguinte).
            loop {
                if idx >= level.len() {
                    break;
                }
                let node = &level[idx];
                // ao adicionar este nó, o nó ANTERIOR deixa de ser o right-most: o seu
                // divisor passa a ser uma célula. Estima o custo.
                if let Some((_, last_div)) = group.last() {
                    let dl = last_div.as_ref().map(|d| d.len()).unwrap_or(0);
                    let cell_len = 4 + varint_len(dl as u64) + dl + 2;
                    if 12 + bytes + cell_len > u {
                        // não cabe mais → fecha o grupo aqui (o último nó é o right-most).
                        break;
                    }
                    bytes += cell_len;
                }
                group.push((node.page, node.divider.clone()));
                idx += 1;
            }
            // o último nó do grupo é o right-most: o seu divisor sobe ao pai.
            let promote = group.last_mut().unwrap().1.take();
            let no = pager.alloc();
            let page = assemble_index_interior(page_size, u, &group)?;
            pager.put(no, page);
            parents.push(IxNode { page: no, divider: promote });
        }
        level = parents;
    }
    Ok(level[0].page)
}

/// Serializa uma tabela `WITHOUT ROWID` como B-tree de índice: cada linha vira um registo na
/// **ordem física** do SQLite (colunas da PK primeiro, na ordem da PK; depois as restantes
/// pela ordem declarada), os registos são ordenados pela chave da PK (collation BINARY) e a
/// unicidade da PK é imposta. Devolve a página raiz. Erro claro em colisão de PK ou PK NULL.
fn serialize_without_rowid(pager: &mut Pager, t: &TableDump, pk: &[usize]) -> Result<usize, String> {
    let ncols = t.columns.len();
    // ordem física: PK primeiro, depois as não-PK pela ordem declarada.
    let mut order: Vec<usize> = pk.to_vec();
    for i in 0..ncols {
        if !pk.contains(&i) {
            order.push(i);
        }
    }
    // monta (chave_pk, registo_físico) por linha, validando NULL e duplicados na PK.
    let mut entries: Vec<(Vec<Cell>, Vec<u8>)> = Vec::with_capacity(t.rows.len());
    let mut seen_keys: Vec<Vec<Cell>> = Vec::new();
    for (_k, row) in &t.rows {
        let key: Vec<Cell> = pk.iter().map(|&i| row.get(i).cloned().unwrap_or(Cell::Null)).collect();
        if key.iter().any(|c| matches!(c, Cell::Null)) {
            return Err(format!(
                "sqlite write: NOT NULL constraint failed: PRIMARY KEY column of WITHOUT ROWID table `{}`",
                t.name
            ));
        }
        if seen_keys.iter().any(|k| keys_equal(k, &key)) {
            return Err(format!(
                "sqlite write: UNIQUE constraint failed: PRIMARY KEY of WITHOUT ROWID table `{}`",
                t.name
            ));
        }
        seen_keys.push(key.clone());
        let phys: Vec<Cell> = order.iter().map(|&i| row.get(i).cloned().unwrap_or(Cell::Null)).collect();
        entries.push((key, encode_record(&phys, None)));
    }
    // ordena pela chave da PK (BINARY), tal como o SQLite numa B-tree de índice.
    entries.sort_by(|(ka, _), (kb, _)| cmp_index_key_cols(ka, kb));
    let recs: Vec<Vec<u8>> = entries.into_iter().map(|(_, r)| r).collect();
    build_index_btree(pager, &recs)
}

/// Comparação de chaves multi-coluna (sem tiebreak de rowid — WITHOUT ROWID exige PK única).
fn cmp_index_key_cols(a: &[Cell], b: &[Cell]) -> std::cmp::Ordering {
    for (x, y) in a.iter().zip(b.iter()) {
        let o = cmp_index_cell(x, y);
        if o != std::cmp::Ordering::Equal {
            return o;
        }
    }
    std::cmp::Ordering::Equal
}

/// Escreve o cabeçalho de 100 bytes da BD em `file[0..100]`. Com `orig` (o cabeçalho do
/// ficheiro que está a ser reescrito), PRESERVA os campos do utilizador — `default cache
/// size` (48..52), `user_version` (60..64), `application_id` (68..72) e a zona reservada
/// (72..92) — e incrementa o *file change counter* e o *schema cookie* (outros leitores
/// sabem assim que a BD mudou). `orig` já foi validado (`check_header`): sem auto-vacuum,
/// UTF-8, sem bytes reservados, modo rollback-journal.
fn write_db_header(file: &mut [u8], page_size: usize, total_pages: u32, orig: Option<&[u8]>) {
    let be = |b: &[u8], at: usize| u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    let (counter, cookie) = match orig {
        Some(h) => (be(h, 24).wrapping_add(1), be(h, 40).wrapping_add(1)),
        None => (1, 1),
    };
    file[0..16].copy_from_slice(SQLITE_HEADER);
    let ps = if page_size == 65536 { 1u16 } else { page_size as u16 };
    file[16..18].copy_from_slice(&ps.to_be_bytes());
    file[18] = 1; // write version (rollback journal)
    file[19] = 1; // read version
    file[20] = orig.map(|h| h[20]).unwrap_or(0); // bytes reservados por página (preservados)
    file[21] = 64; // max embedded payload fraction
    file[22] = 32; // min embedded payload fraction
    file[23] = 32; // leaf payload fraction
    file[24..28].copy_from_slice(&counter.to_be_bytes()); // file change counter
    file[28..32].copy_from_slice(&total_pages.to_be_bytes()); // tamanho da BD em páginas
    // 32..40: freelist (0)
    file[40..44].copy_from_slice(&cookie.to_be_bytes()); // schema cookie
    file[44..48].copy_from_slice(&4u32.to_be_bytes()); // schema format (4 = moderno)
    // 48..52: default page cache size (preservado); 52..56: largest root (0 = sem auto-vacuum)
    file[56..60].copy_from_slice(&1u32.to_be_bytes()); // text encoding = UTF-8
    if let Some(h) = orig {
        file[48..52].copy_from_slice(&h[48..52]);
        file[60..64].copy_from_slice(&h[60..64]); // user_version
        // 64..68: incremental-vacuum (0 — validado)
        file[68..92].copy_from_slice(&h[68..92]); // application_id + reservado
    }
    file[92..96].copy_from_slice(&counter.to_be_bytes()); // version-valid-for = counter
    file[96..100].copy_from_slice(&3_045_000u32.to_be_bytes()); // SQLITE_VERSION_NUMBER
}

/// As entradas de um índice — `(valores indexados…, rowid)` — por ordem de chave do SQLite
/// (collation BINARY, ASC; empate pelo rowid). É a ÚNICA forma de construir um índice (a
/// serialização e a verificação de reprodutibilidade usam-na), por isso o que se verifica é
/// exactamente o que se escreve.
fn index_entries(t: &TableDump, ix: &IndexDef) -> Result<Vec<Vec<Cell>>, String> {
    if t.without_rowid_pk.is_some() {
        return Err(format!(
            "sqlite write: index `{}` on WITHOUT ROWID table `{}` is not supported",
            ix.name, t.name
        ));
    }
    let col_idx: Vec<usize> = ix
        .columns
        .iter()
        .map(|c| {
            t.columns
                .iter()
                .position(|tc| tc.eq_ignore_ascii_case(c))
                .ok_or_else(|| format!("sqlite write: index `{}` references unknown column `{c}`", ix.name))
        })
        .collect::<Result<_, _>>()?;
    let mut entries: Vec<(Vec<Cell>, i64)> = t
        .rows
        .iter()
        .map(|(rid, row)| {
            let key: Vec<Cell> = col_idx
                .iter()
                .map(|&i| match row.get(i).cloned().unwrap_or(Cell::Null) {
                    Cell::Float(f) if f.is_nan() => Cell::Null, // como na tabela (encode_value)
                    c => c,
                })
                .collect();
            (key, *rid)
        })
        .collect();
    entries.sort_by(|(ka, ra), (kb, rb)| cmp_index_key(ka, kb, *ra, *rb));
    Ok(entries
        .into_iter()
        .map(|(mut key, rid)| {
            key.push(Cell::Int(rid));
            key
        })
        .collect())
}

/// Serializa o esquema completo (tabelas + índices + triggers/views + sqlite_sequence)
/// num ficheiro SQLite válido. As B-trees de índice são **reconstruídas de raiz** a partir
/// das linhas das tabelas; triggers/views são copiados verbatim (rootpage 0).
fn serialize(page_size: usize, schema: &SchemaDump, orig_header: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let tables = &schema.tables;
    let reserved = orig_header.map(|h| h[20] as usize).unwrap_or(0);
    let mut pager = Pager::new(page_size, reserved);
    // Linhas de sqlite_master: (rowid, [type, name, tbl_name, rootpage, sql]). `sql` NULL
    // para os índices implícitos (`sqlite_autoindex_*`), como o SQLite espera.
    let mut schema_rows: Vec<Vec<Cell>> = Vec::new();
    let push_master = |rows: &mut Vec<Vec<Cell>>, typ: &str, name: &str, tbl: &str, root: i64, sql: Option<&str>| {
        rows.push(vec![
            Cell::Text(typ.into()),
            Cell::Text(name.into()),
            Cell::Text(tbl.into()),
            Cell::Int(root),
            sql.map(|s| Cell::Text(s.into())).unwrap_or(Cell::Null),
        ]);
    };

    // 1) cada tabela → B-tree (páginas ≥ 2). Tabelas WITHOUT ROWID usam uma B-tree de índice
    //    (folha 0x0a/interior 0x02) ordenada pela PK; as restantes uma B-tree de tabela.
    let any_autoinc = tables.iter().any(|t| t.autoincrement);
    for t in tables.iter() {
        let root = if let Some(pk) = &t.without_rowid_pk {
            serialize_without_rowid(&mut pager, t, pk)?
        } else {
            let mut recs: Vec<(i64, Vec<u8>)> =
                t.rows.iter().map(|(rid, cells)| (*rid, encode_record(cells, t.ipk))).collect();
            recs.sort_by_key(|(rid, _)| *rid);
            if recs.windows(2).any(|w| w[0].0 == w[1].0) {
                return Err(format!("sqlite write: internal: duplicate rowid in table `{}`", t.name));
            }
            build_table_btree(&mut pager, &recs)?
        };
        push_master(&mut schema_rows, "table", &t.name, &t.name, root as i64, Some(&t.sql));
    }

    // 2) sqlite_sequence (interna): existe sse houver QUALQUER tabela AUTOINCREMENT. Linhas
    //    = `(name, seq)` para cada tabela AUTOINCREMENT com seq conhecido.
    if any_autoinc {
        let seq_sql = "CREATE TABLE sqlite_sequence(name,seq)";
        let mut seq_rows: Vec<(i64, Vec<u8>)> = Vec::new();
        let mut rid = 1i64;
        for t in tables.iter().filter(|t| t.autoincrement) {
            let seq = schema.sequences.iter().find(|(n, _)| n == &t.name).map(|(_, s)| *s);
            // emite só se já houve inserções (seq registado) — igual ao SQLite.
            if let Some(s) = seq {
                let cells = vec![Cell::Text(t.name.clone()), Cell::Int(s)];
                seq_rows.push((rid, encode_record(&cells, None)));
                rid += 1;
            }
        }
        seq_rows.sort_by_key(|(r, _)| *r);
        let root = build_table_btree(&mut pager, &seq_rows)?;
        push_master(&mut schema_rows, "table", "sqlite_sequence", "sqlite_sequence", root as i64, Some(seq_sql));
    }

    // 3) índices → B-trees reconstruídas de raiz a partir das linhas da tabela.
    for ix in &schema.indexes {
        let t = tables.iter().find(|t| t.name.eq_ignore_ascii_case(&ix.table));
        let t = match t {
            Some(t) => t,
            None => return Err(format!("sqlite write: index `{}` references unknown table `{}`", ix.name, ix.table)),
        };
        let recs: Vec<Vec<u8>> = index_entries(t, ix)?.iter().map(|cells| encode_record(cells, None)).collect();
        let root = build_index_btree(&mut pager, &recs)?;
        let sql = if ix.auto { None } else { Some(ix.sql.as_str()) };
        push_master(&mut schema_rows, "index", &ix.name, &t.name, root as i64, sql);
    }

    // 4) triggers/views preservados verbatim (rootpage 0; sem B-tree própria).
    for e in &schema.extra {
        push_master(&mut schema_rows, &e.typ, &e.name, &e.tbl_name, 0, Some(&e.sql));
    }

    // 5) sqlite_master na página 1 (folha única — v1; erro claro se não couber).
    let master_cells: Vec<Vec<u8>> = schema_rows
        .iter()
        .enumerate()
        .map(|(i, cells)| build_leaf_cell(&mut pager, (i + 1) as i64, &encode_record(cells, None)))
        .collect();
    let page1 = assemble_leaf(page_size, pager.usable, 100, &master_cells)
        .map_err(|_| "sqlite write: schema (sqlite_master) does not fit one page — too many objects".to_string())?;

    // 3) monta o ficheiro: página 1 (header + schema), depois as páginas 2..N.
    let total_pages = pager.pages.len();
    let mut file = vec![0u8; page_size * total_pages];
    file[..page_size].copy_from_slice(&page1);
    write_db_header(&mut file, page_size, total_pages as u32, orig_header);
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
    Punct(char),    // ( ) , ; * = .
    Op(CmpOp),      // < <= > >= != <> (= é Punct('='); == normaliza para Eq)
    Op2(Op2),       // + - / % || (aritmética e concatenação; `*` continua Punct('*'))
    /// Placeholder posicional `?` (à espera de bind). Nunca deve sobreviver ao
    /// `bind_params` — se chegar ao parser é porque faltou um valor para um `?`.
    Param,
    /// Valor já ligado (bind), inserido **ao nível do token** por `bind_params` a partir
    /// da lista de parâmetros. Carrega um `Cell` tipado: NUNCA é re-tokenizado nem
    /// re-parseado como SQL — é o que torna o bind à prova de injeção.
    Lit(Cell),
}

/// Operadores aritméticos / de concatenação ao nível do tokenizer (`*` é `Punct('*')`).
#[derive(Debug, Clone, Copy, PartialEq)]
enum Op2 {
    Add,
    Sub,
    Div,
    Mod,
    Concat,
}

/// Operadores de comparação (partilhados pelo tokenizer e pelo avaliador de WHERE).
#[derive(Debug, Clone, Copy, PartialEq)]
enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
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
        } else if c.is_ascii_digit() || (c == b'.' && i + 1 < b.len() && b[i + 1].is_ascii_digit()) {
            // literal numérico (o sinal `+`/`-` é tratado como operador unário pelo parser).
            // O `e+`/`e-` da notação científica é absorvido aqui (só logo após um `e`/`E`).
            let start = i;
            i += 1;
            while i < b.len() {
                let d = b[i];
                let is_digit_part = d.is_ascii_digit() || d == b'.' || d == b'e' || d == b'E';
                // o sinal `+`/`-` só faz parte do número logo após um expoente (`e`/`E`).
                let is_exp_sign = (d == b'+' || d == b'-') && (b[i - 1] == b'e' || b[i - 1] == b'E');
                if is_digit_part || is_exp_sign {
                    i += 1;
                } else {
                    break;
                }
            }
            out.push(Tok::Num(sql[start..i].to_string()));
        } else if c == b'+' {
            out.push(Tok::Op2(Op2::Add));
            i += 1;
        } else if c == b'-' {
            out.push(Tok::Op2(Op2::Sub));
            i += 1;
        } else if c == b'/' {
            out.push(Tok::Op2(Op2::Div));
            i += 1;
        } else if c == b'%' {
            out.push(Tok::Op2(Op2::Mod));
            i += 1;
        } else if c == b'|' {
            // `||` = concatenação (o `|` sozinho — bitwise-or — não é suportado).
            if i + 1 < b.len() && b[i + 1] == b'|' {
                out.push(Tok::Op2(Op2::Concat));
                i += 2;
            } else {
                return Err("sqlite write: unexpected `|` (did you mean `||`?)".to_string());
            }
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            out.push(Tok::Word(sql[start..i].to_string()));
        } else if c == b'<' {
            // `<`, `<=` ou `<>`.
            if i + 1 < b.len() && b[i + 1] == b'=' {
                out.push(Tok::Op(CmpOp::Le));
                i += 2;
            } else if i + 1 < b.len() && b[i + 1] == b'>' {
                out.push(Tok::Op(CmpOp::Ne));
                i += 2;
            } else {
                out.push(Tok::Op(CmpOp::Lt));
                i += 1;
            }
        } else if c == b'>' {
            // `>` ou `>=`.
            if i + 1 < b.len() && b[i + 1] == b'=' {
                out.push(Tok::Op(CmpOp::Ge));
                i += 2;
            } else {
                out.push(Tok::Op(CmpOp::Gt));
                i += 1;
            }
        } else if c == b'!' {
            // `!=` (o `!` sozinho não é válido).
            if i + 1 < b.len() && b[i + 1] == b'=' {
                out.push(Tok::Op(CmpOp::Ne));
                i += 2;
            } else {
                return Err("sqlite write: unexpected `!` (did you mean `!=`?)".to_string());
            }
        } else if c == b'=' {
            // `=` ou `==` — ambos são igualdade. Mantém `Punct('=')` para os SET do UPDATE.
            if i + 1 < b.len() && b[i + 1] == b'=' {
                out.push(Tok::Op(CmpOp::Eq));
                i += 2;
            } else {
                out.push(Tok::Punct('='));
                i += 1;
            }
        } else if c == b'?' {
            // placeholder posicional — ligado depois por `bind_params`.
            out.push(Tok::Param);
            i += 1;
        } else if matches!(c, b'(' | b')' | b',' | b';' | b'*' | b'.') {
            out.push(Tok::Punct(c as char));
            i += 1;
        } else {
            return Err(format!("sqlite write: unexpected character `{}` in SQL", c as char));
        }
    }
    Ok(out)
}

/// Liga os parâmetros à lista de tokens, **substituindo cada `?` pelo `Cell` ligado**
/// (tipado) na posição correspondente. O valor entra como um único `Tok::Lit(cell)`, por
/// isso NUNCA volta a ser tokenizado nem parseado como SQL — uma string `'; DROP TABLE t; --`
/// fica como **um** literal de texto, jamais executada. Erro se o nº de `?` não bater com o
/// nº de parâmetros (defesa contra binds em falta/excesso).
fn bind_params(toks: &mut [Tok], params: &[Cell]) -> Result<(), String> {
    let n_holes = toks.iter().filter(|t| matches!(t, Tok::Param)).count();
    if n_holes != params.len() {
        return Err(format!(
            "sqlite: parameter count mismatch — SQL has {n_holes} `?` placeholder(s) but {} value(s) were bound",
            params.len()
        ));
    }
    let mut next = 0usize;
    for t in toks.iter_mut() {
        if matches!(t, Tok::Param) {
            *t = Tok::Lit(params[next].clone());
            next += 1;
        }
    }
    Ok(())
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
        // valor já ligado (bind) → devolve o `Cell` tipado tal-e-qual (sem sinal/parse).
        if let Some(Tok::Lit(c)) = self.peek() {
            let c = c.clone();
            self.i += 1;
            return Ok(c);
        }
        // sinal opcional `+`/`-` antes de um número (o tokenizer emite-o como operador).
        let mut sign = 1i64;
        loop {
            match self.peek() {
                Some(Tok::Op2(Op2::Sub)) => {
                    sign = -sign;
                    self.i += 1;
                }
                Some(Tok::Op2(Op2::Add)) => {
                    self.i += 1;
                }
                _ => break,
            }
        }
        let signed = sign < 0;
        match self.next() {
            Some(Tok::Str(s)) if !signed => Ok(Cell::Text(s)),
            Some(Tok::Blob(b)) if !signed => Ok(Cell::Blob(b)),
            Some(Tok::Word(w)) if !signed && w.eq_ignore_ascii_case("null") => Ok(Cell::Null),
            Some(Tok::Num(n)) => {
                if let Ok(i) = n.parse::<i64>() {
                    Ok(Cell::Int(if signed { -i } else { i }))
                } else if let Ok(f) = n.parse::<f64>() {
                    Ok(Cell::Float(if signed { -f } else { f }))
                } else {
                    Err(format!("sqlite write: invalid numeric literal `{n}`"))
                }
            }
            other => Err(format!("sqlite write: expected a value, got {other:?}")),
        }
    }
}

/// Aplica uma sequência de statements ao esquema (em memória). Devolve linhas afetadas.
#[cfg(test)]
fn apply_sql(schema: &mut SchemaDump, sql: &str) -> Result<u64, String> {
    apply_sql_params(schema, sql, &[])
}

fn apply_sql_params(schema: &mut SchemaDump, sql: &str, params: &[Cell]) -> Result<u64, String> {
    let mut toks = tokenize(sql)?;
    bind_params(&mut toks, params)?;
    apply_tokens(schema, toks)
}

thread_local! {
    /// Modo lote (`exec_many`): `Some(maior rowid por tabela)`; `None` fora de um lote.
    static BATCH: std::cell::RefCell<Option<std::collections::HashMap<String, i64>>> = const { std::cell::RefCell::new(None) };
}

fn batch_active() -> bool {
    BATCH.with(|b| b.borrow().is_some())
}
fn batch_max(table: &str) -> Option<i64> {
    BATCH.with(|b| b.borrow().as_ref().and_then(|m| m.get(&table.to_ascii_lowercase()).copied()))
}
fn batch_set_max(table: &str, v: i64) {
    BATCH.with(|b| {
        if let Some(m) = b.borrow_mut().as_mut() {
            m.insert(table.to_ascii_lowercase(), v);
        }
    })
}
/// Qualquer statement que não seja INSERT pode baixar o maior rowid: invalida a cache.
fn batch_invalidate() {
    BATCH.with(|b| {
        if let Some(m) = b.borrow_mut().as_mut() {
            m.clear();
        }
    })
}

/// Liga o modo lote durante `f` (e desliga-o sempre no fim, mesmo em erro).
fn with_batch<R>(f: impl FnOnce() -> R) -> R {
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            BATCH.with(|b| *b.borrow_mut() = None);
        }
    }
    BATCH.with(|b| *b.borrow_mut() = Some(std::collections::HashMap::new()));
    let _g = Guard;
    f()
}

/// Aplica uma sequência de statements já tokenizada. Toda a chamada é UMA transação (um
/// só reescrever do ficheiro, tudo-ou-nada); `BEGIN [TRANSACTION]` … `COMMIT`/`END` são
/// aceites e `ROLLBACK` desfaz até ao `BEGIN`. Um `BEGIN` sem `COMMIT` é erro (o sqlite3
/// faria rollback ao fechar — aqui não se escreve nada em silêncio).
fn apply_tokens(schema: &mut SchemaDump, toks: Vec<Tok>) -> Result<u64, String> {
    let mut p = P { t: toks, i: 0 };
    let mut affected = 0u64;
    let mut txn: Option<(SchemaDump, u64)> = None;
    while p.peek().is_some() {
        // ignora `;` vazios
        if matches!(p.peek(), Some(Tok::Punct(';'))) {
            p.i += 1;
            continue;
        }
        if p.eat_kw("begin") {
            let _ = p.eat_kw("deferred") || p.eat_kw("immediate") || p.eat_kw("exclusive");
            let _ = p.eat_kw("transaction");
            if txn.is_some() {
                return Err("sqlite write: cannot start a transaction within a transaction".to_string());
            }
            txn = Some((schema.clone(), affected));
        } else if p.eat_kw("commit") || p.eat_kw("end") {
            let _ = p.eat_kw("transaction");
            if txn.take().is_none() {
                return Err("sqlite write: cannot commit - no transaction is active".to_string());
            }
        } else if p.eat_kw("rollback") {
            let _ = p.eat_kw("transaction");
            match txn.take() {
                Some((snap, a)) => {
                    *schema = snap;
                    affected = a;
                    batch_invalidate();
                }
                None => return Err("sqlite write: cannot rollback - no transaction is active".to_string()),
            }
        } else {
            if !matches!(p.peek(), Some(Tok::Word(w)) if w.eq_ignore_ascii_case("insert")) {
                batch_invalidate();
            }
            affected += apply_one(schema, &mut p)?;
        }
        // consome o `;` terminador, se houver.
        if matches!(p.peek(), Some(Tok::Punct(';'))) {
            p.i += 1;
        }
    }
    if txn.is_some() {
        return Err("sqlite write: transaction was not committed (add COMMIT; nothing was written)".to_string());
    }
    Ok(affected)
}

fn find_table<'a>(tables: &'a mut [TableDump], name: &str) -> Result<&'a mut TableDump, String> {
    tables
        .iter_mut()
        .find(|t| t.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| format!("sqlite write: no such table `{name}`"))
}

/// Estado do `seq` armazenado para uma tabela AUTOINCREMENT (0 se ainda não registado).
fn stored_seq(schema: &SchemaDump, table: &str) -> i64 {
    schema.sequences.iter().find(|(n, _)| n.eq_ignore_ascii_case(table)).map(|(_, s)| *s).unwrap_or(0)
}

/// Atualiza (ou cria) o `seq` de uma tabela AUTOINCREMENT — monotónico (nunca diminui).
fn set_seq(schema: &mut SchemaDump, table: &str, seq: i64) {
    if let Some(e) = schema.sequences.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(table)) {
        if seq > e.1 {
            e.1 = seq;
        }
    } else {
        schema.sequences.push((table.to_string(), seq));
    }
}

/// Verifica os índices UNIQUE da tabela `table` contra TODAS as suas linhas atuais. Erro
/// claro no primeiro conflito. NULLs são distintos (como no SQLite) → uma chave com algum
/// NULL nunca colide. Chamado após INSERT/UPDATE (a escrita é atómica → ficheiro intacto).
fn check_unique(schema: &SchemaDump, table: &str) -> Result<(), String> {
    let t = match schema.tables.iter().find(|t| t.name.eq_ignore_ascii_case(table)) {
        Some(t) => t,
        None => return Ok(()),
    };
    for ix in schema.indexes.iter().filter(|ix| ix.unique && ix.table.eq_ignore_ascii_case(table)) {
        let col_idx: Vec<usize> = ix
            .columns
            .iter()
            .map(|c| {
                t.columns
                    .iter()
                    .position(|tc| tc.eq_ignore_ascii_case(c))
                    .ok_or_else(|| format!("sqlite write: unique index `{}` references unknown column `{c}`", ix.name))
            })
            .collect::<Result<_, _>>()?;
        // ordena as chaves não-NULL (NULLs são distintos, nunca colidem) e compara vizinhas:
        // O(n log n) em vez de O(n²).
        let mut keys: Vec<Vec<Cell>> = t
            .rows
            .iter()
            .map(|(_rid, row)| col_idx.iter().map(|&i| row.get(i).cloned().unwrap_or(Cell::Null)).collect::<Vec<Cell>>())
            .filter(|k| !k.iter().any(|c| matches!(c, Cell::Null) || matches!(c, Cell::Float(f) if f.is_nan())))
            .collect();
        keys.sort_by(|a, b| cmp_index_key_cols(a, b));
        if keys.windows(2).any(|w| keys_equal(&w[0], &w[1])) {
            let cols = ix.columns.join(", ");
            return Err(format!(
                "sqlite write: UNIQUE constraint failed: {table}.{cols} (index `{}`)",
                ix.name
            ));
        }
    }
    Ok(())
}

/// Para uma tabela `WITHOUT ROWID`, valida que a PRIMARY KEY é única e não-NULL em todas as
/// linhas atuais. Sem efeito em tabelas *rowid* normais.
fn check_without_rowid_pk(schema: &SchemaDump, table: &str) -> Result<(), String> {
    let t = match schema.tables.iter().find(|t| t.name.eq_ignore_ascii_case(table)) {
        Some(t) => t,
        None => return Ok(()),
    };
    let pk = match &t.without_rowid_pk {
        Some(pk) => pk,
        None => return Ok(()),
    };
    // ordena e compara vizinhas: O(n log n) (antes O(n²) — `seen.iter().any` por linha).
    let mut keys: Vec<Vec<Cell>> = Vec::with_capacity(t.rows.len());
    for (_k, row) in &t.rows {
        let key: Vec<Cell> = pk.iter().map(|&i| row.get(i).cloned().unwrap_or(Cell::Null)).collect();
        if key.iter().any(|c| matches!(c, Cell::Null)) {
            return Err(format!(
                "sqlite write: NOT NULL constraint failed: PRIMARY KEY column of WITHOUT ROWID table `{table}`"
            ));
        }
        keys.push(key);
    }
    keys.sort_by(|a, b| cmp_index_key_cols(a, b));
    if keys.windows(2).any(|w| keys_equal(&w[0], &w[1])) {
        return Err(format!("sqlite write: UNIQUE constraint failed: PRIMARY KEY of WITHOUT ROWID table `{table}`"));
    }
    Ok(())
}

/// Igualdade de chaves de índice (mesma semântica de comparação do índice).
fn keys_equal(a: &[Cell], b: &[Cell]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| cmp_index_cell(x, y) == std::cmp::Ordering::Equal)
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

// ── motor de expressões WHERE (AST + parser + avaliador) ─────────────────────
//
// Gramática (precedência: NOT > AND > OR; comparações entre os dois):
//   expr    := or
//   or      := and ( OR and )*
//   and     := not ( AND not )*
//   not     := NOT not | predicate
//   predicate := operand
//                ( IS [NOT] NULL
//                | [NOT] LIKE operand
//                | (= | == | != | <> | < | <= | > | >=) operand )?
//   operand := '(' expr ')' | column | literal
//
// O resultado de um predicado é ternário (SQLite): true / false / "unknown" (NULL).
// Para filtrar uma linha, só `true` a inclui (unknown e false excluem).

/// Operador aritmético binário usado em expressões de valor.
#[derive(Debug, Clone, Copy, PartialEq)]
enum ArithOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Concat, // `||` (concatenação de texto)
}

/// Expressão de **valor** (avalia para um `Cell`): literais, colunas, aritmética, `||`,
/// menos unário, parênteses e subconsultas escalares. Usada em projeções, WHERE, HAVING e
/// ORDER BY (substitui o antigo `Operand`, que era só coluna/literal).
#[derive(Debug, Clone)]
enum ValExpr {
    /// Literal (int/float/texto/NULL/blob).
    Lit(Cell),
    /// Referência a uma coluna (`alias.col` ou `col`; `rowid` é pseudo-coluna).
    Col(String),
    /// Menos unário (`-x`).
    Neg(Box<ValExpr>),
    /// Operação binária aritmética ou `||`.
    Bin(ArithOp, Box<ValExpr>, Box<ValExpr>),
    /// Subconsulta escalar `( SELECT ... )` — devolve o 1.º valor da 1.ª linha (ou NULL).
    Scalar(Box<SelectStmt>),
    /// Agregação `FN(*)` / `FN(expr)` (pode envolver uma expressão: `SUM(a*b)`). Resolvida
    /// no caminho agrupado; fora desse caminho é um erro.
    Agg { func: AggFn, arg: Option<Box<ValExpr>>, star: bool },
}

/// Lado direito de um `IN`/`NOT IN`: uma lista de valores literais ou uma subconsulta.
#[derive(Debug, Clone)]
enum InRhs {
    /// `IN (v1, v2, ...)` — lista de expressões de valor.
    List(Vec<ValExpr>),
    /// `IN (SELECT ...)` — subconsulta (usa a 1.ª coluna de cada linha).
    Sub(Box<SelectStmt>),
}

/// Árvore de sintaxe de uma expressão WHERE/HAVING (resultado ternário).
#[derive(Debug, Clone)]
enum Expr {
    Cmp(ValExpr, CmpOp, ValExpr),
    IsNull(ValExpr, bool),    // bool = negado (IS NOT NULL)
    Like(ValExpr, ValExpr, bool), // bool = negado (NOT LIKE)
    In(ValExpr, InRhs, bool), // bool = negado (NOT IN)
    Exists(Box<SelectStmt>, bool), // bool = negado (NOT EXISTS)
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
}

/// Valor ternário do SQLite: além de true/false existe "unknown" (NULL).
#[derive(Debug, Clone, Copy, PartialEq)]
enum Tri {
    True,
    False,
    Unknown,
}
impl Tri {
    fn from_bool(b: bool) -> Tri {
        if b {
            Tri::True
        } else {
            Tri::False
        }
    }
}

impl CmpOp {
    fn as_sql(self) -> &'static str {
        match self {
            CmpOp::Eq => "=",
            CmpOp::Ne => "<>",
            CmpOp::Lt => "<",
            CmpOp::Le => "<=",
            CmpOp::Gt => ">",
            CmpOp::Ge => ">=",
        }
    }
}

/// `WHERE <expr>` opcional. Devolve `None` se não houver cláusula WHERE.
fn parse_where(p: &mut P) -> Result<Option<Expr>, String> {
    if !p.eat_kw("where") {
        return Ok(None);
    }
    Ok(Some(parse_or(p)?))
}

fn parse_or(p: &mut P) -> Result<Expr, String> {
    let mut left = parse_and(p)?;
    while p.eat_kw("or") {
        let right = parse_and(p)?;
        left = Expr::Or(Box::new(left), Box::new(right));
    }
    Ok(left)
}

fn parse_and(p: &mut P) -> Result<Expr, String> {
    let mut left = parse_not(p)?;
    while p.eat_kw("and") {
        let right = parse_not(p)?;
        left = Expr::And(Box::new(left), Box::new(right));
    }
    Ok(left)
}

fn parse_not(p: &mut P) -> Result<Expr, String> {
    if p.eat_kw("not") {
        return Ok(Expr::Not(Box::new(parse_not(p)?)));
    }
    parse_predicate(p)
}

fn parse_predicate(p: &mut P) -> Result<Expr, String> {
    // EXISTS ( SELECT ... )
    if let Some(Tok::Word(w)) = p.peek() {
        if w.eq_ignore_ascii_case("exists") {
            p.i += 1;
            let sub = parse_paren_select(p)?;
            return Ok(Expr::Exists(Box::new(sub), false));
        }
    }
    // `( <bool-expr> )` agrupa ao nível booleano — mas só quando o conteúdo é mesmo uma
    // expressão booleana (contém AND/OR de topo, ou um predicado), e não um valor `(a+b)`
    // nem uma subconsulta escalar `(SELECT...)`. A heurística olha para os tokens dentro
    // dos parênteses.
    if matches!(p.peek(), Some(Tok::Punct('('))) && paren_is_bool_group(p) {
        p.i += 1;
        let e = parse_or(p)?;
        p.expect_punct(')')?;
        return Ok(e);
    }
    let left = parse_valexpr(p)?;
    // IS [NOT] NULL
    if p.eat_kw("is") {
        let negated = p.eat_kw("not");
        p.expect_kw("null")?;
        return Ok(Expr::IsNull(left, negated));
    }
    // [NOT] LIKE operand | [NOT] IN (...)
    if p.eat_kw("not") {
        if p.eat_kw("like") {
            let pat = parse_valexpr(p)?;
            return Ok(Expr::Like(left, pat, true));
        }
        if p.eat_kw("in") {
            let rhs = parse_in_rhs(p)?;
            return Ok(Expr::In(left, rhs, true));
        }
        return Err("sqlite write: expected LIKE or IN after NOT".to_string());
    }
    if p.eat_kw("like") {
        let pat = parse_valexpr(p)?;
        return Ok(Expr::Like(left, pat, false));
    }
    if p.eat_kw("in") {
        let rhs = parse_in_rhs(p)?;
        return Ok(Expr::In(left, rhs, false));
    }
    // operador de comparação
    if let Some(op) = peek_cmp(p) {
        p.i += 1;
        let right = parse_valexpr(p)?;
        return Ok(Expr::Cmp(left, op, right));
    }
    // `WHERE col` sozinho não é suportado (SQLite trataria como truthiness).
    Err("sqlite write: expected a comparison operator (=, !=, <, <=, >, >=, LIKE, IN, IS NULL) in WHERE".to_string())
}

/// Heurística: o `(` atual abre um grupo BOOLEANO (e não um valor `(a+b)` nem `(SELECT…)`)?
/// Verdadeiro se, dentro dos parênteses equilibrados, existir ao nível de topo um `AND`/`OR`
/// ou um operador de comparação (`=`,`<`,… , IS, LIKE, IN). Não consome tokens.
fn paren_is_bool_group(p: &P) -> bool {
    debug_assert!(matches!(p.t.get(p.i), Some(Tok::Punct('('))));
    // `( SELECT ...` nunca é um grupo booleano (é subconsulta escalar).
    if let Some(Tok::Word(w)) = p.t.get(p.i + 1) {
        if w.eq_ignore_ascii_case("select") {
            return false;
        }
    }
    let mut depth = 0i32;
    let mut j = p.i;
    while let Some(tok) = p.t.get(j) {
        match tok {
            Tok::Punct('(') => depth += 1,
            Tok::Punct(')') => {
                depth -= 1;
                if depth == 0 {
                    return false;
                }
            }
            Tok::Op(_) if depth == 1 => return true,
            Tok::Punct('=') if depth == 1 => return true,
            Tok::Word(w) if depth == 1 => {
                let kw = w.to_ascii_uppercase();
                if matches!(kw.as_str(), "AND" | "OR" | "IS" | "LIKE" | "IN" | "NOT" | "EXISTS") {
                    return true;
                }
            }
            _ => {}
        }
        j += 1;
    }
    false
}

/// Parseia o lado direito de `IN`: `( v1, v2, ... )` (lista) ou `( SELECT ... )` (subconsulta).
fn parse_in_rhs(p: &mut P) -> Result<InRhs, String> {
    if !matches!(p.peek(), Some(Tok::Punct('('))) {
        return Err("sqlite write: expected `(` after IN".to_string());
    }
    // subconsulta?
    if matches!(p.t.get(p.i + 1), Some(Tok::Word(w)) if w.eq_ignore_ascii_case("select")) {
        let sub = parse_paren_select(p)?;
        return Ok(InRhs::Sub(Box::new(sub)));
    }
    p.expect_punct('(')?;
    let mut items = Vec::new();
    if matches!(p.peek(), Some(Tok::Punct(')'))) {
        // `IN ()` — lista vazia (sempre falso/unknown como no SQLite).
        p.i += 1;
        return Ok(InRhs::List(items));
    }
    loop {
        items.push(parse_valexpr(p)?);
        match p.next() {
            Some(Tok::Punct(',')) => continue,
            Some(Tok::Punct(')')) => break,
            other => return Err(format!("sqlite write: malformed IN list (near {other:?})")),
        }
    }
    Ok(InRhs::List(items))
}

/// Parseia `( SELECT ... )` e devolve o `SelectStmt` (subconsulta). Consome ambos os parênteses.
fn parse_paren_select(p: &mut P) -> Result<SelectStmt, String> {
    p.expect_punct('(')?;
    let sub = parse_select_from(p)?;
    p.expect_punct(')')?;
    Ok(sub)
}

fn peek_cmp(p: &P) -> Option<CmpOp> {
    match p.peek() {
        Some(Tok::Op(op)) => Some(*op),
        Some(Tok::Punct('=')) => Some(CmpOp::Eq),
        _ => None,
    }
}

// ── parser de expressões de valor (aritmética, `||`, menos unário, subconsulta escalar) ──
//
// Precedência (do mais fraco ao mais forte):
//   concat (`||`)  <  add/sub (`+ -`)  <  mul/div/mod (`* / %`)  <  unário (`-`)  <  primário
// (segue o SQLite: `||` é mais fraco que `+`; `*` mais forte que `+`.)

fn parse_valexpr(p: &mut P) -> Result<ValExpr, String> {
    parse_concat(p)
}

fn parse_concat(p: &mut P) -> Result<ValExpr, String> {
    let mut left = parse_addsub(p)?;
    while matches!(p.peek(), Some(Tok::Op2(Op2::Concat))) {
        p.i += 1;
        let right = parse_addsub(p)?;
        left = ValExpr::Bin(ArithOp::Concat, Box::new(left), Box::new(right));
    }
    Ok(left)
}

fn parse_addsub(p: &mut P) -> Result<ValExpr, String> {
    let mut left = parse_muldiv(p)?;
    loop {
        let op = match p.peek() {
            Some(Tok::Op2(Op2::Add)) => ArithOp::Add,
            Some(Tok::Op2(Op2::Sub)) => ArithOp::Sub,
            _ => break,
        };
        p.i += 1;
        let right = parse_muldiv(p)?;
        left = ValExpr::Bin(op, Box::new(left), Box::new(right));
    }
    Ok(left)
}

fn parse_muldiv(p: &mut P) -> Result<ValExpr, String> {
    let mut left = parse_unary(p)?;
    loop {
        let op = match p.peek() {
            Some(Tok::Punct('*')) => ArithOp::Mul,
            Some(Tok::Op2(Op2::Div)) => ArithOp::Div,
            Some(Tok::Op2(Op2::Mod)) => ArithOp::Mod,
            _ => break,
        };
        p.i += 1;
        let right = parse_unary(p)?;
        left = ValExpr::Bin(op, Box::new(left), Box::new(right));
    }
    Ok(left)
}

fn parse_unary(p: &mut P) -> Result<ValExpr, String> {
    if matches!(p.peek(), Some(Tok::Op2(Op2::Sub))) {
        p.i += 1;
        return Ok(ValExpr::Neg(Box::new(parse_unary(p)?)));
    }
    // `+x` (menos-unário positivo) é um no-op no SQLite.
    if matches!(p.peek(), Some(Tok::Op2(Op2::Add))) {
        p.i += 1;
        return parse_unary(p);
    }
    parse_primary(p)
}

fn parse_primary(p: &mut P) -> Result<ValExpr, String> {
    match p.peek() {
        Some(Tok::Punct('(')) => {
            // subconsulta escalar `( SELECT ... )` ou agrupamento `( valexpr )`.
            if matches!(p.t.get(p.i + 1), Some(Tok::Word(w)) if w.eq_ignore_ascii_case("select")) {
                let sub = parse_paren_select(p)?;
                return Ok(ValExpr::Scalar(Box::new(sub)));
            }
            p.i += 1;
            let e = parse_valexpr(p)?;
            p.expect_punct(')')?;
            Ok(e)
        }
        Some(Tok::Word(w)) if w.eq_ignore_ascii_case("null") => {
            p.i += 1;
            Ok(ValExpr::Lit(Cell::Null))
        }
        Some(Tok::Word(_)) => {
            // agregação `FN(...)`?
            if let Some(agg) = try_parse_agg(p)? {
                return Ok(agg);
            }
            // refs qualificadas `alias.col` (guardadas como "alias.col").
            let first = p.ident()?;
            if matches!(p.peek(), Some(Tok::Punct('.'))) {
                p.i += 1;
                let second = p.ident()?;
                Ok(ValExpr::Col(format!("{first}.{second}")))
            } else {
                Ok(ValExpr::Col(first))
            }
        }
        Some(Tok::Str(_)) | Some(Tok::Num(_)) | Some(Tok::Blob(_)) | Some(Tok::Lit(_)) => {
            Ok(ValExpr::Lit(p.value()?))
        }
        other => Err(format!("sqlite write: expected a value expression, got {other:?}")),
    }
}

/// Compara duas células à maneira do SQLite (para os operadores de comparação).
/// `None` quando o resultado é "unknown" (algum lado é NULL ou os tipos não são
/// comparáveis numericamente/textualmente).
fn cmp_cells(a: &Cell, b: &Cell) -> Option<std::cmp::Ordering> {
    // classe de armazenamento: NULL < INTEGER/REAL < TEXT < BLOB (SQLite §4.1). Tipos
    // mistos têm ordem DEFINIDA (`1 < 'a'` é verdadeiro no sqlite3) — antes davam
    // "unknown" e a linha desaparecia do resultado.
    let class = |c: &Cell| match c {
        Cell::Null => 0,
        Cell::Int(_) | Cell::Float(_) => 1,
        Cell::Text(_) => 2,
        Cell::Blob(_) => 3,
    };
    match (a, b) {
        (Cell::Null, _) | (_, Cell::Null) => None,
        // numérico vs numérico, EXACTO (antes via f64: 2^53+1 == 2^53).
        (Cell::Int(x), Cell::Int(y)) => Some(x.cmp(y)),
        (Cell::Int(x), Cell::Float(y)) => Some(cmp_int_float(*x, *y)),
        (Cell::Float(x), Cell::Int(y)) => Some(cmp_int_float(*y, *x).reverse()),
        (Cell::Float(x), Cell::Float(y)) => x.partial_cmp(y),
        // texto vs texto (lexicográfico por bytes, como o BINARY collation por omissão).
        (Cell::Text(x), Cell::Text(y)) => Some(x.as_bytes().cmp(y.as_bytes())),
        // blob vs blob.
        (Cell::Blob(x), Cell::Blob(y)) => Some(x.cmp(y)),
        _ => Some(class(a).cmp(&class(b))),
    }
}

/// Texto que o SQLite considera um número bem-formado (`sqlite3AtoF` estrito): espaços à
/// volta, sinal opcional, dígitos com `.` e expoente opcionais. Inteiro que cabe em i64 →
/// `Int`; caso contrário `Float`. `inf`/`nan`/hex NÃO são números para o SQLite.
fn sqlite_numeric_text(s: &str) -> Option<Cell> {
    let t = s.trim_matches([' ', '\t', '\n', '\r', '\u{b}', '\u{c}']);
    let d = t.strip_prefix(['+', '-']).unwrap_or(t);
    let (mant, exp) = match d.find(['e', 'E']) {
        Some(i) => (&d[..i], Some(&d[i + 1..])),
        None => (d, None),
    };
    let (ip, fp) = match mant.find('.') {
        Some(i) => (&mant[..i], Some(&mant[i + 1..])),
        None => (mant, None),
    };
    let digits = |x: &str| x.bytes().all(|b| b.is_ascii_digit());
    let ok = digits(ip)
        && fp.is_none_or(digits)
        && (!ip.is_empty() || fp.is_some_and(|f| !f.is_empty()))
        && exp.is_none_or(|e| {
            let e = e.strip_prefix(['+', '-']).unwrap_or(e);
            !e.is_empty() && digits(e)
        });
    if !ok {
        return None;
    }
    if fp.is_none() && exp.is_none() {
        if let Ok(n) = t.trim_start_matches('+').parse::<i64>() {
            return Some(Cell::Int(n));
        }
    }
    t.trim_start_matches('+').parse::<f64>().ok().filter(|f| f.is_finite()).map(Cell::Float)
}

/// Real integral dentro de i64 → `Int` (a conversão "sem perda" da afinidade NUMERIC/INTEGER).
fn int_if_exact(c: Cell) -> Cell {
    match c {
        Cell::Float(f) if f.fract() == 0.0 && f > -9_223_372_036_854_775_808.0 && f < 9_223_372_036_854_775_808.0 => {
            Cell::Int(f as i64)
        }
        other => other,
    }
}

/// Aplica a afinidade de coluna a um valor (SQLite §3): é o que o sqlite3 faz ao guardar
/// (INSERT/UPDATE) e, para comparações, a ambos os operandos.
///   - TEXT: números → texto;
///   - NUMERIC/INTEGER: texto numérico → número (real integral → inteiro); real
///     integral → inteiro;
///   - REAL: texto numérico e inteiros → real;
///   - BLOB: nada.
fn apply_affinity(c: Cell, aff: Affinity) -> Cell {
    match aff {
        Affinity::Blob => c,
        Affinity::Text => match c {
            Cell::Int(n) => Cell::Text(n.to_string()),
            Cell::Float(f) => Cell::Text(format_float_sqlite(f)),
            o => o,
        },
        Affinity::Integer | Affinity::Numeric => match c {
            Cell::Text(s) => match sqlite_numeric_text(&s) {
                Some(n) => int_if_exact(n),
                None => Cell::Text(s),
            },
            f @ Cell::Float(_) => int_if_exact(f),
            o => o,
        },
        Affinity::Real => match c {
            Cell::Text(s) => match sqlite_numeric_text(&s) {
                Some(Cell::Int(n)) => Cell::Float(n as f64),
                Some(n) => n,
                None => Cell::Text(s),
            },
            Cell::Int(n) => Cell::Float(n as f64),
            o => o,
        },
    }
}

/// Afinidade a aplicar numa comparação (`sqlite3CompareAffinity`): duas colunas → NUMERIC
/// se alguma for numérica, senão nenhuma; uma coluna → a dela; nenhuma → nenhuma.
fn compare_affinity(a: Option<Affinity>, b: Option<Affinity>) -> Option<Affinity> {
    let numeric = |x: Affinity| matches!(x, Affinity::Integer | Affinity::Real | Affinity::Numeric);
    match (a, b) {
        (Some(x), Some(y)) => {
            if numeric(x) || numeric(y) {
                Some(Affinity::Numeric)
            } else {
                None
            }
        }
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

/// Para comparações só se converte texto→número (NUMERIC) ou número→texto (TEXT); o
/// valor do outro tipo fica como está (como o `OP_Lt` do sqlite3).
fn cmp_affinity(c: Cell, aff: Option<Affinity>) -> Cell {
    match aff {
        Some(Affinity::Integer | Affinity::Real | Affinity::Numeric) => match c {
            Cell::Text(s) => sqlite_numeric_text(&s).unwrap_or(Cell::Text(s)),
            o => o,
        },
        Some(Affinity::Text) => apply_affinity(c, Affinity::Text),
        _ => c,
    }
}

/// Afinidade de uma expressão de valor: só a referência simples a coluna tem afinidade.
fn val_affinity(ve: &ValExpr, ctx: &EvalCtx) -> Option<Affinity> {
    match ve {
        ValExpr::Col(name) => (ctx.aff)(name),
        // `(SELECT y …)` escalar: a afinidade da coluna projetada.
        ValExpr::Scalar(sub) => ctx.db.and_then(|db| select_affinities(db, sub).ok()).and_then(|a| a.first().copied().flatten()),
        _ => None,
    }
}

/// `EvalCtx::aff` para contextos sem informação de esquema (nenhuma afinidade).
fn no_aff(_: &str) -> Option<Affinity> {
    None
}

/// Contexto de avaliação de uma expressão: resolve nomes de coluna a valores e (quando
/// disponível) corre subconsultas contra a BD aberta. Unifica os três caminhos antigos
/// (WHERE plano de UPDATE/DELETE, WHERE de JOIN, HAVING).
struct EvalCtx<'a> {
    /// Resolve uma referência de coluna (`alias.col`/`col`/`rowid`) ao seu valor.
    lookup: &'a dyn Fn(&str) -> Result<Cell, String>,
    /// BD aberta para subconsultas (`None` → subconsultas não suportadas neste contexto).
    db: Option<&'a Db>,
    /// Afinidade da coluna referida (para comparações à maneira do SQLite).
    aff: &'a dyn Fn(&str) -> Option<Affinity>,
}

/// Constrói um `EvalCtx` para o caminho plano (UPDATE/DELETE): colunas + rowid, sem subconsultas.
fn flat_ctx<'a>(
    rowid: i64,
    row: &'a [Cell],
    columns: &'a [String],
) -> impl Fn(&str) -> Result<Cell, String> + 'a {
    move |name: &str| {
        if name.eq_ignore_ascii_case("rowid") {
            return Ok(Cell::Int(rowid));
        }
        let idx = columns
            .iter()
            .position(|c| c.eq_ignore_ascii_case(name))
            .ok_or_else(|| format!("sqlite write: no such column `{name}` in WHERE"))?;
        Ok(row.get(idx).cloned().unwrap_or(Cell::Null))
    }
}

/// Avalia uma expressão de valor (`ValExpr`) → `Cell`.
fn eval_val(ve: &ValExpr, ctx: &EvalCtx) -> Result<Cell, String> {
    match ve {
        ValExpr::Lit(c) => Ok(c.clone()),
        ValExpr::Col(name) => (ctx.lookup)(name),
        ValExpr::Neg(inner) => {
            let v = eval_val(inner, ctx)?;
            Ok(match v {
                Cell::Int(n) => Cell::Int(n.wrapping_neg()),
                Cell::Float(f) => Cell::Float(-f),
                Cell::Null => Cell::Null,
                // texto/blob: o SQLite aplica afinidade numérica (0 por omissão) → -0.
                other => match numeric_affinity(&other) {
                    Some(NumAff::Int(n)) => Cell::Int(n.wrapping_neg()),
                    Some(NumAff::Float(f)) => Cell::Float(-f),
                    None => Cell::Int(0),
                },
            })
        }
        ValExpr::Bin(op, l, r) => {
            let a = eval_val(l, ctx)?;
            let b = eval_val(r, ctx)?;
            apply_arith(*op, &a, &b)
        }
        ValExpr::Scalar(sub) => {
            let db = ctx
                .db
                .ok_or("sqlite write: scalar subqueries are only supported inside SELECT")?;
            let (_cols, rows) = query_db(db, sub)?;
            // 1.º valor da 1.ª linha; nenhuma linha → NULL (como o SQLite).
            Ok(rows.first().and_then(|r| r.first()).cloned().unwrap_or(Cell::Null))
        }
        ValExpr::Agg { .. } => {
            // No caminho agrupado os agregados são pré-calculados e substituídos por
            // literais antes da avaliação; chegar aqui significa um agregado fora de um
            // contexto de agregação.
            Err("sqlite query: aggregate function used outside an aggregated query".to_string())
        }
    }
}

/// Resultado da afinidade numérica do SQLite ao avaliar aritmética sobre texto/blob.
enum NumAff {
    Int(i64),
    Float(f64),
}

/// Afinidade numérica do SQLite para aritmética: texto que pareça um número converte-se;
/// caso contrário, `None` (tratado como 0 pelos operadores). Blob → `None`.
fn numeric_affinity(c: &Cell) -> Option<NumAff> {
    match c {
        Cell::Int(n) => Some(NumAff::Int(*n)),
        Cell::Float(f) => Some(NumAff::Float(*f)),
        Cell::Text(s) => {
            let t = s.trim();
            if let Ok(n) = t.parse::<i64>() {
                Some(NumAff::Int(n))
            } else {
                t.parse::<f64>().ok().map(NumAff::Float)
            }
        }
        _ => None,
    }
}

/// Aplica uma operação aritmética/concat à maneira do SQLite.
/// - Qualquer operando NULL → NULL (exceto `||`, onde NULL também dá NULL).
/// - `+ - *`: inteiro se ambos forem inteiros (sem overflow), senão real.
/// - `/`: divisão inteira quando ambos são inteiros; real se algum for real. ÷0 → NULL.
/// - `%`: módulo inteiro; %0 → NULL.
/// - `||`: concatenação textual (operandos convertidos a texto).
fn apply_arith(op: ArithOp, a: &Cell, b: &Cell) -> Result<Cell, String> {
    if op == ArithOp::Concat {
        // `||`: NULL em qualquer lado → NULL; senão concatena a representação textual.
        if matches!(a, Cell::Null) || matches!(b, Cell::Null) {
            return Ok(Cell::Null);
        }
        return Ok(Cell::Text(format!("{}{}", cell_to_concat_str(a), cell_to_concat_str(b))));
    }
    // aritmética: NULL → NULL.
    if matches!(a, Cell::Null) || matches!(b, Cell::Null) {
        return Ok(Cell::Null);
    }
    let na = numeric_affinity(a);
    let nb = numeric_affinity(b);
    // se ambos forem inteiros (após afinidade), o resultado de + - * é inteiro.
    let both_int = matches!(na, Some(NumAff::Int(_))) && matches!(nb, Some(NumAff::Int(_)));
    let xi = match &na {
        Some(NumAff::Int(n)) => *n,
        _ => 0,
    };
    let yi = match &nb {
        Some(NumAff::Int(n)) => *n,
        _ => 0,
    };
    let xf = af_to_f64(&na);
    let yf = af_to_f64(&nb);
    Ok(match op {
        ArithOp::Add => {
            if both_int {
                xi.checked_add(yi).map(Cell::Int).unwrap_or(Cell::Float(xf + yf))
            } else {
                Cell::Float(xf + yf)
            }
        }
        ArithOp::Sub => {
            if both_int {
                xi.checked_sub(yi).map(Cell::Int).unwrap_or(Cell::Float(xf - yf))
            } else {
                Cell::Float(xf - yf)
            }
        }
        ArithOp::Mul => {
            if both_int {
                xi.checked_mul(yi).map(Cell::Int).unwrap_or(Cell::Float(xf * yf))
            } else {
                Cell::Float(xf * yf)
            }
        }
        ArithOp::Div => {
            if both_int {
                if yi == 0 {
                    Cell::Null // divisão inteira por zero → NULL (como o SQLite)
                } else {
                    Cell::Int(xi.wrapping_div(yi))
                }
            } else if yf == 0.0 {
                Cell::Null
            } else {
                Cell::Float(xf / yf)
            }
        }
        ArithOp::Mod => {
            if both_int {
                if yi == 0 {
                    Cell::Null
                } else {
                    Cell::Int(xi.wrapping_rem(yi))
                }
            } else if yf == 0.0 {
                Cell::Null
            } else {
                // o SQLite calcula `%` com afinidade inteira sobre os reais truncados.
                let (xt, yt) = (xf.trunc() as i64, yf.trunc() as i64);
                if yt == 0 {
                    Cell::Null
                } else {
                    Cell::Int(xt.wrapping_rem(yt))
                }
            }
        }
        ArithOp::Concat => unreachable!(),
    })
}

fn af_to_f64(n: &Option<NumAff>) -> f64 {
    match n {
        Some(NumAff::Int(i)) => *i as f64,
        Some(NumAff::Float(f)) => *f,
        None => 0.0,
    }
}

/// Representação textual de um `Cell` para `||` (como o SQLite: inteiros/reais → dígitos).
fn cell_to_concat_str(c: &Cell) -> String {
    match c {
        Cell::Null => String::new(),
        Cell::Int(n) => n.to_string(),
        Cell::Float(f) => format_float_sqlite(*f),
        Cell::Text(s) => s.clone(),
        Cell::Blob(b) => String::from_utf8_lossy(b).into_owned(),
    }
}

/// Formata um real como o SQLite faz na conversão para texto (ex.: `1.5`, `3.0`).
fn format_float_sqlite(f: f64) -> String {
    // `%!.15g` do SQLite: 15 algarismos significativos, zeros à direita cortados, sempre
    // com `.0` se integral; notação científica (`1.0e+20`) se o expoente for < -4 ou ≥ 15.
    if !f.is_finite() {
        return if f.is_nan() { String::new() } else if f > 0.0 { "Inf".into() } else { "-Inf".into() };
    }
    if f == 0.0 {
        return "0.0".into();
    }
    let sci = format!("{f:.14e}"); // d.ddddddddddddddde±x
    let (mant, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let trim = |m: &str| -> String {
        let m = if m.contains('.') { m.trim_end_matches('0') } else { m };
        let m = m.strip_suffix('.').unwrap_or(m);
        if m.contains('.') { m.to_string() } else { format!("{m}.0") }
    };
    if !(-4..15).contains(&exp) {
        format!("{}e{}{:02}", trim(mant), if exp < 0 { '-' } else { '+' }, exp.abs())
    } else {
        let decimals = (14 - exp).max(0) as usize;
        trim(&format!("{f:.decimals$}"))
    }
}

/// Avalia uma expressão booleana (`Expr`) → valor ternário do SQLite.
fn eval_expr(expr: &Expr, ctx: &EvalCtx) -> Result<Tri, String> {
    match expr {
        Expr::Cmp(l, op, r) => {
            let aff = compare_affinity(val_affinity(l, ctx), val_affinity(r, ctx));
            let a = cmp_affinity(eval_val(l, ctx)?, aff);
            let b = cmp_affinity(eval_val(r, ctx)?, aff);
            Ok(cmp_to_tri(*op, &a, &b))
        }
        Expr::IsNull(o, negated) => {
            let v = eval_val(o, ctx)?;
            let is_null = matches!(v, Cell::Null);
            Ok(Tri::from_bool(if *negated { !is_null } else { is_null }))
        }
        Expr::Like(o, pat, negated) => {
            let v = eval_val(o, ctx)?;
            let p = eval_val(pat, ctx)?;
            match (&v, &p) {
                (Cell::Text(s), Cell::Text(pattern)) => {
                    let m = like_match(pattern, s);
                    Ok(Tri::from_bool(if *negated { !m } else { m }))
                }
                _ => Ok(Tri::Unknown),
            }
        }
        Expr::In(o, rhs, negated) => {
            // `x IN (…)`: a afinidade de `x` (se for coluna) aplica-se aos dois lados.
            let mut aff = val_affinity(o, ctx);
            let v = eval_val(o, ctx)?;
            // recolhe os valores candidatos do lado direito.
            let candidates: Vec<Cell> = match rhs {
                InRhs::List(items) => items.iter().map(|e| eval_val(e, ctx)).collect::<Result<_, _>>()?,
                InRhs::Sub(sub) => {
                    let db = ctx
                        .db
                        .ok_or("sqlite write: IN (subquery) is only supported inside SELECT")?;
                    // `x IN (SELECT y …)`: afinidade de comparação entre `x` e `y`.
                    aff = compare_affinity(aff, select_affinities(db, sub)?.first().copied().flatten());
                    let (_c, rows) = query_db(db, sub)?;
                    rows.iter().map(|r| r.first().cloned().unwrap_or(Cell::Null)).collect()
                }
            };
            let v = cmp_affinity(v, aff);
            let candidates: Vec<Cell> = candidates.into_iter().map(|c| cmp_affinity(c, aff)).collect();
            // semântica ternária do IN: NULL no lado esquerdo → unknown; senão procura
            // igualdade; se não houver match mas existir um NULL no conjunto → unknown.
            let tri = if matches!(v, Cell::Null) {
                Tri::Unknown
            } else {
                let mut saw_null = false;
                let mut found = false;
                for c in &candidates {
                    if matches!(c, Cell::Null) {
                        saw_null = true;
                        continue;
                    }
                    if cmp_cells(&v, c) == Some(std::cmp::Ordering::Equal) {
                        found = true;
                        break;
                    }
                }
                if found {
                    Tri::True
                } else if saw_null {
                    Tri::Unknown
                } else {
                    Tri::False
                }
            };
            Ok(if *negated { tri_not(tri) } else { tri })
        }
        Expr::Exists(sub, negated) => {
            let db = ctx
                .db
                .ok_or("sqlite write: EXISTS (subquery) is only supported inside SELECT")?;
            let (_c, rows) = query_db(db, sub)?;
            let exists = !rows.is_empty();
            Ok(Tri::from_bool(if *negated { !exists } else { exists }))
        }
        Expr::Not(e) => Ok(tri_not(eval_expr(e, ctx)?)),
        Expr::And(a, b) => {
            let x = eval_expr(a, ctx)?;
            if x == Tri::False {
                return Ok(Tri::False);
            }
            let y = eval_expr(b, ctx)?;
            Ok(match (x, y) {
                (_, Tri::False) => Tri::False,
                (Tri::True, Tri::True) => Tri::True,
                _ => Tri::Unknown,
            })
        }
        Expr::Or(a, b) => {
            let x = eval_expr(a, ctx)?;
            if x == Tri::True {
                return Ok(Tri::True);
            }
            let y = eval_expr(b, ctx)?;
            Ok(match (x, y) {
                (_, Tri::True) => Tri::True,
                (Tri::False, Tri::False) => Tri::False,
                _ => Tri::Unknown,
            })
        }
    }
}

fn tri_not(t: Tri) -> Tri {
    match t {
        Tri::True => Tri::False,
        Tri::False => Tri::True,
        Tri::Unknown => Tri::Unknown,
    }
}

/// Aplica um operador de comparação a dois valores → ternário (NULL/tipos incompatíveis → unknown).
fn cmp_to_tri(op: CmpOp, a: &Cell, b: &Cell) -> Tri {
    match cmp_cells(a, b) {
        None => Tri::Unknown,
        Some(ord) => {
            use std::cmp::Ordering::*;
            let res = match op {
                CmpOp::Eq => ord == Equal,
                CmpOp::Ne => ord != Equal,
                CmpOp::Lt => ord == Less,
                CmpOp::Le => ord != Greater,
                CmpOp::Gt => ord == Greater,
                CmpOp::Ge => ord != Less,
            };
            Tri::from_bool(res)
        }
    }
}

/// Uma linha passa o filtro (caminho plano UPDATE/DELETE) só se a expressão for `True`.
fn where_keeps(
    expr: &Option<Expr>,
    rowid: i64,
    row: &[Cell],
    columns: &[String],
    affs: &[Affinity],
) -> Result<bool, String> {
    match expr {
        None => Ok(true),
        Some(e) => {
            let lookup = flat_ctx(rowid, row, columns);
            let aff = |name: &str| -> Option<Affinity> {
                if name.eq_ignore_ascii_case("rowid") {
                    return Some(Affinity::Integer);
                }
                columns.iter().position(|c| c.eq_ignore_ascii_case(name)).and_then(|i| affs.get(i).copied())
            };
            let ctx = EvalCtx { lookup: &lookup, db: None, aff: &aff };
            Ok(eval_expr(e, &ctx)? == Tri::True)
        }
    }
}

/// `LIKE` do SQLite: `%` = qualquer sequência (0+), `_` = exatamente 1 char.
/// Case-insensitive para ASCII (omissão do SQLite). Compara por chars (não bytes) para
/// `_` contar 1 caractere unicode.
fn like_match(pattern: &str, text: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let txt: Vec<char> = text.chars().collect();
    like_rec(&pat, &txt)
}

fn ascii_ci_eq(a: char, b: char) -> bool {
    a.eq_ignore_ascii_case(&b)
}

fn like_rec(pat: &[char], txt: &[char]) -> bool {
    // backtracking simples com memo implícito via avanço de `%`.
    let mut pi = 0;
    let mut ti = 0;
    let mut star_pat: Option<usize> = None;
    let mut star_txt = 0;
    while ti < txt.len() {
        if pi < pat.len() && pat[pi] == '%' {
            star_pat = Some(pi);
            star_txt = ti;
            pi += 1;
        } else if pi < pat.len() && (pat[pi] == '_' || ascii_ci_eq(pat[pi], txt[ti])) {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pat {
            // recua até ao último `%` e consome mais um char do texto.
            pi = sp + 1;
            star_txt += 1;
            ti = star_txt;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == '%' {
        pi += 1;
    }
    pi == pat.len()
}

fn apply_one(schema: &mut SchemaDump, p: &mut P) -> Result<u64, String> {
    if p.eat_kw("create") {
        // CREATE [UNIQUE] INDEX … | CREATE TABLE …
        let unique = p.eat_kw("unique");
        if unique || matches!(p.peek(), Some(Tok::Word(w)) if w.eq_ignore_ascii_case("index")) {
            return create_index(schema, p, unique);
        }
        p.expect_kw("table")?;
        let if_not_exists = p.eat_kw("if") && {
            p.expect_kw("not")?;
            p.expect_kw("exists")?;
            true
        };
        let start = p.i;
        let name = p.ident()?;
        if schema.tables.iter().any(|t| t.name.eq_ignore_ascii_case(&name)) {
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
        // o SQL canónico das colunas é o que está entre o nome e o `)` (sem opções de tabela).
        let create_sql = render_tokens(&p.t[start..p.i]);
        // opções de tabela após o `)`: apanha `WITHOUT ROWID` (a única que suportamos).
        let mut without_rowid_opt = false;
        if p.eat_kw("without") {
            p.expect_kw("rowid")?;
            without_rowid_opt = true;
        }
        // `STRICT` (e outras opções) não é suportada (recusa para não fingir).
        if let Some(Tok::Word(w)) = p.peek() {
            if w.eq_ignore_ascii_case("strict") {
                return Err("sqlite write: STRICT tables are not supported".to_string());
            }
        }
        let full_sql = if without_rowid_opt {
            format!("CREATE TABLE {create_sql} WITHOUT ROWID")
        } else {
            format!("CREATE TABLE {create_sql}")
        };
        let (columns, ipk, _real) = parse_columns(&full_sql);
        if columns.is_empty() {
            return Err("sqlite write: CREATE TABLE needs at least one column".to_string());
        }
        // Recusa o que o writer não sabe aplicar/reproduzir (CHECK, COLLATE, DESC, …).
        check_table_features(&name, &full_sql, true)?;
        let (defaults, not_null) = column_meta(&full_sql);
        let autos = derive_autoindexes(&name, &full_sql, &columns)?;
        if full_sql.to_ascii_uppercase().contains("AUTOINCREMENT") && ipk.is_none() {
            return Err(format!("sqlite write: AUTOINCREMENT is only allowed on an INTEGER PRIMARY KEY (table `{name}`)"));
        }
        let autoincrement = full_sql.to_ascii_uppercase().contains("AUTOINCREMENT");
        let without_rowid_pk = if crate::sqlite::is_without_rowid(&full_sql) {
            let pk = crate::sqlite::without_rowid_pk_indices(&full_sql, &columns);
            if pk.is_empty() {
                return Err(format!(
                    "sqlite write: WITHOUT ROWID table `{name}` requires a PRIMARY KEY"
                ));
            }
            Some(pk)
        } else {
            None
        };
        schema.tables.push(TableDump {
            name: name.clone(),
            sql: full_sql,
            columns,
            ipk,
            autoincrement,
            without_rowid_pk,
            defaults,
            not_null,
            rows: Vec::new(),
        });
        for (ix_name, cols) in autos {
            schema.indexes.push(IndexDef {
                table: name.clone(),
                name: ix_name,
                sql: String::new(),
                columns: cols,
                unique: true,
                auto: true,
                rootpage: 0,
            });
        }
        Ok(0)
    } else if p.eat_kw("drop") {
        if p.eat_kw("index") {
            let _ = p.eat_kw("if") && {
                let _ = p.expect_kw("exists");
                true
            };
            let name = p.ident()?;
            if schema.indexes.iter().any(|ix| ix.auto && ix.name.eq_ignore_ascii_case(&name)) {
                return Err(format!(
                    "sqlite write: index `{name}` belongs to a UNIQUE or PRIMARY KEY constraint and cannot be dropped"
                ));
            }
            let before = schema.indexes.len();
            schema.indexes.retain(|ix| !ix.name.eq_ignore_ascii_case(&name));
            return Ok((before - schema.indexes.len()) as u64);
        }
        p.expect_kw("table")?;
        let _ = p.eat_kw("if") && {
            let _ = p.expect_kw("exists");
            true
        };
        let name = p.ident()?;
        let before = schema.tables.len();
        schema.tables.retain(|t| !t.name.eq_ignore_ascii_case(&name));
        // ao largar a tabela, larga também os seus índices e a entrada de sqlite_sequence.
        schema.indexes.retain(|ix| !ix.table.eq_ignore_ascii_case(&name));
        schema.sequences.retain(|(n, _)| !n.eq_ignore_ascii_case(&name));
        Ok((before - schema.tables.len()) as u64)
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
        // AUTOINCREMENT: o próximo rowid é max(maior_rowid_atual, seq_guardado)+1, e o seq
        // sobe para o maior rowid alguma vez usado (monotónico — nunca reutiliza).
        let autoinc = find_table(&mut schema.tables, &name)?.autoincrement;
        let stored = if autoinc { stored_seq(schema, &name) } else { 0 };
        let mut new_seq = stored;
        let t = find_table(&mut schema.tables, &name)?;
        let ncols = t.columns.len();
        let affs = column_affinities(&t.sql);
        let rows_before = t.rows.len();
        // maior rowid e conjunto de rowids calculados UMA vez por statement (antes cada
        // linha do VALUES fazia dois varrimentos O(n): `max_rowid` e o teste de duplicado).
        // Num lote (`exec_many`) o maior rowid vem da cache do lote.
        let deferred = batch_active();
        let mut cur_max = batch_max(&name).unwrap_or_else(|| max_rowid(t));
        let mut ids: Option<std::collections::HashSet<i64>> = None;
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
                    let mut given = vec![false; ncols];
                    for (cn, v) in cols.iter().zip(vals) {
                        let idx = col_index(t, cn)?;
                        if given[idx] {
                            return Err(format!("sqlite write: column `{cn}` given more than once"));
                        }
                        given[idx] = true;
                        row[idx] = v;
                    }
                    // colunas omitidas recebem o seu DEFAULT (só constantes literais).
                    for (i, g) in given.iter().enumerate() {
                        if *g || Some(i) == t.ipk {
                            continue;
                        }
                        row[i] = match t.defaults.get(i) {
                            None | Some(ColDefault::Null) => Cell::Null,
                            Some(ColDefault::Lit(c)) => c.clone(),
                            Some(ColDefault::Unsupported(d)) => {
                                return Err(format!(
                                    "sqlite write: column `{}` of `{}` has DEFAULT `{d}`, which this writer cannot evaluate; supply a value explicitly",
                                    t.columns[i], t.name
                                ))
                            }
                        };
                    }
                }
            }
            // afinidade de coluna (como o sqlite3 ao guardar): '1' numa coluna INTEGER
            // fica 1, 5 numa coluna TEXT fica '5'. Antes guardava-se o valor tal-e-qual.
            for (c, a) in row.iter_mut().zip(&affs) {
                *c = apply_affinity(std::mem::replace(c, Cell::Null), *a);
            }
            if t.without_rowid_pk.is_some() {
                // WITHOUT ROWID: não há rowid nem alias da ipk — guarda a linha tal-e-qual
                // (os valores da PK vêm do utilizador). A chave `i64` é só sintética: a
                // ordem real é imposta pela PK na serialização. Unicidade validada abaixo.
                cur_max = cur_max.saturating_add(1);
                t.rows.push((cur_max, row));
            } else {
                // determina o rowid (com a regra AUTOINCREMENT quando aplicável).
                let explicit_rowid = match t.ipk {
                    Some(i) => ipk_value(&t.name, &t.columns[i], &row[i])?,
                    None => None,
                };
                let rowid = match explicit_rowid {
                    Some(n) => {
                        // em lote, rowids duplicados são verificados no fim (validate_constraints).
                        let dup = !deferred
                            && !ids.get_or_insert_with(|| t.rows.iter().map(|(r, _)| *r).collect()).insert(n);
                        if dup {
                            return Err(format!(
                                "sqlite write: UNIQUE constraint failed: {}.{}",
                                t.name,
                                t.ipk.map(|i| t.columns[i].as_str()).unwrap_or("rowid")
                            ));
                        }
                        n
                    }
                    None => {
                        let base = if autoinc { cur_max.max(new_seq) } else { cur_max };
                        base.checked_add(1).ok_or_else(|| {
                            format!("sqlite write: cannot allocate a new rowid for `{}` (largest rowid is already i64::MAX)", t.name)
                        })?
                    }
                };
                if autoinc && rowid > new_seq {
                    new_seq = rowid;
                }
                if let Some(i) = t.ipk {
                    row[i] = Cell::Int(rowid); // a coluna ipk reflete o rowid
                }
                cur_max = cur_max.max(rowid);
                if let Some(set) = ids.as_mut() {
                    set.insert(rowid);
                }
                t.rows.push((rowid, row));
            }
            count += 1;
            if matches!(p.peek(), Some(Tok::Punct(','))) {
                p.i += 1;
                continue;
            }
            break;
        }
        if autoinc {
            set_seq(schema, &name, new_seq);
        }
        if deferred {
            // lote: UNIQUE/PK/rowids validados UMA vez no fim (validate_constraints) — por
            // statement seria O(N·n log n) para N linhas sobre n existentes.
            batch_set_max(&name, cur_max);
            return Ok(count);
        }
        // valida UNIQUE (índices) + PK de WITHOUT ROWID; em conflito desfaz as linhas
        // adicionadas e o seq (a escrita é atómica, mas o estado em memória deve ficar limpo
        // para statements seguintes).
        if let Err(e) = check_unique(schema, &name).and_then(|()| check_without_rowid_pk(schema, &name)) {
            if let Ok(t) = find_table(&mut schema.tables, &name) {
                t.rows.truncate(rows_before);
            }
            if autoinc {
                if let Some(s) = schema.sequences.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(&name)) {
                    s.1 = stored;
                }
            }
            return Err(e);
        }
        Ok(count)
    } else if p.eat_kw("delete") {
        p.expect_kw("from")?;
        let name = p.ident()?;
        let wc = parse_where(p)?;
        let t = find_table(&mut schema.tables, &name)?;
        let cols = t.columns.clone();
        let affs = column_affinities(&t.sql);
        // pré-valida as colunas referidas na primeira linha (erro claro sobre coluna).
        let mut err: Option<String> = None;
        let before = t.rows.len();
        t.rows.retain(|(rid, row)| {
            if err.is_some() {
                return true;
            }
            match where_keeps(&wc, *rid, row, &cols, &affs) {
                Ok(keep) => !keep, // apaga quando o filtro casa (keep == true)
                Err(e) => {
                    err = Some(e);
                    true
                }
            }
        });
        if let Some(e) = err {
            return Err(e);
        }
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
        let t = find_table(&mut schema.tables, &name)?;
        let cols = t.columns.clone();
        let affs = column_affinities(&t.sql);
        // pré-resolve índices das colunas a atualizar; o valor recebe a afinidade da
        // coluna (como o sqlite3 ao guardar).
        let mut set_idx = Vec::new();
        for (c, v) in &sets {
            let i = col_index(t, c)?;
            let v = match affs.get(i) {
                Some(a) => apply_affinity(v.clone(), *a),
                None => v.clone(),
            };
            set_idx.push((i, v));
        }
        // WITHOUT ROWID não tem alias da ipk (a `i64` é só sintética) → não sincroniza.
        let ipk = if t.without_rowid_pk.is_some() { None } else { t.ipk };
        let mut count = 0;
        for (rid, row) in t.rows.iter_mut() {
            if where_keeps(&wc, *rid, row, &cols, &affs)? {
                for (i, v) in &set_idx {
                    row[*i] = v.clone();
                }
                if let Some(ip) = ipk {
                    // atualizar a coluna ipk muda o rowid; um valor não-inteiro é erro
                    // (o SQLite dá "datatype mismatch") — nunca se perde em silêncio.
                    match ipk_value(&name, &cols[ip], &row[ip])? {
                        Some(n) => {
                            row[ip] = Cell::Int(n);
                            *rid = n;
                        }
                        None => {
                            return Err(format!("sqlite write: NOT NULL constraint failed: {name}.{} (rowid alias)", cols[ip]))
                        }
                    }
                }
                count += 1;
            }
        }
        check_unique(schema, &name)?;
        check_without_rowid_pk(schema, &name)?;
        Ok(count)
    } else {
        Err(format!("sqlite write: unsupported statement (starts with {:?})", p.peek()))
    }
}

/// `CREATE [UNIQUE] INDEX [IF NOT EXISTS] name ON table (col, …)`. Regista a definição;
/// a B-tree é construída na serialização. Aplica UNIQUE imediatamente aos dados atuais.
fn create_index(schema: &mut SchemaDump, p: &mut P, unique: bool) -> Result<u64, String> {
    p.expect_kw("index")?;
    let if_not_exists = p.eat_kw("if") && {
        p.expect_kw("not")?;
        p.expect_kw("exists")?;
        true
    };
    let name = p.ident()?;
    if schema.indexes.iter().any(|ix| ix.name.eq_ignore_ascii_case(&name)) {
        if if_not_exists {
            skip_to_semicolon(p);
            return Ok(0);
        }
        return Err(format!("sqlite write: index `{name}` already exists"));
    }
    p.expect_kw("on")?;
    let table = p.ident()?;
    p.expect_punct('(')?;
    let mut columns = Vec::new();
    loop {
        columns.push(p.ident()?);
        // ignora ASC/DESC/COLLATE x por coluna.
        // ASC é o default; DESC/COLLATE mudariam a ordem do índice, que este writer não
        // reproduz → recusa explícita (nunca um índice com a ordem errada).
        let _ = p.eat_kw("asc");
        if p.eat_kw("desc") || p.eat_kw("collate") {
            return Err(format!("sqlite write: DESC/COLLATE in index `{name}` is not supported"));
        }
        match p.peek() {
            Some(Tok::Punct(',')) => {
                p.i += 1;
                continue;
            }
            Some(Tok::Punct(')')) => {
                p.i += 1;
                break;
            }
            other => return Err(format!("sqlite write: malformed index column list (near {other:?})")),
        }
    }
    // valida tabela/colunas.
    let t = schema
        .tables
        .iter()
        .find(|t| t.name.eq_ignore_ascii_case(&table))
        .ok_or_else(|| format!("sqlite write: no such table `{table}` for index `{name}`"))?;
    for c in &columns {
        if !t.columns.iter().any(|tc| tc.eq_ignore_ascii_case(c)) {
            return Err(format!("sqlite write: table `{table}` has no column `{c}` (index `{name}`)"));
        }
    }
    if t.without_rowid_pk.is_some() {
        return Err(format!("sqlite write: indexes on WITHOUT ROWID table `{table}` are not supported"));
    }
    if matches!(p.peek(), Some(Tok::Word(w)) if w.eq_ignore_ascii_case("where")) {
        return Err(format!("sqlite write: partial index `{name}` (WHERE …) is not supported"));
    }
    // reconstrói o SQL canónico (guardado em sqlite_master).
    let cols_sql = columns.join(", ");
    let sql = if unique {
        format!("CREATE UNIQUE INDEX {name} ON {table} ({cols_sql})")
    } else {
        format!("CREATE INDEX {name} ON {table} ({cols_sql})")
    };
    schema.indexes.push(IndexDef { name, table: table.clone(), sql, columns, unique, auto: false, rootpage: 0 });
    // aplica UNIQUE aos dados existentes já.
    check_unique(schema, &table)?;
    Ok(0)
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
            Tok::Op(op) => op.as_sql().to_string(),
            Tok::Op2(o) => match o {
                Op2::Add => "+",
                Op2::Sub => "-",
                Op2::Div => "/",
                Op2::Mod => "%",
                Op2::Concat => "||",
            }
            .to_string(),
            Tok::Param => "?".to_string(),
            // um valor ligado (bind) renderiza como o seu literal SQL equivalente.
            Tok::Lit(c) => match c {
                Cell::Null => "NULL".to_string(),
                Cell::Int(n) => n.to_string(),
                Cell::Float(f) => f.to_string(),
                Cell::Text(s) => format!("'{}'", s.replace('\'', "''")),
                Cell::Blob(b) => format!("x'{}'", b.iter().map(|x| format!("{x:02x}")).collect::<String>()),
            },
        };
        if i > 0 && !matches!(t, Tok::Punct(')') | Tok::Punct(',')) && !matches!(toks[i - 1], Tok::Punct('(')) {
            s.push(' ');
        }
        s.push_str(&piece);
    }
    s
}

// ── SELECT (consulta em memória) ─────────────────────────────────────────────

/// Funções de agregação suportadas.
#[derive(Debug, Clone, Copy, PartialEq)]
enum AggFn {
    Count, // COUNT(*) ou COUNT(col)
    Sum,
    Avg,
    Min,
    Max,
    Total,
}

/// Um item da lista de projeção do SELECT.
#[derive(Debug, Clone)]
enum SelItem {
    /// `*` (todas as colunas de todas as tabelas, na ordem do FROM/JOIN).
    Star,
    /// `alias.*` (todas as colunas de uma tabela/alias).
    QualStar(String),
    /// Uma expressão de valor (coluna, aritmética, `||`, agregação, subconsulta escalar),
    /// com alias de saída opcional (`AS`).
    Expr { expr: ValExpr, out: Option<String> },
}

/// Uma fonte de tabela no FROM/JOIN: ou uma tabela real, ou uma subconsulta `(SELECT…) AS s`.
#[derive(Debug, Clone)]
struct Source {
    /// Nome da tabela real (`""` quando a fonte é uma subconsulta).
    table: String,
    /// Alias da fonte (= nome da tabela se não houver `AS`/alias; obrigatório p/ subconsulta).
    alias: String,
    /// Subconsulta `FROM (SELECT …)` (quando presente, `table` é vazio).
    subquery: Option<Box<SelectStmt>>,
}

/// Tipo de junção: interna (descarta não-correspondências) ou esquerda (preenche NULL).
#[derive(Debug, Clone, Copy, PartialEq)]
enum JoinKind {
    Inner,
    Left,
}

/// Um JOIN: a tabela junta + a condição `ON a.x = b.y` (apenas igualdade de colunas em v1).
#[derive(Debug, Clone)]
struct Join {
    kind: JoinKind,
    src: Source,
    /// `(esquerda, direita)` da condição `ON left = right` (refs de coluna qualificadas/não).
    on: Option<(String, String)>,
}

/// Um `SELECT [DISTINCT] ... FROM ... [JOIN ...] [WHERE] [GROUP BY] [HAVING] [ORDER BY]
/// [LIMIT n [OFFSET m]]`.
#[derive(Debug, Clone)]
struct SelectStmt {
    distinct: bool,
    items: Vec<SelItem>,
    from: Source,
    joins: Vec<Join>,
    where_clause: Option<Expr>,
    group_by: Vec<ValExpr>,
    having: Option<Expr>,
    order_by: Vec<(ValExpr, bool)>, // (expressão, descendente?)
    limit: Option<i64>,
    offset: i64,
}

/// Lê uma referência de coluna possivelmente qualificada `alias.col` (ou `col`).
fn parse_colref(p: &mut P) -> Result<String, String> {
    let first = p.ident()?;
    if matches!(p.peek(), Some(Tok::Punct('.'))) {
        p.i += 1;
        // `alias.*` é tratado pelo chamador; aqui só `alias.col`.
        let second = p.ident()?;
        Ok(format!("{first}.{second}"))
    } else {
        Ok(first)
    }
}

/// Tenta parsear `FN ( ... )` como agregação → `ValExpr::Agg`. `None` (sem consumir) se o
/// `Word` atual não for uma função de agregação seguida de `(`. O argumento pode ser uma
/// expressão de valor inteira (`SUM(a*b)`), não apenas uma coluna.
fn try_parse_agg(p: &mut P) -> Result<Option<ValExpr>, String> {
    let func = match p.peek() {
        Some(Tok::Word(w)) => match w.to_ascii_uppercase().as_str() {
            "COUNT" => AggFn::Count,
            "SUM" => AggFn::Sum,
            "AVG" => AggFn::Avg,
            "MIN" => AggFn::Min,
            "MAX" => AggFn::Max,
            "TOTAL" => AggFn::Total,
            _ => return Ok(None),
        },
        _ => return Ok(None),
    };
    // só é agregação se vier `(` logo a seguir.
    if !matches!(p.t.get(p.i + 1), Some(Tok::Punct('('))) {
        return Ok(None);
    }
    p.i += 2; // consome FN e (
    if matches!(p.peek(), Some(Tok::Punct('*'))) {
        p.i += 1;
        p.expect_punct(')')?;
        return Ok(Some(ValExpr::Agg { func, arg: None, star: true }));
    }
    let arg = parse_valexpr(p)?;
    p.expect_punct(')')?;
    Ok(Some(ValExpr::Agg { func, arg: Some(Box::new(arg)), star: false }))
}

/// `AS out` ou um identificador-alias implícito (sem `AS`). `None` se não houver alias.
fn parse_out_alias(p: &mut P) -> Option<String> {
    if p.eat_kw("as") {
        return p.ident().ok();
    }
    // alias implícito: um Word que não seja palavra-chave de continuação.
    if let Some(Tok::Word(w)) = p.peek() {
        let kw = w.to_ascii_uppercase();
        if !matches!(
            kw.as_str(),
            "FROM" | "WHERE" | "GROUP" | "ORDER" | "HAVING" | "LIMIT" | "OFFSET" | "JOIN" | "INNER"
                | "LEFT" | "RIGHT" | "FULL" | "OUTER" | "CROSS" | "ON" | "AND" | "OR" | "IS" | "LIKE" | "IN"
        ) {
            return p.ident().ok();
        }
    }
    None
}

/// Lê uma fonte de tabela: `nome [AS alias | alias]` ou subconsulta `(SELECT…) [AS] alias`.
fn parse_source(p: &mut P) -> Result<Source, String> {
    // subconsulta no FROM: `( SELECT ... ) [AS] alias`.
    if matches!(p.peek(), Some(Tok::Punct('(')))
        && matches!(p.t.get(p.i + 1), Some(Tok::Word(w)) if w.eq_ignore_ascii_case("select"))
    {
        let sub = parse_paren_select(p)?;
        let _ = p.eat_kw("as");
        let alias = p
            .ident()
            .map_err(|_| "sqlite query: subquery in FROM requires an alias".to_string())?;
        return Ok(Source { table: String::new(), alias, subquery: Some(Box::new(sub)) });
    }
    let table = p.ident()?;
    let mut alias = table.clone();
    if p.eat_kw("as") {
        alias = p.ident()?;
    } else if let Some(Tok::Word(w)) = p.peek() {
        let kw = w.to_ascii_uppercase();
        if !matches!(
            kw.as_str(),
            "WHERE" | "GROUP" | "ORDER" | "HAVING" | "LIMIT" | "OFFSET" | "JOIN" | "INNER" | "LEFT"
                | "RIGHT" | "FULL" | "OUTER" | "CROSS" | "ON"
        ) {
            alias = p.ident()?;
        }
    }
    Ok(Source { table, alias, subquery: None })
}

/// Parseia um único `SELECT` a partir de uma string (tokeniza e exige consumir tudo).
fn parse_select(sql: &str, params: &[Cell]) -> Result<SelectStmt, String> {
    let mut toks = tokenize(sql)?;
    bind_params(&mut toks, params)?;
    let mut p = P { t: toks, i: 0 };
    let stmt = parse_select_from(&mut p)?;
    if matches!(p.peek(), Some(Tok::Punct(';'))) {
        p.i += 1;
    }
    if p.peek().is_some() {
        return Err(format!("sqlite query: unexpected trailing tokens in SELECT (near {:?})", p.peek()));
    }
    Ok(stmt)
}

/// Parseia um `SELECT` a partir de um cursor de tokens (não exige fim; usado por subconsultas).
fn parse_select_from(p: &mut P) -> Result<SelectStmt, String> {
    if !p.eat_kw("select") {
        return Err("sqlite query: only SELECT statements are supported here".to_string());
    }
    let mut distinct = false;
    if p.eat_kw("distinct") {
        distinct = true;
    } else {
        let _ = p.eat_kw("all"); // `SELECT ALL` = sem DISTINCT.
    }
    // lista de projeção.
    let mut items = Vec::new();
    loop {
        if matches!(p.peek(), Some(Tok::Punct('*'))) {
            p.i += 1;
            items.push(SelItem::Star);
        } else if matches!(p.peek(), Some(Tok::Word(_)))
            && matches!(p.t.get(p.i + 1), Some(Tok::Punct('.')))
            && matches!(p.t.get(p.i + 2), Some(Tok::Punct('*')))
        {
            // `alias.*`
            let first = p.ident()?;
            p.i += 2; // consome `.` e `*`
            items.push(SelItem::QualStar(first));
        } else {
            let expr = parse_valexpr(p)?;
            let out = parse_out_alias(p);
            items.push(SelItem::Expr { expr, out });
        }
        if matches!(p.peek(), Some(Tok::Punct(','))) {
            p.i += 1;
            continue;
        }
        break;
    }
    p.expect_kw("from")?;
    let from = parse_source(p)?;
    // JOINs (INNER/LEFT [OUTER] JOIN ... ON ...; `,`-style cross join; CROSS JOIN).
    let mut joins = Vec::new();
    loop {
        if matches!(p.peek(), Some(Tok::Punct(','))) {
            p.i += 1;
            let src = parse_source(p)?;
            joins.push(Join { kind: JoinKind::Inner, src, on: None });
            continue;
        }
        // [INNER | LEFT [OUTER] | RIGHT [OUTER] | FULL [OUTER] | CROSS] JOIN src [ON l = r]
        let save = p.i;
        let mut kind = JoinKind::Inner;
        let mut emulate_right = false;
        let mut emulate_full = false;
        if p.eat_kw("inner") {
            // INNER JOIN
        } else if p.eat_kw("cross") {
            // CROSS JOIN
        } else if p.eat_kw("left") {
            let _ = p.eat_kw("outer");
            kind = JoinKind::Left;
        } else if p.eat_kw("right") {
            let _ = p.eat_kw("outer");
            emulate_right = true;
        } else if p.eat_kw("full") {
            let _ = p.eat_kw("outer");
            emulate_full = true;
        }
        if !p.eat_kw("join") {
            p.i = save;
            break;
        }
        if emulate_right || emulate_full {
            return Err(
                "sqlite query: RIGHT/FULL JOIN are not supported yet (use LEFT JOIN)".to_string(),
            );
        }
        let src = parse_source(p)?;
        let on = if p.eat_kw("on") {
            let l = parse_colref(p)?;
            match peek_cmp(p) {
                Some(CmpOp::Eq) => p.i += 1,
                _ => return Err("sqlite query: JOIN ON supports only `a.x = b.y` equality in v1".to_string()),
            }
            let r = parse_colref(p)?;
            Some((l, r))
        } else {
            if kind == JoinKind::Left {
                return Err("sqlite query: LEFT JOIN requires an ON clause".to_string());
            }
            None
        };
        joins.push(Join { kind, src, on });
    }
    let where_clause = parse_where(p)?;
    // GROUP BY expr[, expr...]
    let mut group_by = Vec::new();
    if p.eat_kw("group") {
        p.expect_kw("by")?;
        loop {
            group_by.push(parse_valexpr(p)?);
            if matches!(p.peek(), Some(Tok::Punct(','))) {
                p.i += 1;
                continue;
            }
            break;
        }
    }
    // HAVING <expr> (reusa o motor de WHERE).
    let having = if p.eat_kw("having") { Some(parse_or(p)?) } else { None };
    // ORDER BY expr [ASC|DESC] [, expr [ASC|DESC]]...
    let mut order_by = Vec::new();
    if p.eat_kw("order") {
        p.expect_kw("by")?;
        loop {
            let e = parse_valexpr(p)?;
            let desc = if p.eat_kw("desc") {
                true
            } else {
                let _ = p.eat_kw("asc");
                false
            };
            order_by.push((e, desc));
            if matches!(p.peek(), Some(Tok::Punct(','))) {
                p.i += 1;
                continue;
            }
            break;
        }
    }
    // LIMIT n [OFFSET m] | LIMIT m, n (sintaxe MySQL aceite pelo SQLite).
    let mut limit = None;
    let mut offset = 0i64;
    if p.eat_kw("limit") {
        let first = match p.value()? {
            Cell::Int(n) => n,
            _ => return Err("sqlite query: LIMIT expects an integer".to_string()),
        };
        if matches!(p.peek(), Some(Tok::Punct(','))) {
            // `LIMIT m, n` → offset = m, limit = n.
            p.i += 1;
            let n = match p.value()? {
                Cell::Int(n) => n,
                _ => return Err("sqlite query: LIMIT expects an integer".to_string()),
            };
            offset = first.max(0);
            limit = Some(n);
        } else {
            limit = Some(first);
            if p.eat_kw("offset") {
                offset = match p.value()? {
                    Cell::Int(n) => n.max(0),
                    _ => return Err("sqlite query: OFFSET expects an integer".to_string()),
                };
            }
        }
    }
    Ok(SelectStmt { distinct, items, from, joins, where_clause, group_by, having, order_by, limit, offset })
}

/// Ordenação total e estável para o ORDER BY (NULLs primeiro, depois números, depois
/// texto, depois blobs — a ordem do SQLite para a collation por omissão).
fn order_key(c: &Cell) -> (u8, f64, &str, &[u8]) {
    match c {
        Cell::Null => (0, 0.0, "", &[]),
        Cell::Int(n) => (1, *n as f64, "", &[]),
        Cell::Float(f) => (1, *f, "", &[]),
        Cell::Text(s) => (2, 0.0, s.as_str(), &[]),
        Cell::Blob(b) => (3, 0.0, "", b.as_slice()),
    }
}

fn cmp_for_order(a: &Cell, b: &Cell) -> std::cmp::Ordering {
    let (ka, na, ta, ba) = order_key(a);
    let (kb, nb, tb, bb) = order_key(b);
    ka.cmp(&kb)
        .then_with(|| na.partial_cmp(&nb).unwrap_or(std::cmp::Ordering::Equal))
        .then_with(|| ta.cmp(tb))
        .then_with(|| ba.cmp(bb))
}

/// Descritor de uma coluna na linha (potencialmente juntada): `(alias_da_tabela, nome)`.
#[derive(Clone)]
struct JoinCol {
    alias: String,
    name: String,
    /// afinidade da coluna de origem (`None` para colunas de subconsultas).
    aff: Option<Affinity>,
}

/// Resolve uma referência de coluna (`alias.col` ou `col`) num índice na linha juntada.
/// Erro claro se não existir ou se um nome não-qualificado for ambíguo (em ≥2 tabelas).
fn resolve_col(cols: &[JoinCol], reference: &str) -> Result<usize, String> {
    if let Some((a, c)) = reference.split_once('.') {
        for (i, jc) in cols.iter().enumerate() {
            if jc.alias.eq_ignore_ascii_case(a) && jc.name.eq_ignore_ascii_case(c) {
                return Ok(i);
            }
        }
        return Err(format!("sqlite query: no such column `{reference}`"));
    }
    let mut found = None;
    for (i, jc) in cols.iter().enumerate() {
        if jc.name.eq_ignore_ascii_case(reference) {
            if found.is_some() {
                return Err(format!("sqlite query: ambiguous column name `{reference}`"));
            }
            found = Some(i);
        }
    }
    found.ok_or_else(|| format!("sqlite query: no such column `{reference}`"))
}

/// Constrói uma closure de resolução de coluna para uma linha juntada (suporta `alias.col`,
/// `col` e a pseudo-coluna `rowid` quando há uma única fonte sem qualificação ambígua).
fn join_lookup<'a>(row: &'a [Cell], cols: &'a [JoinCol]) -> impl Fn(&str) -> Result<Cell, String> + 'a {
    move |name: &str| {
        let idx = resolve_col(cols, name)?;
        Ok(row.get(idx).cloned().unwrap_or(Cell::Null))
    }
}

/// Afinidade de uma referência de coluna numa linha juntada (`None` se não resolver).
fn join_aff(cols: &[JoinCol]) -> impl Fn(&str) -> Option<Affinity> + '_ {
    move |name: &str| resolve_col(cols, name).ok().and_then(|i| cols[i].aff)
}

/// Avalia uma expressão booleana (WHERE) sobre uma linha juntada, com a BD aberta disponível
/// para subconsultas.
fn eval_join(expr: &Expr, row: &[Cell], cols: &[JoinCol], db: &Db) -> Result<Tri, String> {
    let lookup = join_lookup(row, cols);
    let aff = join_aff(cols);
    let ctx = EvalCtx { lookup: &lookup, db: Some(db), aff: &aff };
    eval_expr(expr, &ctx)
}

/// Acumulador de uma agregação sobre um grupo de linhas.
/// Estado de uma agregação. A soma segue o `sumStep` do SQLite: acumulador **i64
/// verificado** enquanto só houver inteiros (`approx == false`); ao primeiro valor não
/// inteiro passa a f64 com soma compensada Kahan-Babuska-Neumaier. Um overflow do
/// acumulador inteiro fica registado (`ovrfl`) e `SUM` devolve o erro "integer overflow"
/// (como o sqlite3) — antes somava em f64 e devolvia 9223372036854775808.0 em silêncio.
struct AggState {
    count: i64, // nº de valores não-NULL (ou nº de linhas para COUNT(*))
    isum: i64,
    approx: bool,
    ovrfl: bool,
    rsum: f64,
    rerr: f64,
    min: Option<Cell>,
    max: Option<Cell>,
}
impl AggState {
    fn new() -> Self {
        AggState { count: 0, isum: 0, approx: false, ovrfl: false, rsum: 0.0, rerr: 0.0, min: None, max: None }
    }
    /// Passo Kahan-Babuska-Neumaier (o mesmo algoritmo do SQLite ≥ 3.43).
    fn kbn(&mut self, x: f64) {
        let t = self.rsum + x;
        if self.rsum.abs() >= x.abs() {
            self.rerr += (self.rsum - t) + x;
        } else {
            self.rerr += (x - t) + self.rsum;
        }
        self.rsum = t;
    }
    /// Soma em f64 (para TOTAL/AVG e SUM aproximado).
    fn fsum(&self) -> f64 {
        if self.approx {
            self.rsum + self.rerr
        } else {
            self.isum as f64
        }
    }
    fn push(&mut self, v: &Cell) {
        if matches!(v, Cell::Null) {
            return;
        }
        self.count += 1;
        match v {
            Cell::Int(n) if !self.approx => match self.isum.checked_add(*n) {
                Some(s) => self.isum = s,
                None => {
                    self.ovrfl = true;
                    self.approx = true;
                    self.rsum = self.isum as f64;
                    self.rerr = 0.0;
                    self.kbn(*n as f64);
                }
            },
            Cell::Int(n) => self.kbn(*n as f64),
            other => {
                if !self.approx {
                    self.approx = true;
                    self.rsum = self.isum as f64;
                    self.rerr = 0.0;
                }
                // REAL/TEXT/BLOB: `sqlite3_value_double` (texto → prefixo numérico, senão 0).
                let x = match other {
                    Cell::Float(f) => *f,
                    Cell::Text(t) => text_prefix_f64(t),
                    Cell::Blob(b) => text_prefix_f64(&String::from_utf8_lossy(b)),
                    _ => 0.0,
                };
                self.kbn(x);
            }
        }
        self.min = Some(match self.min.take() {
            None => v.clone(),
            Some(cur) => if cmp_for_order(v, &cur) == std::cmp::Ordering::Less { v.clone() } else { cur },
        });
        self.max = Some(match self.max.take() {
            None => v.clone(),
            Some(cur) => if cmp_for_order(v, &cur) == std::cmp::Ordering::Greater { v.clone() } else { cur },
        });
    }
}

/// Conversão texto→real do SQLite (`sqlite3AtoF` em modo prefixo): espaços iniciais,
/// sinal, dígitos, `.`, expoente; o maior prefixo válido, `0.0` se não houver nenhum.
fn text_prefix_f64(s: &str) -> f64 {
    let t = s.trim_start_matches([' ', '\t', '\n', '\r', '\u{b}', '\u{c}']);
    let b = t.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let ds = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let mut nd = i - ds;
    if i < b.len() && b[i] == b'.' {
        let f0 = i + 1;
        let mut j = f0;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        nd += j - f0;
        if nd > 0 {
            i = j;
        }
    }
    if nd == 0 {
        return 0.0;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        let e0 = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > e0 {
            i = j;
        }
    }
    t[..i].parse::<f64>().unwrap_or(0.0)
}

/// Executa um `SELECT` contra o ficheiro SQLite em `path`, **em memória**: lê as tabelas via
/// o leitor, junta (nested-loop), filtra pelo WHERE, agrupa (GROUP BY/agregações), filtra por
/// HAVING, ordena (ORDER BY multi-coluna) e aplica LIMIT. Devolve `(colunas_de_saída, linhas)`.
/// Executa um `SELECT` contra o ficheiro SQLite em `path`, **em memória**. Abre a BD e
/// delega em `query_db`. Devolve `(colunas_de_saída, linhas)`.
pub fn query(path: &str, sql: &str) -> Result<(Vec<String>, Vec<Vec<Cell>>), String> {
    query_params(path, sql, &[])
}

/// Como `query`, mas liga `params` aos placeholders `?` do SQL **ao nível do token** (cada
/// `?` vira um `Cell` tipado, nunca re-parseado como SQL → à prova de injeção). O nº de `?`
/// tem de bater com `params.len()`.
pub fn query_params(path: &str, sql: &str, params: &[Cell]) -> Result<(Vec<String>, Vec<Vec<Cell>>), String> {
    let stmt = parse_select(sql, params)?;
    // Um `-wal` não-vazio tem commits que o ficheiro principal ainda não contém: ler só o
    // ficheiro principal devolveria dados desatualizados em silêncio → erro.
    if let Ok(m) = std::fs::metadata(format!("{path}-wal")) {
        if m.len() > 0 {
            return Err(format!(
                "sqlite query: '{path}-wal' is not empty — the database has WAL commits this reader cannot see; checkpoint it first"
            ));
        }
    }
    let bytes = std::fs::read(path).map_err(|e| format!("sqlite query: could not read '{path}': {e}"))?;
    let db = Db::open(bytes)?;
    query_db(&db, &stmt)
}

/// Executa um `SELECT` (já parseado) contra uma BD aberta. Recursivo: subconsultas no FROM /
/// escalares / IN / EXISTS reentram aqui com a mesma `db`. Faz junção (nested-loop, com LEFT
/// JOIN a preencher NULL), filtra (WHERE), agrupa (GROUP BY/agregados), filtra (HAVING),
/// projeta (expressões), ordena (ORDER BY), aplica DISTINCT e LIMIT/OFFSET.
fn query_db(db: &Db, stmt: &SelectStmt) -> Result<(Vec<String>, Vec<Vec<Cell>>), String> {
    // 1) carrega a 1.ª fonte (tabela ou subconsulta) → linhas + colunas (com alias).
    let (mut joined, mut cols) = load_source(db, &stmt.from)?;

    // 2) junta as fontes seguintes (nested-loop). INNER descarta não-correspondências; LEFT
    //    preenche as colunas do lado direito com NULL quando nenhuma linha casa.
    for j in &stmt.joins {
        let (right_rows, right_cols) = load_source(db, &j.src)?;
        let on_idx = match &j.on {
            None => None,
            Some((l, r)) => Some(resolve_on_pair(&cols, &right_cols, l, r)?),
        };
        let nright = right_cols.len();
        let mut next: Vec<Vec<Cell>> = Vec::new();
        for lrow in &joined {
            let mut matched = false;
            for rrow in &right_rows {
                let keep = match on_idx {
                    None => true, // cross join
                    Some((li, ri)) => {
                        let aff = compare_affinity(cols.get(li).and_then(|c| c.aff), right_cols.get(ri).and_then(|c| c.aff));
                        let a = cmp_affinity(lrow.get(li).cloned().unwrap_or(Cell::Null), aff);
                        let b = cmp_affinity(rrow.get(ri).cloned().unwrap_or(Cell::Null), aff);
                        cmp_cells(&a, &b) == Some(std::cmp::Ordering::Equal)
                    }
                };
                if keep {
                    let mut row = lrow.clone();
                    row.extend(rrow.iter().cloned());
                    next.push(row);
                    matched = true;
                }
            }
            // LEFT JOIN sem correspondência → linha esquerda + NULLs no lado direito.
            if !matched && j.kind == JoinKind::Left {
                let mut row = lrow.clone();
                row.extend(std::iter::repeat_n(Cell::Null, nright));
                next.push(row);
            }
        }
        joined = next;
        cols.extend(right_cols);
    }

    // 3) WHERE.
    let mut kept: Vec<Vec<Cell>> = Vec::new();
    for row in joined {
        let pass = match &stmt.where_clause {
            None => true,
            Some(e) => eval_join(e, &row, &cols, db)? == Tri::True,
        };
        if pass {
            kept.push(row);
        }
    }

    // 4) agregação/GROUP BY vs projeção simples.
    let has_agg = stmt.items.iter().any(|it| matches!(it, SelItem::Expr { expr, .. } if expr_has_agg(expr)))
        || stmt.having.as_ref().map(having_has_agg).unwrap_or(false);
    let (out_names, mut out_rows) = if has_agg || !stmt.group_by.is_empty() {
        finish_grouped(stmt, &cols, kept, db)?
    } else {
        finish_simple(stmt, &cols, kept, db)?
    };

    // 5) DISTINCT (após projeção; igualdade/tipo à maneira do SQLite).
    if stmt.distinct {
        dedup_rows(&mut out_rows);
    }

    // 6) OFFSET / LIMIT (após ORDER BY, que já foi aplicado dentro de finish_*).
    apply_limit_offset(&mut out_rows, stmt.limit, stmt.offset);
    Ok((out_names, out_rows))
}

/// Colunas (com afinidade) de uma fonte, SEM carregar as linhas.
fn source_cols(db: &Db, s: &Source) -> Result<Vec<JoinCol>, String> {
    if let Some(sub) = &s.subquery {
        let names = select_names_only(db, sub)?;
        let affs = select_affinities(db, sub)?;
        Ok(names
            .into_iter()
            .enumerate()
            .map(|(i, c)| JoinCol { alias: s.alias.clone(), name: c, aff: affs.get(i).copied().flatten() })
            .collect())
    } else {
        let names = db.columns(&s.table)?;
        let affs = db.affinities(&s.table)?;
        Ok(names
            .iter()
            .enumerate()
            .map(|(i, c)| JoinCol { alias: s.alias.clone(), name: c.clone(), aff: affs.get(i).copied() })
            .collect())
    }
}

/// Nº/nomes das colunas de saída de um SELECT (só para alinhar as afinidades).
fn select_names_only(db: &Db, stmt: &SelectStmt) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut all = source_cols(db, &stmt.from)?;
    for j in &stmt.joins {
        all.extend(source_cols(db, &j.src)?);
    }
    for it in &stmt.items {
        match it {
            SelItem::Star => out.extend(all.iter().map(|c| c.name.clone())),
            SelItem::QualStar(a) => out.extend(all.iter().filter(|c| c.alias.eq_ignore_ascii_case(a)).map(|c| c.name.clone())),
            SelItem::Expr { expr, out: o } => out.push(o.clone().unwrap_or_else(|| item_default_name(expr))),
        }
    }
    Ok(out)
}

/// Afinidade de cada coluna de saída de um SELECT: `*`/`a.*` e referências simples a
/// colunas herdam a da coluna de origem; outras expressões não têm afinidade.
fn select_affinities(db: &Db, stmt: &SelectStmt) -> Result<Vec<Option<Affinity>>, String> {
    let mut all = source_cols(db, &stmt.from)?;
    for j in &stmt.joins {
        all.extend(source_cols(db, &j.src)?);
    }
    let mut out = Vec::new();
    for it in &stmt.items {
        match it {
            SelItem::Star => out.extend(all.iter().map(|c| c.aff)),
            SelItem::QualStar(a) => out.extend(all.iter().filter(|c| c.alias.eq_ignore_ascii_case(a)).map(|c| c.aff)),
            SelItem::Expr { expr: ValExpr::Col(name), .. } => out.push(resolve_col(&all, name).ok().and_then(|i| all[i].aff)),
            SelItem::Expr { .. } => out.push(None),
        }
    }
    Ok(out)
}

/// Carrega uma fonte (tabela real ou subconsulta `(SELECT…) AS s`) → (linhas, colunas com alias).
fn load_source(db: &Db, s: &Source) -> Result<(Vec<Vec<Cell>>, Vec<JoinCol>), String> {
    if let Some(sub) = &s.subquery {
        let (sub_cols, sub_rows) = query_db(db, sub)?;
        // afinidade das colunas da subconsulta = a da expressão projetada (uma coluna
        // simples herda a da tabela de origem), como no SQLite.
        let affs = select_affinities(db, sub)?;
        let cols: Vec<JoinCol> = sub_cols
            .iter()
            .enumerate()
            .map(|(i, c)| JoinCol { alias: s.alias.clone(), name: c.clone(), aff: affs.get(i).copied().flatten() })
            .collect();
        Ok((sub_rows, cols))
    } else {
        let names = db.columns(&s.table)?;
        let rows = db.rows(&s.table)?;
        let affs = db.affinities(&s.table)?;
        let cols: Vec<JoinCol> = names
            .iter()
            .enumerate()
            .map(|(i, c)| JoinCol { alias: s.alias.clone(), name: c.clone(), aff: affs.get(i).copied() })
            .collect();
        Ok((rows, cols))
    }
}

/// Aplica OFFSET (salta `m` linhas) e depois LIMIT (`n` linhas, `n < 0` = sem limite).
fn apply_limit_offset(rows: &mut Vec<Vec<Cell>>, limit: Option<i64>, offset: i64) {
    let off = offset.max(0) as usize;
    if off > 0 {
        if off >= rows.len() {
            rows.clear();
        } else {
            rows.drain(0..off);
        }
    }
    if let Some(n) = limit {
        if n < 0 {
            return; // LIMIT negativo = sem limite (semântica do SQLite)
        }
        rows.truncate(n as usize);
    }
}

/// Remove linhas duplicadas preservando a 1.ª ocorrência (igualdade da collation BINARY).
fn dedup_rows(rows: &mut Vec<Vec<Cell>>) {
    let mut seen: Vec<Vec<Cell>> = Vec::new();
    rows.retain(|r| {
        if seen.iter().any(|s| keys_equal(s, r)) {
            false
        } else {
            seen.push(r.clone());
            true
        }
    });
}

/// Resolve `alias.col`/`col` para o lado certo de um JOIN ON (esquerda acumulada vs direita).
fn resolve_on_pair(left: &[JoinCol], right: &[JoinCol], a: &str, b: &str) -> Result<(usize, usize), String> {
    if let (Ok(li), Ok(ri)) = (resolve_col(left, a), resolve_col(right, b)) {
        return Ok((li, ri));
    }
    if let (Ok(ri), Ok(li)) = (resolve_col(right, a), resolve_col(left, b)) {
        return Ok((li, ri));
    }
    Err(format!("sqlite query: JOIN ON columns `{a}` / `{b}` do not resolve to the two joined tables"))
}

/// Nome de saída por omissão de uma coluna (sem o prefixo `alias.`, como o SQLite).
fn display_name(reference: &str) -> String {
    match reference.split_once('.') {
        Some((_, c)) => c.to_string(),
        None => reference.to_string(),
    }
}

/// Nome de saída por omissão de um item de projeção (`SELECT expr`): coluna → nome simples;
/// outra expressão → o seu texto canónico reconstruído (como o SQLite faz aproximadamente).
fn item_default_name(expr: &ValExpr) -> String {
    match expr {
        ValExpr::Col(name) => display_name(name),
        other => valexpr_text(other),
    }
}

/// Texto canónico aproximado de uma expressão de valor (para o nome de coluna por omissão).
fn valexpr_text(e: &ValExpr) -> String {
    match e {
        ValExpr::Lit(c) => match c {
            Cell::Null => "NULL".to_string(),
            Cell::Int(n) => n.to_string(),
            Cell::Float(f) => format_float_sqlite(*f),
            Cell::Text(s) => format!("'{s}'"),
            Cell::Blob(_) => "?".to_string(),
        },
        ValExpr::Col(name) => name.clone(),
        ValExpr::Neg(x) => format!("-{}", valexpr_text(x)),
        ValExpr::Bin(op, l, r) => {
            let o = match op {
                ArithOp::Add => "+",
                ArithOp::Sub => "-",
                ArithOp::Mul => "*",
                ArithOp::Div => "/",
                ArithOp::Mod => "%",
                ArithOp::Concat => "||",
            };
            format!("{}{}{}", valexpr_text(l), o, valexpr_text(r))
        }
        ValExpr::Scalar(_) => "(subquery)".to_string(),
        ValExpr::Agg { func, arg, star } => {
            if *star {
                format!("{}(*)", agg_name(*func))
            } else {
                format!("{}({})", agg_name(*func), arg.as_ref().map(|a| valexpr_text(a)).unwrap_or_default())
            }
        }
    }
}

/// `true` se a expressão contém alguma agregação (em qualquer nível).
fn expr_has_agg(e: &ValExpr) -> bool {
    match e {
        ValExpr::Agg { .. } => true,
        ValExpr::Neg(x) => expr_has_agg(x),
        ValExpr::Bin(_, l, r) => expr_has_agg(l) || expr_has_agg(r),
        // subconsultas têm os seus próprios agregados (não contam para este SELECT).
        ValExpr::Scalar(_) | ValExpr::Lit(_) | ValExpr::Col(_) => false,
    }
}

/// `true` se um predicado HAVING contém alguma agregação.
fn having_has_agg(e: &Expr) -> bool {
    match e {
        Expr::Cmp(l, _, r) => expr_has_agg(l) || expr_has_agg(r),
        Expr::IsNull(o, _) => expr_has_agg(o),
        Expr::Like(o, p, _) => expr_has_agg(o) || expr_has_agg(p),
        Expr::In(o, rhs, _) => {
            expr_has_agg(o)
                || matches!(rhs, InRhs::List(items) if items.iter().any(expr_has_agg))
        }
        Expr::Exists(_, _) => false,
        Expr::Not(x) => having_has_agg(x),
        Expr::And(a, b) | Expr::Or(a, b) => having_has_agg(a) || having_has_agg(b),
    }
}

/// Caminho sem agregação/GROUP BY: ordena, projeta cada item (expressão) por linha. ORDER BY
/// é aplicado ANTES da projeção (pode referir colunas não projetadas), exceto alias de saída.
fn finish_simple(
    stmt: &SelectStmt,
    cols: &[JoinCol],
    mut rows: Vec<Vec<Cell>>,
    db: &Db,
) -> Result<(Vec<String>, Vec<Vec<Cell>>), String> {
    // nomes de saída.
    let out_names = projection_names(&stmt.items, cols)?;
    // ORDER BY: ordena pela avaliação das expressões (resolve alias de saída → expressão).
    order_simple(&mut rows, &stmt.order_by, &stmt.items, &out_names, cols, db)?;
    // projeta.
    let mut out_rows = Vec::with_capacity(rows.len());
    for row in &rows {
        out_rows.push(project_items(&stmt.items, row, cols, db)?);
    }
    Ok((out_names, out_rows))
}

/// Nomes das colunas de saída para uma lista de itens de projeção (expande `*`/`alias.*`).
fn projection_names(items: &[SelItem], cols: &[JoinCol]) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for it in items {
        match it {
            SelItem::Star => {
                for c in cols {
                    names.push(c.name.clone());
                }
            }
            SelItem::QualStar(alias) => {
                let mut any = false;
                for c in cols {
                    if c.alias.eq_ignore_ascii_case(alias) {
                        names.push(c.name.clone());
                        any = true;
                    }
                }
                if !any {
                    return Err(format!("sqlite query: no such table/alias `{alias}` in `{alias}.*`"));
                }
            }
            SelItem::Expr { expr, out } => {
                names.push(out.clone().unwrap_or_else(|| item_default_name(expr)));
            }
        }
    }
    Ok(names)
}

/// Projeta uma linha juntada → linha de saída (caminho simples), avaliando cada expressão.
fn project_items(items: &[SelItem], row: &[Cell], cols: &[JoinCol], db: &Db) -> Result<Vec<Cell>, String> {
    let lookup = join_lookup(row, cols);
    let ctx = EvalCtx { lookup: &lookup, db: Some(db), aff: &no_aff };
    let mut out = Vec::new();
    for it in items {
        match it {
            SelItem::Star => {
                for (i, _c) in cols.iter().enumerate() {
                    out.push(row.get(i).cloned().unwrap_or(Cell::Null));
                }
            }
            SelItem::QualStar(alias) => {
                for (i, c) in cols.iter().enumerate() {
                    if c.alias.eq_ignore_ascii_case(alias) {
                        out.push(row.get(i).cloned().unwrap_or(Cell::Null));
                    }
                }
            }
            SelItem::Expr { expr, .. } => {
                out.push(eval_val(expr, &ctx)?);
            }
        }
    }
    Ok(out)
}

/// ORDER BY do caminho simples: cada chave é uma expressão; um nome simples que case um alias
/// de saída usa a expressão correspondente. Estável e multi-coluna.
fn order_simple(
    rows: &mut [Vec<Cell>],
    order_by: &[(ValExpr, bool)],
    items: &[SelItem],
    out_names: &[String],
    cols: &[JoinCol],
    db: &Db,
) -> Result<(), String> {
    if order_by.is_empty() {
        return Ok(());
    }
    // resolve cada expressão de ORDER BY para uma expressão avaliável: se for um nome simples
    // que case um alias de saída (e não uma coluna), usa a expressão projetada com esse alias.
    let mut keys: Vec<(ValExpr, bool)> = Vec::new();
    for (e, desc) in order_by {
        let resolved = resolve_order_expr(e, items, out_names, cols);
        keys.push((resolved, *desc));
    }
    // pré-calcula as chaves de cada linha (evita reavaliar subconsultas no comparador) e
    // ordena por índices (a permutação é aplicada a `rows` no fim).
    let mut idx_keys: Vec<(usize, Vec<Cell>)> = Vec::with_capacity(rows.len());
    for (i, row) in rows.iter().enumerate() {
        let lookup = join_lookup(row, cols);
        let ctx = EvalCtx { lookup: &lookup, db: Some(db), aff: &no_aff };
        let mut k = Vec::with_capacity(keys.len());
        for (e, _) in &keys {
            k.push(eval_val(e, &ctx)?);
        }
        idx_keys.push((i, k));
    }
    idx_keys.sort_by(|(_, ka), (_, kb)| {
        for (col, (_, desc)) in keys.iter().enumerate() {
            let ord = cmp_for_order(&ka[col], &kb[col]);
            let ord = if *desc { ord.reverse() } else { ord };
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
        }
        std::cmp::Ordering::Equal
    });
    // reordena `rows` segundo a permutação estável obtida.
    let order: Vec<usize> = idx_keys.iter().map(|(i, _)| *i).collect();
    let snapshot: Vec<Vec<Cell>> = rows.to_vec();
    for (dst, &src) in order.iter().enumerate() {
        rows[dst] = snapshot[src].clone();
    }
    Ok(())
}

/// Se uma expressão de ORDER BY é um nome simples que NÃO é uma coluna mas casa um alias de
/// saída, devolve a expressão projetada com esse alias; senão devolve a própria expressão.
fn resolve_order_expr(e: &ValExpr, items: &[SelItem], out_names: &[String], cols: &[JoinCol]) -> ValExpr {
    if let ValExpr::Col(name) = e {
        // se é uma coluna real, usa-a tal-e-qual.
        if resolve_col(cols, name).is_ok() {
            return e.clone();
        }
        // senão, procura um alias de saída com esse nome → usa a expressão projetada.
        if let Some(pos) = out_names.iter().position(|n| n.eq_ignore_ascii_case(name)) {
            if let Some(SelItem::Expr { expr, .. }) = items.get(pos) {
                return expr.clone();
            }
        }
    }
    e.clone()
}

/// Uma linha de grupo já calculada: `(linha_de_saída, [(nome_saída, valor)], linha_representante)`.
type GroupComputed = (Vec<Cell>, Vec<(String, Cell)>, Vec<Cell>);

/// Caminho com agregação/GROUP BY: agrupa as linhas, calcula os agregados de cada grupo, e
/// avalia as expressões de projeção/HAVING/ORDER BY com os agregados substituídos por valores.
fn finish_grouped(
    stmt: &SelectStmt,
    cols: &[JoinCol],
    rows: Vec<Vec<Cell>>,
    db: &Db,
) -> Result<(Vec<String>, Vec<Vec<Cell>>), String> {
    // `*`/`alias.*` não fazem sentido numa projeção agregada.
    if stmt.items.iter().any(|it| matches!(it, SelItem::Star | SelItem::QualStar(_))) {
        return Err("sqlite query: `*` is not allowed with aggregation/GROUP BY".to_string());
    }

    // agrupa: chave = valores das expressões de GROUP BY (na ordem de chave do SQLite).
    let mut groups: Vec<(Vec<Cell>, Vec<Vec<Cell>>)> = Vec::new();
    if stmt.group_by.is_empty() {
        groups.push((Vec::new(), rows));
    } else {
        for row in rows {
            let key: Vec<Cell> = {
                let lookup = join_lookup(&row, cols);
                let ctx = EvalCtx { lookup: &lookup, db: Some(db), aff: &no_aff };
                stmt.group_by.iter().map(|e| eval_val(e, &ctx)).collect::<Result<_, _>>()?
            };
            match groups.iter_mut().find(|(k, _)| keys_equal(k, &key)) {
                Some((_, g)) => g.push(row),
                None => groups.push((key, vec![row])),
            }
        }
    }

    let out_names = projection_names(&stmt.items, cols)?;

    // por grupo: calcula a linha de saída avaliando cada item; mantém também (nome→valor) para
    // o ORDER BY por alias e a linha representante (para colunas não agregadas).
    let mut computed: Vec<GroupComputed> = Vec::new();
    for (_key, grows) in &groups {
        let rep = grows.first().cloned().unwrap_or_default();
        // calcula a linha de saída primeiro (HAVING pode referir alias de saída).
        let mut out_row = Vec::with_capacity(stmt.items.len());
        let mut named: Vec<(String, Cell)> = Vec::new();
        for (ci, it) in stmt.items.iter().enumerate() {
            let v = match it {
                SelItem::Expr { expr, .. } => eval_grouped_val(expr, grows, cols, db, &rep, &named)?,
                SelItem::Star | SelItem::QualStar(_) => unreachable!(),
            };
            named.push((out_names[ci].clone(), v.clone()));
            out_row.push(v);
        }
        // avalia HAVING (agregados sobre o grupo; nomes simples casam alias de saída).
        if let Some(h) = &stmt.having {
            if eval_having_grouped(h, grows, cols, db, &rep, &named)? != Tri::True {
                continue;
            }
        }
        computed.push((out_row, named, rep));
    }

    // ORDER BY: resolve cada expressão; nomes simples casam alias de saída → valor já calculado.
    if !stmt.order_by.is_empty() {
        // pré-calcula chaves por grupo.
        let mut idx_keys: Vec<(usize, Vec<Cell>)> = Vec::with_capacity(computed.len());
        for (i, (_out, named, rep)) in computed.iter().enumerate() {
            let mut k = Vec::with_capacity(stmt.order_by.len());
            for (e, _desc) in &stmt.order_by {
                k.push(order_grouped_value(e, named, &groups, i, cols, db, rep)?);
            }
            idx_keys.push((i, k));
        }
        let descs: Vec<bool> = stmt.order_by.iter().map(|(_, d)| *d).collect();
        idx_keys.sort_by(|(_, ka), (_, kb)| {
            for (col, desc) in descs.iter().enumerate() {
                let ord = cmp_for_order(&ka[col], &kb[col]);
                let ord = if *desc { ord.reverse() } else { ord };
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
            std::cmp::Ordering::Equal
        });
        let order: Vec<usize> = idx_keys.iter().map(|(i, _)| *i).collect();
        let snapshot = computed.clone();
        for (dst, &src) in order.iter().enumerate() {
            computed[dst] = snapshot[src].clone();
        }
    }

    let out_rows: Vec<Vec<Cell>> = computed.into_iter().map(|(o, _, _)| o).collect();
    Ok((out_names, out_rows))
}

/// Avalia uma chave de ORDER BY no caminho agrupado: nome simples que case um alias de saída
/// usa o valor já calculado; senão avalia a expressão sobre o grupo `gi`.
fn order_grouped_value(
    e: &ValExpr,
    named: &[(String, Cell)],
    groups: &[(Vec<Cell>, Vec<Vec<Cell>>)],
    gi: usize,
    cols: &[JoinCol],
    db: &Db,
    rep: &[Cell],
) -> Result<Cell, String> {
    if let ValExpr::Col(name) = e {
        if let Some((_, v)) = named.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
            // só usa o alias de saída se não for também uma coluna real do esquema.
            if resolve_col(cols, name).is_err() {
                return Ok(v.clone());
            }
        }
    }
    eval_grouped_val(e, &groups[gi].1, cols, db, rep, named)
}

/// Avalia uma expressão de valor no contexto de um grupo: agregados são calculados sobre as
/// linhas do grupo; colunas não-agregadas vêm da linha representante.
fn eval_grouped_val(e: &ValExpr, grows: &[Vec<Cell>], cols: &[JoinCol], db: &Db, rep: &[Cell], named: &[(String, Cell)]) -> Result<Cell, String> {
    match e {
        ValExpr::Agg { func, arg, star } => Ok(compute_agg(*func, arg.as_deref(), *star, grows, cols, db)?),
        ValExpr::Lit(c) => Ok(c.clone()),
        ValExpr::Col(name) => {
            // coluna real (da linha representante) tem prioridade; senão um alias de saída.
            match (join_lookup(rep, cols))(name) {
                Ok(v) => Ok(v),
                Err(e) => named
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v.clone())
                    .ok_or(e),
            }
        }
        ValExpr::Neg(x) => {
            let v = eval_grouped_val(x, grows, cols, db, rep, named)?;
            Ok(match v {
                Cell::Int(n) => Cell::Int(n.wrapping_neg()),
                Cell::Float(f) => Cell::Float(-f),
                Cell::Null => Cell::Null,
                other => match numeric_affinity(&other) {
                    Some(NumAff::Int(n)) => Cell::Int(n.wrapping_neg()),
                    Some(NumAff::Float(f)) => Cell::Float(-f),
                    None => Cell::Int(0),
                },
            })
        }
        ValExpr::Bin(op, l, r) => {
            let a = eval_grouped_val(l, grows, cols, db, rep, named)?;
            let b = eval_grouped_val(r, grows, cols, db, rep, named)?;
            apply_arith(*op, &a, &b)
        }
        ValExpr::Scalar(sub) => {
            let (_c, rows) = query_db(db, sub)?;
            Ok(rows.first().and_then(|r| r.first()).cloned().unwrap_or(Cell::Null))
        }
    }
}

/// Calcula uma agregação sobre as linhas de um grupo (avaliando o argumento por linha).
fn compute_agg(
    func: AggFn,
    arg: Option<&ValExpr>,
    star: bool,
    grows: &[Vec<Cell>],
    cols: &[JoinCol],
    db: &Db,
) -> Result<Cell, String> {
    let mut st = AggState::new();
    if star {
        st.count = grows.len() as i64; // COUNT(*) conta todas as linhas do grupo
    } else if let Some(a) = arg {
        for row in grows {
            let lookup = join_lookup(row, cols);
            let ctx = EvalCtx { lookup: &lookup, db: Some(db), aff: &no_aff };
            let v = eval_val(a, &ctx)?;
            st.push(&v);
        }
    }
    agg_result(func, &st)
}

/// HAVING no caminho agrupado: avalia o predicado com agregados calculados sobre o grupo.
/// Afinidade de uma expressão no contexto agrupado (HAVING): coluna real → a dela.
fn grouped_affinity(e: &ValExpr, cols: &[JoinCol], db: &Db) -> Option<Affinity> {
    match e {
        ValExpr::Col(name) => resolve_col(cols, name).ok().and_then(|i| cols[i].aff),
        ValExpr::Scalar(sub) => select_affinities(db, sub).ok().and_then(|a| a.first().copied().flatten()),
        _ => None,
    }
}

fn eval_having_grouped(expr: &Expr, grows: &[Vec<Cell>], cols: &[JoinCol], db: &Db, rep: &[Cell], named: &[(String, Cell)]) -> Result<Tri, String> {
    match expr {
        Expr::Cmp(l, op, r) => {
            // afinidade como no WHERE: só uma referência simples a uma coluna REAL a tem
            // (um alias de saída de um agregado não tem afinidade).
            let aff = compare_affinity(grouped_affinity(l, cols, db), grouped_affinity(r, cols, db));
            let a = cmp_affinity(eval_grouped_val(l, grows, cols, db, rep, named)?, aff);
            let b = cmp_affinity(eval_grouped_val(r, grows, cols, db, rep, named)?, aff);
            Ok(cmp_to_tri(*op, &a, &b))
        }
        Expr::IsNull(o, negated) => {
            let v = eval_grouped_val(o, grows, cols, db, rep, named)?;
            let is_null = matches!(v, Cell::Null);
            Ok(Tri::from_bool(if *negated { !is_null } else { is_null }))
        }
        Expr::Like(o, pat, negated) => {
            let v = eval_grouped_val(o, grows, cols, db, rep, named)?;
            let p = eval_grouped_val(pat, grows, cols, db, rep, named)?;
            match (&v, &p) {
                (Cell::Text(s), Cell::Text(pattern)) => {
                    let m = like_match(pattern, s);
                    Ok(Tri::from_bool(if *negated { !m } else { m }))
                }
                _ => Ok(Tri::Unknown),
            }
        }
        Expr::In(o, rhs, negated) => {
            let mut aff = grouped_affinity(o, cols, db);
            let v = eval_grouped_val(o, grows, cols, db, rep, named)?;
            let candidates: Vec<Cell> = match rhs {
                InRhs::List(items) => items
                    .iter()
                    .map(|e| eval_grouped_val(e, grows, cols, db, rep, named))
                    .collect::<Result<_, _>>()?,
                InRhs::Sub(sub) => {
                    aff = compare_affinity(aff, select_affinities(db, sub)?.first().copied().flatten());
                    let (_c, rows) = query_db(db, sub)?;
                    rows.iter().map(|r| r.first().cloned().unwrap_or(Cell::Null)).collect()
                }
            };
            let v = cmp_affinity(v, aff);
            let candidates: Vec<Cell> = candidates.into_iter().map(|c| cmp_affinity(c, aff)).collect();
            let tri = if matches!(v, Cell::Null) {
                Tri::Unknown
            } else {
                let mut saw_null = false;
                let mut found = false;
                for c in &candidates {
                    if matches!(c, Cell::Null) {
                        saw_null = true;
                    } else if cmp_cells(&v, c) == Some(std::cmp::Ordering::Equal) {
                        found = true;
                        break;
                    }
                }
                if found {
                    Tri::True
                } else if saw_null {
                    Tri::Unknown
                } else {
                    Tri::False
                }
            };
            Ok(if *negated { tri_not(tri) } else { tri })
        }
        Expr::Exists(sub, negated) => {
            let (_c, rows) = query_db(db, sub)?;
            let exists = !rows.is_empty();
            Ok(Tri::from_bool(if *negated { !exists } else { exists }))
        }
        Expr::Not(e) => Ok(tri_not(eval_having_grouped(e, grows, cols, db, rep, named)?)),
        Expr::And(a, b) => {
            let x = eval_having_grouped(a, grows, cols, db, rep, named)?;
            if x == Tri::False {
                return Ok(Tri::False);
            }
            let y = eval_having_grouped(b, grows, cols, db, rep, named)?;
            Ok(match (x, y) {
                (_, Tri::False) => Tri::False,
                (Tri::True, Tri::True) => Tri::True,
                _ => Tri::Unknown,
            })
        }
        Expr::Or(a, b) => {
            let x = eval_having_grouped(a, grows, cols, db, rep, named)?;
            if x == Tri::True {
                return Ok(Tri::True);
            }
            let y = eval_having_grouped(b, grows, cols, db, rep, named)?;
            Ok(match (x, y) {
                (_, Tri::True) => Tri::True,
                (Tri::False, Tri::False) => Tri::False,
                _ => Tri::Unknown,
            })
        }
    }
}

fn agg_name(f: AggFn) -> &'static str {
    match f {
        AggFn::Count => "COUNT",
        AggFn::Sum => "SUM",
        AggFn::Avg => "AVG",
        AggFn::Min => "MIN",
        AggFn::Max => "MAX",
        AggFn::Total => "TOTAL",
    }
}

/// Resultado final de uma agregação a partir do seu estado acumulado (semântica do SQLite).
fn agg_result(f: AggFn, st: &AggState) -> Result<Cell, String> {
    Ok(match f {
        AggFn::Count => Cell::Int(st.count),
        // SUM (como o sqlite3): NULL sem valores; inteiro exacto se só houve inteiros;
        // erro "integer overflow" se o acumulador i64 transbordou; senão real.
        AggFn::Sum => {
            if st.count == 0 {
                Cell::Null
            } else if st.ovrfl {
                return Err("sqlite query: integer overflow in SUM()".to_string());
            } else if st.approx {
                Cell::Float(st.fsum())
            } else {
                Cell::Int(st.isum)
            }
        }
        // TOTAL: sempre real, 0.0 sem valores, nunca dá overflow.
        AggFn::Total => Cell::Float(st.fsum()),
        AggFn::Avg => {
            if st.count == 0 {
                Cell::Null
            } else {
                Cell::Float(st.fsum() / st.count as f64)
            }
        }
        AggFn::Min => st.min.clone().unwrap_or(Cell::Null),
        AggFn::Max => st.max.clone().unwrap_or(Cell::Null),
    })
}

// ── entrada pública ──────────────────────────────────────────────────────────
//
// Modelo de concorrência e durabilidade (ler antes de usar em produção):
//
// * Cada `exec`/`vacuum` é UMA transação: lê a BD inteira, aplica o SQL em memória,
//   serializa um ficheiro novo e troca-o atomicamente (`rename`). Todo o ciclo
//   ler→alterar→trocar corre sob um lock EXCLUSIVO num ficheiro lateral estável
//   `<db>-ayize.lock` (o `rename` muda o inode da BD, por isso o lock não pode ser na
//   própria BD). Escritores Ayize concorrentes — threads ou processos — ficam assim
//   serializados: nenhuma escrita confirmada (`Ok`) se perde. Espera até
//   `LOCK_TIMEOUT`; depois devolve `Err("database is locked")`.
// * Este lock **NÃO interopera com os locks `fcntl` do próprio SQLite**. Um processo
//   `sqlite3`/driver nativo a escrever AO MESMO TEMPO não é excluído; só é detetado se
//   deixar um `-journal` quente ou um `-wal` (verificados antes de ler e outra vez antes
//   de trocar o ficheiro). Não partilhes o mesmo ficheiro entre este writer e um escritor
//   SQLite nativo ativo.
// * A BD tem de estar em modo rollback-journal: WAL (cabeçalho 18/19 == 2 ou `-wal`
//   presente) é recusado, tal como auto-vacuum, bytes reservados e encodings ≠ UTF-8.
// * Esquemas que o writer não sabe reproduzir EXACTAMENTE são recusados em vez de
//   reescritos com perdas: triggers (não seriam disparados), índices DESC/COLLATE/parciais/
//   de expressão, colunas geradas, e — para tabelas alteradas — CHECK, COLLATE e
//   ON CONFLICT. Cada índice existente é relido do ficheiro e comparado, registo a
//   registo, com o que o writer reconstruiria; qualquer diferença é recusa.
// * A troca preserva o modo (permissões) do ficheiro original e escreve no ALVO de um
//   symlink. O dono do ficheiro passa a ser o utilizador que escreve (limitação do
//   `rename`; correr como outro utilizador muda o dono).

/// Tempo máximo à espera do lock de escrita antes de desistir com `Err`.
const LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Executa `sql` (`CREATE`/`INSERT`/`UPDATE`/`DELETE`/`DROP`) sobre o ficheiro SQLite em
/// `path`, reescrevendo-o atomicamente. Cria o ficheiro se não existir. Devolve o nº de
/// linhas afetadas. O que o writer não sabe fazer corretamente é `Err` — nunca `Ok` com
/// dados perdidos (ver o modelo acima).
pub fn exec(path: &str, sql: &str) -> Result<u64, String> {
    exec_params(path, sql, &[])
}

/// Como `exec`, mas liga `params` aos placeholders `?` do SQL **ao nível do token** (cada
/// `?` vira um `Cell` tipado, nunca re-parseado como SQL → à prova de injeção). O nº de `?`
/// tem de bater com `params.len()`.
pub fn exec_params(path: &str, sql: &str, params: &[Cell]) -> Result<u64, String> {
    write_txn(path, true, false, |schema| {
        let before = schema.clone();
        let affected = apply_sql_params(schema, sql, params)?;
        // Caminho rápido: se a mutação não alterou nada (UPDATE/DELETE sem linhas,
        // `CREATE … IF NOT EXISTS` existente), não reescreve o ficheiro.
        if *schema == before {
            return Ok((affected, false));
        }
        validate_constraints(schema)?;
        check_modified_tables(&before, schema)?;
        Ok((affected, true))
    })
}

/// `executemany`: aplica o MESMO statement uma vez por linha de `rows` (cada uma ligada
/// aos `?`), tudo numa só transação e num só reescrever do ficheiro. É o caminho para
/// cargas em massa: N chamadas a `exec_params` custam N reescritas completas da BD.
pub fn exec_many(path: &str, sql: &str, rows: &[Vec<Cell>]) -> Result<u64, String> {
    let toks = tokenize(sql)?;
    write_txn(path, true, false, |schema| {
        let before = schema.clone();
        let mut affected = 0u64;
        with_batch(|| -> Result<(), String> {
            for row in rows {
                let mut t = toks.clone();
                bind_params(&mut t, row)?;
                affected += apply_tokens(schema, t)?;
            }
            Ok(())
        })?;
        if *schema == before {
            return Ok((affected, false));
        }
        validate_constraints(schema)?;
        check_modified_tables(&before, schema)?;
        Ok((affected, true))
    })
}

/// Compacta/desfragmenta um ficheiro SQLite (estilo `VACUUM`): relê os dados e
/// reserializa-os densamente, substituindo o ficheiro **atomicamente** sob o mesmo lock e
/// as mesmas recusas do `exec` (aqui os triggers são permitidos: não há DML a dispará-los,
/// e são copiados verbatim). O ficheiro tem de existir.
pub fn vacuum(path: &str) -> Result<(), String> {
    write_txn(path, false, true, |_schema| Ok(((), true)))
}

/// O ciclo transacional comum a `exec`/`vacuum`: resolve o alvo, tranca, valida, lê,
/// aplica `f`, revalida e troca o ficheiro. `f` devolve `(resultado, mudou?)`.
fn write_txn<R>(
    path: &str,
    create: bool,
    allow_triggers: bool,
    f: impl FnOnce(&mut SchemaDump) -> Result<(R, bool), String>,
) -> Result<R, String> {
    let real = resolve_target(path)?;
    let _lock = acquire_lock(&real)?; // libertado no fim (drop) — inclui os caminhos de erro
    check_sidecars(&real)?;
    let (mut schema, page_size, header, mode) = match std::fs::metadata(&real) {
        Ok(meta) => {
            if !meta.is_file() {
                return Err(format!("sqlite write: '{}' is not a regular file", real.display()));
            }
            let bytes = std::fs::read(&real)
                .map_err(|e| format!("sqlite write: could not read '{}': {e}", real.display()))?;
            check_header(&bytes)?;
            let header = bytes[..100].to_vec();
            let db = Db::open(bytes)?;
            let schema = db.dump_full()?;
            check_reproducible(&db, &schema, allow_triggers)?;
            (schema, db.page_size(), Some(header), file_mode(&meta))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if !create {
                return Err(format!("sqlite write: '{}' does not exist", real.display()));
            }
            let empty = SchemaDump { tables: Vec::new(), indexes: Vec::new(), extra: Vec::new(), sequences: Vec::new() };
            (empty, DEFAULT_PAGE_SIZE, None, 0o644)
        }
        Err(e) => return Err(format!("sqlite write: could not stat '{}': {e}", real.display())),
    };
    let (result, changed) = f(&mut schema)?;
    if !changed {
        return Ok(result);
    }
    let file = serialize(page_size, &schema, header.as_deref())?;
    // Segunda verificação, imediatamente antes da troca: estreita a janela em que um
    // escritor SQLite nativo (que não vê o nosso lock) possa ter começado uma transação.
    check_sidecars(&real)?;
    atomic_write(&real, &file, mode)?;
    Ok(result)
}

/// O caminho REAL a escrever: um symlink é resolvido para o seu alvo (escreve-se no
/// ficheiro apontado, e o symlink mantém-se). Para um ficheiro novo, resolve o diretório.
fn resolve_target(path: &str) -> Result<std::path::PathBuf, String> {
    let p = std::path::Path::new(path);
    match std::fs::symlink_metadata(p) {
        Ok(_) => std::fs::canonicalize(p)
            .map_err(|e| format!("sqlite write: could not resolve '{path}' (dangling symlink?): {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let name = p.file_name().ok_or_else(|| format!("sqlite write: '{path}' is not a file path"))?;
            let parent = p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or_else(|| std::path::Path::new("."));
            let dir = std::fs::canonicalize(parent)
                .map_err(|e| format!("sqlite write: directory of '{path}' is not accessible: {e}"))?;
            Ok(dir.join(name))
        }
        Err(e) => Err(format!("sqlite write: could not stat '{path}': {e}")),
    }
}

/// `<db><sufixo>` (ex.: `-journal`, `-wal`, `-ayize.lock`).
fn sidecar(real: &std::path::Path, suffix: &str) -> std::path::PathBuf {
    let mut s = real.as_os_str().to_os_string();
    s.push(suffix);
    std::path::PathBuf::from(s)
}

/// Lock exclusivo no ficheiro lateral `<db>-ayize.lock` (estável: o `rename` não lhe toca).
/// Recusa um symlink no lugar do lock. Espera até `LOCK_TIMEOUT`.
#[cfg(not(target_family = "wasm"))]
fn acquire_lock(real: &std::path::Path) -> Result<std::fs::File, String> {
    let lp = sidecar(real, "-ayize.lock");
    if let Ok(m) = std::fs::symlink_metadata(&lp) {
        if m.file_type().is_symlink() {
            return Err(format!("sqlite write: lock file '{}' is a symlink; refusing", lp.display()));
        }
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o644);
    }
    let f = match opts.open(&lp) {
        Ok(f) => f,
        // sem permissão de escrita no lock (criado por outro utilizador): um fd só de
        // leitura também serve para `flock`.
        Err(_) => std::fs::File::open(&lp)
            .map_err(|e| format!("sqlite write: could not open lock file '{}': {e}", lp.display()))?,
    };
    let deadline = std::time::Instant::now() + LOCK_TIMEOUT;
    let mut wait = std::time::Duration::from_millis(1);
    loop {
        match f.try_lock() {
            Ok(()) => return Ok(f),
            Err(std::fs::TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    return Err(format!(
                        "sqlite write: database is locked (another writer held '{}' for more than {}s)",
                        lp.display(),
                        LOCK_TIMEOUT.as_secs()
                    ));
                }
                std::thread::sleep(wait);
                wait = (wait * 2).min(std::time::Duration::from_millis(50));
            }
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(format!("sqlite write: could not lock '{}': {e}", lp.display()))
            }
        }
    }
}

/// O lock em WASI, que não tem `flock`: um ficheiro que só um consegue criar, e que se apaga no fim.
///
/// PORQUÊ não escrever sem lock: dois módulos a correr na mesma pasta perdiam as escritas um do outro, sem
/// erro. Um módulo morto a meio deixa o ficheiro, e a mensagem diz qual é, porque não há como saber se quem o
/// criou ainda vive. Um `ayize` nativo usa o outro lock e não vê este: a doc avisa.
#[cfg(target_family = "wasm")]
fn acquire_lock(real: &std::path::Path) -> Result<ExclusiveFile, String> {
    let lp = sidecar(real, "-ayize.wasm-lock");
    let deadline = std::time::Instant::now() + LOCK_TIMEOUT;
    loop {
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&lp) {
            Ok(_) => return Ok(ExclusiveFile(lp)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if std::time::Instant::now() >= deadline {
                    return Err(format!(
                        "sqlite write: database is locked for more than {}s (if no other program is writing to it, one was interrupted: delete '{}')",
                        LOCK_TIMEOUT.as_secs(),
                        lp.display()
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(e) => return Err(format!("sqlite write: could not create lock file '{}': {e}", lp.display())),
        }
    }
}

#[cfg(target_family = "wasm")]
struct ExclusiveFile(std::path::PathBuf);

#[cfg(target_family = "wasm")]
impl Drop for ExclusiveFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Recusa se houver um `-wal` (BD em modo WAL / com alterações por consolidar) ou um
/// `-journal` quente (transação SQLite interrompida ou em curso).
fn check_sidecars(real: &std::path::Path) -> Result<(), String> {
    let wal = sidecar(real, "-wal");
    if std::fs::symlink_metadata(&wal).is_ok() {
        return Err(format!(
            "sqlite write: '{}' exists — the database is in WAL mode (possibly with un-checkpointed commits); \
             this writer only supports rollback-journal mode. Checkpoint and switch with `PRAGMA journal_mode=DELETE` first",
            wal.display()
        ));
    }
    let journal = sidecar(real, "-journal");
    if let Ok(m) = std::fs::symlink_metadata(&journal) {
        if m.len() > 0 {
            return Err(format!(
                "sqlite write: hot journal '{}' exists — a SQLite transaction is in progress or was interrupted; \
                 open the database with sqlite3 to recover it first",
                journal.display()
            ));
        }
    }
    Ok(())
}

/// Recusa cabeçalhos que o writer não reproduz fielmente.
fn check_header(b: &[u8]) -> Result<(), String> {
    if b.len() < 100 || &b[..16] != SQLITE_HEADER {
        return Err("sqlite write: not a SQLite database".to_string());
    }
    if b[18] == 2 || b[19] == 2 {
        return Err("sqlite write: database is in WAL mode (header bytes 18/19 = 2); \
                    only rollback-journal databases can be written — run `PRAGMA journal_mode=DELETE` first"
            .to_string());
    }
    if b[18] != 1 || b[19] != 1 {
        return Err(format!("sqlite write: unsupported file format version ({}/{})", b[18], b[19]));
    }
    // bytes reservados por página (o sqlite3 da Apple usa 12 por omissão): preservados,
    // com a zona reservada a zeros. Um mínimo de espaço útil de 480 é exigido pelo formato.
    let ps = match u16::from_be_bytes([b[16], b[17]]) {
        1 => 65536usize,
        n => n as usize,
    };
    if ps.saturating_sub(b[20] as usize) < 480 {
        return Err(format!("sqlite write: {} reserved bytes leave too little usable space per page", b[20]));
    }
    let be = |at: usize| u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    if be(52) != 0 || be(64) != 0 {
        return Err("sqlite write: auto-vacuum databases are not supported".to_string());
    }
    if be(56) != 1 {
        return Err(format!("sqlite write: text encoding {} is not supported (only UTF-8)", be(56)));
    }
    Ok(())
}

#[cfg(unix)]
fn file_mode(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o7777
}
#[cfg(not(unix))]
fn file_mode(_meta: &std::fs::Metadata) -> u32 {
    0
}

/// Valor de uma coluna `INTEGER PRIMARY KEY` (alias do rowid): inteiro, float integral ou
/// texto que seja um inteiro; NULL → `None` (rowid automático). Outro valor é erro
/// ("datatype mismatch" no SQLite) — nunca é descartado em silêncio.
fn ipk_value(table: &str, col: &str, c: &Cell) -> Result<Option<i64>, String> {
    let mismatch = || format!("sqlite write: datatype mismatch: {table}.{col} is an INTEGER PRIMARY KEY");
    match c {
        Cell::Null => Ok(None),
        Cell::Int(n) => Ok(Some(*n)),
        Cell::Float(f) if f.fract() == 0.0 && *f >= -9.223_372_036_854_776e18 && *f < 9.223_372_036_854_776e18 => {
            Ok(Some(*f as i64))
        }
        Cell::Text(s) => s.trim().parse::<i64>().map(Some).map_err(|_| mismatch()),
        _ => Err(mismatch()),
    }
}

/// Restrições sobre o estado FINAL de todas as tabelas: rowids únicos, NOT NULL, UNIQUE
/// (índices explícitos e implícitos) e a PK das tabelas WITHOUT ROWID.
fn validate_constraints(schema: &SchemaDump) -> Result<(), String> {
    for t in &schema.tables {
        if t.without_rowid_pk.is_none() {
            let mut seen = std::collections::HashSet::with_capacity(t.rows.len());
            for (rid, _) in &t.rows {
                if !seen.insert(*rid) {
                    let col = t.ipk.map(|i| t.columns[i].as_str()).unwrap_or("rowid");
                    return Err(format!("sqlite write: UNIQUE constraint failed: {}.{col}", t.name));
                }
            }
        }
        for (i, nn) in t.not_null.iter().enumerate() {
            if !*nn || Some(i) == t.ipk {
                continue;
            }
            if t.rows.iter().any(|(_, r)| matches!(r.get(i), None | Some(Cell::Null)) || matches!(r.get(i), Some(Cell::Float(f)) if f.is_nan())) {
                return Err(format!("sqlite write: NOT NULL constraint failed: {}.{}", t.name, t.columns[i]));
            }
        }
        check_unique(schema, &t.name)?;
        check_without_rowid_pk(schema, &t.name)?;
    }
    Ok(())
}

/// Funcionalidades de uma tabela que o writer não aplica: recusa-as numa tabela que vai
/// ser criada/alterada. `CHECK` não é avaliado; `COLLATE` e `ON CONFLICT` mudariam a
/// comparação/semântica; colunas geradas, `DESC` e `STRICT` mudam o armazenamento.
fn check_table_features(table: &str, sql: &str, _creating: bool) -> Result<(), String> {
    let w = sql_words(sql);
    let has = |k: &str| w.iter().any(|x| x == k);
    let refuse = |what: &str| Err(format!("sqlite write: table `{table}` uses {what}, which this writer cannot enforce; refusing to write it"));
    if has("CHECK") {
        return refuse("CHECK constraints");
    }
    if w.windows(2).any(|p| p[0] == "ON" && p[1] == "CONFLICT") {
        return refuse("ON CONFLICT clauses");
    }
    if has("COLLATE") {
        return refuse("COLLATE");
    }
    if has("GENERATED") || has("AS") {
        return refuse("generated columns");
    }
    if has("DESC") {
        return refuse("DESC in a key");
    }
    if has("STRICT") {
        return refuse("STRICT");
    }
    if has("VIRTUAL") {
        return refuse("a virtual table");
    }
    Ok(())
}

/// Aplica `check_table_features` a cada tabela criada ou cujo conteúdo mudou.
fn check_modified_tables(before: &SchemaDump, after: &SchemaDump) -> Result<(), String> {
    for t in &after.tables {
        let unchanged = before.tables.iter().any(|b| b.name == t.name && b == t);
        if !unchanged {
            check_table_features(&t.name, &t.sql, false)?;
        }
    }
    Ok(())
}

/// Igualdade de valores como o SQLite a vê num registo: `3` (inteiro) e `3.0` (REAL
/// guardado como inteiro) são o mesmo valor.
fn same_value(a: &Cell, b: &Cell) -> bool {
    match (a, b) {
        (Cell::Int(x), Cell::Float(y)) | (Cell::Float(y), Cell::Int(x)) => cmp_int_float(*x, *y) == std::cmp::Ordering::Equal,
        _ => a == b,
    }
}

/// Recusa reescrever uma BD cujo esquema o writer não reproduz EXACTAMENTE. Para além das
/// recusas textuais, relê cada índice do ficheiro e compara-o com o que `index_entries`
/// reconstruiria a partir das linhas: qualquer diferença (ordem, collation, índice parcial,
/// colunas mal derivadas) é recusa — nunca um índice corrompido.
fn check_reproducible(db: &Db, schema: &SchemaDump, allow_triggers: bool) -> Result<(), String> {
    if !allow_triggers {
        if let Some(tr) = schema.extra.iter().find(|e| e.typ == "trigger") {
            return Err(format!(
                "sqlite write: the database has trigger `{}`, which this writer would not fire; refusing to write",
                tr.name
            ));
        }
    }
    for t in &schema.tables {
        let w = sql_words(&t.sql);
        let has = |k: &str| w.iter().any(|x| x == k);
        if has("GENERATED") || has("AS") {
            return Err(format!("sqlite write: table `{}` has generated columns, which this writer cannot reproduce", t.name));
        }
        if has("DESC") {
            return Err(format!("sqlite write: table `{}` declares a DESC key, which this writer cannot reproduce", t.name));
        }
        if has("COLLATE") && schema.indexes.iter().any(|ix| ix.table.eq_ignore_ascii_case(&t.name)) {
            return Err(format!(
                "sqlite write: table `{}` uses COLLATE on an indexed table, which this writer cannot reproduce",
                t.name
            ));
        }
    }
    for ix in &schema.indexes {
        if !ix.auto {
            let w = sql_words(&ix.sql);
            let body = match (ix.sql.find('('), ix.sql.rfind(')')) {
                (Some(o), Some(c)) if c > o => &ix.sql[o + 1..c],
                _ => "",
            };
            if w.iter().any(|x| x == "DESC" || x == "COLLATE" || x == "WHERE") || body.contains('(') {
                return Err(format!(
                    "sqlite write: index `{}` uses DESC/COLLATE/WHERE or an expression, which this writer cannot reproduce",
                    ix.name
                ));
            }
        }
        if ix.rootpage == 0 {
            continue;
        }
        let t = schema
            .tables
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(&ix.table))
            .ok_or_else(|| format!("sqlite write: index `{}` references unknown table `{}`", ix.name, ix.table))?;
        let expected = index_entries(t, ix)?;
        let actual = db.index_records(ix.rootpage)?;
        let same = expected.len() == actual.len()
            && expected.iter().zip(&actual).all(|(e, a)| e.len() == a.len() && e.iter().zip(a).all(|(x, y)| same_value(x, y)));
        if !same {
            return Err(format!(
                "sqlite write: index `{}` on `{}` cannot be reproduced exactly (order/collation/columns differ from the file); \
                 refusing to rewrite",
                ix.name, t.name
            ));
        }
    }
    Ok(())
}

/// Escreve `data` em `real` de forma **durável e atómica**:
/// 1. temporário NOVO no mesmo diretório, nome com 96 bits aleatórios, aberto com
///    `create_new` (O_EXCL: nunca segue um symlink plantado nem reutiliza um ficheiro) e
///    modo 0600 enquanto contém dados;
/// 2. escreve, aplica o modo do ficheiro original e faz `fsync`;
/// 3. `rename` atómico sobre o alvo (que já é o caminho real, sem symlinks);
/// 4. `fsync` do diretório (best-effort) — torna o próprio `rename` durável.
fn atomic_write(real: &std::path::Path, data: &[u8], mode: u32) -> Result<(), String> {
    // implementação partilhada em `io::atomic_replace` (também usada por io/toml/yaml/
    // checkpoint): O_EXCL + 0600 enquanto escreve, modo original, fsync, rename, fsync dir.
    crate::io::atomic_replace(real, data, Some(mode))
        .map_err(|e| format!("sqlite write: could not replace '{}' atomically: {e}", real.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_writers_keep_db_valid_and_no_temp_leftover() {
        // Vários escritores em paralelo no MESMO ficheiro (serializados pelo lock): o
        // ficheiro tem de ficar SEMPRE legível e nenhum `.ayize-tmp` pode sobrar.
        let dir = std::env::temp_dir().join("ayize_sqlite_concurrent");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("t.db");
        let p = path.to_str().unwrap().to_string();
        let _ = std::fs::remove_file(&path);
        exec(&p, "CREATE TABLE t (id INTEGER PRIMARY KEY, n INT)").unwrap();
        exec(&p, "INSERT INTO t (n) VALUES (1)").unwrap();

        let handles: Vec<_> = (0..8)
            .map(|i| {
                let p = p.clone();
                std::thread::spawn(move || {
                    for _ in 0..10 {
                        // INSERT e VACUUM concorrentes; ignoramos erros transitórios de corrida,
                        // o que importa é que nunca deixam o ficheiro inválido.
                        let _ = exec(&p, &format!("INSERT INTO t (n) VALUES ({i})"));
                        let _ = vacuum(&p);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }

        // o ficheiro tem de abrir e ler sem erro (sempre um estado válido).
        let db = Db::open(std::fs::read(&path).unwrap()).unwrap();
        assert!(db.rows("t").is_ok());
        // nenhum temporário deixado para trás.
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".ayize-tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp files left behind: {leftovers:?}");
    }

    #[test]
    fn noop_exec_leaves_file_untouched() {
        let dir = std::env::temp_dir().join("ayize_sqlite_noop");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("t.db");
        let p = path.to_str().unwrap();
        let _ = std::fs::remove_file(&path);
        exec(p, "CREATE TABLE t (id INTEGER PRIMARY KEY, n TEXT)").unwrap();
        exec(p, "INSERT INTO t (n) VALUES ('a'), ('b')").unwrap();
        let before = std::fs::read(&path).unwrap();
        // DELETE/UPDATE que não casam nada → nº afetadas 0 e ficheiro intacto.
        assert_eq!(exec(p, "DELETE FROM t WHERE id = 999999").unwrap(), 0);
        assert_eq!(exec(p, "UPDATE t SET n = 'z' WHERE id = 999999").unwrap(), 0);
        assert_eq!(std::fs::read(&path).unwrap(), before, "no-op exec must not rewrite the file");
        // uma mutação real volta a escrever.
        assert_eq!(exec(p, "DELETE FROM t WHERE n = 'a'").unwrap(), 1);
        assert_ne!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn vacuum_preserves_data_and_compacts() {
        let dir = std::env::temp_dir().join("ayize_sqlite_vac");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("t.db");
        let p = path.to_str().unwrap();
        let _ = std::fs::remove_file(&path);
        exec(p, "CREATE TABLE t (id INTEGER PRIMARY KEY, blob TEXT)").unwrap();
        let vals: Vec<String> = (1..=500).map(|_| format!("('{}')", "x".repeat(100))).collect();
        exec(p, &format!("INSERT INTO t (blob) VALUES {}", vals.join(","))).unwrap();
        exec(p, "DELETE FROM t WHERE id > 10").unwrap();
        let big = std::fs::metadata(&path).unwrap().len();
        vacuum(p).unwrap();
        let small = std::fs::metadata(&path).unwrap().len();
        assert!(small <= big, "vacuum should not grow the file ({small} vs {big})");
        // dados preservados.
        let db = Db::open(std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(db.rows("t").unwrap().len(), 10);
    }

    /// Esquema vazio (para os testes que constroem statements à mão).
    fn empty_schema() -> SchemaDump {
        SchemaDump { tables: Vec::new(), indexes: Vec::new(), extra: Vec::new(), sequences: Vec::new() }
    }

    /// Esquema com uma única tabela (para os testes de serialização).
    fn schema_with(t: TableDump) -> SchemaDump {
        SchemaDump { tables: vec![t], indexes: Vec::new(), extra: Vec::new(), sequences: Vec::new() }
    }

    /// Cria um ficheiro de teste limpo num diretório temporário e devolve o caminho.
    fn fresh_db(name: &str) -> String {
        let dir = std::env::temp_dir().join("ayize_sqlite_params_ut");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(name);
        let _ = std::fs::remove_file(&path);
        path.to_str().unwrap().to_string()
    }

    // ── parâmetros ligados (`?`): à prova de injeção + round-trip tipado ──────────

    #[test]
    fn bound_string_is_stored_verbatim_not_executed() {
        // O caso clássico de injeção: uma string maliciosa ligada a um `?` tem de ficar
        // guardada como UM literal de texto — nunca executada como SQL. A tabela sobrevive.
        let p = fresh_db("inject.db");
        exec(&p, "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)").unwrap();
        exec(&p, "INSERT INTO t (name) VALUES ('safe')").unwrap();

        let evil = "'; DROP TABLE t; --";
        let n = exec_params(&p, "INSERT INTO t (name) VALUES (?)", &[Cell::Text(evil.to_string())]).unwrap();
        assert_eq!(n, 1);

        // a tabela continua a existir (não foi feito DROP) e tem AS DUAS linhas.
        let db = Db::open(std::fs::read(&p).unwrap()).unwrap();
        assert!(db.tables().unwrap().contains(&"t".to_string()), "table t must survive the injection attempt");
        let rows = db.rows("t").unwrap();
        assert_eq!(rows.len(), 2);
        // a string maliciosa ficou GUARDADA VERBATIM como texto.
        assert_eq!(rows[1][1], Cell::Text(evil.to_string()));

        // e lê-se de volta como um único valor, tal-e-qual, via SELECT com `?`.
        let (_c, got) = query_params(&p, "SELECT name FROM t WHERE name = ?", &[Cell::Text(evil.to_string())]).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0][0], Cell::Text(evil.to_string()));
    }

    #[test]
    fn typed_param_binding_round_trips() {
        // int / float / text / null / bool / blob ligados a `?` fazem round-trip exato.
        let p = fresh_db("typed.db");
        exec(&p, "CREATE TABLE v (id INTEGER PRIMARY KEY, i INT, f REAL, s TEXT, n TEXT, b INT, raw BLOB)").unwrap();
        exec_params(
            &p,
            "INSERT INTO v (i, f, s, n, b, raw) VALUES (?, ?, ?, ?, ?, ?)",
            &[
                Cell::Int(-42),
                Cell::Float(3.5),
                Cell::Text("o'brien".to_string()), // aspa interior: tem de continuar 1 só valor
                Cell::Null,
                // não há tipo bool em SQLite — representa-se como 0/1 (Int).
                Cell::Int(1),
                Cell::Blob(vec![0xde, 0xad, 0xbe, 0xef]),
            ],
        )
        .unwrap();

        let db = Db::open(std::fs::read(&p).unwrap()).unwrap();
        let row = &db.rows("v").unwrap()[0];
        assert_eq!(row[1], Cell::Int(-42));
        assert_eq!(row[2], Cell::Float(3.5));
        assert_eq!(row[3], Cell::Text("o'brien".to_string()));
        assert_eq!(row[4], Cell::Null);
        assert_eq!(row[5], Cell::Int(1));
        assert_eq!(row[6], Cell::Blob(vec![0xde, 0xad, 0xbe, 0xef]));
    }

    #[test]
    fn param_count_mismatch_is_an_error() {
        let p = fresh_db("mismatch.db");
        exec(&p, "CREATE TABLE t (id INTEGER PRIMARY KEY, a TEXT, b TEXT)").unwrap();
        // dois `?`, um só valor → erro claro, sem escrita.
        let e = exec_params(&p, "INSERT INTO t (a, b) VALUES (?, ?)", &[Cell::Text("x".into())]).unwrap_err();
        assert!(e.contains("parameter count mismatch"), "got: {e}");
        // zero `?`, um valor → também erro.
        let e2 = exec_params(&p, "INSERT INTO t (a, b) VALUES ('x', 'y')", &[Cell::Int(1)]).unwrap_err();
        assert!(e2.contains("parameter count mismatch"), "got: {e2}");
    }

    #[test]
    fn bound_params_work_in_where_update_delete() {
        let p = fresh_db("where.db");
        exec(&p, "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, age INT)").unwrap();
        exec_params(&p, "INSERT INTO t (name, age) VALUES (?, ?)", &[Cell::Text("Ana".into()), Cell::Int(30)]).unwrap();
        exec_params(&p, "INSERT INTO t (name, age) VALUES (?, ?)", &[Cell::Text("Bob".into()), Cell::Int(40)]).unwrap();

        let (_c, rows) = query_params(&p, "SELECT name FROM t WHERE age > ? ORDER BY name", &[Cell::Int(35)]).unwrap();
        assert_eq!(rows, vec![vec![Cell::Text("Bob".into())]]);

        let n = exec_params(&p, "UPDATE t SET age = ? WHERE name = ?", &[Cell::Int(31), Cell::Text("Ana".into())]).unwrap();
        assert_eq!(n, 1);
        let n = exec_params(&p, "DELETE FROM t WHERE age = ?", &[Cell::Int(40)]).unwrap();
        assert_eq!(n, 1);
    }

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
            autoincrement: false,
            without_rowid_pk: None,
            defaults: Vec::new(),
            not_null: Vec::new(),
            rows: vec![
                (1, vec![Cell::Int(1), Cell::Text("Ana".into()), Cell::Int(30)]),
                (2, vec![Cell::Int(2), Cell::Text("Bruno".into()), Cell::Null]),
            ],
        };
        let file = serialize(4096, &schema_with(t), None).unwrap();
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
            autoincrement: false,
            without_rowid_pk: None,
            defaults: Vec::new(),
            not_null: Vec::new(),
            rows,
        };
        let file = serialize(4096, &schema_with(t), None).unwrap();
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
            autoincrement: false,
            without_rowid_pk: None,
            defaults: Vec::new(),
            not_null: Vec::new(),
            rows: vec![(1, vec![Cell::Int(1), Cell::Text(big.clone())])],
        };
        let file = serialize(4096, &schema_with(t), None).unwrap();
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

    // ── WHERE engine ─────────────────────────────────────────────────────────

    /// Avalia uma expressão WHERE contra uma linha de teste.
    fn where_eval(sql: &str, rowid: i64, row: &[Cell], cols: &[&str]) -> Tri {
        let toks = tokenize(&format!("WHERE {sql}")).unwrap();
        let mut p = P { t: toks, i: 0 };
        let expr = parse_where(&mut p).unwrap().unwrap();
        let cols: Vec<String> = cols.iter().map(|s| s.to_string()).collect();
        let lookup = flat_ctx(rowid, row, &cols);
        let ctx = EvalCtx { lookup: &lookup, db: None, aff: &no_aff };
        eval_expr(&expr, &ctx).unwrap()
    }

    #[test]
    fn where_comparisons_numeric_and_text() {
        let cols = ["age", "name"];
        let row = [Cell::Int(30), Cell::Text("Ana".into())];
        assert_eq!(where_eval("age > 20", 1, &row, &cols), Tri::True);
        assert_eq!(where_eval("age >= 30", 1, &row, &cols), Tri::True);
        assert_eq!(where_eval("age < 30", 1, &row, &cols), Tri::False);
        assert_eq!(where_eval("age <= 29", 1, &row, &cols), Tri::False);
        assert_eq!(where_eval("age = 30", 1, &row, &cols), Tri::True);
        assert_eq!(where_eval("age == 30", 1, &row, &cols), Tri::True);
        assert_eq!(where_eval("age != 30", 1, &row, &cols), Tri::False);
        assert_eq!(where_eval("age <> 7", 1, &row, &cols), Tri::True);
        // texto lexicográfico
        assert_eq!(where_eval("name = 'Ana'", 1, &row, &cols), Tri::True);
        assert_eq!(where_eval("name < 'Bob'", 1, &row, &cols), Tri::True);
        // número vs float
        assert_eq!(where_eval("age > 29.5", 1, &row, &cols), Tri::True);
    }

    #[test]
    fn where_rowid_pseudo_column() {
        let cols = ["name"];
        let row = [Cell::Text("x".into())];
        assert_eq!(where_eval("rowid = 5", 5, &row, &cols), Tri::True);
        assert_eq!(where_eval("rowid <> 2", 5, &row, &cols), Tri::True);
    }

    #[test]
    fn where_null_handling() {
        let cols = ["score"];
        let row = [Cell::Null];
        // qualquer comparação com NULL é "unknown" (exclui a linha).
        assert_eq!(where_eval("score = 1", 1, &row, &cols), Tri::Unknown);
        assert_eq!(where_eval("score != 1", 1, &row, &cols), Tri::Unknown);
        assert_eq!(where_eval("score > 0", 1, &row, &cols), Tri::Unknown);
        assert_eq!(where_eval("score IS NULL", 1, &row, &cols), Tri::True);
        assert_eq!(where_eval("score IS NOT NULL", 1, &row, &cols), Tri::False);
        let row2 = [Cell::Int(9)];
        assert_eq!(where_eval("score IS NULL", 1, &row2, &cols), Tri::False);
        assert_eq!(where_eval("score IS NOT NULL", 1, &row2, &cols), Tri::True);
        // where_keeps só mantém quando True.
        let c = vec!["score".to_string()];
        let e = {
            let toks = tokenize("WHERE score = 1").unwrap();
            let mut p = P { t: toks, i: 0 };
            parse_where(&mut p).unwrap()
        };
        assert!(!where_keeps(&e, 1, &row, &c, &[]).unwrap());
    }

    #[test]
    fn where_and_or_not_precedence() {
        let cols = ["age", "active"];
        // age>30 AND active=1 OR age=10 → (age>30 AND active=1) OR age=10
        let r1 = [Cell::Int(40), Cell::Int(1)];
        let r2 = [Cell::Int(40), Cell::Int(0)];
        let r3 = [Cell::Int(10), Cell::Int(0)];
        let sql = "age > 30 AND active = 1 OR age = 10";
        assert_eq!(where_eval(sql, 1, &r1, &cols), Tri::True);
        assert_eq!(where_eval(sql, 1, &r2, &cols), Tri::False);
        assert_eq!(where_eval(sql, 1, &r3, &cols), Tri::True);
        // NOT liga mais que AND: NOT active=1 AND age>0 → (NOT active=1) AND age>0
        assert_eq!(where_eval("NOT active = 1 AND age > 0", 1, &r2, &cols), Tri::True);
        assert_eq!(where_eval("NOT active = 1 AND age > 0", 1, &r1, &cols), Tri::False);
        // parênteses alteram a precedência.
        assert_eq!(where_eval("age > 30 AND (active = 1 OR age = 40)", 1, &r2, &cols), Tri::True);
    }

    #[test]
    fn where_not_with_unknown() {
        let cols = ["x"];
        let row = [Cell::Null];
        // NOT (unknown) == unknown
        assert_eq!(where_eval("NOT x = 1", 1, &row, &cols), Tri::Unknown);
    }

    #[test]
    fn where_like() {
        let cols = ["name"];
        let ana = [Cell::Text("Ana".into())];
        let bob = [Cell::Text("Bob".into())];
        assert_eq!(where_eval("name LIKE 'A%'", 1, &ana, &cols), Tri::True);
        assert_eq!(where_eval("name LIKE 'A%'", 1, &bob, &cols), Tri::False);
        assert_eq!(where_eval("name LIKE '%a'", 1, &ana, &cols), Tri::True);
        assert_eq!(where_eval("name LIKE '_na'", 1, &ana, &cols), Tri::True);
        assert_eq!(where_eval("name LIKE '__a'", 1, &ana, &cols), Tri::True);
        assert_eq!(where_eval("name LIKE '_a'", 1, &ana, &cols), Tri::False);
        // case-insensitive ASCII (omissão do SQLite).
        assert_eq!(where_eval("name LIKE 'ana'", 1, &ana, &cols), Tri::True);
        assert_eq!(where_eval("name NOT LIKE 'B%'", 1, &ana, &cols), Tri::True);
        // LIKE sobre NULL → unknown.
        assert_eq!(where_eval("name LIKE 'A%'", 1, &[Cell::Null], &cols), Tri::Unknown);
    }

    #[test]
    fn like_match_unit() {
        assert!(like_match("a%", "abc"));
        assert!(like_match("%c", "abc"));
        assert!(like_match("%b%", "abc"));
        assert!(like_match("a_c", "abc"));
        assert!(!like_match("a_c", "abbc"));
        assert!(like_match("%", ""));
        assert!(like_match("", ""));
        assert!(!like_match("", "x"));
        assert!(like_match("ABC", "abc")); // ci
    }

    // ── SELECT (em memória, via reader) ──────────────────────────────────────

    /// Cria uma BD temporária com dados de teste e devolve o caminho.
    fn make_test_db(tag: &str) -> String {
        let dir = std::env::temp_dir().join("ayize_sqlite_select_ut");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!("{tag}.db"));
        let p = path.to_str().unwrap().to_string();
        let _ = std::fs::remove_file(&path);
        exec(&p, "CREATE TABLE u (id INTEGER PRIMARY KEY, name TEXT, age INT, score REAL)").unwrap();
        exec(
            &p,
            "INSERT INTO u (name, age, score) VALUES \
             ('Ana', 30, 9.5), ('Bruno', 25, 7.0), ('Alice', 41, NULL), ('Bia', 30, 3.0)",
        )
        .unwrap();
        p
    }

    #[test]
    fn select_star_and_projection() {
        let p = make_test_db("proj");
        let (cols, rows) = query(&p, "SELECT * FROM u ORDER BY id").unwrap();
        assert_eq!(cols, vec!["id", "name", "age", "score"]);
        assert_eq!(rows.len(), 4);
        let (cols, rows) = query(&p, "SELECT name, age FROM u ORDER BY id").unwrap();
        assert_eq!(cols, vec!["name", "age"]);
        assert_eq!(rows[0], vec![Cell::Text("Ana".into()), Cell::Int(30)]);
    }

    #[test]
    fn select_where_filters() {
        let p = make_test_db("where");
        let (_c, rows) = query(&p, "SELECT name FROM u WHERE age > 30 ORDER BY name").unwrap();
        assert_eq!(rows, vec![vec![Cell::Text("Alice".into())]]);
        let (_c, rows) = query(&p, "SELECT name FROM u WHERE name LIKE 'A%' ORDER BY name").unwrap();
        assert_eq!(rows, vec![vec![Cell::Text("Alice".into())], vec![Cell::Text("Ana".into())]]);
        let (_c, rows) = query(&p, "SELECT name FROM u WHERE score IS NOT NULL ORDER BY name").unwrap();
        assert_eq!(rows.len(), 3);
        let (_c, rows) =
            query(&p, "SELECT name FROM u WHERE age = 30 AND name LIKE 'B%' ORDER BY name").unwrap();
        assert_eq!(rows, vec![vec![Cell::Text("Bia".into())]]);
    }

    #[test]
    fn select_order_and_limit() {
        let p = make_test_db("orderlimit");
        let (_c, rows) = query(&p, "SELECT name FROM u ORDER BY name DESC").unwrap();
        let names: Vec<String> = rows.iter().map(|r| match &r[0] {
            Cell::Text(s) => s.clone(),
            _ => String::new(),
        }).collect();
        assert_eq!(names, vec!["Bruno", "Bia", "Ana", "Alice"]);
        let (_c, rows) = query(&p, "SELECT name FROM u ORDER BY age DESC LIMIT 2").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], vec![Cell::Text("Alice".into())]);
        // ORDER BY com NULLs (score) — NULL primeiro em ASC.
        let (_c, rows) = query(&p, "SELECT name FROM u ORDER BY score").unwrap();
        assert_eq!(rows[0], vec![Cell::Text("Alice".into())]); // score NULL
    }

    #[test]
    fn select_aggregations_no_group() {
        let p = make_test_db("agg");
        // COUNT(*) / COUNT(col) / SUM / AVG / MIN / MAX / TOTAL → uma linha.
        let (cols, rows) = query(&p, "SELECT COUNT(*), COUNT(score) FROM u").unwrap();
        assert_eq!(cols, vec!["COUNT(*)", "COUNT(score)"]);
        assert_eq!(rows, vec![vec![Cell::Int(4), Cell::Int(3)]]); // score tem 1 NULL
        let (_c, rows) = query(&p, "SELECT SUM(age), AVG(age), MIN(age), MAX(age) FROM u").unwrap();
        assert_eq!(rows[0][0], Cell::Int(126)); // 30+25+41+30
        assert_eq!(rows[0][1], Cell::Float(126.0 / 4.0));
        assert_eq!(rows[0][2], Cell::Int(25));
        assert_eq!(rows[0][3], Cell::Int(41));
        // SUM de coluna toda-NULL → NULL; TOTAL → 0.0.
        let (_c, rows) = query(&p, "SELECT SUM(score) FROM u WHERE score IS NULL").unwrap();
        assert_eq!(rows[0][0], Cell::Null);
        let (_c, rows) = query(&p, "SELECT TOTAL(score) FROM u WHERE score IS NULL").unwrap();
        assert_eq!(rows[0][0], Cell::Float(0.0));
    }

    #[test]
    fn select_group_by_having() {
        let p = make_test_db("group");
        // agrupa por age, conta; HAVING sobre o agregado.
        let (cols, rows) = query(&p, "SELECT age, COUNT(*) AS n FROM u GROUP BY age ORDER BY age").unwrap();
        assert_eq!(cols, vec!["age", "n"]);
        // ages: 25(1), 30(2), 41(1)
        assert_eq!(rows, vec![
            vec![Cell::Int(25), Cell::Int(1)],
            vec![Cell::Int(30), Cell::Int(2)],
            vec![Cell::Int(41), Cell::Int(1)],
        ]);
        let (_c, rows) = query(&p, "SELECT age, COUNT(*) AS n FROM u GROUP BY age HAVING n > 1").unwrap();
        assert_eq!(rows, vec![vec![Cell::Int(30), Cell::Int(2)]]);
    }

    #[test]
    fn select_inner_join_aliases() {
        let dir = std::env::temp_dir().join("ayize_sqlite_join_ut");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("j.db");
        let p = path.to_str().unwrap().to_string();
        let _ = std::fs::remove_file(&path);
        exec(&p, "CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT)").unwrap();
        exec(&p, "CREATE TABLE books (id INTEGER PRIMARY KEY, aid INT, title TEXT)").unwrap();
        exec(&p, "INSERT INTO authors (name) VALUES ('Ana'), ('Bob')").unwrap();
        exec(&p, "INSERT INTO books (aid, title) VALUES (1, 'X'), (1, 'Y'), (2, 'Z')").unwrap();
        let (cols, rows) = query(
            &p,
            "SELECT a.name, b.title FROM authors a JOIN books b ON a.id = b.aid ORDER BY b.title",
        )
        .unwrap();
        assert_eq!(cols, vec!["name", "title"]);
        assert_eq!(rows, vec![
            vec![Cell::Text("Ana".into()), Cell::Text("X".into())],
            vec![Cell::Text("Ana".into()), Cell::Text("Y".into())],
            vec![Cell::Text("Bob".into()), Cell::Text("Z".into())],
        ]);
        // JOIN + GROUP BY + COUNT.
        let (cols, rows) = query(
            &p,
            "SELECT a.name, COUNT(*) AS n FROM authors a JOIN books b ON a.id = b.aid GROUP BY a.name ORDER BY a.name",
        )
        .unwrap();
        assert_eq!(cols, vec!["name", "n"]);
        assert_eq!(rows, vec![
            vec![Cell::Text("Ana".into()), Cell::Int(2)],
            vec![Cell::Text("Bob".into()), Cell::Int(1)],
        ]);
    }

    #[test]
    fn select_multi_order_by() {
        let p = make_test_db("multiord");
        // ORDER BY age ASC, name DESC.
        let (_c, rows) = query(&p, "SELECT name, age FROM u ORDER BY age ASC, name DESC").unwrap();
        let names: Vec<String> = rows.iter().map(|r| match &r[0] {
            Cell::Text(s) => s.clone(),
            _ => String::new(),
        }).collect();
        // age 25:Bruno; age 30:Bia,Ana (name desc); age 41:Alice
        assert_eq!(names, vec!["Bruno", "Bia", "Ana", "Alice"]);
    }

    // ── SELECT extras (DISTINCT, OFFSET, OUTER JOIN, aritmética, subconsultas) ──

    #[test]
    fn select_distinct_dedups() {
        let p = make_test_db("distinct");
        // age tem 30 duas vezes → DISTINCT colapsa.
        let (_c, rows) = query(&p, "SELECT DISTINCT age FROM u ORDER BY age").unwrap();
        let ages: Vec<i64> = rows.iter().map(|r| match r[0] { Cell::Int(n) => n, _ => -1 }).collect();
        assert_eq!(ages, vec![25, 30, 41]);
        // sem DISTINCT são 4 linhas.
        let (_c, rows) = query(&p, "SELECT age FROM u").unwrap();
        assert_eq!(rows.len(), 4);
    }

    #[test]
    fn select_limit_offset_both_syntaxes() {
        let p = make_test_db("offset");
        // ORDER BY id; LIMIT 2 OFFSET 1 → 2.ª e 3.ª linhas.
        let (_c, rows) = query(&p, "SELECT id FROM u ORDER BY id LIMIT 2 OFFSET 1").unwrap();
        let ids: Vec<i64> = rows.iter().map(|r| match r[0] { Cell::Int(n) => n, _ => -1 }).collect();
        assert_eq!(ids, vec![2, 3]);
        // sintaxe `LIMIT m, n` (= OFFSET m LIMIT n).
        let (_c, rows) = query(&p, "SELECT id FROM u ORDER BY id LIMIT 1, 2").unwrap();
        let ids: Vec<i64> = rows.iter().map(|r| match r[0] { Cell::Int(n) => n, _ => -1 }).collect();
        assert_eq!(ids, vec![2, 3]);
        // OFFSET além do fim → vazio.
        let (_c, rows) = query(&p, "SELECT id FROM u ORDER BY id LIMIT 5 OFFSET 10").unwrap();
        assert!(rows.is_empty());
    }

    /// Cria duas tabelas com uma linha sem correspondência para testar LEFT JOIN.
    fn make_join_db(tag: &str) -> String {
        let dir = std::env::temp_dir().join("ayize_sqlite_ljoin_ut");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!("{tag}.db"));
        let p = path.to_str().unwrap().to_string();
        let _ = std::fs::remove_file(&path);
        exec(&p, "CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT)").unwrap();
        exec(&p, "CREATE TABLE books (id INTEGER PRIMARY KEY, aid INT, title TEXT)").unwrap();
        // Ana(1) e Bob(2); Carol(3) não tem livros.
        exec(&p, "INSERT INTO authors (name) VALUES ('Ana'), ('Bob'), ('Carol')").unwrap();
        exec(&p, "INSERT INTO books (aid, title) VALUES (1, 'X'), (1, 'Y'), (2, 'Z')").unwrap();
        p
    }

    #[test]
    fn select_left_join_fills_null() {
        let p = make_join_db("left");
        let (cols, rows) = query(
            &p,
            "SELECT a.name, b.title FROM authors a LEFT JOIN books b ON a.id = b.aid ORDER BY a.name, b.title",
        )
        .unwrap();
        assert_eq!(cols, vec!["name", "title"]);
        // Carol sem livros → title NULL.
        assert_eq!(rows, vec![
            vec![Cell::Text("Ana".into()), Cell::Text("X".into())],
            vec![Cell::Text("Ana".into()), Cell::Text("Y".into())],
            vec![Cell::Text("Bob".into()), Cell::Text("Z".into())],
            vec![Cell::Text("Carol".into()), Cell::Null],
        ]);
        // `LEFT OUTER JOIN` é equivalente.
        let (_c, rows2) = query(
            &p,
            "SELECT a.name, b.title FROM authors a LEFT OUTER JOIN books b ON a.id = b.aid ORDER BY a.name, b.title",
        )
        .unwrap();
        assert_eq!(rows2.len(), 4);
    }

    #[test]
    fn arith_div_is_integer_when_both_ints() {
        let p = make_test_db("arith");
        // 7/2 = 3 (divisão inteira); 7.0/2 = 3.5 (real); 7%3 = 1.
        let (_c, rows) = query(&p, "SELECT 7/2, 7.0/2, 7%3, 2+3*4 FROM u LIMIT 1").unwrap();
        assert_eq!(rows[0][0], Cell::Int(3));
        assert_eq!(rows[0][1], Cell::Float(3.5));
        assert_eq!(rows[0][2], Cell::Int(1));
        assert_eq!(rows[0][3], Cell::Int(14)); // precedência: 3*4 antes de +
        // divisão por zero → NULL.
        let (_c, rows) = query(&p, "SELECT 1/0 FROM u LIMIT 1").unwrap();
        assert_eq!(rows[0][0], Cell::Null);
        // menos unário e parênteses.
        let (_c, rows) = query(&p, "SELECT -(2+3) FROM u LIMIT 1").unwrap();
        assert_eq!(rows[0][0], Cell::Int(-5));
    }

    #[test]
    fn arith_in_select_and_order_by() {
        let dir = std::env::temp_dir().join("ayize_sqlite_arith_ut");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("a.db");
        let p = path.to_str().unwrap().to_string();
        let _ = std::fs::remove_file(&path);
        exec(&p, "CREATE TABLE items (id INTEGER PRIMARY KEY, price INT, qty INT)").unwrap();
        exec(&p, "INSERT INTO items (price, qty) VALUES (10, 2), (5, 5), (3, 1)").unwrap();
        // price*qty: 20, 25, 3 → ORDER BY DESC.
        let (cols, rows) = query(&p, "SELECT id, price*qty AS total FROM items ORDER BY total DESC").unwrap();
        assert_eq!(cols, vec!["id", "total"]);
        let totals: Vec<i64> = rows.iter().map(|r| match r[1] { Cell::Int(n) => n, _ => -1 }).collect();
        assert_eq!(totals, vec![25, 20, 3]);
    }

    #[test]
    fn string_concat() {
        let p = make_test_db("concat");
        let (_c, rows) = query(&p, "SELECT name || '!' FROM u WHERE name = 'Ana'").unwrap();
        assert_eq!(rows[0][0], Cell::Text("Ana!".into()));
        // NULL em qualquer lado → NULL.
        let (_c, rows) = query(&p, "SELECT score || 'x' FROM u WHERE name = 'Alice'").unwrap();
        assert_eq!(rows[0][0], Cell::Null);
        // número concatenado vira texto.
        let (_c, rows) = query(&p, "SELECT 'age=' || age FROM u WHERE name = 'Ana'").unwrap();
        assert_eq!(rows[0][0], Cell::Text("age=30".into()));
    }

    #[test]
    fn agg_over_expression() {
        let dir = std::env::temp_dir().join("ayize_sqlite_aggexpr_ut");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("a.db");
        let p = path.to_str().unwrap().to_string();
        let _ = std::fs::remove_file(&path);
        exec(&p, "CREATE TABLE s (id INTEGER PRIMARY KEY, a INT, b INT)").unwrap();
        exec(&p, "INSERT INTO s (a, b) VALUES (2, 3), (4, 5)").unwrap();
        // SUM(a*b) = 6 + 20 = 26.
        let (_c, rows) = query(&p, "SELECT SUM(a*b) FROM s").unwrap();
        assert_eq!(rows[0][0], Cell::Int(26));
    }

    #[test]
    fn scalar_subquery_in_where_and_select() {
        let p = make_test_db("scalar");
        // WHERE age = (SELECT MAX(age) ...) → Alice(41).
        let (_c, rows) = query(&p, "SELECT name FROM u WHERE age = (SELECT MAX(age) FROM u)").unwrap();
        assert_eq!(rows, vec![vec![Cell::Text("Alice".into())]]);
        // subconsulta escalar na projeção.
        let (_c, rows) = query(&p, "SELECT name, (SELECT COUNT(*) FROM u) AS total FROM u WHERE name = 'Ana'").unwrap();
        assert_eq!(rows[0][1], Cell::Int(4));
    }

    #[test]
    fn in_subquery_and_list() {
        let p = make_join_db("insub");
        // autores que TÊM livros: IN (SELECT aid FROM books).
        let (_c, rows) = query(
            &p,
            "SELECT name FROM authors WHERE id IN (SELECT aid FROM books) ORDER BY name",
        )
        .unwrap();
        assert_eq!(rows, vec![vec![Cell::Text("Ana".into())], vec![Cell::Text("Bob".into())]]);
        // NOT IN → Carol.
        let (_c, rows) = query(
            &p,
            "SELECT name FROM authors WHERE id NOT IN (SELECT aid FROM books) ORDER BY name",
        )
        .unwrap();
        assert_eq!(rows, vec![vec![Cell::Text("Carol".into())]]);
        // IN com lista literal.
        let (_c, rows) = query(&p, "SELECT name FROM authors WHERE id IN (1, 3) ORDER BY name").unwrap();
        assert_eq!(rows, vec![vec![Cell::Text("Ana".into())], vec![Cell::Text("Carol".into())]]);
    }

    #[test]
    fn exists_subquery() {
        let p = make_join_db("exists");
        // EXISTS correlacionado não é suportado; usamos EXISTS não-correlacionado.
        let (_c, rows) = query(
            &p,
            "SELECT name FROM authors WHERE EXISTS (SELECT 1 FROM books WHERE aid = 2) ORDER BY name",
        )
        .unwrap();
        // a subconsulta tem linhas → todos os autores passam.
        assert_eq!(rows.len(), 3);
        // EXISTS de um conjunto vazio → nenhum.
        let (_c, rows) = query(
            &p,
            "SELECT name FROM authors WHERE EXISTS (SELECT 1 FROM books WHERE aid = 99)",
        )
        .unwrap();
        assert!(rows.is_empty());
    }

    #[test]
    fn subquery_in_from() {
        let p = make_test_db("fromsub");
        let (cols, rows) = query(
            &p,
            "SELECT s.name FROM (SELECT name, age FROM u WHERE age >= 30) AS s ORDER BY s.name",
        )
        .unwrap();
        assert_eq!(cols, vec!["name"]);
        let names: Vec<String> = rows.iter().map(|r| match &r[0] { Cell::Text(t) => t.clone(), _ => String::new() }).collect();
        assert_eq!(names, vec!["Alice", "Ana", "Bia"]);
    }

    #[test]
    fn arith_int_division_semantics_unit() {
        // documenta a escolha: `/` inteiro quando ambos inteiros; real se algum real.
        assert_eq!(apply_arith(ArithOp::Div, &Cell::Int(7), &Cell::Int(2)).unwrap(), Cell::Int(3));
        assert_eq!(apply_arith(ArithOp::Div, &Cell::Int(-7), &Cell::Int(2)).unwrap(), Cell::Int(-3));
        assert_eq!(apply_arith(ArithOp::Div, &Cell::Float(7.0), &Cell::Int(2)).unwrap(), Cell::Float(3.5));
        assert_eq!(apply_arith(ArithOp::Div, &Cell::Int(1), &Cell::Int(0)).unwrap(), Cell::Null);
        assert_eq!(apply_arith(ArithOp::Mod, &Cell::Int(7), &Cell::Int(3)).unwrap(), Cell::Int(1));
        assert_eq!(apply_arith(ArithOp::Add, &Cell::Int(2), &Cell::Null).unwrap(), Cell::Null);
        assert_eq!(apply_arith(ArithOp::Concat, &Cell::Text("a".into()), &Cell::Int(3)).unwrap(), Cell::Text("a3".into()));
    }

    #[test]
    fn delete_update_with_rich_where() {
        let mut schema = empty_schema();
        apply_sql(&mut schema, "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, age INT, active INT)").unwrap();
        apply_sql(
            &mut schema,
            "INSERT INTO t (name, age, active) VALUES ('Ana', 30, 1), ('Bob', 40, 0), ('Cid', 20, 1), ('Dan', 50, 1)",
        )
        .unwrap();
        // UPDATE com AND/OR
        let n = apply_sql(&mut schema, "UPDATE t SET active = 0 WHERE age > 35 AND active = 1").unwrap();
        assert_eq!(n, 1); // só Dan (Bob já está 0)
        // DELETE com LIKE / OR
        let n = apply_sql(&mut schema, "DELETE FROM t WHERE name LIKE 'A%' OR age < 25").unwrap();
        assert_eq!(n, 2); // Ana, Cid
        assert_eq!(schema.tables[0].rows.len(), 2);
    }

    /// Validação cruzada do WHERE/SELECT contra o `sqlite3` do Python (gated).
    #[test]
    fn integration_python_where_select() {
        if std::env::var("AYIZE_SQLITE_PY").is_err() {
            return;
        }
        let dir = std::env::temp_dir().join("ayize_sqlite_where_it");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("w.db");
        let p = path.to_str().unwrap();
        let _ = std::fs::remove_file(&path);
        exec(p, "CREATE TABLE u (id INTEGER PRIMARY KEY, name TEXT, age INT, score REAL)").unwrap();
        exec(
            p,
            "INSERT INTO u (name, age, score) VALUES \
             ('Ana', 30, 9.5), ('Bruno', 25, 7.0), ('Alice', 41, NULL), ('Bia', 30, 3.0), ('xavier', 33, 1.0)",
        )
        .unwrap();
        let cases = [
            "SELECT id,name FROM u WHERE age > 30 AND score IS NOT NULL ORDER BY id",
            "SELECT name FROM u WHERE name LIKE 'A%' ORDER BY name",
            "SELECT name,score FROM u WHERE score IS NOT NULL ORDER BY score DESC",
            "SELECT id FROM u WHERE id <> 2 OR name = 'xavier' ORDER BY id",
            "SELECT * FROM u WHERE age >= 30 ORDER BY id LIMIT 3",
        ];
        for q in cases {
            let (cols, rows) = query(p, q).unwrap();
            let ours = rows_to_py_repr(&cols, &rows);
            let theirs = python_query(p, q);
            assert_eq!(ours, theirs, "mismatch for: {q}");
        }
    }

    #[cfg(test)]
    fn rows_to_py_repr(_cols: &[String], rows: &[Vec<Cell>]) -> Vec<Vec<String>> {
        rows.iter()
            .map(|r| {
                r.iter()
                    .map(|c| match c {
                        Cell::Null => "None".to_string(),
                        Cell::Int(n) => n.to_string(),
                        Cell::Float(f) => format!("{f:?}"),
                        Cell::Text(s) => s.clone(),
                        Cell::Blob(b) => format!("{b:?}"),
                    })
                    .collect()
            })
            .collect()
    }

    #[cfg(test)]
    fn python_query(path: &str, sql: &str) -> Vec<Vec<String>> {
        let code = "import sqlite3,sys\n\
                    c=sqlite3.connect(sys.argv[1])\n\
                    rows=c.execute(sys.argv[2]).fetchall()\n\
                    def f(v):\n\
                    \x20if v is None: return 'None'\n\
                    \x20if isinstance(v,float): return repr(v)\n\
                    \x20if isinstance(v,bytes): return repr(list(v))\n\
                    \x20return str(v)\n\
                    for r in rows:\n\
                    \x20print('\\t'.join(f(v) for v in r))\n";
        let out = std::process::Command::new("python3")
            .arg("-c")
            .arg(code)
            .arg(path)
            .arg(sql)
            .output()
            .expect("run python3");
        assert!(out.status.success(), "python failed: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| l.split('\t').map(|s| s.to_string()).collect())
            .collect()
    }

    // ── WITHOUT ROWID ────────────────────────────────────────────────────────

    #[test]
    fn without_rowid_round_trip_single_pk() {
        let dir = std::env::temp_dir().join("ayize_sqlite_wro_ut");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("wro1.db");
        let p = path.to_str().unwrap().to_string();
        let _ = std::fs::remove_file(&path);
        exec(&p, "CREATE TABLE kv (k TEXT PRIMARY KEY, v INT) WITHOUT ROWID").unwrap();
        exec(&p, "INSERT INTO kv (k, v) VALUES ('b', 2), ('a', 1), ('c', 3)").unwrap();
        // lê de volta — ordenado pela PK (k) na B-tree de índice.
        let db = Db::open(std::fs::read(&path).unwrap()).unwrap();
        let rows = db.rows("kv").unwrap();
        assert_eq!(rows, vec![
            vec![Cell::Text("a".into()), Cell::Int(1)],
            vec![Cell::Text("b".into()), Cell::Int(2)],
            vec![Cell::Text("c".into()), Cell::Int(3)],
        ]);
        // UPDATE / DELETE.
        exec(&p, "UPDATE kv SET v = 20 WHERE k = 'b'").unwrap();
        exec(&p, "DELETE FROM kv WHERE k = 'a'").unwrap();
        let db = Db::open(std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(db.rows("kv").unwrap(), vec![
            vec![Cell::Text("b".into()), Cell::Int(20)],
            vec![Cell::Text("c".into()), Cell::Int(3)],
        ]);
        // PK duplicada → erro (não corrompe).
        assert!(exec(&p, "INSERT INTO kv (k, v) VALUES ('c', 9)").is_err());
    }

    #[test]
    fn without_rowid_column_reorder_and_composite() {
        // colunas não-PK antes da PK + PK composta → ordem física PK-primeiro deve
        // reordenar de volta para a ordem lógica declarada na leitura.
        let dir = std::env::temp_dir().join("ayize_sqlite_wro2_ut");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("wro2.db");
        let p = path.to_str().unwrap().to_string();
        let _ = std::fs::remove_file(&path);
        exec(&p, "CREATE TABLE t (a TEXT, b INT, c TEXT, PRIMARY KEY(c, a)) WITHOUT ROWID").unwrap();
        exec(&p, "INSERT INTO t (a, b, c) VALUES ('aa', 9, 'cc'), ('zz', 1, 'aa')").unwrap();
        let db = Db::open(std::fs::read(&path).unwrap()).unwrap();
        let rows = db.rows("t").unwrap();
        // ordenado pela PK (c, a): ('zz',1,'aa') antes de ('aa',9,'cc').
        assert_eq!(rows, vec![
            vec![Cell::Text("zz".into()), Cell::Int(1), Cell::Text("aa".into())],
            vec![Cell::Text("aa".into()), Cell::Int(9), Cell::Text("cc".into())],
        ]);
    }

    #[test]
    fn without_rowid_multi_page() {
        // muitas linhas → B-tree de índice com folhas + interiores (divisores promovidos).
        let dir = std::env::temp_dir().join("ayize_sqlite_wro3_ut");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("wro3.db");
        let p = path.to_str().unwrap().to_string();
        let _ = std::fs::remove_file(&path);
        exec(&p, "CREATE TABLE t (k INT PRIMARY KEY, v TEXT) WITHOUT ROWID").unwrap();
        let vals: Vec<String> = (1..=2000).map(|i| format!("({i}, '{}')", "x".repeat(20))).collect();
        exec(&p, &format!("INSERT INTO t (k, v) VALUES {}", vals.join(","))).unwrap();
        let db = Db::open(std::fs::read(&path).unwrap()).unwrap();
        let rows = db.rows("t").unwrap();
        assert_eq!(rows.len(), 2000);
        assert_eq!(rows[0][0], Cell::Int(1));
        assert_eq!(rows[1999][0], Cell::Int(2000));
    }

    /// Lê uma tabela `WITHOUT ROWID` criada pelo `sqlite3` do Python (gated). Garante que o
    /// leitor descodifica o layout real do SQLite (não só o que nós próprios escrevemos).
    #[test]
    fn integration_python_without_rowid_read() {
        if std::env::var("AYIZE_SQLITE_PY").is_err() {
            return;
        }
        let dir = std::env::temp_dir().join("ayize_sqlite_wro_pyread");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("pyr.db");
        let p = path.to_str().unwrap().to_string();
        let _ = std::fs::remove_file(&path);
        let code = "import sqlite3,sys,os\n\
                    p=sys.argv[1]\n\
                    c=sqlite3.connect(p)\n\
                    c.execute('CREATE TABLE t (a TEXT, b INT, c TEXT, PRIMARY KEY(b)) WITHOUT ROWID')\n\
                    for i in range(1,1001):\n\
                    \x20c.execute('INSERT INTO t VALUES (?,?,?)',(f'n{i}', i, 'v'*((i%30)+1)))\n\
                    c.commit()\n";
        let out = std::process::Command::new("python3").arg("-c").arg(code).arg(&p).output().expect("run python3");
        assert!(out.status.success(), "python create failed: {}", String::from_utf8_lossy(&out.stderr));
        let db = Db::open(std::fs::read(&path).unwrap()).unwrap();
        let rows = db.rows("t").unwrap();
        assert_eq!(rows.len(), 1000);
        // ordenado por b (PK); coluna lógica 0 = a, 1 = b, 2 = c (c = 'v'*((i%30)+1)).
        assert_eq!(rows[0], vec![Cell::Text("n1".into()), Cell::Int(1), Cell::Text("vv".into())]);
        assert_eq!(rows[999][1], Cell::Int(1000));
    }

    /// Cria/insere uma tabela `WITHOUT ROWID` via Ayize e valida com Python:
    /// `PRAGMA integrity_check = ok` + conteúdo correto (gated).
    #[test]
    fn integration_python_without_rowid_write() {
        if std::env::var("AYIZE_SQLITE_PY").is_err() {
            return;
        }
        let dir = std::env::temp_dir().join("ayize_sqlite_wro_pywrite");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("pyw.db");
        let p = path.to_str().unwrap().to_string();
        let _ = std::fs::remove_file(&path);
        exec(&p, "CREATE TABLE t (a TEXT, b INT, c TEXT, PRIMARY KEY(b)) WITHOUT ROWID").unwrap();
        let vals: Vec<String> = (1..=500).map(|i| format!("('n{i}', {i}, 'v{i}')")).collect();
        exec(&p, &format!("INSERT INTO t (a, b, c) VALUES {}", vals.join(","))).unwrap();
        let code = "import sqlite3,sys\n\
                    c=sqlite3.connect(sys.argv[1])\n\
                    assert c.execute('PRAGMA integrity_check').fetchone()[0]=='ok', 'integrity'\n\
                    rows=c.execute('SELECT a,b,c FROM t ORDER BY b').fetchall()\n\
                    assert len(rows)==500, len(rows)\n\
                    assert rows[0]==('n1',1,'v1'), rows[0]\n\
                    assert rows[499]==('n500',500,'v500'), rows[499]\n\
                    print('OK')";
        let out = std::process::Command::new("python3").arg("-c").arg(code).arg(&p).output().expect("run python3");
        assert!(out.status.success(), "python validation failed: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// Validação cruzada de agregações / GROUP BY / HAVING / JOIN / multi-ORDER contra o
    /// `sqlite3` do Python (gated).
    #[test]
    fn integration_python_select_rich() {
        if std::env::var("AYIZE_SQLITE_PY").is_err() {
            return;
        }
        let dir = std::env::temp_dir().join("ayize_sqlite_rich_it");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("rich.db");
        let p = path.to_str().unwrap().to_string();
        let _ = std::fs::remove_file(&path);
        exec(&p, "CREATE TABLE u (id INTEGER PRIMARY KEY, dept TEXT, age INT, score REAL)").unwrap();
        exec(
            &p,
            "INSERT INTO u (dept, age, score) VALUES \
             ('eng', 30, 9.5), ('eng', 25, 7.0), ('sales', 41, 2.0), ('sales', 30, 3.0), ('eng', 33, 1.0)",
        )
        .unwrap();
        exec(&p, "CREATE TABLE d (name TEXT, region TEXT)").unwrap();
        exec(&p, "INSERT INTO d (name, region) VALUES ('eng', 'N'), ('sales', 'S')").unwrap();
        let cases = [
            "SELECT COUNT(*), SUM(age), AVG(age), MIN(score), MAX(score) FROM u",
            "SELECT dept, COUNT(*) AS n, AVG(age) AS a FROM u GROUP BY dept ORDER BY dept",
            "SELECT dept, COUNT(*) AS n FROM u GROUP BY dept HAVING n > 2 ORDER BY dept",
            "SELECT age, score FROM u ORDER BY age ASC, score DESC",
            "SELECT u.id, d.region FROM u JOIN d ON u.dept = d.name ORDER BY u.id",
            "SELECT d.region, COUNT(*) AS n FROM u JOIN d ON u.dept = d.name GROUP BY d.region ORDER BY d.region",
        ];
        for q in cases {
            let (cols, rows) = query(&p, q).unwrap();
            let ours = rows_to_py_repr(&cols, &rows);
            let theirs = python_query(&p, q);
            assert_eq!(ours, theirs, "mismatch for: {q}");
        }
    }

    /// Validação cruzada dos *extras* (DISTINCT, OFFSET, LEFT JOIN, aritmética, `||`, scalar
    /// subquery, IN (SELECT…), EXISTS, FROM (SELECT…)) contra o `sqlite3` do Python (gated).
    #[test]
    fn integration_python_select_extras() {
        if std::env::var("AYIZE_SQLITE_PY").is_err() {
            return;
        }
        let dir = std::env::temp_dir().join("ayize_sqlite_extras_it");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("ex.db");
        let p = path.to_str().unwrap().to_string();
        let _ = std::fs::remove_file(&path);
        exec(&p, "CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT)").unwrap();
        exec(&p, "CREATE TABLE books (id INTEGER PRIMARY KEY, aid INT, price INT, qty INT, title TEXT)").unwrap();
        exec(&p, "INSERT INTO authors (name) VALUES ('Ana'), ('Bob'), ('Carol')").unwrap();
        exec(
            &p,
            "INSERT INTO books (aid, price, qty, title) VALUES \
             (1, 10, 2, 'X'), (1, 5, 5, 'Y'), (2, 3, 1, 'Z'), (2, 3, 4, 'Z')",
        )
        .unwrap();
        let cases = [
            // DISTINCT
            "SELECT DISTINCT price FROM books ORDER BY price",
            "SELECT DISTINCT aid, price FROM books ORDER BY aid, price",
            // LIMIT/OFFSET (ambas as sintaxes)
            "SELECT id FROM books ORDER BY id LIMIT 2 OFFSET 1",
            "SELECT id FROM books ORDER BY id LIMIT 1, 2",
            // LEFT JOIN com NULLs (Carol não tem livros)
            "SELECT a.name, b.title FROM authors a LEFT JOIN books b ON a.id = b.aid ORDER BY a.name, b.title",
            // aritmética em SELECT + ORDER BY
            "SELECT id, price*qty AS total FROM books ORDER BY total DESC, id",
            "SELECT 7/2, 7.0/2, 7%3, 2+3*4, -(1+2) FROM books LIMIT 1",
            // concatenação
            "SELECT title || '-' || aid FROM books ORDER BY id",
            "SELECT 'p=' || price FROM books ORDER BY id",
            // agregação sobre expressão
            "SELECT aid, SUM(price*qty) AS rev FROM books GROUP BY aid ORDER BY aid",
            // subconsulta escalar
            "SELECT name FROM authors WHERE id = (SELECT MAX(aid) FROM books)",
            "SELECT id, (SELECT COUNT(*) FROM books) AS n FROM books ORDER BY id LIMIT 1",
            // IN (SELECT…) / NOT IN
            "SELECT name FROM authors WHERE id IN (SELECT aid FROM books) ORDER BY name",
            "SELECT name FROM authors WHERE id NOT IN (SELECT aid FROM books) ORDER BY name",
            // EXISTS (não-correlacionado)
            "SELECT name FROM authors WHERE EXISTS (SELECT 1 FROM books WHERE aid = 2) ORDER BY name",
            // FROM (SELECT…)
            "SELECT s.aid, s.total FROM (SELECT aid, price*qty AS total FROM books) AS s ORDER BY s.total DESC, s.aid",
        ];
        for q in cases {
            let (cols, rows) = query(&p, q).unwrap();
            let ours = rows_to_py_repr(&cols, &rows);
            let theirs = python_query(&p, q);
            assert_eq!(ours, theirs, "mismatch for: {q}");
        }
    }

    #[test]
    fn sql_create_insert_update_delete() {
        let mut schema = empty_schema();
        apply_sql(&mut schema, "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, active INT)").unwrap();
        let n = apply_sql(&mut schema, "INSERT INTO t (name, active) VALUES ('a', 1), ('b', 0)").unwrap();
        assert_eq!(n, 2);
        assert_eq!(schema.tables[0].rows.len(), 2);
        assert_eq!(schema.tables[0].rows[0].0, 1); // rowid auto
        let n = apply_sql(&mut schema, "UPDATE t SET active = 1 WHERE name = 'b'").unwrap();
        assert_eq!(n, 1);
        let n = apply_sql(&mut schema, "DELETE FROM t WHERE id = 1").unwrap();
        assert_eq!(n, 1);
        assert_eq!(schema.tables[0].rows.len(), 1);
        assert_eq!(schema.tables[0].rows[0].1[1], Cell::Text("b".into()));
    }

    // ── AUTOINCREMENT / índices / UNIQUE ─────────────────────────────────────

    #[test]
    fn autoincrement_rowid_monotonic() {
        let mut schema = empty_schema();
        apply_sql(&mut schema, "CREATE TABLE t (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT)").unwrap();
        assert!(schema.tables[0].autoincrement);
        apply_sql(&mut schema, "INSERT INTO t (name) VALUES ('a'), ('b'), ('c')").unwrap();
        assert_eq!(stored_seq(&schema, "t"), 3);
        // apaga a última linha; o seq NÃO recua.
        apply_sql(&mut schema, "DELETE FROM t WHERE id = 3").unwrap();
        assert_eq!(stored_seq(&schema, "t"), 3);
        // novo INSERT não reutiliza o rowid 3 → vai para 4.
        apply_sql(&mut schema, "INSERT INTO t (name) VALUES ('d')").unwrap();
        let last = schema.tables[0].rows.iter().map(|(r, _)| *r).max().unwrap();
        assert_eq!(last, 4);
        assert_eq!(stored_seq(&schema, "t"), 4);
    }

    #[test]
    fn unique_index_rejects_duplicate() {
        let mut schema = empty_schema();
        apply_sql(&mut schema, "CREATE TABLE u (id INTEGER PRIMARY KEY, email TEXT)").unwrap();
        apply_sql(&mut schema, "CREATE UNIQUE INDEX ix_email ON u (email)").unwrap();
        assert_eq!(schema.indexes.len(), 1);
        assert!(schema.indexes[0].unique);
        apply_sql(&mut schema, "INSERT INTO u (email) VALUES ('a@x'), ('b@x')").unwrap();
        // duplicado → erro.
        let e = apply_sql(&mut schema, "INSERT INTO u (email) VALUES ('a@x')").unwrap_err();
        assert!(e.contains("UNIQUE constraint failed"), "got: {e}");
        // NULLs são distintos: vários NULL não colidem.
        apply_sql(&mut schema, "INSERT INTO u (email) VALUES (NULL), (NULL)").unwrap();
    }

    /// Round-trip pelo leitor próprio: serializa um esquema com índice + AUTOINCREMENT,
    /// reabre, e confirma que as definições (índice, seq, autoincrement) são recuperadas.
    /// (As páginas de índice não são lidas — são re-derivadas; validamos a B-tree de índice
    /// contra o Python no teste integração.)
    #[test]
    fn schema_round_trip_via_reader() {
        let mut schema = empty_schema();
        apply_sql(&mut schema, "CREATE TABLE u (id INTEGER PRIMARY KEY AUTOINCREMENT, email TEXT)").unwrap();
        apply_sql(&mut schema, "CREATE UNIQUE INDEX ix_email ON u (email)").unwrap();
        apply_sql(&mut schema, "CREATE INDEX ix_id ON u (id)").unwrap();
        apply_sql(&mut schema, "INSERT INTO u (email) VALUES ('a@x'), ('b@x')").unwrap();
        let file = serialize(4096, &schema, None).unwrap();
        let db = Db::open(file).unwrap();
        let dump = db.dump_full().unwrap();
        // tabela + dados.
        assert_eq!(dump.tables.len(), 1);
        assert!(dump.tables[0].autoincrement);
        assert_eq!(dump.tables[0].rows.len(), 2);
        // índices recuperados (nome, unique, colunas).
        let mut ix: Vec<_> = dump.indexes.iter().map(|i| (i.name.clone(), i.unique, i.columns.clone())).collect();
        ix.sort();
        assert_eq!(ix, vec![
            ("ix_email".to_string(), true, vec!["email".to_string()]),
            ("ix_id".to_string(), false, vec!["id".to_string()]),
        ]);
        // sqlite_sequence recuperado (seq = maior rowid usado = 2).
        assert_eq!(dump.sequences, vec![("u".to_string(), 2)]);
    }

    #[test]
    fn index_key_order_nulls_first_then_num_text_blob() {
        // ordem total de chaves: NULL < número < texto < blob; rowid desempata.
        let mut keys = [
            (vec![Cell::Text("b".into())], 1i64),
            (vec![Cell::Null], 2),
            (vec![Cell::Int(5)], 3),
            (vec![Cell::Blob(vec![0])], 4),
            (vec![Cell::Text("a".into())], 5),
            (vec![Cell::Int(-1)], 6),
        ];
        keys.sort_by(|(ka, ra), (kb, rb)| cmp_index_key(ka, kb, *ra, *rb));
        let rids: Vec<i64> = keys.iter().map(|(_, r)| *r).collect();
        assert_eq!(rids, vec![2, 6, 3, 5, 1, 4]);
    }

    #[test]
    fn index_key_rowid_tiebreak() {
        let a = [Cell::Int(7)];
        let b = [Cell::Int(7)];
        assert_eq!(cmp_index_key(&a, &b, 1, 2), std::cmp::Ordering::Less);
        assert_eq!(cmp_index_key(&a, &b, 5, 5), std::cmp::Ordering::Equal);
    }

    #[test]
    fn drop_index_and_drop_table_cascade() {
        let mut schema = empty_schema();
        apply_sql(&mut schema, "CREATE TABLE t (id INTEGER PRIMARY KEY, x TEXT)").unwrap();
        apply_sql(&mut schema, "CREATE INDEX ix ON t (x)").unwrap();
        assert_eq!(schema.indexes.len(), 1);
        apply_sql(&mut schema, "DROP INDEX ix").unwrap();
        assert_eq!(schema.indexes.len(), 0);
        // DROP TABLE também remove índices e sequência da tabela.
        apply_sql(&mut schema, "CREATE INDEX ix2 ON t (x)").unwrap();
        apply_sql(&mut schema, "DROP TABLE t").unwrap();
        assert!(schema.tables.is_empty());
        assert!(schema.indexes.is_empty());
    }

    /// Validação cruzada AUTOINCREMENT + índice/UNIQUE + round-trip, contra o `sqlite3`
    /// do Python (gated por `AYIZE_SQLITE_PY`).
    #[test]
    fn integration_python_schema() {
        if std::env::var("AYIZE_SQLITE_PY").is_err() {
            return;
        }
        let dir = std::env::temp_dir().join("ayize_sqlite_schema_it");
        let _ = std::fs::create_dir_all(&dir);

        // (a) AUTOINCREMENT: insere, apaga a última, insere de novo → não reutiliza.
        {
            let path = dir.join("ai.db");
            let p = path.to_str().unwrap();
            let _ = std::fs::remove_file(&path);
            exec(p, "CREATE TABLE t (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT)").unwrap();
            exec(p, "INSERT INTO t (name) VALUES ('a'), ('b'), ('c')").unwrap();
            exec(p, "DELETE FROM t WHERE id = 3").unwrap();
            exec(p, "INSERT INTO t (name) VALUES ('d')").unwrap();
            let code = "import sqlite3,sys\n\
                        c=sqlite3.connect(sys.argv[1])\n\
                        assert c.execute('PRAGMA integrity_check').fetchone()[0]=='ok'\n\
                        ids=[r[0] for r in c.execute('SELECT id FROM t ORDER BY id')]\n\
                        assert ids==[1,2,4], ids\n\
                        seq=c.execute(\"SELECT seq FROM sqlite_sequence WHERE name='t'\").fetchone()[0]\n\
                        assert seq==4, seq\n\
                        print('OK')";
            let out = std::process::Command::new("python3").arg("-c").arg(code).arg(p).output().expect("python3");
            assert!(out.status.success(), "AUTOINCREMENT validation failed: {}", String::from_utf8_lossy(&out.stderr));
        }

        // (b) UNIQUE index: rejeita duplicado; Python confirma índice + integridade + uso.
        {
            let path = dir.join("uq.db");
            let p = path.to_str().unwrap();
            let _ = std::fs::remove_file(&path);
            exec(p, "CREATE TABLE u (id INTEGER PRIMARY KEY, email TEXT)").unwrap();
            exec(p, "CREATE UNIQUE INDEX ix_email ON u (email)").unwrap();
            exec(p, "INSERT INTO u (email) VALUES ('a@x'), ('b@x')").unwrap();
            let dup = exec(p, "INSERT INTO u (email) VALUES ('a@x')");
            assert!(dup.is_err(), "duplicate should be rejected");
            assert!(dup.unwrap_err().contains("UNIQUE"));
            let code = "import sqlite3,sys\n\
                        c=sqlite3.connect(sys.argv[1])\n\
                        assert c.execute('PRAGMA integrity_check').fetchone()[0]=='ok'\n\
                        il=c.execute('PRAGMA index_list(u)').fetchall()\n\
                        assert any(r[1]=='ix_email' and r[2]==1 for r in il), il\n\
                        plan=c.execute(\"EXPLAIN QUERY PLAN SELECT id FROM u WHERE email='b@x'\").fetchall()\n\
                        assert any('ix_email' in str(r) for r in plan), plan\n\
                        rid=c.execute(\"SELECT id FROM u WHERE email='b@x'\").fetchone()[0]\n\
                        assert rid==2, rid\n\
                        print('OK')";
            let out = std::process::Command::new("python3").arg("-c").arg(code).arg(p).output().expect("python3");
            assert!(out.status.success(), "UNIQUE validation failed: {}", String::from_utf8_lossy(&out.stderr));
        }

        // (c) round-trip: BD criada pelo Python (índice + AUTOINCREMENT), INSERT via Ayize,
        //     reaberta no Python → integridade ok, índice presente, dados corretos.
        {
            let path = dir.join("rt.db");
            let p = path.to_str().unwrap();
            let _ = std::fs::remove_file(&path);
            let setup = "import sqlite3,sys\n\
                         c=sqlite3.connect(sys.argv[1])\n\
                         c.execute('CREATE TABLE t (id INTEGER PRIMARY KEY AUTOINCREMENT, k TEXT)')\n\
                         c.execute('CREATE INDEX ix_k ON t (k)')\n\
                         c.execute(\"INSERT INTO t (k) VALUES ('x'),('y')\")\n\
                         c.commit()";
            let out = std::process::Command::new("python3").arg("-c").arg(setup).arg(p).output().expect("python3");
            assert!(out.status.success(), "python setup failed: {}", String::from_utf8_lossy(&out.stderr));
            exec(p, "INSERT INTO t (k) VALUES ('z')").unwrap();
            let code = "import sqlite3,sys\n\
                        c=sqlite3.connect(sys.argv[1])\n\
                        assert c.execute('PRAGMA integrity_check').fetchone()[0]=='ok'\n\
                        il=c.execute('PRAGMA index_list(t)').fetchall()\n\
                        assert any(r[1]=='ix_k' for r in il), il\n\
                        rows=c.execute('SELECT id,k FROM t ORDER BY id').fetchall()\n\
                        assert rows==[(1,'x'),(2,'y'),(3,'z')], rows\n\
                        seq=c.execute(\"SELECT seq FROM sqlite_sequence WHERE name='t'\").fetchone()[0]\n\
                        assert seq==3, seq\n\
                        print('OK')";
            let out = std::process::Command::new("python3").arg("-c").arg(code).arg(p).output().expect("python3");
            assert!(out.status.success(), "round-trip validation failed: {}", String::from_utf8_lossy(&out.stderr));
        }

        // (d) índice multi-página: muitas linhas forçam folhas + interiores no índice; a
        //     B-tree reconstruída tem de passar `integrity_check` e ter todas as entradas.
        {
            let path = dir.join("bigidx.db");
            let p = path.to_str().unwrap();
            let _ = std::fs::remove_file(&path);
            exec(p, "CREATE TABLE t (id INTEGER PRIMARY KEY, n INT)").unwrap();
            exec(p, "CREATE INDEX ix_n ON t (n)").unwrap();
            // 30000 entradas → folhas + DOIS níveis de interiores (raiz com vários filhos).
            let mut vals = String::new();
            for i in 0..30000 {
                if i > 0 {
                    vals.push(',');
                }
                vals.push_str(&format!("({})", i * 3));
            }
            exec(p, &format!("INSERT INTO t (n) VALUES {vals}")).unwrap();
            let code = "import sqlite3,sys\n\
                        c=sqlite3.connect(sys.argv[1])\n\
                        assert c.execute('PRAGMA integrity_check').fetchone()[0]=='ok'\n\
                        assert c.execute('SELECT count(*) FROM t').fetchone()[0]==30000\n\
                        plan=c.execute('EXPLAIN QUERY PLAN SELECT id FROM t WHERE n=4500').fetchall()\n\
                        assert any('ix_n' in str(r) for r in plan), plan\n\
                        assert c.execute('SELECT id FROM t WHERE n=4500').fetchone()[0]==1501\n\
                        assert c.execute('SELECT count(*) FROM t WHERE n>45000').fetchone()[0]==14999\n\
                        print('OK')";
            let out = std::process::Command::new("python3").arg("-c").arg(code).arg(p).output().expect("python3");
            assert!(out.status.success(), "multi-page index validation failed: {}", String::from_utf8_lossy(&out.stderr));
        }
    }

    // ── regressões da auditoria (writer: lock, restrições, reescrita, WAL, temp) ─────────

    /// Diretório de teste novo e vazio.
    fn audit_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ayize_sqlite_audit_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Corre o CLI `sqlite3` (o oráculo); `None` se não estiver instalado.
    fn sqlite3(db: &std::path::Path, sql: &str) -> Option<String> {
        let out = std::process::Command::new("sqlite3").arg(db).arg(sql).output().ok()?;
        assert!(out.status.success(), "sqlite3 failed on `{sql}`: {}", String::from_utf8_lossy(&out.stderr));
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    fn assert_integrity(db: &std::path::Path) {
        if let Some(r) = sqlite3(db, "PRAGMA integrity_check") {
            assert_eq!(r, "ok", "integrity_check failed");
        }
    }

    /// Render de uma célula como o CLI `sqlite3` a imprime.
    fn render(c: &Cell) -> String {
        match c {
            Cell::Null => String::new(),
            Cell::Int(n) => n.to_string(),
            Cell::Float(f) => format_float_sqlite(*f),
            Cell::Text(t) => t.clone(),
            Cell::Blob(b) => String::from_utf8_lossy(b).into_owned(),
        }
    }

    fn render_rows(rows: &[Vec<Cell>]) -> String {
        rows.iter().map(|r| r.iter().map(render).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn audit_sum_overflow_is_an_error_like_sqlite3() {
        let dir = audit_dir("sum");
        let path = dir.join("s.db");
        let p = path.to_str().unwrap();
        exec(p, "CREATE TABLE o (v INTEGER)").unwrap();
        exec(p, "INSERT INTO o VALUES (9223372036854775807), (1)").unwrap();
        // antes: 9223372036854775808.0 em silêncio.
        assert!(query(p, "SELECT SUM(v) FROM o").unwrap_err().contains("integer overflow"));
        // TOTAL/AVG nunca dão overflow (são reais), como no sqlite3.
        let (_c, rows) = query(p, "SELECT TOTAL(v) FROM o").unwrap();
        assert_eq!(rows[0][0], Cell::Float(9223372036854775808.0));
        // soma exacta perto do limite continua inteira (antes passava por f64).
        exec(p, "CREATE TABLE e (v INTEGER)").unwrap();
        exec(p, "INSERT INTO e VALUES (9007199254740993), (1)").unwrap();
        let (_c, rows) = query(p, "SELECT SUM(v) FROM e").unwrap();
        assert_eq!(rows[0][0], Cell::Int(9007199254740994));
        // um real presente → resultado real (como o sqlite3: 1.5+1.5 = 3.0, não 3).
        exec(p, "CREATE TABLE f (v REAL)").unwrap();
        exec(p, "INSERT INTO f VALUES (1.5), (1.5)").unwrap();
        let (_c, rows) = query(p, "SELECT SUM(v) FROM f").unwrap();
        assert_eq!(rows[0][0], Cell::Float(3.0));
        if let Ok(out) = std::process::Command::new("sqlite3").arg(&path).arg("SELECT SUM(v) FROM o").output() {
            assert!(String::from_utf8_lossy(&out.stderr).contains("integer overflow"));
            assert_eq!(sqlite3(&path, "SELECT SUM(v) FROM e").unwrap(), "9007199254740994");
            assert_eq!(sqlite3(&path, "SELECT SUM(v) FROM f").unwrap(), "3.0");
        }
    }

    #[test]
    fn audit_column_affinity_matches_sqlite3() {
        let dir = audit_dir("aff");
        let path = dir.join("a.db");
        let p = path.to_str().unwrap();
        exec(p, "CREATE TABLE t (id INTEGER PRIMARY KEY, n INT, s TEXT, r REAL, x NUMERIC, b BLOB)").unwrap();
        exec(p, "INSERT INTO t VALUES (1, '1', 5, '2.5', '3.0', '7')").unwrap();
        exec(p, "INSERT INTO t VALUES (2, 1, 'abc', 3, '1e3', 7)").unwrap();
        exec(p, "INSERT INTO t VALUES ('3', ' 42 ', 6, 'x', '007', NULL)").unwrap();
        // valores guardados com a afinidade da coluna
        let (_c, rows) = query(p, "SELECT id, n, s, r, x, b FROM t ORDER BY id").unwrap();
        assert_eq!(rows[0], vec![Cell::Int(1), Cell::Int(1), Cell::Text("5".into()), Cell::Float(2.5), Cell::Int(3), Cell::Text("7".into())]);
        assert_eq!(rows[2][1], Cell::Int(42));
        assert_eq!(rows[2][4], Cell::Int(7));
        exec(p, "UPDATE t SET s = 9 WHERE id = 2").unwrap();
        let queries = [
            "SELECT id, n, s, r, x, b FROM t ORDER BY id",
            "SELECT id FROM t WHERE n = '1' ORDER BY id",
            "SELECT id FROM t WHERE s > 5 ORDER BY id",
            "SELECT id FROM t WHERE n > 'a' ORDER BY id",
            "SELECT id FROM t WHERE n <> 'zzz' ORDER BY id",
            "SELECT id FROM t WHERE x = 3 ORDER BY id",
            "SELECT id FROM t WHERE x = '1000' ORDER BY id",
            "SELECT id FROM t WHERE x = '007' ORDER BY id",
            "SELECT id FROM t WHERE b = 7 ORDER BY id",
            "SELECT id FROM t WHERE b = '7' ORDER BY id",
            "SELECT id FROM t WHERE s IN (5, 6) ORDER BY id",
            "SELECT id FROM t WHERE id = '2'",
            "SELECT id FROM t WHERE r < 'b' ORDER BY id",
            "SELECT SUM(n), TOTAL(n), AVG(n), SUM(r) FROM t",
        ];
        let expected = [
            "1|1|5|2.5|3|7\n2|1|9|3.0|1000|7\n3|42|6|x|7|",
            "1\n2",
            "2\n3",
            "",
            "1\n2\n3",
            "1",
            "2",
            "3",
            "2",
            "1",
            "1\n3",
            "2",
            "1\n2",
            "44|44.0|14.6666666666667|5.5",
        ];
        for (q, want) in queries.iter().zip(expected) {
            let (_c, rows) = query(p, q).unwrap_or_else(|e| panic!("{q}: {e}"));
            assert_eq!(render_rows(&rows), want, "ayize: {q}");
            if let Some(got) = sqlite3(&path, q) {
                assert_eq!(got, want, "sqlite3 oracle disagrees with the expected value for: {q}");
            }
        }
        assert_integrity(&path);
    }

    #[test]
    fn audit_having_and_subquery_affinity_match_sqlite3() {
        let dir = audit_dir("aff2");
        let path = dir.join("h.db");
        let p = path.to_str().unwrap();
        exec(p, "CREATE TABLE t (id INTEGER PRIMARY KEY, g TEXT, n INT)").unwrap();
        exec(p, "INSERT INTO t VALUES (1, '1', 5), (2, '1', 6), (3, '2', 7)").unwrap();
        let cases = [
            ("SELECT g, SUM(n) FROM t GROUP BY g HAVING g = 1", "1|11"),
            ("SELECT g FROM t GROUP BY g HAVING g IN (2)", "2"),
            ("SELECT id FROM (SELECT id, g FROM t) AS s WHERE g = 2", "3"),
            ("SELECT id FROM (SELECT * FROM t) AS s WHERE n = '6'", "2"),
            ("SELECT id FROM t WHERE id IN (SELECT g FROM t) ORDER BY id", "1\n2"),
            ("SELECT id FROM t WHERE id = (SELECT g FROM t WHERE id = 3)", "2"),
        ];
        for (q, want) in cases {
            let (_c, rows) = query(p, q).unwrap_or_else(|e| panic!("{q}: {e}"));
            assert_eq!(render_rows(&rows), want, "ayize: {q}");
            if let Some(got) = sqlite3(&path, q) {
                assert_eq!(got, want, "sqlite3 oracle disagrees for: {q}");
            }
        }
    }

    #[test]
    fn audit_batches_are_one_rewrite_and_scale() {
        let dir = audit_dir("batch");
        let path = dir.join("b.db");
        let p = path.to_str().unwrap();
        exec(p, "CREATE TABLE t (id INTEGER PRIMARY KEY, email TEXT UNIQUE, n INT)").unwrap();
        // 60k linhas num só exec_many (antes: 60k reescritas, ou um VALUES com O(k·n))
        let rows: Vec<Vec<Cell>> = (1..=60_000).map(|i| vec![Cell::Text(format!("u{i}@x.ao")), Cell::Int(i)]).collect();
        let t0 = std::time::Instant::now();
        assert_eq!(exec_many(p, "INSERT INTO t (email, n) VALUES (?, ?)", &rows).unwrap(), 60_000);
        let bulk = t0.elapsed();
        assert!(bulk < std::time::Duration::from_secs(20), "bulk load took {bulk:?}");
        // uma INSERT avulsa sobre 60k linhas com UNIQUE (antes 3.9 s com o teste O(n²))
        let t0 = std::time::Instant::now();
        exec(p, "INSERT INTO t (email, n) VALUES ('new@x.ao', 0)").unwrap();
        let one = t0.elapsed();
        assert!(one < std::time::Duration::from_secs(5), "single insert took {one:?}");
        eprintln!("exec_many 60k rows: {bulk:?}; one INSERT at 60k rows: {one:?}");
        // um lote com um duplicado falha INTEIRO e o ficheiro fica intacto
        let before = std::fs::read(&path).unwrap();
        let bad = vec![vec![Cell::Text("a@x".into()), Cell::Int(1)], vec![Cell::Text("u5@x.ao".into()), Cell::Int(2)]];
        assert!(exec_many(p, "INSERT INTO t (email, n) VALUES (?, ?)", &bad).unwrap_err().contains("UNIQUE"));
        let dup_id = vec![vec![Cell::Int(7), Cell::Text("z@x".into())]];
        assert!(exec_many(p, "INSERT INTO t (id, email) VALUES (?, ?)", &dup_id).unwrap_err().contains("UNIQUE"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        // rowids alocados como no sqlite3 mesmo com DELETE no meio do lote
        exec(p, "CREATE TABLE r (id INTEGER PRIMARY KEY, v INT)").unwrap();
        let ops = vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(3)]];
        exec_many(p, "INSERT INTO r (v) VALUES (?); DELETE FROM r WHERE v = 3", &ops).unwrap();
        let (_c, got) = query(p, "SELECT id, v FROM r ORDER BY id").unwrap();
        assert_eq!(got, vec![vec![Cell::Int(1), Cell::Int(1)], vec![Cell::Int(2), Cell::Int(2)]]);
        // BEGIN/COMMIT/ROLLBACK dentro de um exec
        exec(p, "BEGIN; INSERT INTO r (v) VALUES (10); ROLLBACK; BEGIN TRANSACTION; INSERT INTO r (v) VALUES (11); COMMIT").unwrap();
        let (_c, got) = query(p, "SELECT v FROM r WHERE v >= 10").unwrap();
        assert_eq!(got, vec![vec![Cell::Int(11)]]);
        assert!(exec(p, "BEGIN; INSERT INTO r (v) VALUES (12)").unwrap_err().contains("not committed"));
        assert!(exec(p, "COMMIT").is_err());
        assert_integrity(&path);
        if let Some(n) = sqlite3(&path, "SELECT count(*) FROM t") {
            assert_eq!(n, "60001");
        }
    }

    #[test]
    fn audit_without_rowid_pk_check_is_not_quadratic() {
        let mut t = TableDump {
            name: "w".into(),
            sql: "CREATE TABLE w (k INT PRIMARY KEY, v INT) WITHOUT ROWID".into(),
            columns: vec!["k".into(), "v".into()],
            ipk: None,
            autoincrement: false,
            without_rowid_pk: Some(vec![0]),
            defaults: Vec::new(),
            not_null: Vec::new(),
            rows: (0..100_000).map(|i| (i, vec![Cell::Int(i), Cell::Int(0)])).collect(),
        };
        let schema = |t: &TableDump| SchemaDump { tables: vec![t.clone()], indexes: Vec::new(), extra: Vec::new(), sequences: Vec::new() };
        let t0 = std::time::Instant::now();
        assert!(check_without_rowid_pk(&schema(&t), "w").is_ok());
        assert!(t0.elapsed() < std::time::Duration::from_secs(5));
        t.rows.push((100_000, vec![Cell::Int(5), Cell::Int(1)]));
        assert!(check_without_rowid_pk(&schema(&t), "w").unwrap_err().contains("UNIQUE"));
    }

    #[test]
    fn audit_concurrent_writers_lose_no_acknowledged_insert() {
        let dir = audit_dir("conc");
        let path = dir.join("c.db");
        let p = path.to_str().unwrap().to_string();
        exec(&p, "CREATE TABLE t (id INTEGER PRIMARY KEY AUTOINCREMENT, w INT)").unwrap();
        let handles: Vec<_> = (0..6)
            .map(|i| {
                let p = p.clone();
                std::thread::spawn(move || {
                    let mut ok = 0u64;
                    for _ in 0..25 {
                        if let Ok(n) = exec(&p, &format!("INSERT INTO t (w) VALUES ({i})")) {
                            ok += n;
                        }
                    }
                    ok
                })
            })
            .collect();
        let acked: u64 = handles.into_iter().map(|h| h.join().unwrap()).sum();
        let (_c, rows) = query(&p, "SELECT COUNT(*) FROM t").unwrap();
        assert_eq!(acked, 150, "every insert should succeed (they are serialized, not failed)");
        assert_eq!(rows[0][0], Cell::Int(acked as i64), "acknowledged inserts were lost");
        assert_integrity(&path);
    }

    #[test]
    fn audit_duplicate_rowid_and_constraints_are_errors() {
        let dir = audit_dir("cons");
        let path = dir.join("c.db");
        let p = path.to_str().unwrap();
        exec(p, "CREATE TABLE c (id INTEGER PRIMARY KEY, nif TEXT UNIQUE NOT NULL, pais TEXT DEFAULT 'AO', n INT DEFAULT -5)")
            .unwrap();
        exec(p, "INSERT INTO c (id, nif) VALUES (1, '007')").unwrap();
        let before = std::fs::read(&path).unwrap();
        // INTEGER PRIMARY KEY duplicada (no mesmo statement e contra o ficheiro).
        assert!(exec(p, "INSERT INTO c (id, nif) VALUES (1, 'x')").unwrap_err().contains("UNIQUE constraint failed: c.id"));
        assert!(exec(p, "INSERT INTO c (id, nif) VALUES (5, 'a'), (5, 'b')").unwrap_err().contains("UNIQUE"));
        assert!(exec(p, "UPDATE c SET id = 'abc' WHERE id = 1").unwrap_err().contains("datatype mismatch"));
        // UNIQUE implícito (coluna) e NOT NULL.
        assert!(exec(p, "INSERT INTO c (id, nif) VALUES (2, '007')").unwrap_err().contains("UNIQUE constraint failed"));
        assert!(exec(p, "INSERT INTO c (id, nif) VALUES (3, NULL)").unwrap_err().contains("NOT NULL constraint failed: c.nif"));
        assert!(exec(p, "INSERT INTO c (id) VALUES (4)").unwrap_err().contains("NOT NULL"));
        assert_eq!(std::fs::read(&path).unwrap(), before, "a rejected statement must not touch the file");
        // DEFAULT literal aplicado às colunas omitidas.
        exec(p, "INSERT INTO c (id, nif) VALUES (2, '008')").unwrap();
        let (_c, rows) = query(p, "SELECT pais, n FROM c WHERE id = 2").unwrap();
        assert_eq!(rows, vec![vec![Cell::Text("AO".into()), Cell::Int(-5)]]);
        // CHECK não é avaliado → a tabela é recusada; DEFAULT não-constante omitido → erro.
        assert!(exec(p, "CREATE TABLE k (id INTEGER PRIMARY KEY, s INT CHECK (s >= 0))").unwrap_err().contains("CHECK"));
        exec(p, "CREATE TABLE d (id INTEGER PRIMARY KEY, ts TEXT DEFAULT CURRENT_TIMESTAMP)").unwrap();
        assert!(exec(p, "INSERT INTO d (id) VALUES (1)").unwrap_err().contains("cannot evaluate"));
        exec(p, "INSERT INTO d (id, ts) VALUES (1, 'now')").unwrap();
        assert_integrity(&path);
        if let Some(il) = sqlite3(&path, "SELECT name FROM sqlite_master WHERE type='index' AND sql IS NULL") {
            assert_eq!(il, "sqlite_autoindex_c_1");
        }
    }

    #[test]
    fn audit_sqlite3_created_db_round_trips_with_autoindexes_and_defaults() {
        let dir = audit_dir("rt");
        let path = dir.join("g.db");
        let p = path.to_str().unwrap();
        let setup = "PRAGMA user_version=42; PRAGMA application_id=1234; \
            CREATE TABLE p (code TEXT PRIMARY KEY, a INT, b TEXT UNIQUE, c INT, UNIQUE(a, c)); \
            CREATE TABLE q (id INTEGER NOT NULL PRIMARY KEY, v TEXT); \
            CREATE INDEX ix_a ON p(a); \
            INSERT INTO p VALUES ('AO', 1, 'x', 1), ('NA', 2, 'y', 2); INSERT INTO q VALUES (7, 'seven'); \
            ALTER TABLE q ADD COLUMN status TEXT NOT NULL DEFAULT 'active';";
        if sqlite3(&path, setup).is_none() {
            return; // sem CLI sqlite3: o oráculo não está disponível
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        exec(p, "INSERT INTO p (code, a, b, c) VALUES ('BR', 3, 'z', 3)").unwrap();
        assert!(exec(p, "INSERT INTO p (code, a, b, c) VALUES ('AO', 9, 'w', 9)").unwrap_err().contains("UNIQUE"));
        assert!(exec(p, "INSERT INTO p (code, a, b, c) VALUES ('ZZ', 9, 'x', 9)").unwrap_err().contains("UNIQUE"));
        assert!(exec(p, "INSERT INTO p (code, a, b, c) VALUES ('ZY', 1, 'q', 1)").unwrap_err().contains("UNIQUE"));
        exec(p, "INSERT INTO q (id, v) VALUES (8, 'eight')").unwrap();
        assert_integrity(&path);
        assert_eq!(sqlite3(&path, "PRAGMA user_version").unwrap(), "42");
        assert_eq!(sqlite3(&path, "PRAGMA application_id").unwrap(), "1234");
        assert_eq!(sqlite3(&path, "SELECT id || ':' || status FROM q ORDER BY id").unwrap(), "7:active\n8:active");
        assert_eq!(sqlite3(&path, "SELECT count(*) FROM p").unwrap(), "3");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "original file mode must be preserved");
        }
    }

    #[test]
    fn audit_unreproducible_schemas_are_refused_and_file_untouched() {
        let dir = audit_dir("refuse");
        let cases = [
            ("trigger", "CREATE TABLE t(id INTEGER PRIMARY KEY, v INT); CREATE TABLE a(x); \
                         CREATE TRIGGER tr AFTER INSERT ON t BEGIN INSERT INTO a VALUES(new.id); END;", "trigger"),
            ("desc", "CREATE TABLE t(id INTEGER PRIMARY KEY, v INT); CREATE INDEX ix ON t(v DESC); INSERT INTO t VALUES(1,5),(2,20);", "DESC"),
            ("partial", "CREATE TABLE t(id INTEGER PRIMARY KEY, v INT); CREATE INDEX ix ON t(v) WHERE v > 10;", "WHERE"),
            ("collate", "CREATE TABLE t(id INTEGER PRIMARY KEY, v TEXT COLLATE NOCASE UNIQUE);", "COLLATE"),
            ("wal", "PRAGMA journal_mode=WAL; CREATE TABLE t(id INTEGER PRIMARY KEY, v INT);", "WAL"),
        ];
        for (name, setup, needle) in cases {
            let path = dir.join(format!("{name}.db"));
            if sqlite3(&path, setup).is_none() {
                return;
            }
            let before = std::fs::read(&path).unwrap();
            let e = exec(path.to_str().unwrap(), "INSERT INTO t (id, v) VALUES (99, 1)").unwrap_err();
            assert!(e.contains(needle), "{name}: expected `{needle}` in: {e}");
            assert_eq!(std::fs::read(&path).unwrap(), before, "{name}: file must be untouched");
        }
        // CHECK em tabela existente: só a ESCRITA nessa tabela é recusada.
        let path = dir.join("check.db");
        sqlite3(&path, "CREATE TABLE t(id INTEGER PRIMARY KEY, v INT CHECK (v >= 0)); CREATE TABLE o(id INTEGER PRIMARY KEY);");
        assert!(exec(path.to_str().unwrap(), "INSERT INTO t (id, v) VALUES (1, -5)").unwrap_err().contains("CHECK"));
        exec(path.to_str().unwrap(), "INSERT INTO o (id) VALUES (1)").unwrap();
        assert_integrity(&path);
    }

    #[test]
    fn audit_wal_and_hot_journal_sidecars_are_refused() {
        let dir = audit_dir("side");
        let path = dir.join("s.db");
        let p = path.to_str().unwrap();
        exec(p, "CREATE TABLE t (id INTEGER PRIMARY KEY)").unwrap();
        let before = std::fs::read(&path).unwrap();
        std::fs::write(dir.join("s.db-wal"), b"").unwrap();
        assert!(exec(p, "INSERT INTO t (id) VALUES (1)").unwrap_err().contains("WAL"));
        std::fs::write(dir.join("s.db-wal"), b"walframes").unwrap();
        assert!(query(p, "SELECT * FROM t").unwrap_err().contains("WAL"));
        std::fs::remove_file(dir.join("s.db-wal")).unwrap();
        std::fs::write(dir.join("s.db-journal"), b"journal").unwrap();
        assert!(exec(p, "INSERT INTO t (id) VALUES (1)").unwrap_err().contains("hot journal"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        // um -journal VAZIO (modo TRUNCATE/PERSIST após commit) não é quente.
        std::fs::write(dir.join("s.db-journal"), b"").unwrap();
        exec(p, "INSERT INTO t (id) VALUES (1)").unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn audit_symlinks_are_written_through_and_temp_files_never_followed() {
        let dir = audit_dir("sym");
        let real = dir.join("real.db");
        let link = dir.join("link.db");
        exec(real.to_str().unwrap(), "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        // armadilhas com o esquema de nomes antigo (pid + contador): nunca podem ser seguidas.
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"VICTIM").unwrap();
        for seq in 0..64 {
            let _ = std::os::unix::fs::symlink(&victim, dir.join(format!("real.db.ayize-tmp.{}.{seq}", std::process::id())));
        }
        exec(link.to_str().unwrap(), "INSERT INTO t (v) VALUES ('via-link')").unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "symlink must survive");
        assert_eq!(std::fs::read(&victim).unwrap(), b"VICTIM", "planted symlink was followed");
        let (_c, rows) = query(real.to_str().unwrap(), "SELECT v FROM t").unwrap();
        assert_eq!(rows, vec![vec![Cell::Text("via-link".into())]]);
        assert_integrity(&real);
    }

}
