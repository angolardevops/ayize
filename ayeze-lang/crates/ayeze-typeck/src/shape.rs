//! Verificação de formas (*shapes*) de tensores — o diferencial LLM da Ayeze.
//!
//! As formas são **graduais**: só verificamos quando ambas estão especificadas, e
//! só reportamos incompatibilidade quando é **demonstrável** (duas dimensões
//! concretas diferentes, ou dois nomes diferentes). Dimensões mistas
//! (nome vs literal) são permissivas — não dá para provar que diferem.

use crate::infer::TypeError;
use crate::ty::Ty;
use ayeze_parser::ast::Dim;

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
pub fn shapes_match(a: &[Dim], b: &[Dim]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| dims_match(x, y))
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
/// internas. Regra 2D: `[m, k] @ [k, n] -> [m, n]`. Se alguma forma for desconhecida
/// (vazia) ou não-2D, devolve forma desconhecida (vazia) — gradual, sem erro.
pub fn matmul_shape(lhs: &Ty, rhs: &Ty) -> Result<Vec<Dim>, TypeError> {
    let (sl, sr) = match (lhs, rhs) {
        (Ty::Tensor(_, sl), Ty::Tensor(_, sr)) => (sl, sr),
        _ => return Ok(Vec::new()),
    };
    if sl.len() != 2 || sr.len() != 2 {
        return Ok(Vec::new()); // gradual: só validamos matmul 2D por agora
    }
    if !dims_match(&sl[1], &sr[0]) {
        return Err(TypeError::ShapeMismatch {
            msg: format!(
                "matmul: inner dimensions do not match: {} @ {} ({} vs {})",
                fmt_shape(sl),
                fmt_shape(sr),
                fmt_one(&sl[1]),
                fmt_one(&sr[0]),
            ),
        });
    }
    Ok(vec![sl[0].clone(), sr[1].clone()])
}

fn fmt_one(d: &Dim) -> String {
    match d {
        Dim::Named(n) => n.clone(),
        Dim::Lit(n) => n.to_string(),
    }
}
