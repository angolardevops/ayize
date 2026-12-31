//! Inteiros positivos com qualquer número de algarismos, para as contas que não cabem em 128 bits.
//!
//! PORQUÊ base 10^9: cortar os últimos `k` algarismos, que é o que um arredondamento faz, lê-se directamente
//! nos algarismos. Em base 2 era uma divisão.

use crate::Cut;
use std::cmp::Ordering;

const BASE: u64 = 1_000_000_000;
const WIDTH: usize = 9;

/// Do menos para o mais significativo, sem zeros no fim. Zero é a lista vazia.
#[derive(Clone)]
pub(crate) struct Digits(Vec<u32>);

impl From<u128> for Digits {
    fn from(mut n: u128) -> Digits {
        let mut out = Vec::new();
        while n > 0 {
            out.push((n % u128::from(BASE)) as u32);
            n /= u128::from(BASE);
        }
        Digits(out)
    }
}

impl Digits {
    /// Quantos algarismos tem.
    pub(crate) fn len(&self) -> usize {
        self.0.last().map_or(1, |top| (self.0.len() - 1) * WIDTH + top.to_string().len())
    }

    pub(crate) fn mul(&self, o: &Digits) -> Digits {
        let mut out = vec![0u32; self.0.len() + o.0.len()];
        for (i, a) in self.0.iter().enumerate() {
            let mut carry = 0u64;
            for (j, b) in o.0.iter().enumerate() {
                let n = u64::from(out[i + j]) + u64::from(*a) * u64::from(*b) + carry;
                out[i + j] = (n % BASE) as u32;
                carry = n / BASE;
            }
            // Esta posição ainda está a zero, e o que sobra é menor do que a base.
            out[i + o.0.len()] = carry as u32;
        }
        while out.last() == Some(&0) {
            out.pop();
        }
        Digits(out)
    }

    /// O algarismo na posição `i`, a contar do fim.
    fn at(&self, i: usize) -> u32 {
        self.0.get(i / WIDTH).map_or(0, |limb| limb / 10u32.pow((i % WIDTH) as u32) % 10)
    }

    /// O número sem os últimos `k` algarismos.
    pub(crate) fn without(&self, k: usize) -> Option<u128> {
        if self.0.is_empty() {
            return Some(0);
        }
        (k..self.len()).rev().try_fold(0u128, |n, i| n.checked_mul(10)?.checked_add(self.at(i).into()))
    }

    /// Quantos zeros tem no fim, até `max`.
    pub(crate) fn zeros(&self, max: usize) -> usize {
        (0..max).take_while(|i| self.at(*i) == 0).count()
    }

    /// O número sem os últimos `k` algarismos (`None` se não couber em 128 bits), e o que se perdeu.
    pub(crate) fn cut(&self, k: u32) -> (Option<u128>, Cut) {
        let k = k as usize;
        if k == 0 {
            return (self.without(0), Cut::Nothing);
        }
        let below = (0..(k - 1).min(self.len())).any(|i| self.at(i) != 0);
        let lost = match (self.at(k - 1).cmp(&5), below) {
            (Ordering::Less, false) if self.at(k - 1) == 0 => Cut::Nothing,
            (Ordering::Equal, true) => Cut::Some(Ordering::Greater),
            (o, _) => Cut::Some(o),
        };
        (self.without(k), lost)
    }
}
