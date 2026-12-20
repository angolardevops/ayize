//! Núcleo de **álgebra linear densa em dupla precisão (`f64`)** para computação
//! científica. É deliberadamente independente do `Tensor` de ML (que é `f32`,
//! optimizado para treino): aqui a precisão é `f64` de ponta a ponta, como a ciência
//! exige. Decomposições clássicas (LU com pivotamento parcial, Cholesky, QR de
//! Householder) e os seus derivados (solve, det, inv), validadas contra identidades
//! analíticas com tolerâncias documentadas (ver `docs/REPRODUCIBILITY.md`).
//!
//! Tudo `f64`, sem dependências. Armazenamento *row-major*: `data[i*cols + j]`.
//!
//! Em kernels de álgebra linear densa os índices acedem a vários buffers em
//! simultâneo (`self.at(i,j)`, `x[j]`, `L`, `U`, …); os laços indexados são mais
//! legíveis que iteradores encadeados, daí o `allow` abaixo.
#![allow(clippy::needless_range_loop)]

/// Uma matriz densa `rows × cols` em `f64`.
#[derive(Clone, Debug, PartialEq)]
pub struct Matrix {
    pub rows: usize,
    pub cols: usize,
    pub data: Vec<f64>,
}

impl Matrix {
    /// Constrói a partir de dados *row-major*; erra se o tamanho não bater certo.
    pub fn new(rows: usize, cols: usize, data: Vec<f64>) -> Result<Self, String> {
        let Some(n) = rows.checked_mul(cols) else {
            return Err(format!("matrix {rows}x{cols} overflows the element count"));
        };
        if data.len() != n {
            return Err(format!("matrix {rows}x{cols} needs {n} values, got {}", data.len()));
        }
        Ok(Matrix { rows, cols, data })
    }

    pub fn zeros(rows: usize, cols: usize) -> Self {
        Matrix { rows, cols, data: vec![0.0; rows * cols] }
    }

    /// A identidade `n × n`.
    pub fn identity(n: usize) -> Self {
        let mut m = Self::zeros(n, n);
        for i in 0..n {
            m.data[i * n + i] = 1.0;
        }
        m
    }

    /// Constrói a partir de uma lista de linhas (todas do mesmo comprimento).
    pub fn from_rows(rows: &[Vec<f64>]) -> Result<Self, String> {
        let r = rows.len();
        if r == 0 {
            return Err("from_rows: at least one row is required".into());
        }
        let c = rows[0].len();
        if c == 0 {
            return Err("from_rows: rows must be non-empty".into());
        }
        let mut data = Vec::with_capacity(r * c);
        for (i, row) in rows.iter().enumerate() {
            if row.len() != c {
                return Err(format!("from_rows: row {i} has length {} (expected {c})", row.len()));
            }
            data.extend_from_slice(row);
        }
        Ok(Matrix { rows: r, cols: c, data })
    }

    #[inline]
    pub fn at(&self, i: usize, j: usize) -> f64 {
        self.data[i * self.cols + j]
    }
    #[inline]
    fn set(&mut self, i: usize, j: usize, v: f64) {
        self.data[i * self.cols + j] = v;
    }

    pub fn transpose(&self) -> Matrix {
        let mut t = Matrix::zeros(self.cols, self.rows);
        for i in 0..self.rows {
            for j in 0..self.cols {
                t.set(j, i, self.at(i, j));
            }
        }
        t
    }

    /// Norma de Frobenius `‖A‖_F = sqrt(Σ aᵢⱼ²)`.
    pub fn frobenius(&self) -> f64 {
        self.data.iter().map(|x| x * x).sum::<f64>().sqrt()
    }

    pub fn matmul(&self, b: &Matrix) -> Result<Matrix, String> {
        if self.cols != b.rows {
            return Err(format!(
                "matmul shape mismatch: {}x{} @ {}x{}",
                self.rows, self.cols, b.rows, b.cols
            ));
        }
        let (m, k, n) = (self.rows, self.cols, b.cols);
        let mut out = Matrix::zeros(m, n);
        for i in 0..m {
            for p in 0..k {
                let a = self.at(i, p);
                if a == 0.0 {
                    continue;
                }
                for j in 0..n {
                    out.data[i * n + j] += a * b.at(p, j);
                }
            }
        }
        Ok(out)
    }

