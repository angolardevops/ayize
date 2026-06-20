//! Suite de **validação numérica** — impõe as identidades e tolerâncias do contrato
//! em `docs/REPRODUCIBILITY.md` sobre **muitos casos aleatórios** (não só matrizes
//! escolhidas à mão). Falha o build se uma identidade for violada. Também verifica
//! o **determinismo** (mesma seed → saída idêntica).
//!
//! PRNG próprio (splitmix64) → reprodutível e sem dependências.
#![allow(clippy::needless_range_loop)]

use ayize_stdlib::complex::{self, Complex};
use ayize_stdlib::random::Rng as SeededRng;
use ayize_stdlib::sci::Matrix;

struct Rng(u64);
impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    /// uniforme em [-1, 1)
    fn sym(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    }
}

fn fro_diff(a: &Matrix, b: &Matrix) -> f64 {
    assert_eq!((a.rows, a.cols), (b.rows, b.cols));
    a.data.iter().zip(&b.data).map(|(x, y)| (x - y) * (x - y)).sum::<f64>().sqrt()
}

fn diag(s: &[f64], rows: usize, cols: usize) -> Matrix {
    let mut m = Matrix::zeros(rows, cols);
    for (i, &v) in s.iter().enumerate() {
        m.set_at(i, i, v);
    }
    m
}

// helper de teste para escrever na matriz (a stdlib não expõe `set` público)
trait SetAt {
    fn set_at(&mut self, i: usize, j: usize, v: f64);
}
impl SetAt for Matrix {
    fn set_at(&mut self, i: usize, j: usize, v: f64) {
        self.data[i * self.cols + j] = v;
    }
}

/// Matriz aleatória `n×n` com dominância diagonal → bem-condicionada (κ moderado).
fn well_conditioned(rng: &mut Rng, n: usize) -> Matrix {
    let mut m = Matrix::zeros(n, n);
    for i in 0..n {
        for j in 0..n {
            m.set_at(i, j, rng.sym());
        }
        m.set_at(i, i, m.at(i, i) + n as f64 + 1.0);
    }
    m
}

#[test]
fn identidades_solve_inv_det() {
    let mut rng = Rng(0xC0FFEE);
    for _ in 0..50 {
        let n = 2 + (rng.next_u64() % 5) as usize; // 2..=6
        let a = well_conditioned(&mut rng, n);

        // solve: ‖A·x − b‖/‖b‖ ≤ 1e-9
        let b: Vec<f64> = (0..n).map(|_| rng.sym()).collect();
        let x = a.solve(&b).unwrap();
        let ax = a.matvec(&x).unwrap();
        let num: f64 = ax.iter().zip(&b).map(|(p, q)| (p - q).powi(2)).sum::<f64>().sqrt();
        let den: f64 = b.iter().map(|q| q * q).sum::<f64>().sqrt();
        assert!(num / den <= 1e-9, "solve residual {} (n={n})", num / den);

        // inv: ‖A·A⁻¹ − I‖_F pequeno (bem-condicionada)
        let inv = a.inv().unwrap();
        let id = a.matmul(&inv).unwrap();
        assert!(fro_diff(&id, &Matrix::identity(n)) < 1e-8, "A·A⁻¹ ≠ I (n={n})");

        // det(A) ≠ 0 (bem-condicionada) e det(A)·det(A⁻¹) ≈ 1
        let da = a.det().unwrap();
        let di = inv.det().unwrap();
        assert!((da * di - 1.0).abs() < 1e-6, "det(A)·det(A⁻¹) = {}", da * di);
    }
}

