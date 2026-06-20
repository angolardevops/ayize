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
    fn dft_idft_round_trip() {
        let x: Vec<Complex> = [1.0, 2.0, -3.0, 0.5, 4.0, -1.0, 2.5, 0.0]
            .iter()
            .map(|&r| Complex::new(r, 0.0))
            .collect();
        let back = idft(&dft(&x));
        assert!(x.iter().zip(&back).all(|(a, b)| cclose(*a, *b)));
    }
}