    pub fn matvec(&self, x: &[f64]) -> Result<Vec<f64>, String> {
        if self.cols != x.len() {
            return Err(format!("matvec: {}x{} times vector of {}", self.rows, self.cols, x.len()));
        }
        let mut out = vec![0.0; self.rows];
        for i in 0..self.rows {
            let mut s = 0.0;
            for j in 0..self.cols {
                s += self.at(i, j) * x[j];
            }
            out[i] = s;
        }
        Ok(out)
    }

    fn require_square(&self, op: &str) -> Result<usize, String> {
        if self.rows != self.cols {
            return Err(format!("{op} requires a square matrix, got {}x{}", self.rows, self.cols));
        }
        Ok(self.rows)
    }

    /// LU com pivotamento parcial: `P·A = L·U`. Devolve `(packed, piv, sign)`, onde
    /// `packed` guarda L (estritamente abaixo da diagonal, diagonal unitária
    /// implícita) e U (na diagonal e acima); `piv[i]` é a linha original na posição
    /// `i`; `sign` é o sinal da permutação (para o determinante).
    fn lu_decompose(&self) -> Result<(Matrix, Vec<usize>, f64), String> {
        let n = self.require_square("LU")?;
        let mut a = self.clone();
        let mut piv: Vec<usize> = (0..n).collect();
        let mut sign = 1.0;
        for k in 0..n {
            // pivô parcial: a maior magnitude na coluna k, linhas >= k.
            let mut p = k;
            let mut max = a.at(k, k).abs();
            for i in (k + 1)..n {
                let v = a.at(i, k).abs();
                if v > max {
                    max = v;
                    p = i;
                }
            }
            if max == 0.0 {
                return Err(format!("matrix is singular (zero pivot at column {k})"));
            }
            if p != k {
                for j in 0..n {
                    let tmp = a.at(k, j);
                    a.set(k, j, a.at(p, j));
                    a.set(p, j, tmp);
                }
                piv.swap(k, p);
                sign = -sign;
            }
            let akk = a.at(k, k);
            for i in (k + 1)..n {
                let f = a.at(i, k) / akk;
                a.set(i, k, f);
                for j in (k + 1)..n {
                    let v = a.at(i, j) - f * a.at(k, j);
                    a.set(i, j, v);
                }
            }
        }
        Ok((a, piv, sign))
    }

    /// Determinante (via LU). Uma matriz singular dá `0.0` (não é erro).
    pub fn det(&self) -> Result<f64, String> {
        let n = self.require_square("det")?;
        match self.lu_decompose() {
            Ok((lu, _piv, sign)) => {
                let mut d = sign;
                for i in 0..n {
                    d *= lu.at(i, i);
                }
                Ok(d)
            }
            Err(_) => Ok(0.0),
        }
    }

    /// Resolve `A·x = b` (LU + substituição forward/backward).
    pub fn solve(&self, b: &[f64]) -> Result<Vec<f64>, String> {
        let n = self.require_square("solve")?;
        if b.len() != n {
            return Err(format!("solve: matrix is {n}x{n} but b has {}", b.len()));
        }
        let (lu, piv, _sign) = self.lu_decompose()?;
        let mut y: Vec<f64> = (0..n).map(|i| b[piv[i]]).collect();
        // forward (L, diagonal unitária)
        for i in 0..n {
            for j in 0..i {
                let v = lu.at(i, j);
                y[i] -= v * y[j];
            }
        }
        // backward (U)
        for i in (0..n).rev() {
            for j in (i + 1)..n {
                let v = lu.at(i, j);
                y[i] -= v * y[j];
            }
            y[i] /= lu.at(i, i);
        }
        Ok(y)
    }

