//! Números complexos (`f64`) — a base de processamento de sinal e de computação
//! quântica (amplitudes são complexas). Inclui a DFT (transformada discreta de
//! Fourier) e a sua inversa. É o tipo numérico que falta para esses domínios.

/// Um número complexo `re + im·i`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Complex {
    pub re: f64,
    pub im: f64,
}

impl Complex {
    pub fn new(re: f64, im: f64) -> Self {
        Complex { re, im }
    }
    /// A unidade imaginária `i`.
    pub fn i() -> Self {
        Complex { re: 0.0, im: 1.0 }
    }
    pub fn scale(self, s: f64) -> Complex {
        Complex::new(self.re * s, self.im * s)
    }
    /// Soma `(a+bi) + (c+di) = (a+c) + (b+d)i`.
    #[allow(clippy::should_implement_trait)]
    pub fn add(self, o: Complex) -> Complex {
        Complex::new(self.re + o.re, self.im + o.im)
    }
    /// Produto `(a+bi)(c+di) = (ac−bd) + (ad+bc)i`.
    #[allow(clippy::should_implement_trait)]
    pub fn mul(self, o: Complex) -> Complex {
        Complex::new(self.re * o.re - self.im * o.im, self.re * o.im + self.im * o.re)
    }
    /// O conjugado `re − im·i`.
    pub fn conj(self) -> Complex {
        Complex::new(self.re, -self.im)
    }
    /// O módulo `|z| = √(re² + im²)`.
    pub fn abs(self) -> f64 {
        (self.re * self.re + self.im * self.im).sqrt()
    }
    /// A exponencial complexa `e^z = e^re·(cos im + i·sin im)`.
    pub fn exp(self) -> Complex {
        let e = self.re.exp();
        Complex::new(e * self.im.cos(), e * self.im.sin())
    }
    /// O argumento (ângulo/fase) `atan2(im, re)` em radianos.
    pub fn arg(self) -> f64 {
        self.im.atan2(self.re)
    }
    /// O logaritmo natural complexo `ln|z| + i·arg(z)`.
    pub fn ln(self) -> Complex {
        Complex::new(self.abs().ln(), self.arg())
    }
    /// A raiz quadrada complexa (ramo principal).
    pub fn sqrt(self) -> Complex {
        let r = self.abs().sqrt();
        let theta = self.arg() / 2.0;
        Complex::new(r * theta.cos(), r * theta.sin())
    }
    /// Potência complexa `z^w = e^{w·ln z}`.
    pub fn pow(self, w: Complex) -> Complex {
        if self.re == 0.0 && self.im == 0.0 {
            return Complex::new(0.0, 0.0);
        }
        (w * self.ln()).exp()
    }
    /// Diferença e quociente (expostos ao `.az`; a aritmética já existe via operadores).
    #[allow(clippy::should_implement_trait)]
    pub fn sub(self, o: Complex) -> Complex {
        self - o
    }
    #[allow(clippy::should_implement_trait)]
    pub fn div(self, o: Complex) -> Complex {
        self / o
    }
}

impl std::ops::Add for Complex {
    type Output = Complex;
    fn add(self, o: Complex) -> Complex {
        Complex::new(self.re + o.re, self.im + o.im)
    }
}
impl std::ops::Sub for Complex {
    type Output = Complex;
    fn sub(self, o: Complex) -> Complex {
        Complex::new(self.re - o.re, self.im - o.im)
    }
}
impl std::ops::Mul for Complex {
    type Output = Complex;
    fn mul(self, o: Complex) -> Complex {
        Complex::new(self.re * o.re - self.im * o.im, self.re * o.im + self.im * o.re)
    }
}
impl std::ops::Div for Complex {
    type Output = Complex;
    fn div(self, o: Complex) -> Complex {
        let d = o.re * o.re + o.im * o.im;
        Complex::new((self.re * o.re + self.im * o.im) / d, (self.im * o.re - self.re * o.im) / d)
    }
}

/// DFT (O(n²)): `X_k = Σ_n x_n · e^{−2πi·kn/N}`.
pub fn dft(x: &[Complex]) -> Vec<Complex> {
    let n = x.len();
    (0..n)
        .map(|k| {
            let mut acc = Complex::new(0.0, 0.0);
            for (j, &xj) in x.iter().enumerate() {
                let angle = -2.0 * std::f64::consts::PI * (k * j) as f64 / n as f64;
                acc = acc + xj * Complex::new(angle.cos(), angle.sin());
            }
            acc
        })
        .collect()
}

/// DFT inversa: `x_n = (1/N) Σ_k X_k · e^{+2πi·kn/N}`.
pub fn idft(spec: &[Complex]) -> Vec<Complex> {
    let n = spec.len();
    (0..n)
        .map(|j| {
            let mut acc = Complex::new(0.0, 0.0);
            for (k, &xk) in spec.iter().enumerate() {
                let angle = 2.0 * std::f64::consts::PI * (k * j) as f64 / n as f64;
                acc = acc + xk * Complex::new(angle.cos(), angle.sin());
            }
            acc.scale(1.0 / n as f64)
        })
        .collect()
}

use std::f64::consts::PI;

/// FFT (Cooley–Tukey) — O(n log n), o mesmo resultado da `dft` mas rápido. Funciona
/// para **qualquer** `n`: radix-2 iterativo quando `n` é potência de 2; Bluestein
/// (via convolução) caso contrário.
pub fn fft(x: &[Complex]) -> Vec<Complex> {
    transform(x, false)
}

/// FFT inversa (normalizada por `1/n`). `ifft(fft(x)) == x` (até erro numérico).
pub fn ifft(x: &[Complex]) -> Vec<Complex> {
    transform(x, true)
}

