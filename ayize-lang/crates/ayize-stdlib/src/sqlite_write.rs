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
//! `DROP TABLE`/`DROP INDEX`, `WHERE` rico), **AUTOINCREMENT** (via `sqlite_sequence`,
//! rowid monotónico), **índices** (`CREATE [UNIQUE] INDEX` — B-trees reconstruídas de
//! raiz a cada escrita, com `UNIQUE` aplicado em INSERT/UPDATE), **tabelas `WITHOUT ROWID`**
//! (armazenadas na B-tree de índice da PRIMARY KEY, ordenadas/únicas pela PK) e a
//! **preservação** de triggers/views (copiados verbatim, rootpage 0). O `SELECT` (em
//! memória) é rico: agregações, `GROUP BY`/`HAVING`, `JOIN` e `ORDER BY` multi-coluna.

use crate::sqlite::{parse_columns, Cell, Db, IndexDef, SchemaDump, TableDump};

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

// ── índices: ordenação de chaves + B-tree de índice ──────────────────────────
//
// A B-tree de um índice é **derivada por completo** das linhas da tabela + a definição
// `CREATE INDEX` — por isso é reconstruída de raiz a cada escrita (nunca lemos páginas de
// índice). Cada entrada é um registo `(valores_indexados..., rowid)`, ordenado pela ordem
// de chave do SQLite (collation BINARY; NULLs primeiro). Folha = `0x0a`, interior = `0x02`.

/// Chave de ordenação total de uma célula, igual à collation BINARY do SQLite:
/// NULL < números < texto (bytes) < blobs. Espelha `cmp_for_order` do SELECT.
fn index_cell_order(c: &Cell) -> (u8, f64, &[u8]) {
    match c {
        Cell::Null => (0, 0.0, &[]),
        Cell::Int(n) => (1, *n as f64, &[]),
        Cell::Float(f) => (1, *f, &[]),
        Cell::Text(s) => (2, 0.0, s.as_bytes()),
        Cell::Blob(b) => (3, 0.0, b.as_slice()),
    }
}