    /// Inversa (resolve `A·X = I` coluna a coluna). Erra se singular.
    pub fn inv(&self) -> Result<Matrix, String> {
        let n = self.require_square("inv")?;
        let (lu, piv, _sign) = self.lu_decompose()?;
        let mut out = Matrix::zeros(n, n);
        for k in 0..n {
            let mut y: Vec<f64> = (0..n).map(|i| if piv[i] == k { 1.0 } else { 0.0 }).collect();
            for i in 0..n {
                for j in 0..i {
                    y[i] -= lu.at(i, j) * y[j];
                }
            }
            for i in (0..n).rev() {
                for j in (i + 1)..n {
                    y[i] -= lu.at(i, j) * y[j];
                }
                y[i] /= lu.at(i, i);
            }
            for (i, yi) in y.into_iter().enumerate() {
                out.set(i, k, yi);
            }
        }
        Ok(out)
    }

    /// LU explícito: devolve `(L, U, P)` com `P·A = L·U` (P matriz de permutação).
    pub fn lu(&self) -> Result<(Matrix, Matrix, Matrix), String> {
        let n = self.require_square("LU")?;
        let (packed, piv, _sign) = self.lu_decompose()?;
        let mut l = Matrix::identity(n);
        let mut u = Matrix::zeros(n, n);
        for i in 0..n {
            for j in 0..n {
                if j < i {
                    l.set(i, j, packed.at(i, j));
                } else {
                    u.set(i, j, packed.at(i, j));
                }
            }
        }
        let mut p = Matrix::zeros(n, n);
        for i in 0..n {
            p.set(i, piv[i], 1.0);
        }
        Ok((l, u, p))
    }

    /// Cholesky: para `A` simétrica positiva-definida, `A = L·Lᵀ` (L inferior).
    /// Erra se `A` não for simétrica ou não for positiva-definida.
    pub fn cholesky(&self) -> Result<Matrix, String> {
        let n = self.require_square("cholesky")?;
        // Verifica a simetria — senão fatorizaríamos uma matriz diferente em silêncio.
        for i in 0..n {
            for j in (i + 1)..n {
                if (self.at(i, j) - self.at(j, i)).abs() > 1e-9 * (1.0 + self.at(i, j).abs()) {
                    return Err(format!(
                        "cholesky: matrix is not symmetric (A[{i}][{j}] != A[{j}][{i}])"
                    ));
                }
            }
        }
        let mut l = Matrix::zeros(n, n);
        for i in 0..n {
            for j in 0..=i {
                let mut s = self.at(i, j);
                for k in 0..j {
                    s -= l.at(i, k) * l.at(j, k);
                }
                if i == j {
                    if s <= 0.0 {
                        return Err(format!(
                            "cholesky: matrix is not positive-definite (pivot {s} at {i})"
                        ));
                    }
                    l.set(i, j, s.sqrt());
                } else {
                    l.set(i, j, s / l.at(j, j));
                }
            }
        }
        Ok(l)
    }

    /// QR via reflexões de Householder: `A = Q·R`, com `Q` (m×m) ortogonal e `R`
    /// (m×n) triangular superior. Estável numericamente.
    pub fn qr(&self) -> Result<(Matrix, Matrix), String> {
        let (m, n) = (self.rows, self.cols);
        if m == 0 || n == 0 {
            return Err("qr: empty matrix".into());
        }
        let mut r = self.clone();
        let mut q = Matrix::identity(m);
        for k in 0..n.min(m) {
            // norma da subcoluna x = R[k.., k]
            let mut norm = 0.0;
            for i in k..m {
                let v = r.at(i, k);
                norm += v * v;
            }
            norm = norm.sqrt();
            if norm == 0.0 {
                continue;
            }
            // alpha escolhido para minimizar cancelamento
            let alpha = if r.at(k, k) >= 0.0 { -norm } else { norm };
            // vetor de Householder v = x - alpha·e_k
            let mut v = vec![0.0; m];
            v[k] = r.at(k, k) - alpha;
            for i in (k + 1)..m {
                v[i] = r.at(i, k);
            }
            let vnorm2: f64 = v.iter().map(|x| x * x).sum();
            if vnorm2 == 0.0 {
                continue;
            }
            // R := H·R  (H = I - 2 v vᵀ / vᵀv), aplicado às colunas
            for j in 0..n {
                let mut dot = 0.0;
                for i in k..m {
                    dot += v[i] * r.at(i, j);
                }
                let f = 2.0 * dot / vnorm2;
                for i in k..m {
                    let nv = r.at(i, j) - f * v[i];
                    r.set(i, j, nv);
                }
            }
            // Q := Q·H  (acumula a ortogonal), aplicado às linhas
            for i in 0..m {
                let mut dot = 0.0;
                for t in k..m {
                    dot += q.at(i, t) * v[t];
                }
                let f = 2.0 * dot / vnorm2;
                for t in k..m {
                    let nv = q.at(i, t) - f * v[t];
                    q.set(i, t, nv);
                }
            }
        }
        // limpa o ruído numérico abaixo da diagonal de R
        for i in 0..m {
            for j in 0..i.min(n) {
                r.set(i, j, 0.0);
            }
        }
        Ok((q, r))
    }