fn transform(x: &[Complex], inverse: bool) -> Vec<Complex> {
    let n = x.len();
    if n == 0 {
        return Vec::new();
    }
    let mut out =
        if n.is_power_of_two() { radix2(x, inverse) } else { bluestein(x, inverse) };
    if inverse {
        let s = 1.0 / n as f64;
        for c in &mut out {
            *c = c.scale(s);
        }
    }
    out
}

/// FFT iterativa radix-2 (n potência de 2). NÃO normaliza (o `transform` trata disso).
fn radix2(x: &[Complex], inverse: bool) -> Vec<Complex> {
    let n = x.len();
    let mut a = x.to_vec();
    // permutação por inversão de bits
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            a.swap(i, j);
        }
    }
    let mut len = 2usize;
    while len <= n {
        let sign = if inverse { 1.0 } else { -1.0 };
        let ang = sign * 2.0 * PI / len as f64;
        let wlen = Complex::new(ang.cos(), ang.sin());
        let mut i = 0usize;
        while i < n {
            let mut w = Complex::new(1.0, 0.0);
            for k in 0..len / 2 {
                let u = a[i + k];
                let v = a[i + k + len / 2] * w;
                a[i + k] = u + v;
                a[i + k + len / 2] = u - v;
                w = w * wlen;
            }
            i += len;
        }
        len <<= 1;
    }
    a
}

/// Algoritmo de Bluestein: reduz uma DFT de tamanho arbitrário a uma convolução
/// (calculada por FFTs radix-2 de tamanho `m ≥ 2n−1`). NÃO normaliza.
// Índices acedem a `chirp`/`av`/`bv` em simultâneo: o laço indexado é mais claro.
#[allow(clippy::needless_range_loop)]
fn bluestein(x: &[Complex], inverse: bool) -> Vec<Complex> {
    let n = x.len();
    let sign = if inverse { 1.0 } else { -1.0 };
    // chirp_j = exp(sign·i·π·j²/n); j² mod 2n preserva a precisão para n grande
    let mut chirp = vec![Complex::new(0.0, 0.0); n];
    for j in 0..n {
        let jj = ((j as u128 * j as u128) % (2 * n as u128)) as f64;
        let ang = sign * PI * jj / n as f64;
        chirp[j] = Complex::new(ang.cos(), ang.sin());
    }
    let m = (2 * n - 1).next_power_of_two();
    let mut av = vec![Complex::new(0.0, 0.0); m];
    let mut bv = vec![Complex::new(0.0, 0.0); m];
    for j in 0..n {
        av[j] = x[j] * chirp[j];
    }
    bv[0] = chirp[0].conj();
    for j in 1..n {
        let conj = chirp[j].conj();
        bv[j] = conj;
        bv[m - j] = conj;
    }
    // convolução circular = ifft(fft(a)·fft(b))
    let fa = radix2(&av, false);
    let fb = radix2(&bv, false);
    let fc: Vec<Complex> = fa.iter().zip(&fb).map(|(p, q)| *p * *q).collect();
    let mut conv = radix2(&fc, true);
    let invm = 1.0 / m as f64;
    for c in &mut conv {
        *c = c.scale(invm);
    }
    (0..n).map(|k| conv[k] * chirp[k]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    fn cclose(a: Complex, b: Complex) -> bool {
        (a.re - b.re).abs() < 1e-9 && (a.im - b.im).abs() < 1e-9
    }

    #[test]
    fn aritmetica() {
        let a = Complex::new(1.0, 2.0);
        let b = Complex::new(3.0, 4.0);
        assert_eq!(a * b, Complex::new(-5.0, 10.0)); // (1+2i)(3+4i) = -5+10i
        assert_eq!(a + b, Complex::new(4.0, 6.0));
        assert_eq!(Complex::new(3.0, 4.0).abs(), 5.0);
        assert!(cclose(b / b, Complex::new(1.0, 0.0)));
    }

    #[test]
    fn euler_e_ipi_e_menos_um() {
        // e^{iπ} = −1 (a identidade de Euler)
        let z = Complex::i().scale(PI).exp();
        assert!(cclose(z, Complex::new(-1.0, 0.0)));
    }

    #[test]
    fn dft_de_constante_tem_pico_em_zero() {
        // DFT de [1,1,1,1] = [4,0,0,0]
        let x: Vec<Complex> = vec![Complex::new(1.0, 0.0); 4];
        let spec = dft(&x);
        assert!(cclose(spec[0], Complex::new(4.0, 0.0)));
        for s in &spec[1..] {
            assert!(cclose(*s, Complex::new(0.0, 0.0)));
        }
    }

    #[test]
    fn fft_iguala_dft_e_round_trip() {
        for n in [1usize, 2, 4, 5, 6, 7, 8, 12, 16] {
            let x: Vec<Complex> =
                (0..n).map(|i| Complex::new((i as f64 * 0.7).sin(), (i as f64 * 0.3).cos())).collect();
            // fft == dft
            let f = fft(&x);
            let d = dft(&x);
            assert!(f.iter().zip(&d).all(|(a, b)| cclose(*a, *b)), "fft≠dft em n={n}");
            // ifft(fft(x)) == x
            let back = ifft(&f);
            assert!(x.iter().zip(&back).all(|(a, b)| cclose(*a, *b)), "round-trip falhou em n={n}");
        }
    }

    #[test]
    fn dft_idft_round_trip() {
        let x: Vec<Complex> = [1.0, 2.0, -3.0, 0.5, 4.0, -1.0, 2.5, 0.0]
            .iter()
            .map(|&r| Complex::new(r, 0.0))
            .collect();
        let back = idft(&dft(&x));
        assert!(x.iter().zip(&back).all(|(a, b)| cclose(*a, *b)));
    }
}