fn cmp_index_cell(a: &Cell, b: &Cell) -> std::cmp::Ordering {
    let (ka, na, ba) = index_cell_order(a);
    let (kb, nb, bb) = index_cell_order(b);
    ka.cmp(&kb)
        .then_with(|| na.partial_cmp(&nb).unwrap_or(std::cmp::Ordering::Equal))
        .then_with(|| ba.cmp(bb))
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
fn assemble_index_leaf(page_size: usize, cells: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    let mut page = vec![0u8; page_size];
    page[0] = 0x0a;
    let n = cells.len();
    page[3..5].copy_from_slice(&(n as u16).to_be_bytes());
    let ptr_end = 8 + n * 2;
    let mut content = page_size;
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
fn assemble_index_interior(page_size: usize, group: &[(usize, Option<Vec<u8>>)]) -> Result<Vec<u8>, String> {
    let mut page = vec![0u8; page_size];
    page[0] = 0x02;
    let ncells = group.len() - 1;
    page[3..5].copy_from_slice(&(ncells as u16).to_be_bytes());
    let right = group[group.len() - 1].0 as u32;
    page[8..12].copy_from_slice(&right.to_be_bytes());
    let ptr_end = 12 + ncells * 2;
    let mut content = page_size;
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
        let page = assemble_index_leaf(page_size, cur_cells)?;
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
            let page = assemble_index_interior(page_size, &group)?;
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

/// Serializa o esquema completo (tabelas + índices + triggers/views + sqlite_sequence)
/// num ficheiro SQLite válido. As B-trees de índice são **reconstruídas de raiz** a partir
/// das linhas das tabelas; triggers/views são copiados verbatim (rootpage 0).
fn serialize(page_size: usize, schema: &SchemaDump) -> Result<Vec<u8>, String> {
    let tables = &schema.tables;
    let mut pager = Pager::new(page_size);
    // Linhas de sqlite_master: (rowid, [type, name, tbl_name, rootpage, sql]).
    let mut schema_rows: Vec<Vec<Cell>> = Vec::new();
    let push_master = |rows: &mut Vec<Vec<Cell>>, typ: &str, name: &str, tbl: &str, root: i64, sql: &str| {
        rows.push(vec![
            Cell::Text(typ.into()),
            Cell::Text(name.into()),
            Cell::Text(tbl.into()),
            Cell::Int(root),
            Cell::Text(sql.into()),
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
            build_table_btree(&mut pager, &recs)?
        };
        push_master(&mut schema_rows, "table", &t.name, &t.name, root as i64, &t.sql);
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
        push_master(&mut schema_rows, "table", "sqlite_sequence", "sqlite_sequence", root as i64, seq_sql);
    }

    // 3) índices → B-trees reconstruídas de raiz a partir das linhas da tabela.
    for ix in &schema.indexes {
        let t = tables.iter().find(|t| t.name.eq_ignore_ascii_case(&ix.table));
        let t = match t {
            Some(t) => t,
            None => return Err(format!("sqlite write: index `{}` references unknown table `{}`", ix.name, ix.table)),
        };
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
        // monta as entradas (valores indexados..., rowid) e ordena pela ordem de chave.
        let mut entries: Vec<(Vec<Cell>, i64)> = t
            .rows
            .iter()
            .map(|(rid, row)| {
                let key: Vec<Cell> = col_idx.iter().map(|&i| row.get(i).cloned().unwrap_or(Cell::Null)).collect();
                (key, *rid)
            })
            .collect();
        entries.sort_by(|(ka, ra), (kb, rb)| cmp_index_key(ka, kb, *ra, *rb));
        let recs: Vec<Vec<u8>> = entries
            .iter()
            .map(|(key, rid)| {
                let mut cells = key.clone();
                cells.push(Cell::Int(*rid));
                encode_record(&cells, None)
            })
            .collect();
        let root = build_index_btree(&mut pager, &recs)?;
        push_master(&mut schema_rows, "index", &ix.name, &ix.table, root as i64, &ix.sql);
    }

    // 4) triggers/views preservados verbatim (rootpage 0; sem B-tree própria).
    for e in &schema.extra {
        push_master(&mut schema_rows, &e.typ, &e.name, &e.tbl_name, 0, &e.sql);
    }

    // 5) sqlite_master na página 1 (folha única — v1; erro claro se não couber).
    let master_cells: Vec<Vec<u8>> = schema_rows
        .iter()
        .enumerate()
        .map(|(i, cells)| build_leaf_cell(&mut pager, (i + 1) as i64, &encode_record(cells, None)))
        .collect();
    let page1 = assemble_leaf(page_size, 100, &master_cells)
        .map_err(|_| "sqlite write: schema (sqlite_master) does not fit one page — too many objects".to_string())?;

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
    Punct(char),    // ( ) , ; * = .
    Op(CmpOp),      // < <= > >= != <> (= é Punct('='); == normaliza para Eq)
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
        } else if matches!(c, b'(' | b')' | b',' | b';' | b'*' | b'.') {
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

/// Aplica uma sequência de statements ao esquema (em memória). Devolve linhas afetadas.
fn apply_sql(schema: &mut SchemaDump, sql: &str) -> Result<u64, String> {
    let toks = tokenize(sql)?;
    let mut p = P { t: toks, i: 0 };
    let mut affected = 0u64;
    while p.peek().is_some() {
        // ignora `;` vazios
        if matches!(p.peek(), Some(Tok::Punct(';'))) {
            p.i += 1;
            continue;
        }
        affected += apply_one(schema, &mut p)?;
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
        let mut seen: Vec<Vec<Cell>> = Vec::new();
        for (_rid, row) in &t.rows {
            let key: Vec<Cell> = col_idx.iter().map(|&i| row.get(i).cloned().unwrap_or(Cell::Null)).collect();
            // NULLs distintos: se algum componente for NULL, a chave nunca colide.
            if key.iter().any(|c| matches!(c, Cell::Null)) {
                continue;
            }
            if seen.iter().any(|k| keys_equal(k, &key)) {
                return Err(format!("sqlite write: UNIQUE constraint failed: index `{}` on table `{}`", ix.name, table));
            }
            seen.push(key);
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
    let mut seen: Vec<Vec<Cell>> = Vec::new();
    for (_k, row) in &t.rows {
        let key: Vec<Cell> = pk.iter().map(|&i| row.get(i).cloned().unwrap_or(Cell::Null)).collect();
        if key.iter().any(|c| matches!(c, Cell::Null)) {
            return Err(format!(
                "sqlite write: NOT NULL constraint failed: PRIMARY KEY column of WITHOUT ROWID table `{table}`"
            ));
        }
        if seen.iter().any(|k| keys_equal(k, &key)) {
            return Err(format!(
                "sqlite write: UNIQUE constraint failed: PRIMARY KEY of WITHOUT ROWID table `{table}`"
            ));
        }
        seen.push(key);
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

/// Operandos de uma comparação.
#[derive(Debug, Clone)]
enum Operand {
    /// Referência a uma coluna (resolvida para um índice; `rowid` → índice especial).
    Col(String),
    /// Literal (int/float/texto/NULL/blob).
    Lit(Cell),
}

/// Árvore de sintaxe de uma expressão WHERE.
#[derive(Debug, Clone)]
enum Expr {
    Cmp(Operand, CmpOp, Operand),
    IsNull(Operand, bool), // bool = negado (IS NOT NULL)
    Like(Operand, Operand, bool), // bool = negado (NOT LIKE)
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
    // `( expr )` agrupa; senão é `operand <op?> operand`.
    if matches!(p.peek(), Some(Tok::Punct('('))) {
        p.i += 1;
        let e = parse_or(p)?;
        p.expect_punct(')')?;
        return Ok(e);
    }
    let left = parse_operand(p)?;
    // IS [NOT] NULL
    if p.eat_kw("is") {
        let negated = p.eat_kw("not");
        p.expect_kw("null")?;
        return Ok(Expr::IsNull(left, negated));
    }
    // [NOT] LIKE operand
    if p.eat_kw("not") {
        p.expect_kw("like")?;
        let pat = parse_operand(p)?;
        return Ok(Expr::Like(left, pat, true));
    }
    if p.eat_kw("like") {
        let pat = parse_operand(p)?;
        return Ok(Expr::Like(left, pat, false));
    }
    // operador de comparação
    if let Some(op) = peek_cmp(p) {
        p.i += 1;
        let right = parse_operand(p)?;
        return Ok(Expr::Cmp(left, op, right));
    }
    // `WHERE col` sozinho não é suportado (SQLite trataria como truthiness).
    Err("sqlite write: expected a comparison operator (=, !=, <, <=, >, >=, LIKE, IS NULL) in WHERE".to_string())
}

fn peek_cmp(p: &P) -> Option<CmpOp> {
    match p.peek() {
        Some(Tok::Op(op)) => Some(*op),
        Some(Tok::Punct('=')) => Some(CmpOp::Eq),
        _ => None,
    }
}

fn parse_operand(p: &mut P) -> Result<Operand, String> {
    match p.peek() {
        Some(Tok::Punct('(')) => {
            // parêntese a meio de um operando não é suportado (sub-expressões só ao nível
            // booleano); reporta claramente.
            Err("sqlite write: unexpected `(` in WHERE operand".to_string())
        }
        Some(Tok::Word(w)) if w.eq_ignore_ascii_case("null") => {
            p.i += 1;
            Ok(Operand::Lit(Cell::Null))
        }
        Some(Tok::Word(_)) => {
            // suporta refs qualificadas `alias.col` (guardadas como "alias.col").
            let first = p.ident()?;
            if matches!(p.peek(), Some(Tok::Punct('.'))) {
                p.i += 1;
                let second = p.ident()?;
                Ok(Operand::Col(format!("{first}.{second}")))
            } else {
                Ok(Operand::Col(first))
            }
        }
        Some(Tok::Str(_)) | Some(Tok::Num(_)) | Some(Tok::Blob(_)) => Ok(Operand::Lit(p.value()?)),
        other => Err(format!("sqlite write: expected a column or literal in WHERE, got {other:?}")),
    }
}

/// Resolve o valor de um operando para uma dada linha. `None` = a coluna não existe.
fn operand_value(op: &Operand, rowid: i64, row: &[Cell], columns: &[String]) -> Result<Cell, String> {
    match op {
        Operand::Lit(c) => Ok(c.clone()),
        Operand::Col(name) => {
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
}

/// Compara duas células à maneira do SQLite (para os operadores de comparação).
/// `None` quando o resultado é "unknown" (algum lado é NULL ou os tipos não são
/// comparáveis numericamente/textualmente).
fn cmp_cells(a: &Cell, b: &Cell) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering;
    match (a, b) {
        (Cell::Null, _) | (_, Cell::Null) => None,
        // numérico vs numérico (int/float em qualquer combinação).
        (Cell::Int(_) | Cell::Float(_), Cell::Int(_) | Cell::Float(_)) => {
            let x = match a {
                Cell::Int(n) => *n as f64,
                Cell::Float(f) => *f,
                _ => unreachable!(),
            };
            let y = match b {
                Cell::Int(n) => *n as f64,
                Cell::Float(f) => *f,
                _ => unreachable!(),
            };
            x.partial_cmp(&y)
        }
        // texto vs texto (lexicográfico por bytes, como o BINARY collation por omissão).
        (Cell::Text(x), Cell::Text(y)) => Some(x.as_bytes().cmp(y.as_bytes())),
        // blob vs blob.
        (Cell::Blob(x), Cell::Blob(y)) => Some(x.cmp(y)),
        // tipos mistos (número vs texto/blob, etc.): para filtragem tratamos como
        // "unknown" → a linha é excluída (mantém a semântica simples e previsível).
        _ => {
            let _ = Ordering::Equal;
            None
        }
    }
}

/// Avalia uma expressão WHERE para uma linha. Devolve o valor ternário do SQLite.
fn eval(expr: &Expr, rowid: i64, row: &[Cell], columns: &[String]) -> Result<Tri, String> {
    match expr {
        Expr::Cmp(l, op, r) => {
            let a = operand_value(l, rowid, row, columns)?;
            let b = operand_value(r, rowid, row, columns)?;
            Ok(match cmp_cells(&a, &b) {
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
            })
        }
        Expr::IsNull(o, negated) => {
            let v = operand_value(o, rowid, row, columns)?;
            let is_null = matches!(v, Cell::Null);
            Ok(Tri::from_bool(if *negated { !is_null } else { is_null }))
        }
        Expr::Like(o, pat, negated) => {
            let v = operand_value(o, rowid, row, columns)?;
            let p = operand_value(pat, rowid, row, columns)?;
            match (&v, &p) {
                (Cell::Text(s), Cell::Text(pattern)) => {
                    let m = like_match(pattern, s);
                    Ok(Tri::from_bool(if *negated { !m } else { m }))
                }
                // NULL de qualquer lado → unknown; tipos não-texto → unknown (exclui).
                _ => Ok(Tri::Unknown),
            }
        }
        Expr::Not(e) => Ok(match eval(e, rowid, row, columns)? {
            Tri::True => Tri::False,
            Tri::False => Tri::True,
            Tri::Unknown => Tri::Unknown,
        }),
        Expr::And(a, b) => {
            // lógica ternária: False domina; senão Unknown domina; senão True.
            let x = eval(a, rowid, row, columns)?;
            if x == Tri::False {
                return Ok(Tri::False);
            }
            let y = eval(b, rowid, row, columns)?;
            Ok(match (x, y) {
                (_, Tri::False) => Tri::False,
                (Tri::True, Tri::True) => Tri::True,
                _ => Tri::Unknown,
            })
        }
        Expr::Or(a, b) => {
            // lógica ternária: True domina; senão Unknown domina; senão False.
            let x = eval(a, rowid, row, columns)?;
            if x == Tri::True {
                return Ok(Tri::True);
            }
            let y = eval(b, rowid, row, columns)?;
            Ok(match (x, y) {
                (_, Tri::True) => Tri::True,
                (Tri::False, Tri::False) => Tri::False,
                _ => Tri::Unknown,
            })
        }
    }
}

/// Uma linha passa o filtro só se a expressão for `True` (Unknown/False excluem).
fn where_keeps(expr: &Option<Expr>, rowid: i64, row: &[Cell], columns: &[String]) -> Result<bool, String> {
    match expr {
        None => Ok(true),
        Some(e) => Ok(eval(e, rowid, row, columns)? == Tri::True),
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
            name,
            sql: full_sql,
            columns,
            ipk,
            autoincrement,
            without_rowid_pk,
            rows: Vec::new(),
        });
        Ok(0)
    } else if p.eat_kw("drop") {
        if p.eat_kw("index") {
            let _ = p.eat_kw("if") && {
                let _ = p.expect_kw("exists");
                true
            };
            let name = p.ident()?;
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
        let rows_before = t.rows.len();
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
            if t.without_rowid_pk.is_some() {
                // WITHOUT ROWID: não há rowid nem alias da ipk — guarda a linha tal-e-qual
                // (os valores da PK vêm do utilizador). A chave `i64` é só sintética: a
                // ordem real é imposta pela PK na serialização. Unicidade validada abaixo.
                let synthetic = max_rowid(t) + 1;
                t.rows.push((synthetic, row));
            } else {
                // determina o rowid (com a regra AUTOINCREMENT quando aplicável).
                let explicit_rowid = match t.ipk.and_then(|i| row.get(i)) {
                    Some(Cell::Int(n)) => Some(*n),
                    _ => None,
                };
                let rowid = match explicit_rowid {
                    Some(n) => n,
                    None if autoinc => max_rowid(t).max(new_seq) + 1,
                    None => max_rowid(t) + 1,
                };
                if autoinc && rowid > new_seq {
                    new_seq = rowid;
                }
                if let Some(i) = t.ipk {
                    row[i] = Cell::Int(rowid); // a coluna ipk reflete o rowid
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
        // pré-valida as colunas referidas na primeira linha (erro claro sobre coluna).
        let mut err: Option<String> = None;
        let before = t.rows.len();
        t.rows.retain(|(rid, row)| {
            if err.is_some() {
                return true;
            }
            match where_keeps(&wc, *rid, row, &cols) {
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
        // pré-resolve índices das colunas a atualizar.
        let mut set_idx = Vec::new();
        for (c, v) in &sets {
            set_idx.push((col_index(t, c)?, v.clone()));
        }
        // WITHOUT ROWID não tem alias da ipk (a `i64` é só sintética) → não sincroniza.
        let ipk = if t.without_rowid_pk.is_some() { None } else { t.ipk };
        let mut count = 0;
        for (rid, row) in t.rows.iter_mut() {
            if where_keeps(&wc, *rid, row, &cols)? {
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
        loop {
            if p.eat_kw("asc") || p.eat_kw("desc") {
                continue;
            }
            if p.eat_kw("collate") {
                let _ = p.ident()?;
                continue;
            }
            break;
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
    // reconstrói o SQL canónico (guardado em sqlite_master).
    let cols_sql = columns.join(", ");
    let sql = if unique {
        format!("CREATE UNIQUE INDEX {name} ON {table} ({cols_sql})")
    } else {
        format!("CREATE INDEX {name} ON {table} ({cols_sql})")
    };
    schema.indexes.push(IndexDef { name, table: table.clone(), sql, columns, unique });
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
    /// Uma coluna (qualificada ou não), com alias de saída opcional (`AS`).
    Col { name: String, out: Option<String> },
    /// Uma agregação `FN(*)` ou `FN(col)`, com alias de saída opcional.
    Agg { func: AggFn, arg: Option<String>, star: bool, out: Option<String> },
}

/// Uma fonte de tabela no FROM/JOIN: nome real + alias (= nome se não houver `AS`/alias).
#[derive(Debug, Clone)]
struct Source {
    table: String,
    alias: String,
}

/// Um JOIN: a tabela junta + a condição `ON a.x = b.y` (apenas igualdade de colunas em v1).
#[derive(Debug, Clone)]
struct Join {
    src: Source,
    /// `(esquerda, direita)` da condição `ON left = right` (refs de coluna qualificadas/não).
    on: Option<(String, String)>,
}

/// Um `SELECT ... FROM ... [JOIN ...] [WHERE] [GROUP BY] [HAVING] [ORDER BY] [LIMIT]`.
struct SelectStmt {
    items: Vec<SelItem>,
    from: Source,
    joins: Vec<Join>,
    where_clause: Option<Expr>,
    group_by: Vec<String>,
    having: Option<Expr>,
    order_by: Vec<(String, bool)>, // (coluna, descendente?)
    limit: Option<i64>,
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

/// Tenta parsear `FN ( ... )` como agregação. `None` (sem consumir) se não for uma.
fn try_parse_agg(p: &mut P) -> Result<Option<(AggFn, Option<String>, bool)>, String> {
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
        return Ok(Some((func, None, true)));
    }
    let arg = parse_colref(p)?;
    p.expect_punct(')')?;
    Ok(Some((func, Some(arg), false)))
}

/// `AS out` ou um identificador-alias implícito (sem `AS`). `None` se não houver alias.
fn parse_out_alias(p: &mut P) -> Option<String> {
    if p.eat_kw("as") {
        return p.ident().ok();
    }
    // alias implícito: um Word que não seja palavra-chave de continuação.
    if let Some(Tok::Word(w)) = p.peek() {
        let kw = w.to_ascii_uppercase();
        if !matches!(kw.as_str(), "FROM" | "WHERE" | "GROUP" | "ORDER" | "HAVING" | "LIMIT" | "JOIN" | "INNER" | "LEFT" | "CROSS" | "ON" | "AND" | "OR") {
            return p.ident().ok();
        }
    }
    None
}

/// Lê uma fonte de tabela `nome [AS alias | alias]`.
fn parse_source(p: &mut P) -> Result<Source, String> {
    let table = p.ident()?;
    let mut alias = table.clone();
    if p.eat_kw("as") {
        alias = p.ident()?;
    } else if let Some(Tok::Word(w)) = p.peek() {
        let kw = w.to_ascii_uppercase();
        if !matches!(kw.as_str(), "WHERE" | "GROUP" | "ORDER" | "HAVING" | "LIMIT" | "JOIN" | "INNER" | "LEFT" | "CROSS" | "ON") {
            alias = p.ident()?;
        }
    }
    Ok(Source { table, alias })
}

/// Parseia um único `SELECT`. Devolve erro se a SQL não for um SELECT suportado.
fn parse_select(sql: &str) -> Result<SelectStmt, String> {
    let toks = tokenize(sql)?;
    let mut p = P { t: toks, i: 0 };
    if !p.eat_kw("select") {
        return Err("sqlite query: only SELECT statements are supported here".to_string());
    }
    let _ = p.eat_kw("all"); // `SELECT ALL` = sem DISTINCT (DISTINCT não suportado).
    // lista de projeção.
    let mut items = Vec::new();
    loop {
        if matches!(p.peek(), Some(Tok::Punct('*'))) {
            p.i += 1;
            items.push(SelItem::Star);
        } else if let Some((func, arg, star)) = try_parse_agg(&mut p)? {
            let out = parse_out_alias(&mut p);
            items.push(SelItem::Agg { func, arg, star, out });
        } else {
            // `alias.*` ou `alias.col`/`col` [AS out].
            let first = p.ident()?;
            if matches!(p.peek(), Some(Tok::Punct('.'))) && matches!(p.t.get(p.i + 1), Some(Tok::Punct('*'))) {
                p.i += 2;
                items.push(SelItem::QualStar(first));
            } else if matches!(p.peek(), Some(Tok::Punct('.'))) {
                p.i += 1;
                let second = p.ident()?;
                let out = parse_out_alias(&mut p);
                items.push(SelItem::Col { name: format!("{first}.{second}"), out });
            } else {
                let out = parse_out_alias(&mut p);
                items.push(SelItem::Col { name: first, out });
            }
        }
        if matches!(p.peek(), Some(Tok::Punct(','))) {
            p.i += 1;
            continue;
        }
        break;
    }
    p.expect_kw("from")?;
    let from = parse_source(&mut p)?;
    // JOINs (INNER JOIN ... ON ...; `,`-style cross join; CROSS JOIN).
    let mut joins = Vec::new();
    loop {
        if matches!(p.peek(), Some(Tok::Punct(','))) {
            p.i += 1;
            let src = parse_source(&mut p)?;
            joins.push(Join { src, on: None });
            continue;
        }
        // [INNER|CROSS] JOIN src [ON l = r]
        let is_join = {
            let save = p.i;
            let _ = p.eat_kw("inner");
            let _ = p.eat_kw("cross");
            if p.eat_kw("join") {
                true
            } else {
                p.i = save;
                false
            }
        };
        if !is_join {
            break;
        }
        let src = parse_source(&mut p)?;
        let on = if p.eat_kw("on") {
            let l = parse_colref(&mut p)?;
            // só igualdade de colunas: `l = r`.
            match peek_cmp(&p) {
                Some(CmpOp::Eq) => p.i += 1,
                _ => return Err("sqlite query: JOIN ON supports only `a.x = b.y` equality in v1".to_string()),
            }
            let r = parse_colref(&mut p)?;
            Some((l, r))
        } else {
            None
        };
        joins.push(Join { src, on });
    }
    let where_clause = parse_where(&mut p)?;
    // GROUP BY col[, col...]
    let mut group_by = Vec::new();
    if p.eat_kw("group") {
        p.expect_kw("by")?;
        loop {
            group_by.push(parse_colref(&mut p)?);
            if matches!(p.peek(), Some(Tok::Punct(','))) {
                p.i += 1;
                continue;
            }
            break;
        }
    }
    // HAVING <expr> (reusa o motor de WHERE).
    let having = if p.eat_kw("having") { Some(parse_or(&mut p)?) } else { None };
    // ORDER BY col [ASC|DESC] [, col [ASC|DESC]]...
    let mut order_by = Vec::new();
    if p.eat_kw("order") {
        p.expect_kw("by")?;
        loop {
            let col = parse_colref(&mut p)?;
            let desc = if p.eat_kw("desc") {
                true
            } else {
                let _ = p.eat_kw("asc");
                false
            };
            order_by.push((col, desc));
            if matches!(p.peek(), Some(Tok::Punct(','))) {
                p.i += 1;
                continue;
            }
            break;
        }
    }
    // LIMIT n
    let limit = if p.eat_kw("limit") {
        match p.value()? {
            Cell::Int(n) => Some(n),
            _ => return Err("sqlite query: LIMIT expects an integer".to_string()),
        }
    } else {
        None
    };
    if matches!(p.peek(), Some(Tok::Punct(';'))) {
        p.i += 1;
    }
    if p.peek().is_some() {
        return Err(format!("sqlite query: unexpected trailing tokens in SELECT (near {:?})", p.peek()));
    }
    Ok(SelectStmt { items, from, joins, where_clause, group_by, having, order_by, limit })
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

/// Avalia uma expressão (WHERE/HAVING) sobre uma linha juntada, resolvendo colunas pela
/// `resolve_col` (suporta `alias.col`). Espelha a lógica ternária de `eval`.
fn eval_join(expr: &Expr, row: &[Cell], cols: &[JoinCol]) -> Result<Tri, String> {
    let val = |op: &Operand| -> Result<Cell, String> {
        match op {
            Operand::Lit(c) => Ok(c.clone()),
            Operand::Col(name) => {
                let idx = resolve_col(cols, name)?;
                Ok(row.get(idx).cloned().unwrap_or(Cell::Null))
            }
        }
    };
    match expr {
        Expr::Cmp(l, op, r) => {
            let a = val(l)?;
            let b = val(r)?;
            Ok(match cmp_cells(&a, &b) {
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
            })
        }
        Expr::IsNull(o, negated) => {
            let v = val(o)?;
            let is_null = matches!(v, Cell::Null);
            Ok(Tri::from_bool(if *negated { !is_null } else { is_null }))
        }
        Expr::Like(o, pat, negated) => {
            let v = val(o)?;
            let pp = val(pat)?;
            match (&v, &pp) {
                (Cell::Text(s), Cell::Text(pattern)) => {
                    let m = like_match(pattern, s);
                    Ok(Tri::from_bool(if *negated { !m } else { m }))
                }
                _ => Ok(Tri::Unknown),
            }
        }
        Expr::Not(e) => Ok(match eval_join(e, row, cols)? {
            Tri::True => Tri::False,
            Tri::False => Tri::True,
            Tri::Unknown => Tri::Unknown,
        }),
        Expr::And(a, b) => {
            let x = eval_join(a, row, cols)?;
            if x == Tri::False {
                return Ok(Tri::False);
            }
            let y = eval_join(b, row, cols)?;
            Ok(match (x, y) {
                (_, Tri::False) => Tri::False,
                (Tri::True, Tri::True) => Tri::True,
                _ => Tri::Unknown,
            })
        }
        Expr::Or(a, b) => {
            let x = eval_join(a, row, cols)?;
            if x == Tri::True {
                return Ok(Tri::True);
            }
            let y = eval_join(b, row, cols)?;
            Ok(match (x, y) {
                (_, Tri::True) => Tri::True,
                (Tri::False, Tri::False) => Tri::False,
                _ => Tri::Unknown,
            })
        }
    }
}

/// Acumulador de uma agregação sobre um grupo de linhas.
struct AggState {
    count: i64,        // nº de valores não-NULL (ou nº de linhas para COUNT(*))
    sum: f64,          // soma (para SUM/AVG/TOTAL)
    saw_numeric: bool, // viu pelo menos um valor numérico (SUM devolve NULL se nunca)
    min: Option<Cell>,
    max: Option<Cell>,
}
impl AggState {
    fn new() -> Self {
        AggState { count: 0, sum: 0.0, saw_numeric: false, min: None, max: None }
    }
    fn push(&mut self, v: &Cell) {
        if matches!(v, Cell::Null) {
            return;
        }
        self.count += 1;
        if let Some(n) = numeric(v) {
            self.sum += n;
            self.saw_numeric = true;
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

/// Valor numérico de uma célula (int/float → f64), `None` se não-numérica.
fn numeric(c: &Cell) -> Option<f64> {
    match c {
        Cell::Int(n) => Some(*n as f64),
        Cell::Float(f) => Some(*f),
        _ => None,
    }
}

/// Executa um `SELECT` contra o ficheiro SQLite em `path`, **em memória**: lê as tabelas via
/// o leitor, junta (nested-loop), filtra pelo WHERE, agrupa (GROUP BY/agregações), filtra por
/// HAVING, ordena (ORDER BY multi-coluna) e aplica LIMIT. Devolve `(colunas_de_saída, linhas)`.
pub fn query(path: &str, sql: &str) -> Result<(Vec<String>, Vec<Vec<Cell>>), String> {
    let stmt = parse_select(sql)?;
    let bytes = std::fs::read(path).map_err(|e| format!("sqlite query: could not read '{path}': {e}"))?;
    let db = Db::open(bytes)?;

    // 1) carrega cada fonte (FROM + JOINs) e constrói o esquema juntado.
    let mut sources: Vec<&Source> = vec![&stmt.from];
    for j in &stmt.joins {
        sources.push(&j.src);
    }
    let mut per_source_cols: Vec<Vec<String>> = Vec::new();
    let mut per_source_rows: Vec<Vec<Vec<Cell>>> = Vec::new();
    let mut join_cols: Vec<JoinCol> = Vec::new();
    for s in &sources {
        let cols = db.columns(&s.table)?;
        let rows = db.rows(&s.table)?;
        for c in &cols {
            join_cols.push(JoinCol { alias: s.alias.clone(), name: c.clone() });
        }
        per_source_cols.push(cols);
        per_source_rows.push(rows);
    }

    // 2) produto/junção nested-loop. Começa com a 1ª fonte; junta as restantes aplicando a
    //    condição ON (igualdade de colunas) se existir.
    let mut joined: Vec<Vec<Cell>> = per_source_rows[0].clone();
    let mut cols_so_far: Vec<JoinCol> = per_source_cols[0]
        .iter()
        .map(|c| JoinCol { alias: sources[0].alias.clone(), name: c.clone() })
        .collect();
    for (si, j) in stmt.joins.iter().enumerate() {
        let right_rows = &per_source_rows[si + 1];
        let right_cols: Vec<JoinCol> = per_source_cols[si + 1]
            .iter()
            .map(|c| JoinCol { alias: sources[si + 1].alias.clone(), name: c.clone() })
            .collect();
        // resolve a condição ON em índices (um na esquerda acumulada, outro na direita).
        let on_idx = match &j.on {
            None => None,
            Some((l, r)) => {
                // descobre qual lado pertence à esquerda acumulada e qual à direita.
                let (li, ri) = resolve_on_pair(&cols_so_far, &right_cols, l, r)?;
                Some((li, ri))
            }
        };
        let mut next: Vec<Vec<Cell>> = Vec::new();
        for lrow in &joined {
            for rrow in right_rows {
                let keep = match on_idx {
                    None => true, // cross join
                    Some((li, ri)) => {
                        let a = lrow.get(li).unwrap_or(&Cell::Null);
                        let b = rrow.get(ri).unwrap_or(&Cell::Null);
                        cmp_cells(a, b) == Some(std::cmp::Ordering::Equal)
                    }
                };
                if keep {
                    let mut row = lrow.clone();
                    row.extend(rrow.iter().cloned());
                    next.push(row);
                }
            }
        }
        joined = next;
        cols_so_far.extend(right_cols);
    }
    let cols = join_cols; // esquema final (= cols_so_far)
    debug_assert_eq!(cols.len(), cols_so_far.len());

    // 3) WHERE.
    let mut kept: Vec<Vec<Cell>> = Vec::new();
    for row in joined {
        let pass = match &stmt.where_clause {
            None => true,
            Some(e) => eval_join(e, &row, &cols)? == Tri::True,
        };
        if pass {
            kept.push(row);
        }
    }

    // determina se há agregações na projeção.
    let has_agg = stmt.items.iter().any(|it| matches!(it, SelItem::Agg { .. }));

    if has_agg || !stmt.group_by.is_empty() {
        return finish_grouped(&stmt, &cols, kept);
    }

    // ── caminho simples (sem agregação/GROUP BY): projeção direta ────────────
    let (out_cols, plan) = build_projection(&stmt.items, &cols)?;

    // ORDER BY multi-coluna.
    order_rows(&mut kept, &stmt.order_by, &cols)?;
    // LIMIT.
    if let Some(n) = stmt.limit {
        kept.truncate(n.max(0) as usize);
    }
    let out_rows: Vec<Vec<Cell>> = kept
        .into_iter()
        .map(|row| project_row(&plan, &row))
        .collect();
    Ok((out_cols, out_rows))
}

/// Resolve `alias.col`/`col` para o lado certo de um JOIN ON (esquerda acumulada vs direita).
fn resolve_on_pair(left: &[JoinCol], right: &[JoinCol], a: &str, b: &str) -> Result<(usize, usize), String> {
    // tenta a∈left & b∈right; senão a∈right & b∈left.
    if let (Ok(li), Ok(ri)) = (resolve_col(left, a), resolve_col(right, b)) {
        return Ok((li, ri));
    }
    if let (Ok(ri), Ok(li)) = (resolve_col(right, a), resolve_col(left, b)) {
        return Ok((li, ri));
    }
    Err(format!("sqlite query: JOIN ON columns `{a}` / `{b}` do not resolve to the two joined tables"))
}

/// Constrói o plano de projeção (caminho sem agregação): expande `*`/`alias.*` e resolve
/// cada coluna a um índice na linha juntada. Devolve `(nomes_de_saída, índices)`.
fn build_projection(items: &[SelItem], cols: &[JoinCol]) -> Result<(Vec<String>, Vec<usize>), String> {
    let mut names = Vec::new();
    let mut plan = Vec::new();
    for it in items {
        match it {
            SelItem::Star => {
                for (i, c) in cols.iter().enumerate() {
                    names.push(c.name.clone());
                    plan.push(i);
                }
            }
            SelItem::QualStar(alias) => {
                let mut any = false;
                for (i, c) in cols.iter().enumerate() {
                    if c.alias.eq_ignore_ascii_case(alias) {
                        names.push(c.name.clone());
                        plan.push(i);
                        any = true;
                    }
                }
                if !any {
                    return Err(format!("sqlite query: no such table/alias `{alias}` in `{alias}.*`"));
                }
            }
            SelItem::Col { name, out } => {
                let idx = resolve_col(cols, name)?;
                names.push(out.clone().unwrap_or_else(|| display_name(name)));
                plan.push(idx);
            }
            SelItem::Agg { .. } => {
                return Err("sqlite query: aggregate in a non-aggregated projection".to_string());
            }
        }
    }
    Ok((names, plan))
}

/// Nome de saída por omissão de uma coluna (sem o prefixo `alias.`, como o SQLite).
fn display_name(reference: &str) -> String {
    match reference.split_once('.') {
        Some((_, c)) => c.to_string(),
        None => reference.to_string(),
    }
}

fn project_row(plan: &[usize], row: &[Cell]) -> Vec<Cell> {
    plan.iter().map(|&i| row.get(i).cloned().unwrap_or(Cell::Null)).collect()
}

/// Ordena as linhas por uma lista de `(coluna, descendente)` (multi-coluna, estável).
fn order_rows(rows: &mut [Vec<Cell>], order_by: &[(String, bool)], cols: &[JoinCol]) -> Result<(), String> {
    if order_by.is_empty() {
        return Ok(());
    }
    let mut keyed: Vec<(usize, bool)> = Vec::new();
    for (c, desc) in order_by {
        keyed.push((resolve_col(cols, c)?, *desc));
    }
    rows.sort_by(|a, b| {
        for (idx, desc) in &keyed {
            let ord = cmp_for_order(a.get(*idx).unwrap_or(&Cell::Null), b.get(*idx).unwrap_or(&Cell::Null));
            let ord = if *desc { ord.reverse() } else { ord };
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
        }
        std::cmp::Ordering::Equal
    });
    Ok(())
}

/// Caminho com agregação/GROUP BY: agrupa as linhas, calcula agregados por grupo, aplica
/// HAVING, projeta, ordena e limita. As colunas de saída referenciáveis por ORDER BY/HAVING
/// incluem os agregados (por nome de saída) e as colunas do grupo.
fn finish_grouped(stmt: &SelectStmt, cols: &[JoinCol], rows: Vec<Vec<Cell>>) -> Result<(Vec<String>, Vec<Vec<Cell>>), String> {
    // índices das colunas de GROUP BY.
    let group_idx: Vec<usize> = stmt.group_by.iter().map(|c| resolve_col(cols, c)).collect::<Result<_, _>>()?;

    // agrupa: chave = valores das colunas de GROUP BY (na ordem de chave do SQLite). Sem
    // GROUP BY → um único grupo com todas as linhas.
    let mut groups: Vec<(Vec<Cell>, Vec<Vec<Cell>>)> = Vec::new();
    if group_idx.is_empty() {
        groups.push((Vec::new(), rows));
    } else {
        for row in rows {
            let key: Vec<Cell> = group_idx.iter().map(|&i| row.get(i).cloned().unwrap_or(Cell::Null)).collect();
            match groups.iter_mut().find(|(k, _)| keys_equal(k, &key)) {
                Some((_, g)) => g.push(row),
                None => groups.push((key, vec![row])),
            }
        }
    }

    // pré-resolve as agregações (índice da coluna do argumento, se houver).
    struct AggSpec {
        func: AggFn,
        arg_idx: Option<usize>,
        star: bool,
    }
    let mut agg_specs: Vec<AggSpec> = Vec::new();
    // mapa: posição do item Agg → índice em agg_specs.
    let mut item_agg_pos: Vec<Option<usize>> = Vec::new();
    for it in &stmt.items {
        if let SelItem::Agg { func, arg, star, .. } = it {
            let arg_idx = match arg {
                Some(a) => Some(resolve_col(cols, a)?),
                None => None,
            };
            item_agg_pos.push(Some(agg_specs.len()));
            agg_specs.push(AggSpec { func: *func, arg_idx, star: *star });
        } else {
            item_agg_pos.push(None);
        }
    }

    // nomes de saída + plano (qual valor por coluna de saída).
    let mut out_names: Vec<String> = Vec::new();
    enum OutCol {
        Agg(usize),     // índice em agg_specs
        Group(usize),   // índice da linha (representativo)
    }
    let mut out_plan: Vec<OutCol> = Vec::new();
    for (pos, it) in stmt.items.iter().enumerate() {
        match it {
            SelItem::Agg { func, arg, star, out } => {
                let default = if *star {
                    format!("{}(*)", agg_name(*func))
                } else {
                    format!("{}({})", agg_name(*func), arg.clone().unwrap_or_default())
                };
                out_names.push(out.clone().unwrap_or(default));
                out_plan.push(OutCol::Agg(item_agg_pos[pos].unwrap()));
            }
            SelItem::Col { name, out } => {
                let idx = resolve_col(cols, name)?;
                out_names.push(out.clone().unwrap_or_else(|| display_name(name)));
                out_plan.push(OutCol::Group(idx));
            }
            SelItem::Star | SelItem::QualStar(_) => {
                return Err("sqlite query: `*` is not allowed with aggregation/GROUP BY".to_string());
            }
        }
    }

    // calcula cada grupo → uma linha de saída; mantém também a linha representativa e os
    // valores de agregação por nome, para HAVING/ORDER referenciarem.
    // Por grupo: (linha_de_saída_projetada, linha_representante_juntada, [(nome_saída, valor)]).
    let mut result: Vec<GroupRow> = Vec::new();
    for (_key, grows) in &groups {
        // calcula agregados.
        let mut states: Vec<AggState> = (0..agg_specs.len()).map(|_| AggState::new()).collect();
        for row in grows {
            for (si, spec) in agg_specs.iter().enumerate() {
                if spec.star {
                    states[si].count += 1; // COUNT(*) conta todas as linhas
                } else if let Some(ai) = spec.arg_idx {
                    let v = row.get(ai).unwrap_or(&Cell::Null);
                    states[si].push(v);
                }
            }
        }
        let agg_values: Vec<Cell> = agg_specs.iter().zip(&states).map(|(spec, st)| agg_result(spec.func, st)).collect();
        let rep = grows.first().cloned().unwrap_or_default();
        // linha de saída.
        let mut out_row = Vec::with_capacity(out_plan.len());
        let mut named: Vec<(String, Cell)> = Vec::new();
        for (ci, oc) in out_plan.iter().enumerate() {
            let v = match oc {
                OutCol::Agg(ai) => agg_values[*ai].clone(),
                OutCol::Group(idx) => rep.get(*idx).cloned().unwrap_or(Cell::Null),
            };
            named.push((out_names[ci].clone(), v.clone()));
            out_row.push(v);
        }
        result.push((out_row, rep, named));
    }

    // HAVING: avalia sobre a linha do grupo. Resolve nomes contra (a) nomes de saída
    // [agregados/colunas] e (b) colunas do esquema juntado (representante).
    if let Some(h) = &stmt.having {
        let mut filtered = Vec::new();
        for (out_row, rep, named) in result {
            let keep = eval_having(h, &named, &rep, cols)? == Tri::True;
            if keep {
                filtered.push((out_row, rep, named));
            }
        }
        result = filtered;
    }

    // ORDER BY: resolve cada coluna contra os nomes de saída primeiro, senão contra o
    // esquema juntado (representante).
    if !stmt.order_by.is_empty() {
        let mut keyed: Vec<(OrderRef, bool)> = Vec::new();
        for (c, desc) in &stmt.order_by {
            let r = if let Some(pos) = out_names.iter().position(|n| n.eq_ignore_ascii_case(c)) {
                OrderRef::Out(pos)
            } else {
                OrderRef::Rep(resolve_col(cols, c)?)
            };
            keyed.push((r, *desc));
        }
        result.sort_by(|(oa, ra, _), (ob, rb, _)| {
            for (r, desc) in &keyed {
                let (va, vb) = match r {
                    OrderRef::Out(i) => (oa.get(*i).unwrap_or(&Cell::Null), ob.get(*i).unwrap_or(&Cell::Null)),
                    OrderRef::Rep(i) => (ra.get(*i).unwrap_or(&Cell::Null), rb.get(*i).unwrap_or(&Cell::Null)),
                };
                let ord = cmp_for_order(va, vb);
                let ord = if *desc { ord.reverse() } else { ord };
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
            std::cmp::Ordering::Equal
        });
    }

    // LIMIT.
    if let Some(n) = stmt.limit {
        result.truncate(n.max(0) as usize);
    }
    let out_rows: Vec<Vec<Cell>> = result.into_iter().map(|(o, _, _)| o).collect();
    Ok((out_names, out_rows))
}

enum OrderRef {
    Out(usize),
    Rep(usize),
}

/// Uma linha de grupo calculada: `(linha_saída, linha_representante, [(nome_saída, valor)])`.
type GroupRow = (Vec<Cell>, Vec<Cell>, Vec<(String, Cell)>);

/// Avalia HAVING: resolve operandos primeiro contra os nomes de saída do grupo (agregados /
/// colunas projetadas), senão contra o esquema juntado (linha representante do grupo).
fn eval_having(expr: &Expr, named: &[(String, Cell)], rep: &[Cell], cols: &[JoinCol]) -> Result<Tri, String> {
    let val = |op: &Operand| -> Result<Cell, String> {
        match op {
            Operand::Lit(c) => Ok(c.clone()),
            Operand::Col(name) => {
                if let Some((_, v)) = named.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
                    return Ok(v.clone());
                }
                let idx = resolve_col(cols, name)?;
                Ok(rep.get(idx).cloned().unwrap_or(Cell::Null))
            }
        }
    };
    match expr {
        Expr::Cmp(l, op, r) => {
            let a = val(l)?;
            let b = val(r)?;
            Ok(match cmp_cells(&a, &b) {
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
            })
        }
        Expr::IsNull(o, negated) => {
            let v = val(o)?;
            let is_null = matches!(v, Cell::Null);
            Ok(Tri::from_bool(if *negated { !is_null } else { is_null }))
        }
        Expr::Like(o, pat, negated) => {
            let v = val(o)?;
            let pp = val(pat)?;
            match (&v, &pp) {
                (Cell::Text(s), Cell::Text(pattern)) => {
                    let m = like_match(pattern, s);
                    Ok(Tri::from_bool(if *negated { !m } else { m }))
                }
                _ => Ok(Tri::Unknown),
            }
        }
        Expr::Not(e) => Ok(match eval_having(e, named, rep, cols)? {
            Tri::True => Tri::False,
            Tri::False => Tri::True,
            Tri::Unknown => Tri::Unknown,
        }),
        Expr::And(a, b) => {
            let x = eval_having(a, named, rep, cols)?;
            if x == Tri::False {
                return Ok(Tri::False);
            }
            let y = eval_having(b, named, rep, cols)?;
            Ok(match (x, y) {
                (_, Tri::False) => Tri::False,
                (Tri::True, Tri::True) => Tri::True,
                _ => Tri::Unknown,
            })
        }
        Expr::Or(a, b) => {
            let x = eval_having(a, named, rep, cols)?;
            if x == Tri::True {
                return Ok(Tri::True);
            }
            let y = eval_having(b, named, rep, cols)?;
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
fn agg_result(f: AggFn, st: &AggState) -> Cell {
    match f {
        AggFn::Count => Cell::Int(st.count),
        // SUM: NULL se nenhum valor numérico; inteiro se a soma for exata e cabe; senão float.
        AggFn::Sum => {
            if !st.saw_numeric {
                Cell::Null
            } else if st.sum.fract() == 0.0 && st.sum.abs() < 9.007e15 {
                Cell::Int(st.sum as i64)
            } else {
                Cell::Float(st.sum)
            }
        }
        // TOTAL: como SUM mas devolve 0.0 (float) quando não há valores.
        AggFn::Total => Cell::Float(st.sum),
        AggFn::Avg => {
            if st.count == 0 {
                Cell::Null
            } else {
                Cell::Float(st.sum / st.count as f64)
            }
        }
        AggFn::Min => st.min.clone().unwrap_or(Cell::Null),
        AggFn::Max => st.max.clone().unwrap_or(Cell::Null),
    }
}

// ── entrada pública ──────────────────────────────────────────────────────────

/// Executa `sql` (`CREATE`/`INSERT`/`UPDATE`/`DELETE`/`DROP`) sobre o ficheiro SQLite em
/// `path`, reescrevendo-o atomicamente. Cria o ficheiro se não existir. Devolve o nº de
/// linhas afetadas. Esquemas não suportados (índices/views/…) → erro explícito.
pub fn exec(path: &str, sql: &str) -> Result<u64, String> {
    let (mut schema, page_size) = if std::path::Path::new(path).exists() {
        let bytes = std::fs::read(path).map_err(|e| format!("sqlite write: could not read '{path}': {e}"))?;
        let db = Db::open(bytes)?;
        let ps = db.page_size();
        (db.dump_full()?, ps)
    } else {
        (SchemaDump { tables: Vec::new(), indexes: Vec::new(), extra: Vec::new(), sequences: Vec::new() }, DEFAULT_PAGE_SIZE)
    };
    let before = schema.clone();
    let affected = apply_sql(&mut schema, sql)?;
    // Caminho rápido: se a mutação não alterou nada (ex.: UPDATE/DELETE que não casou
    // nenhuma linha, `CREATE ... IF NOT EXISTS` já existente), não reescreve o ficheiro
    // — poupa o I/O (e o risco) de uma escrita desnecessária.
    if schema == before {
        return Ok(affected);
    }
    let file = serialize(page_size, &schema)?;
    atomic_write(path, &file)?;
    Ok(affected)
}

/// Compacta/desfragmenta um ficheiro SQLite (estilo `VACUUM`): relê os dados e
/// reserializa-os densamente (sem páginas livres/fragmentação), substituindo o ficheiro
/// **atomicamente**. Recusa esquemas não reproduzíveis (índices preservados; ver
/// `dump_full`). O ficheiro tem de existir.
pub fn vacuum(path: &str) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("sqlite vacuum: could not read '{path}': {e}"))?;
    let db = Db::open(bytes)?;
    let page_size = db.page_size();
    let schema = db.dump_full()?;
    let file = serialize(page_size, &schema)?;
    atomic_write(path, &file)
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
            rows: vec![
                (1, vec![Cell::Int(1), Cell::Text("Ana".into()), Cell::Int(30)]),
                (2, vec![Cell::Int(2), Cell::Text("Bruno".into()), Cell::Null]),
            ],
        };
        let file = serialize(4096, &schema_with(t)).unwrap();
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
            rows,
        };
        let file = serialize(4096, &schema_with(t)).unwrap();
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
            rows: vec![(1, vec![Cell::Int(1), Cell::Text(big.clone())])],
        };
        let file = serialize(4096, &schema_with(t)).unwrap();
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
        eval(&expr, rowid, row, &cols).unwrap()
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
        assert!(!where_keeps(&e, 1, &row, &c).unwrap());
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
        let file = serialize(4096, &schema).unwrap();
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
}
