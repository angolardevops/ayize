//! Verificação de formas (*shapes*) de tensores — o diferencial LLM da Ayize.
//!
//! As formas são **graduais**: só verificamos quando ambas estão especificadas, e
//! só reportamos incompatibilidade quando é **demonstrável** (duas dimensões
//! concretas diferentes, ou dois nomes diferentes). Dimensões mistas
//! (nome vs literal) são permissivas — não dá para provar que diferem.

use crate::infer::TypeError;
use crate::ty::Ty;
use ayize_parser::ast::Dim;

/// Duas dimensões são compatíveis? Permissivo no que não se pode provar diferente.
pub fn dims_match(a: &Dim, b: &Dim) -> bool {
    match (a, b) {
        (Dim::Lit(x), Dim::Lit(y)) => x == y,
        (Dim::Named(x), Dim::Named(y)) => x == y,
        // nome vs literal: indemonstrável → permitido (gradual).
        _ => true,
    }
}

/// Duas formas completas são compatíveis (mesmo rank e dimensões compatíveis)?
///
/// NOTA: esta é a regra de **unificação** (atribuição/anotação) — exige formas
/// EXACTAS de propósito. O broadcasting é regra dos OPERADORES elemento-a-elemento
/// e vive em [`broadcast_dims`] — não "consertar" isto para difundir.
pub fn shapes_match(a: &[Dim], b: &[Dim]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| dims_match(x, y))
}

/// Broadcasting ESTÁTICO de duas formas — o espelho compile-time do
/// `linalg::broadcast_shape` do runtime (regras NumPy): alinha à direita ao rank
/// máximo; dimensão em falta conta como 1; `1` difunde para a outra; dois literais
/// diferentes (ambos ≠ 1) são um conflito demonstrável → erro nomeando o eixo.
/// Dimensões nomeadas seguem a doutrina gradual do ficheiro: só é erro o que se
/// prova; no indemonstrável prefere-se a dimensão `Named`/não-1. Forma vazia
/// (desconhecida) de qualquer um dos lados → resultado desconhecido (vazio).
pub fn broadcast_dims(a: &[Dim], b: &[Dim]) -> Result<Vec<Dim>, TypeError> {
    if a.is_empty() || b.is_empty() {
        return Ok(Vec::new()); // gradual: forma desconhecida → sem verificação
    }
    let n = a.len().max(b.len());
    let one = Dim::Lit(1);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let da = if i + a.len() < n { &one } else { &a[i + a.len() - n] };
        let db = if i + b.len() < n { &one } else { &b[i + b.len() - n] };
        let d = match (da, db) {
            (Dim::Lit(x), Dim::Lit(y)) => {
                if x == y || *y == 1 {
                    da.clone()
                } else if *x == 1 {
                    db.clone()
                } else {
                    // Mesmo estilo do E0562 do linalg em runtime.
                    return Err(TypeError::ShapeMismatch {
                        msg: format!(
                            "shapes {} and {} are not broadcastable (axis {i}: {x} vs {y})",
                            fmt_shape(a),
                            fmt_shape(b),
                        ),
                    });
                }
            }
            // Nome vs o MESMO nome: mantém. Nomes DIFERENTES: o resultado é
            // indemonstrável (n pode ser 1 → resultado m; m pode ser 1 → n) —
            // comprometermo-nos com um deles sobre-rejeitava programas correctos
            // na unificação a jusante (ex.: `let c: tensor<f32>[m] = a + b`).
            // Toda a forma passa a DESCONHECIDA (gradual).
            (Dim::Named(x), Dim::Named(y)) => {
                if x == y {
                    da.clone()
                } else {
                    return Ok(Vec::new());
                }
            }
            // Nome vs literal ≠ 1: se o runtime aceitar, o resultado é EXACTAMENTE
            // o literal (o nome só pode ser 1 ou o literal) — mais preciso que
            // devolver o nome. Literal 1 vs nome: fica o nome.
            (Dim::Named(_), Dim::Lit(y)) => {
                if *y == 1 { da.clone() } else { db.clone() }
            }
            (Dim::Lit(x), Dim::Named(_)) => {
                if *x == 1 { db.clone() } else { da.clone() }
            }
        };
        out.push(d);
    }
    Ok(out)
}

/// Formata uma forma para mensagens: `[s, 512]`.
pub fn fmt_shape(shape: &[Dim]) -> String {
    let dims: Vec<String> = shape
        .iter()
        .map(|d| match d {
            Dim::Named(n) => n.clone(),
            Dim::Lit(n) => n.to_string(),
        })
        .collect();
    format!("[{}]", dims.join(", "))
}

/// Calcula a forma do resultado de `lhs @ rhs` (matmul), validando as dimensões
/// internas — o espelho compile-time do matmul n-d do runtime (`linalg::matmul`/bmm):
/// as duas últimas dimensões multiplicam `[.., m, k] @ [.., k, n] -> [lote.., m, n]`
/// e os prefixos de lote difundem via [`broadcast_dims`]. Rank-1 CONHECIDO é
/// rejeitado (o matmul do runtime exige rank ≥ 2). Formas desconhecidas (vazias)
/// ficam graduais — sem erro.
pub fn matmul_shape(lhs: &Ty, rhs: &Ty) -> Result<Vec<Dim>, TypeError> {
    let (sl, sr) = match (lhs, rhs) {
        (Ty::Tensor(_, sl), Ty::Tensor(_, sr)) => (sl, sr),
        _ => return Ok(Vec::new()),
    };
    // Rank-1 conhecido de qualquer um dos lados: erro demonstrável.
    if sl.len() == 1 || sr.len() == 1 {
        return Err(TypeError::ShapeMismatch {
            msg: format!(
                "matmul: requires tensors of rank >= 2: {} @ {}",
                fmt_shape(sl),
                fmt_shape(sr),
            ),
        });
    }
    if sl.is_empty() || sr.is_empty() {
        return Ok(Vec::new()); // gradual: forma desconhecida de um dos lados
    }
    let (k_l, k_r) = (&sl[sl.len() - 1], &sr[sr.len() - 2]);
    if !dims_match(k_l, k_r) {
        return Err(TypeError::ShapeMismatch {
            msg: format!(
                "matmul: inner dimensions do not match: {} @ {} ({} vs {})",
                fmt_shape(sl),
                fmt_shape(sr),
                fmt_one(k_l),
                fmt_one(k_r),
            ),
        });
    }
    // Prefixos de lote: difundem como no bmm do runtime. Um prefixo vazio aqui
    // significa "sem dims de lote" (a forma completa É conhecida) — não é o caso
    // `vazio == desconhecido` do broadcast_dims, por isso trata-se à parte.
    let (bl, br) = (&sl[..sl.len() - 2], &sr[..sr.len() - 2]);
    let mut out = if bl.is_empty() {
        br.to_vec()
    } else if br.is_empty() {
        bl.to_vec()
    } else {
        broadcast_dims(bl, br)?
    };
    out.push(sl[sl.len() - 2].clone());
    out.push(sr[sr.len() - 1].clone());
    Ok(out)
}

fn fmt_one(d: &Dim) -> String {
    match d {
        Dim::Named(n) => n.clone(),
        Dim::Lit(n) => n.to_string(),
    }
}
