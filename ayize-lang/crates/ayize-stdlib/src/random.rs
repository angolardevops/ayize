//! Gerador de números pseudo-aleatórios com **seed determinística** — a base da
//! reprodutibilidade em ML. Algoritmo: xoshiro256** (rápido, boa qualidade),
//! semeado por splitmix64. Mesma seed ⇒ mesma sequência, sempre.

/// Um gerador com estado. Cria-se com uma seed; é determinístico.
pub struct Rng {
    s: [u64; 4],
}

impl Rng {
    /// Cria um gerador a partir de uma seed (splitmix64 expande-a para o estado).
    pub fn new(seed: u64) -> Self {
        let mut sm = seed;
        let mut next = || {
            sm = sm.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = sm;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };
        Rng { s: [next(), next(), next(), next()] }
    }

    /// Próximo `u64` da sequência.
    pub fn next_u64(&mut self) -> u64 {
        let result = self.s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = self.s[1] << 17;
        self.s[2] ^= self.s[0];
        self.s[3] ^= self.s[1];
        self.s[1] ^= self.s[2];
        self.s[0] ^= self.s[3];
        self.s[2] ^= t;
        self.s[3] = self.s[3].rotate_left(45);
        result
    }

    /// Float em `[0, 1)`.
    pub fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }

    /// Float uniforme em `[lo, hi)`.
    pub fn uniform(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next_f64()
    }

    /// Inteiro uniforme em `[lo, hi)`.
    pub fn range(&mut self, lo: i64, hi: i64) -> i64 {
        assert!(hi > lo, "empty range");
        let span = (hi - lo) as u64;
        lo + (self.next_u64() % span) as i64
    }

    /// Amostra de uma normal (Gaussiana) com média e desvio-padrão dados (Box-Muller).
    pub fn normal(&mut self, mean: f64, std: f64) -> f64 {
        let u1 = self.next_f64().max(1e-12);
        let u2 = self.next_f64();
        let z = (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos();
        mean + std * z
    }

    /// Baralha um slice no lugar (Fisher-Yates).
    pub fn shuffle<T>(&mut self, slice: &mut [T]) {
        for i in (1..slice.len()).rev() {
            let j = (self.next_u64() % (i as u64 + 1)) as usize;
            slice.swap(i, j);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mesma_seed_mesma_sequencia() {
        let mut a = Rng::new(42);
        let mut b = Rng::new(42);
        let sa: Vec<u64> = (0..5).map(|_| a.next_u64()).collect();
        let sb: Vec<u64> = (0..5).map(|_| b.next_u64()).collect();
        assert_eq!(sa, sb); // reprodutibilidade — o ponto fulcral
    }

    #[test]
    fn seeds_diferentes_diferem() {
        let mut a = Rng::new(1);
        let mut b = Rng::new(2);
        assert_ne!(a.next_u64(), b.next_u64());
    }

    #[test]
    fn f64_no_intervalo_unitario() {
        let mut r = Rng::new(7);
        for _ in 0..1000 {
            let x = r.next_f64();
            assert!((0.0..1.0).contains(&x));
        }
    }

    #[test]
    fn range_dentro_dos_limites() {
        let mut r = Rng::new(123);
        for _ in 0..1000 {
            let v = r.range(10, 20);
            assert!((10..20).contains(&v));
        }
    }

    #[test]
    fn shuffle_e_uma_permutacao() {
        let mut r = Rng::new(99);
        let mut xs: Vec<i32> = (0..50).collect();
        let original = xs.clone();
        r.shuffle(&mut xs);
        let mut ordenado = xs.clone();
        ordenado.sort();
        assert_eq!(ordenado, original); // mesmos elementos, ordem trocada
    }

    #[test]
    fn normal_tem_media_aproximada() {
        let mut r = Rng::new(2024);
        let n = 20_000;
        let soma: f64 = (0..n).map(|_| r.normal(5.0, 2.0)).sum();
        let media = soma / n as f64;
        assert!((media - 5.0).abs() < 0.1, "média {media} longe de 5.0");
    }
}
