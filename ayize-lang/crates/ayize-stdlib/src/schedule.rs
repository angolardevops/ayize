//! *Schedules* da taxa de aprendizagem (AEP-0045 §5): funções puras do passo.
//!
//! PORQUÊ funções e não objectos com estado: a taxa do passo `s` depende só de `s` e das
//! opções, por isso um treino retomado no passo 5000 tem a mesma taxa que teria sem parar, e
//! cada valor testa-se contra a fórmula. Compõem-se com `opt.set_lr(schedule.cosine(s, …))`,
//! sem uma hierarquia de classes.
//!
//! O aquecimento (*warmup*) é `base·(s+1)/warmup` nos passos `s < warmup`, como no nanoGPT: a
//! taxa sobe até `base` no último passo de aquecimento e nunca é 0 (o `set_lr` recusa 0).

use std::f64::consts::PI;

/// As opções comuns. A validação devolve a regra que falhou, para a mensagem de E0562.
#[derive(Debug, Clone, Copy)]
pub struct Opts {
    pub base: f64,
    pub warmup: i64,
    pub total: Option<i64>,
    pub min: f64,
}

/// A forma da descida depois do aquecimento.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Shape {
    Constant,
    Linear,
    Cosine,
}

fn check(step: i64, o: &Opts, shape: Shape) -> Result<(), String> {
    if step < 0 {
        return Err(format!("the step is >= 0, got {step}"));
    }
    if !(o.base.is_finite() && o.base > 0.0) {
        return Err(format!("`base` is a finite number > 0, got {}", o.base));
    }
    if o.warmup < 0 {
        return Err(format!("`warmup` is >= 0, got {}", o.warmup));
    }
    if shape != Shape::Constant {
        let total = o.total.ok_or("`total` is required")?;
        if total <= o.warmup {
            return Err(format!("`total` is greater than `warmup`, got total {total} and warmup {}", o.warmup));
        }
        if !(o.min.is_finite() && o.min >= 0.0 && o.min <= o.base) {
            return Err(format!("`min` is in [0, base], got {} with base {}", o.min, o.base));
        }
    }
    Ok(())
}

/// A taxa do passo `step`.
pub fn rate(step: i64, o: &Opts, shape: Shape) -> Result<f64, String> {
    check(step, o, shape)?;
    if step < o.warmup {
        return Ok(o.base * (step + 1) as f64 / o.warmup as f64);
    }
    let Some(total) = o.total.filter(|_| shape != Shape::Constant) else { return Ok(o.base) };
    if step >= total {
        return Ok(o.min);
    }
    // a fracção da descida já feita, em [0, 1)
    let p = (step - o.warmup) as f64 / (total - o.warmup) as f64;
    Ok(match shape {
        Shape::Linear => o.base - (o.base - o.min) * p,
        Shape::Cosine => o.min + 0.5 * (o.base - o.min) * (1.0 + (PI * p).cos()),
        Shape::Constant => o.base,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn o(warmup: i64, total: i64, min: f64) -> Opts {
        Opts { base: 1e-3, warmup, total: Some(total), min }
    }

    #[test]
    fn cosseno_bate_com_a_formula() {
        let op = o(10, 110, 1e-4);
        for s in [10, 11, 35, 60, 85, 109] {
            let p = (s - 10) as f64 / 100.0;
            let want = 1e-4 + 0.5 * (1e-3 - 1e-4) * (1.0 + (std::f64::consts::PI * p).cos());
            assert_eq!(rate(s, &op, Shape::Cosine).unwrap(), want, "passo {s}");
        }
        // o meio da descida é a média de base e min; o fim é min
        assert!((rate(60, &op, Shape::Cosine).unwrap() - 5.5e-4).abs() < 1e-15);
        assert_eq!(rate(110, &op, Shape::Cosine).unwrap(), 1e-4);
        assert_eq!(rate(5000, &op, Shape::Cosine).unwrap(), 1e-4);
    }

    #[test]
    fn aquecimento_sobe_ate_base_e_nunca_e_zero() {
        let op = o(4, 10, 0.0);
        let r: Vec<f64> = (0..5).map(|s| rate(s, &op, Shape::Cosine).unwrap()).collect();
        assert_eq!(r, [2.5e-4, 5e-4, 7.5e-4, 1e-3, 1e-3]);
        let c = Opts { base: 1e-3, warmup: 2, total: None, min: 0.0 };
        assert_eq!(rate(0, &c, Shape::Constant).unwrap(), 5e-4);
        assert_eq!(rate(7, &c, Shape::Constant).unwrap(), 1e-3);
    }

    #[test]
    fn linear_desce_ate_min() {
        let op = o(0, 4, 0.0);
        let r: Vec<f64> = (0..6).map(|s| rate(s, &op, Shape::Linear).unwrap()).collect();
        assert_eq!(r, [1e-3, 7.5e-4, 5e-4, 2.5e-4, 0.0, 0.0]);
    }

    #[test]
    fn opcoes_invalidas_dizem_a_regra() {
        let op = o(10, 10, 0.0);
        assert!(rate(0, &op, Shape::Cosine).unwrap_err().contains("`total` is greater than `warmup`"));
        assert!(rate(-1, &o(0, 10, 0.0), Shape::Linear).unwrap_err().contains("the step is >= 0"));
        let neg = Opts { base: 0.0, warmup: 0, total: None, min: 0.0 };
        assert!(rate(0, &neg, Shape::Constant).unwrap_err().contains("`base` is a finite number > 0"));
        assert!(rate(0, &o(0, 10, 2e-3), Shape::Cosine).unwrap_err().contains("`min` is in [0, base]"));
        let sem_total = Opts { base: 1e-3, warmup: 0, total: None, min: 0.0 };
        assert!(rate(0, &sem_total, Shape::Linear).unwrap_err().contains("`total` is required"));
    }
}