    /// Eigendecomposição de uma matriz **simétrica** via rotações de Jacobi cíclicas:
    /// `A·V = V·diag(λ)`. Devolve `(λ, V)` com os valores próprios `λ` (decrescentes)
    /// e as colunas de `V` os vetores próprios ortonormais. Erra se não-simétrica.
    pub fn eig_symmetric(&self) -> Result<(Vec<f64>, Matrix), String> {
        let n = self.require_square("eig_symmetric")?;
        for i in 0..n {
            for j in (i + 1)..n {
                if (self.at(i, j) - self.at(j, i)).abs() > 1e-9 * (1.0 + self.at(i, j).abs()) {
                    return Err("eig_symmetric: matrix must be symmetric".into());
                }
            }
        }
        let mut a = self.clone();
        let mut v = Matrix::identity(n);
        for _sweep in 0..100 {
            let mut off = 0.0;
            for p in 0..n {
                for q in (p + 1)..n {
                    off += a.at(p, q) * a.at(p, q);
                }
            }
            if off.sqrt() < 1e-15 {
                break;
            }
            for p in 0..n {
                for q in (p + 1)..n {
                    let apq = a.at(p, q);
                    if apq.abs() < 1e-300 {
                        continue;
                    }
                    let theta = (a.at(q, q) - a.at(p, p)) / (2.0 * apq);
                    let t = theta.signum() / (theta.abs() + (theta * theta + 1.0).sqrt());
                    let c = 1.0 / (t * t + 1.0).sqrt();
                    let s = t * c;
                    // A := Jᵀ·A·J  (rotaciona colunas p,q e depois linhas p,q)
                    for k in 0..n {
                        let akp = a.at(k, p);
                        let akq = a.at(k, q);
                        a.set(k, p, c * akp - s * akq);
                        a.set(k, q, s * akp + c * akq);
                    }
                    for k in 0..n {
                        let apk = a.at(p, k);
                        let aqk = a.at(q, k);
                        a.set(p, k, c * apk - s * aqk);
                        a.set(q, k, s * apk + c * aqk);
                    }
                    // V := V·J
                    for k in 0..n {
                        let vkp = v.at(k, p);
                        let vkq = v.at(k, q);
                        v.set(k, p, c * vkp - s * vkq);
                        v.set(k, q, s * vkp + c * vkq);
                    }
                }
            }
        }
        let vals: Vec<f64> = (0..n).map(|i| a.at(i, i)).collect();
        Ok(reorder_desc(vals, &v))
    }