#[test]
fn identidades_qr_e_svd() {
    let mut rng = Rng(0x1234_5678);
    for _ in 0..40 {
        let m = 2 + (rng.next_u64() % 5) as usize;
        let n = 2 + (rng.next_u64() % 5) as usize;
        let data: Vec<f64> = (0..m * n).map(|_| rng.sym() * 5.0).collect();
        let a = Matrix::new(m, n, data).unwrap();

        // QR (m×n): QᵀQ = I_m e Q·R = A
        let (q, r) = a.qr().unwrap();
        assert!(fro_diff(&q.transpose().matmul(&q).unwrap(), &Matrix::identity(m)) < 1e-9, "QᵀQ ≠ I");
        assert!(fro_diff(&q.matmul(&r).unwrap(), &a) < 1e-8, "Q·R ≠ A ({m}x{n})");

        // SVD: U·Σ·Vᵀ = A, colunas ortonormais, σ decrescentes ≥ 0
        let (u, s, v) = a.svd().unwrap();
        let k = m.min(n);
        for w in s.windows(2) {
            assert!(w[0] >= w[1] - 1e-12 && w[1] >= -1e-12, "σ não ordenados/≥0");
        }
        let recon = u.matmul(&diag(&s, k, k)).unwrap().matmul(&v.transpose()).unwrap();
        assert!(fro_diff(&recon, &a) < 1e-8, "U·Σ·Vᵀ ≠ A ({m}x{n})");
        assert!(fro_diff(&u.transpose().matmul(&u).unwrap(), &Matrix::identity(k)) < 1e-9, "U não ortonormal");
        assert!(fro_diff(&v.transpose().matmul(&v).unwrap(), &Matrix::identity(k)) < 1e-9, "V não ortonormal");
    }
}

#[test]
fn identidades_cholesky_e_eig() {
    let mut rng = Rng(0xABCD_EF01);
    for _ in 0..40 {
        let n = 2 + (rng.next_u64() % 5) as usize;
        // matriz simétrica S = M + Mᵀ
        let mut s = Matrix::zeros(n, n);
        for i in 0..n {
            for j in 0..n {
                s.set_at(i, j, rng.sym() * 3.0);
            }
        }
        let sym = s.transpose().matmul(&s).unwrap(); // SPD: SᵀS
        // SPD bem-condicionada: SᵀS + nI
        let mut spd = sym.clone();
        for i in 0..n {
            spd.set_at(i, i, spd.at(i, i) + n as f64);
        }

        // Cholesky: L·Lᵀ = SPD
        let l = spd.cholesky().unwrap();
        assert!(fro_diff(&l.matmul(&l.transpose()).unwrap(), &spd) < 1e-8, "L·Lᵀ ≠ A");

        // eig simétrico: V·diag(λ)·Vᵀ = SPD e pares próprios
        let (vals, vmat) = spd.eig_symmetric().unwrap();
        let recon = vmat.matmul(&diag(&vals, n, n)).unwrap().matmul(&vmat.transpose()).unwrap();
        assert!(fro_diff(&recon, &spd) < 1e-7, "V·Λ·Vᵀ ≠ A");
        for i in 0..n {
            assert!(vals[i] > 0.0, "SPD deve ter λ > 0"); // SPD → positivos
            let vi: Vec<f64> = (0..n).map(|r| vmat.at(r, i)).collect();
            let av = spd.matvec(&vi).unwrap();
            for r in 0..n {
                assert!((av[r] - vals[i] * vi[r]).abs() < 1e-7, "par próprio {i}");
            }
        }
    }
}

#[test]
fn fft_round_trip_aleatorio() {
    let mut rng = Rng(0x5555_AAAA);
    for n in 1..=33 {
        let x: Vec<Complex> = (0..n).map(|_| Complex::new(rng.sym(), rng.sym())).collect();
        let back = complex::ifft(&complex::fft(&x));
        let err: f64 = x
            .iter()
            .zip(&back)
            .map(|(a, b)| (a.re - b.re).powi(2) + (a.im - b.im).powi(2))
            .sum::<f64>()
            .sqrt();
        assert!(err < 1e-10, "ifft(fft(x)) ≠ x em n={n} (erro {err})");
    }
}

#[test]
fn determinismo_mesma_seed_mesma_saida() {
    // O contrato de determinismo: mesma seed → sequência idêntica.
    let seq = |seed: u64| {
        let mut r = SeededRng::new(seed);
        (0..64).map(|_| r.next_u64()).collect::<Vec<_>>()
    };
    assert_eq!(seq(42), seq(42), "Rng(seed) não é determinístico");
    assert_ne!(seq(42), seq(43), "seeds diferentes deram a mesma sequência");
}
