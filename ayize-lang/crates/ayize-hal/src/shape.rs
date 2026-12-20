//! Validação de formas ANTES de um kernel de device (auditoria M5).
//!
//! PORQUÊ: os kernels CUDA/wgpu recebem ponteiros crus de device + dimensões (`m`, `n`, `k`, …) e
//! confiam nelas. Uma API pública "segura" (`fn matmul(&self, a: &[f32], …)`) que aceite
//! `a.len() != m*k` deixa o kernel ler/escrever FORA do buffer de device — UB que a linguagem não
//! vê (a memória é da GPU). Estas funções são Rust puro, sem o gate das features GPU, por isso são
//! testadas em qualquer máquina; os backends chamam-nas na fronteira pública, antes de qualquer FFI.
//! Todas as multiplicações são verificadas (`checked_mul`) e as dimensões têm de caber num `c_int`
//! (o tipo dos parâmetros dos kernels).

/// `a*b` verificado (sem *wrap* silencioso numa dimensão gigante).
fn mul(what: &str, a: usize, b: usize) -> Result<usize, String> {
    a.checked_mul(b)
        .ok_or_else(|| format!("{what}: size {a}×{b} overflows usize"))
}

/// A dimensão cabe num `c_int` (os kernels recebem `int`).
fn fits_int(what: &str, name: &str, x: usize) -> Result<(), String> {
    if x > i32::MAX as usize {
        return Err(format!(
            "{what}: {name} = {x} exceeds the kernel limit (i32::MAX)"
        ));
    }
    Ok(())
}

fn expect_len(what: &str, name: &str, got: usize, want: usize) -> Result<(), String> {
    if got != want {
        return Err(format!(
            "{what}: `{name}` has {got} elements, expected {want}"
        ));
    }
    Ok(())
}

/// GEMM `m×k @ k×n`: `a.len() == m*k`, `b.len() == k*n`, dimensões e saída dentro de `c_int`.
pub fn gemm(
    what: &str,
    a_len: usize,
    b_len: usize,
    m: usize,
    n: usize,
    k: usize,
) -> Result<(), String> {
    for (name, x) in [("m", m), ("n", n), ("k", k)] {
        fits_int(what, name, x)?;
    }
    expect_len(what, "a", a_len, mul(what, m, k)?)?;
    expect_len(what, "b", b_len, mul(what, k, n)?)?;
    fits_int(what, "m*n", mul(what, m, n)?)
}

/// GEMM em lote: `a.len() == batch*m*k`, `b.len() == batch*k*n`.
pub fn bmm(
    what: &str,
    a_len: usize,
    b_len: usize,
    batch: usize,
    m: usize,
    n: usize,
    k: usize,
) -> Result<(), String> {
    for (name, x) in [("batch", batch), ("m", m), ("n", n), ("k", k)] {
        fits_int(what, name, x)?;
    }
    expect_len(what, "a", a_len, mul(what, batch, mul(what, m, k)?)?)?;
    expect_len(what, "b", b_len, mul(what, batch, mul(what, k, n)?)?)?;
    mul(what, batch, mul(what, m, n)?).map(|_| ())
}

/// Operação elemento-a-elemento: os dois operandos com o mesmo nº de elementos (e dentro de `c_int`).
pub fn elementwise(what: &str, a_len: usize, b_len: usize) -> Result<(), String> {
    fits_int(what, "len", a_len)?;
    expect_len(what, "b", b_len, a_len)
}

/// Um tensor `rows×cols` a partir de `data`.
pub fn tensor(what: &str, data_len: usize, rows: usize, cols: usize) -> Result<(), String> {
    fits_int(what, "rows", rows)?;
    fits_int(what, "cols", cols)?;
    expect_len(what, "data", data_len, mul(what, rows, cols)?)
}

/// Attention densa: `q`, `k`, `v` (e afins) com `s*d` elementos; `d <= 128` (o acumulador do kernel).
pub fn attention(what: &str, lens: &[(&str, usize)], s: usize, d: usize) -> Result<(), String> {
    if d > 128 {
        return Err(format!(
            "{what}: head_dim {d} exceeds the kernel cap of 128"
        ));
    }
    fits_int(what, "s", s)?;
    let want = mul(what, s, d)?;
    for (name, len) in lens {
        expect_len(what, name, *len, want)?;
    }
    Ok(())
}