    /// SVD por Jacobi unilateral: `A = U·Σ·Vᵀ`. Devolve `(U, σ, V)` com
    /// `k = min(m,n)` valores singulares `σ ≥ 0` decrescentes; `U` é `m×k`, `V` é
    /// `n×k`, ambas com colunas ortonormais.
    pub fn svd(&self) -> Result<(Matrix, Vec<f64>, Matrix), String> {
        let (m, n) = (self.rows, self.cols);
        if m == 0 || n == 0 {
            return Err("svd: empty matrix".into());
        }
        // trabalha com a forma "alta" (linhas ≥ colunas); se não, transpõe e troca.
        let transposed = m < n;
        let mut u = if transposed { self.transpose() } else { self.clone() };
        let (mm, nn) = (u.rows, u.cols); // mm >= nn
        let mut v = Matrix::identity(nn);
        let eps = 1e-15;
        for _sweep in 0..80 {
            let mut changed = false;
            for i in 0..nn {
                for j in (i + 1)..nn {
                    let mut alpha = 0.0;
                    let mut beta = 0.0;
                    let mut gamma = 0.0;
                    for r in 0..mm {
                        let ui = u.at(r, i);
                        let uj = u.at(r, j);
                        alpha += ui * ui;
                        beta += uj * uj;
                        gamma += ui * uj;
                    }
                    if gamma.abs() <= eps * (alpha * beta).sqrt() {
                        continue;
                    }
                    changed = true;
                    let zeta = (beta - alpha) / (2.0 * gamma);
                    let t = zeta.signum() / (zeta.abs() + (1.0 + zeta * zeta).sqrt());
                    let c = 1.0 / (1.0 + t * t).sqrt();
                    let s = c * t;
                    for r in 0..mm {
                        let ui = u.at(r, i);
                        let uj = u.at(r, j);
                        u.set(r, i, c * ui - s * uj);
                        u.set(r, j, s * ui + c * uj);
                    }
                    for r in 0..nn {
                        let vi = v.at(r, i);
                        let vj = v.at(r, j);
                        v.set(r, i, c * vi - s * vj);
                        v.set(r, j, s * vi + c * vj);
                    }
                }
            }
            if !changed {
                break;
            }
        }
        // σ_i = ‖coluna i de U‖; normaliza U para colunas ortonormais.
        let mut sigma = vec![0.0; nn];
        for i in 0..nn {
            let mut norm = 0.0;
            for r in 0..mm {
                norm += u.at(r, i) * u.at(r, i);
            }
            sigma[i] = norm.sqrt();
            if sigma[i] > 1e-300 {
                for r in 0..mm {
                    let val = u.at(r, i) / sigma[i];
                    u.set(r, i, val);
                }
            }
        }
        // ordena por σ decrescente (reordena U e V juntos)
        let mut idx: Vec<usize> = (0..nn).collect();
        idx.sort_by(|&a, &b| sigma[b].partial_cmp(&sigma[a]).unwrap());
        let s_sorted: Vec<f64> = idx.iter().map(|&i| sigma[i]).collect();
        let mut u_s = Matrix::zeros(mm, nn);
        let mut v_s = Matrix::zeros(nn, nn);
        for (newc, &oldc) in idx.iter().enumerate() {
            for r in 0..mm {
                u_s.set(r, newc, u.at(r, oldc));
            }
            for r in 0..nn {
                v_s.set(r, newc, v.at(r, oldc));
            }
        }
        // Aᵀ = Ũ Σ Ṽᵀ  ⇒  A = Ṽ Σ Ũᵀ, logo U↔V trocam.
        if transposed {
            Ok((v_s, s_sorted, u_s))
        } else {
            Ok((u_s, s_sorted, v_s))
        }
    }

    /// Traço (soma da diagonal) — sobre `min(rows, cols)`.
    pub fn trace(&self) -> f64 {
        (0..self.rows.min(self.cols)).map(|i| self.at(i, i)).sum()
    }

    /// A diagonal principal como vetor.
    pub fn diagonal(&self) -> Vec<f64> {
        (0..self.rows.min(self.cols)).map(|i| self.at(i, i)).collect()
    }

    /// Norma 1 (máximo da soma das colunas).
    pub fn norm1(&self) -> f64 {
        (0..self.cols)
            .map(|j| (0..self.rows).map(|i| self.at(i, j).abs()).sum::<f64>())
            .fold(0.0, f64::max)
    }

