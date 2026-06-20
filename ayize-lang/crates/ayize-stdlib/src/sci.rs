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
        if data.len() != rows * cols {
            return Err(format!(
                "matrix {rows}x{cols} needs {} values, got {}",
                rows * cols,
                data.len()
            ));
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
    /// Erra se `A` não for positiva-definida.
    pub fn cholesky(&self) -> Result<Matrix, String> {
        let n = self.require_square("cholesky")?;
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fro_diff(a: &Matrix, b: &Matrix) -> f64 {
        assert_eq!((a.rows, a.cols), (b.rows, b.cols));
        a.data.iter().zip(&b.data).map(|(x, y)| (x - y) * (x - y)).sum::<f64>().sqrt()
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

    #[test]
    fn erros_de_forma() {
        let a = Matrix::new(2, 3, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]).unwrap();
        assert!(a.det().is_err()); // não-quadrada
        assert!(a.inv().is_err());
        assert!(Matrix::new(2, 2, vec![1.0]).is_err()); // tamanho errado
    }
}