/// Attention PAGINADA: `q` com `s*d`; as caches `kc`/`vc` com `num_blocks*block_size*d` (iguais);
/// a tabela cobre TODAS as posições `0..s` (`ceil(s/block_size)` entradas) e cada id de bloco está
/// em `[0, num_blocks)` — o kernel lê `kc[(bt[j/bs]*bs + j%bs)*d]` sem verificar nada.
#[allow(clippy::too_many_arguments)]
pub fn paged_attention(
    what: &str,
    q_len: usize,
    kc_len: usize,
    vc_len: usize,
    block_table: &[i32],
    s: usize,
    d: usize,
    block_size: usize,
) -> Result<(), String> {
    attention(what, &[("q", q_len)], s, d)?;
    if block_size == 0 {
        return Err(format!("{what}: block_size must be > 0"));
    }
    fits_int(what, "block_size", block_size)?;
    expect_len(what, "vc", vc_len, kc_len)?;
    let per_block = mul(what, block_size, d)?;
    if per_block == 0 || !kc_len.is_multiple_of(per_block) {
        return Err(format!(
            "{what}: K/V cache length {kc_len} is not a whole number of blocks of {block_size}×{d}"
        ));
    }
    fits_int(what, "kc", kc_len)?;
    let num_blocks = kc_len / per_block;
    let needed = s.div_ceil(block_size);
    if block_table.len() < needed {
        return Err(format!(
            "{what}: block_table has {} entries but {s} positions need {needed}",
            block_table.len()
        ));
    }
    if let Some((lb, &id)) = block_table[..needed]
        .iter()
        .enumerate()
        .find(|&(_, &id)| id < 0 || id as usize >= num_blocks)
    {
        return Err(format!(
            "{what}: block_table[{lb}] = {id} is out of range for a cache of {num_blocks} block(s)"
        ));
    }
    Ok(())
}

/// Softmax + cross-entropy fundidos: `logits` com `rows*vocab`, um alvo por linha em `[0, vocab)`.
pub fn cross_entropy(
    what: &str,
    logits_len: usize,
    targets: &[usize],
    rows: usize,
    vocab: usize,
) -> Result<(), String> {
    fits_int(what, "vocab", vocab)?;
    expect_len(what, "logits", logits_len, mul(what, rows, vocab)?)?;
    expect_len(what, "targets", targets.len(), rows)?;
    if let Some((r, &t)) = targets.iter().enumerate().find(|&(_, &t)| t >= vocab) {
        return Err(format!(
            "{what}: target {t} at row {r} is out of range for vocab {vocab}"
        ));
    }
    Ok(())
}

/// Converte uma validação falhada num pânico com causa raiz ANTES de qualquer FFI — para as APIs
/// públicas que devolvem `Vec` (sem `Result` na assinatura). Um pânico Rust é definido e
/// recuperável (`catch_unwind`); um acesso fora do buffer de device não é.
pub fn require(r: Result<(), String>) {
    if let Err(e) = r {
        panic!("{e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemm_valida_comprimentos_e_overflow() {
        assert!(gemm("mm", 6, 12, 2, 4, 3).is_ok());
        assert!(gemm("mm", 5, 12, 2, 4, 3)
            .unwrap_err()
            .contains("`a` has 5 elements, expected 6"));
        assert!(gemm("mm", 6, 11, 2, 4, 3).unwrap_err().contains("`b`"));
        assert!(gemm("mm", 0, 0, 1 << 40, 0, 0)
            .unwrap_err()
            .contains("kernel limit"));
        assert!(bmm("bmm", 12, 24, 2, 2, 4, 3).is_ok());
        assert!(bmm("bmm", 6, 24, 2, 2, 4, 3).is_err());
    }

    #[test]
    fn elementwise_e_tensor() {
        assert!(elementwise("add", 4, 4).is_ok());
        assert!(elementwise("add", 4, 3).is_err());
        assert!(tensor("t", 6, 2, 3).is_ok());
        assert!(tensor("t", 5, 2, 3).is_err());
    }

    #[test]
    fn paged_attention_rejeita_ids_fora_da_cache() {
        // s=5, d=2, bs=2 → 3 blocos lógicos; cache com 4 blocos físicos (4*2*2 = 16).
        assert!(paged_attention("pa", 10, 16, 16, &[3, 0, 1], 5, 2, 2).is_ok());
        assert!(paged_attention("pa", 10, 16, 16, &[3, 4, 1], 5, 2, 2)
            .unwrap_err()
            .contains("block_table[1] = 4"));
        assert!(paged_attention("pa", 10, 16, 16, &[3, -1, 1], 5, 2, 2).is_err());
        assert!(paged_attention("pa", 10, 16, 16, &[3, 0], 5, 2, 2)
            .unwrap_err()
            .contains("need 3"));
        assert!(paged_attention("pa", 10, 15, 15, &[0, 0, 0], 5, 2, 2).is_err());
        assert!(paged_attention("pa", 10, 16, 8, &[0, 0, 0], 5, 2, 2).is_err());
        assert!(paged_attention("pa", 10, 16, 16, &[0, 0, 0], 5, 2, 0).is_err());
        assert!(paged_attention("pa", 10, 16, 16, &[0, 0, 0], 5, 200, 2).is_err());
    }

    #[test]
    fn cross_entropy_valida_alvos() {
        assert!(cross_entropy("ce", 6, &[0, 2], 2, 3).is_ok());
        assert!(cross_entropy("ce", 6, &[0, 3], 2, 3).is_err());
        assert!(cross_entropy("ce", 6, &[0], 2, 3).is_err());
    }

    #[test]
    #[should_panic(expected = "`a` has 1 elements")]
    fn require_entra_em_panico_com_a_causa() {
        require(gemm("mm", 1, 1, 2, 2, 2));
    }
}