    /// Norma ∞ (máximo da soma das linhas).
    pub fn norm_inf(&self) -> f64 {
        (0..self.rows)
            .map(|i| (0..self.cols).map(|j| self.at(i, j).abs()).sum::<f64>())
            .fold(0.0, f64::max)
    }

    /// Norma 2 espectral (o maior valor singular).
    pub fn norm2(&self) -> Result<f64, String> {
        Ok(self.svd()?.1.first().copied().unwrap_or(0.0))
    }

    /// Tolerância numérica para valores singulares "zero" (relativa ao maior).
    fn sv_tol(&self, smax: f64) -> f64 {
        self.rows.max(self.cols) as f64 * f64::EPSILON * smax
    }

    /// Característica (rank) numérica: nº de valores singulares acima da tolerância.
    pub fn rank(&self) -> Result<usize, String> {
        let s = self.svd()?.1;
        let tol = self.sv_tol(s.first().copied().unwrap_or(0.0));
        Ok(s.iter().filter(|&&x| x > tol).count())
    }

    /// Número de condição `σ_max / σ_min` (∞ se singular/deficiente).
    pub fn cond(&self) -> Result<f64, String> {
        let s = self.svd()?.1;
        match (s.first(), s.last()) {
            (Some(&smax), Some(&smin)) if smin > 0.0 => Ok(smax / smin),
            _ => Ok(f64::INFINITY),
        }
    }

    /// Pseudo-inversa de Moore–Penrose `A⁺ = V·Σ⁺·Uᵀ` (via SVD). Funciona para
    /// qualquer forma; valores singulares abaixo da tolerância são tratados como 0.
    pub fn pinv(&self) -> Result<Matrix, String> {
        let (u, s, v) = self.svd()?; // U m×k, s k, V n×k
        let tol = self.sv_tol(s.first().copied().unwrap_or(0.0));
        let mut vs = v; // n×k → escala cada coluna por 1/σ (ou 0)
        for j in 0..s.len() {
            let inv = if s[j] > tol { 1.0 / s[j] } else { 0.0 };
            for i in 0..vs.rows {
                let val = vs.at(i, j) * inv;
                vs.set(i, j, val);
            }
        }
        vs.matmul(&u.transpose()) // (n×k)·(k×m) = n×m
    }

    /// Mínimos quadrados: a solução `x` que minimiza `‖A·x − b‖₂` (via pseudo-inversa).
    /// Funciona para sistemas sobre- e sub-determinados.
    pub fn lstsq(&self, b: &[f64]) -> Result<Vec<f64>, String> {
        if b.len() != self.rows {
            return Err(format!("lstsq: A is {}x{} but b has {}", self.rows, self.cols, b.len()));
        }
        self.pinv()?.matvec(b)
    }
}

