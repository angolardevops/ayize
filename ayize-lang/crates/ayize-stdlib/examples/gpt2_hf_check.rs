//! Portão G2 (ADR-0010): os logits do `Gpt` da Ayize, carregado com os pesos publicados do
//! GPT-2, comparados com os da implementação de referência (HuggingFace transformers).
//!
//! ```text
//! python tools/g2/gpt2_reference.py <dir_gpt2> <ref>          # num ambiente com torch
//! cargo run --release -p ayize-stdlib --example gpt2_hf_check -- <dir_gpt2> <ref>
//! ```
//! Sai com código ≠ 0 se a diferença máxima contra a referência f32 passar de 1e-3.

use ayize_stdlib::gpt::Gpt;
use ayize_stdlib::json::{self, Json};

const TOL_F32: f64 = 1e-3;

fn read_f64s(path: &str) -> Result<Vec<f64>, String> {
    let b = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    if b.len() % 8 != 0 {
        return Err(format!("{path}: size {} is not a multiple of 8", b.len()));
    }
    Ok(b.chunks_exact(8)
        .map(|c| f64::from_le_bytes(c.try_into().unwrap()))
        .collect())
}

fn field<'a>(j: &'a Json, k: &str) -> Result<&'a Json, String> {
    match j {
        Json::Object(m) => m
            .iter()
            .find(|(kk, _)| kk == k)
            .map(|(_, v)| v)
            .ok_or(format!("missing `{k}`")),
        _ => Err("reference meta is not an object".into()),
    }
}

fn ints(j: &Json) -> Result<Vec<usize>, String> {
    match j {
        Json::Array(v) => v
            .iter()
            .map(|x| match x {
                Json::Int(i) if *i >= 0 => Ok(*i as usize),
                Json::Num(f) if *f >= 0.0 && f.fract() == 0.0 => Ok(*f as usize),
                _ => Err("expected a non-negative integer".to_string()),
            })
            .collect(),
        _ => Err("expected an array".into()),
    }
}

/// Diferença absoluta máxima e onde ocorre.
fn max_diff(a: &[f64], b: &[f64]) -> (f64, usize) {
    a.iter()
        .zip(b)
        .enumerate()
        .fold((0.0, 0), |(m, at), (i, (x, y))| {
            let d = (x - y).abs();
            if d > m {
                (d, i)
            } else {
                (m, at)
            }
        })
}

fn argmax(row: &[f64]) -> usize {
    row.iter()
        .enumerate()
        .fold(0, |best, (i, &v)| if v > row[best] { i } else { best })
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        return Err("usage: gpt2_hf_check <dir_gpt2> <ref_prefix>".into());
    }
    let (dir, refp) = (&args[1], &args[2]);
    let meta =
        json::parse(&std::fs::read_to_string(format!("{refp}.json")).map_err(|e| e.to_string())?)?;
    let ids = ints(field(&meta, "ids")?)?;
    let shape = ints(field(&meta, "shape")?)?;

    let bytes = std::fs::read(format!("{dir}/model.safetensors")).map_err(|e| e.to_string())?;
    let t0 = std::time::Instant::now();
    let g = Gpt::from_gpt2_hf(&bytes, 12)?;
    drop(bytes);
    let n: usize = g
        .params()
        .iter()
        .map(|p| p.shape().iter().product::<usize>())
        .sum();
    eprintln!(
        "loaded: {n} params, vocab {}, d {}, ctx {}, layers {} ({:.1} s)",
        g.vocab,
        g.d,
        g.block_size,
        g.n_layers,
        t0.elapsed().as_secs_f64()
    );

    let t1 = std::time::Instant::now();
    let logits = g.forward(&ids).value();
    eprintln!(
        "forward: {} tokens in {:.2} s",
        ids.len(),
        t1.elapsed().as_secs_f64()
    );
    if logits.shape != shape {
        return Err(format!(
            "logits shape {:?} != reference {:?}",
            logits.shape, shape
        ));
    }
    let vocab = shape[1];
    let mut worst32 = 0.0;
    for (name, tol) in [("f64", None), ("f32", Some(TOL_F32))] {
        let r = read_f64s(&format!("{refp}.{name}.bin"))?;
        if r.len() != logits.data.len() {
            return Err(format!(
                "reference {name}: {} values, expected {}",
                r.len(),
                logits.data.len()
            ));
        }
        let (d, at) = max_diff(&logits.data, &r);
        let same_argmax = (0..shape[0]).all(|t| {
            argmax(&logits.data[t * vocab..(t + 1) * vocab])
                == argmax(&r[t * vocab..(t + 1) * vocab])
        });
        let mean = logits
            .data
            .iter()
            .zip(&r)
            .map(|(a, b)| (a - b).abs())
            .sum::<f64>()
            / r.len() as f64;
        println!(
            "vs reference {name}: max |Δ| = {d:.3e} (token {}, id {}), mean |Δ| = {mean:.3e}, argmax equal at every position: {same_argmax}{}",
            at / vocab,
            at % vocab,
            tol.map(|t| format!(", tolerance {t:e}")).unwrap_or_default()
        );
        if tol.is_some() {
            worst32 = d;
        }
    }
    let last = &logits.data[(shape[0] - 1) * vocab..];
    println!("argmax of the last position: id {}", argmax(last));
    if worst32 > TOL_F32 {
        return Err(format!(
            "G2 FAILED: max |Δ| vs f32 reference {worst32:e} > {TOL_F32:e}"
        ));
    }
    println!("G2 logits: PASS");
    Ok(())
}