/// Ordena valores por ordem decrescente e reordena as colunas de `v` em conjunto.
fn reorder_desc(vals: Vec<f64>, v: &Matrix) -> (Vec<f64>, Matrix) {
    let n = vals.len();
    let mut idx: Vec<usize> = (0..n).collect();
    idx.sort_by(|&i, &j| vals[j].partial_cmp(&vals[i]).unwrap());
    let sorted: Vec<f64> = idx.iter().map(|&i| vals[i]).collect();
    let mut vs = Matrix::zeros(v.rows, n);
    for (newc, &oldc) in idx.iter().enumerate() {
        for r in 0..v.rows {
            vs.set(r, newc, v.at(r, oldc));
        }
    }
    (sorted, vs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fro_diff(a: &Matrix, b: &Matrix) -> f64 {
        assert_eq!((a.rows, a.cols), (b.rows, b.cols));
        a.data.iter().zip(&b.data).map(|(x, y)| (x - y) * (x - y)).sum::<f64>().sqrt()
    }

    #[test]
    fn pinv_lstsq_rank_cond_normas() {
        // pseudo-inversa: A⁺·A = I para A de característica plena de colunas (4x2)
        let a = Matrix::new(4, 2, vec![1.0, 1.0, 1.0, 2.0, 1.0, 3.0, 1.0, 4.0]).unwrap();
        let pa = a.pinv().unwrap().matmul(&a).unwrap();
        assert!(fro_diff(&pa, &Matrix::identity(2)) < 1e-9, "A⁺·A ≠ I");

        // mínimos quadrados: ajusta y = 1 + 1·x a (1,2),(2,3),(3,4),(4,5) → [1,1]
        let x = a.lstsq(&[2.0, 3.0, 4.0, 5.0]).unwrap();
        assert!((x[0] - 1.0).abs() < 1e-9 && (x[1] - 1.0).abs() < 1e-9, "lstsq {x:?}");

        // rank: matriz deficiente (col2 = 2·col1) → rank 1
        let def = Matrix::new(2, 2, vec![1.0, 2.0, 3.0, 6.0]).unwrap();
        assert_eq!(def.rank().unwrap(), 1);
        assert_eq!(Matrix::identity(3).rank().unwrap(), 3);

        // cond da identidade = 1; normas e traço de uma matriz conhecida
        assert!((Matrix::identity(3).cond().unwrap() - 1.0).abs() < 1e-9);
        let m = Matrix::new(2, 2, vec![1.0, -2.0, -3.0, 4.0]).unwrap();
        assert_eq!(m.norm1(), 6.0); // col1: |1|+|-3|=4 ; col2: |-2|+|4|=6 → 6
        assert_eq!(m.norm_inf(), 7.0); // lin2: |-3|+|4|=7
        assert_eq!(m.trace(), 5.0); // 1+4
        assert_eq!(m.diagonal(), vec![1.0, 4.0]);
    }

    #[test]
    fn solve_resolve_sistema() {
        // [[3,2],[1,2]] x = [5,5]  → x = [0,2.5]? verifica por substituição
        let a = Matrix::new(2, 2, vec![3.0, 2.0, 1.0, 2.0]).unwrap();
        let b = vec![5.0, 5.0];
        let x = a.solve(&b).unwrap();
        let ax = a.matvec(&x).unwrap();
        let res: f64 = ax.iter().zip(&b).map(|(p, q)| (p - q).powi(2)).sum::<f64>().sqrt();
        assert!(res < 1e-12, "residual {res}");
    }

    #[test]
    fn inversa_round_trip() {
        let a = Matrix::new(3, 3, vec![4.0, 3.0, 0.0, 3.0, 4.0, -1.0, 0.0, -1.0, 4.0]).unwrap();
        let inv = a.inv().unwrap();
        let prod = a.matmul(&inv).unwrap();
        let id = Matrix::identity(3);
        assert!(fro_diff(&prod, &id) < 1e-12, "A·A⁻¹ ≠ I");
    }

    #[test]
    fn determinante_conhecido() {
        // det([[1,2],[3,4]]) = -2
        let a = Matrix::new(2, 2, vec![1.0, 2.0, 3.0, 4.0]).unwrap();
        assert!((a.det().unwrap() - (-2.0)).abs() < 1e-12);
        // singular → 0
        let s = Matrix::new(2, 2, vec![1.0, 2.0, 2.0, 4.0]).unwrap();
        assert!(s.det().unwrap().abs() < 1e-12);
    }

    #[test]
    fn cholesky_reconstroi() {
        // SPD
        let a = Matrix::new(3, 3, vec![4.0, 12.0, -16.0, 12.0, 37.0, -43.0, -16.0, -43.0, 98.0]).unwrap();
        let l = a.cholesky().unwrap();
        let recon = l.matmul(&l.transpose()).unwrap();
        assert!(fro_diff(&recon, &a) < 1e-9, "L·Lᵀ ≠ A");
        // não-SPD → erro
        let bad = Matrix::new(2, 2, vec![1.0, 2.0, 2.0, 1.0]).unwrap();
        assert!(bad.cholesky().is_err());
    }

    #[test]
    fn qr_ortogonal_e_reconstroi() {
        let a = Matrix::new(3, 3, vec![12.0, -51.0, 4.0, 6.0, 167.0, -68.0, -4.0, 24.0, -41.0]).unwrap();
        let (q, r) = a.qr().unwrap();
        // Q ortogonal: QᵀQ = I
        let qtq = q.transpose().matmul(&q).unwrap();
        assert!(fro_diff(&qtq, &Matrix::identity(3)) < 1e-10, "QᵀQ ≠ I");
        // R triangular superior
        for i in 0..3 {
            for j in 0..i {
                assert!(r.at(i, j).abs() < 1e-10, "R não é triangular superior");
            }
        }
        // A = Q·R
        let recon = q.matmul(&r).unwrap();
        assert!(fro_diff(&recon, &a) < 1e-9, "Q·R ≠ A");
    }

    #[test]
    fn lu_reconstroi_com_permutacao() {
        let a = Matrix::new(3, 3, vec![2.0, 1.0, 1.0, 4.0, 3.0, 3.0, 8.0, 7.0, 9.0]).unwrap();
        let (l, u, p) = a.lu().unwrap();
        // P·A = L·U
        let pa = p.matmul(&a).unwrap();
        let lu = l.matmul(&u).unwrap();
        assert!(fro_diff(&pa, &lu) < 1e-12, "P·A ≠ L·U");
    }

    fn diag(s: &[f64], rows: usize, cols: usize) -> Matrix {
        let mut m = Matrix::zeros(rows, cols);
        for (i, &v) in s.iter().enumerate() {
            m.set(i, i, v);
        }
        m
    }

    #[test]
    fn eig_simetrico_reconstroi() {
        let a = Matrix::new(3, 3, vec![2.0, 1.0, 0.0, 1.0, 2.0, 1.0, 0.0, 1.0, 2.0]).unwrap();
        let (vals, v) = a.eig_symmetric().unwrap();
        // A = V·diag(λ)·Vᵀ
        let recon = v.matmul(&diag(&vals, 3, 3)).unwrap().matmul(&v.transpose()).unwrap();
        assert!(fro_diff(&recon, &a) < 1e-9, "V·Λ·Vᵀ ≠ A");
        // par próprio: A·v_i ≈ λ_i·v_i
        for i in 0..3 {
            let vi: Vec<f64> = (0..3).map(|r| v.at(r, i)).collect();
            let av = a.matvec(&vi).unwrap();
            for r in 0..3 {
                assert!((av[r] - vals[i] * vi[r]).abs() < 1e-9, "par próprio {i}");
            }
        }
        // não-simétrica → erro
        assert!(Matrix::new(2, 2, vec![1.0, 2.0, 3.0, 4.0]).unwrap().eig_symmetric().is_err());
    }

    #[test]
    fn svd_reconstroi_quadrada_e_retangular() {
        for (r, c, data) in [
            (3usize, 3usize, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 10.0]),
            (4, 2, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]),
            (2, 4, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]),
        ] {
            let a = Matrix::new(r, c, data).unwrap();
            let (u, s, v) = a.svd().unwrap();
            let k = r.min(c);
            assert_eq!(s.len(), k);
            // σ decrescentes e ≥ 0
            for w in s.windows(2) {
                assert!(w[0] >= w[1] - 1e-12 && w[1] >= -1e-12);
            }
            // U Σ Vᵀ ≈ A
            let recon = u.matmul(&diag(&s, k, k)).unwrap().matmul(&v.transpose()).unwrap();
            assert!(fro_diff(&recon, &a) < 1e-9, "U·Σ·Vᵀ ≠ A ({r}x{c})");
            // colunas de U e V ortonormais
            assert!(fro_diff(&u.transpose().matmul(&u).unwrap(), &Matrix::identity(k)) < 1e-9);
            assert!(fro_diff(&v.transpose().matmul(&v).unwrap(), &Matrix::identity(k)) < 1e-9);
        }
    }

    #[test]
    fn erros_de_forma() {
        let a = Matrix::new(2, 3, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]).unwrap();
        assert!(a.det().is_err()); // não-quadrada
        assert!(a.inv().is_err());
        assert!(Matrix::new(2, 2, vec![1.0]).is_err()); // tamanho errado
    }
}
