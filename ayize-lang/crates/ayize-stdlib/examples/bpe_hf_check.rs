//! Valida o tokenizer BPE da Ayize contra o do HuggingFace (`tokenizers`): os mesmos ids em
//! todos os casos do corpus, as mesmas *pieces* do pré-tokenizador (se a referência as tiver),
//! e `decode(ids do HF) == texto`.
//!
//! ```text
//! python tools/g2/bpe_reference.py <dir_tokenizer> <ref.json> [ficheiros...]        # GPT-2
//! python tools/g2/tokenizer_reference.py <dir>/tokenizer.json <ref.json> [ficheiros...]  # qualquer
//! cargo run --release -p ayize-stdlib --example bpe_hf_check -- <dir_tokenizer> <ref.json>
//! ```
//! Sai com código ≠ 0 se algum caso divergir.

use ayize_stdlib::bpe::Bpe;
use ayize_stdlib::json::{self, Json};

fn field<'a>(j: &'a Json, k: &str) -> Result<&'a Json, String> {
    j.get(k).ok_or_else(|| format!("missing `{k}`"))
}

fn text(j: &Json) -> Result<String, String> {
    match j {
        Json::Str(s) => Ok(s.clone()),
        _ => Err("expected a string".into()),
    }
}

fn ids(j: &Json) -> Result<Vec<u32>, String> {
    match j {
        Json::Array(v) => v
            .iter()
            .map(|x| match x {
                Json::Int(i) if *i >= 0 => Ok(*i as u32),
                _ => Err("expected a non-negative integer id".to_string()),
            })
            .collect(),
        _ => Err("expected an array of ids".into()),
    }
}

fn pieces(j: &Json) -> Result<Vec<String>, String> {
    match j {
        Json::Array(v) => v.iter().map(text).collect(),
        _ => Err("expected an array of pieces".into()),
    }
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        return Err("usage: bpe_hf_check <dir_tokenizer> <ref.json>".into());
    }
    let tj = std::fs::read_to_string(format!("{}/tokenizer.json", args[1]))
        .map_err(|e| e.to_string())?;
    let bpe = Bpe::from_json(&tj)?;
    println!("pre-tokenizer: {:?}", bpe.pre_tokenizer());
    let reference = json::parse(&std::fs::read_to_string(&args[2]).map_err(|e| e.to_string())?)?;
    let cases = match field(&reference, "cases")? {
        Json::Array(c) => c,
        _ => return Err("`cases` must be an array".into()),
    };
    let (mut ok, mut bad, mut tokens, mut roundtrip_bad) = (0usize, 0usize, 0usize, 0usize);
    let (mut piece_cases, mut piece_bad) = (0usize, 0usize);
    let mut shown = 0;
    let t0 = std::time::Instant::now();
    for c in cases {
        let (src, t, want) = (
            text(field(c, "source")?)?,
            text(field(c, "text")?)?,
            ids(field(c, "ids")?)?,
        );
        tokens += want.len();
        if let Some(p) = c.get("pieces") {
            piece_cases += 1;
            let want_p = pieces(p)?;
            let got_p = bpe.pre_tokenize(&t);
            if got_p != want_p {
                piece_bad += 1;
                if piece_bad <= 15 {
                    let at = got_p.iter().zip(&want_p).take_while(|(a, b)| a == b).count();
                    println!(
                        "PIECES [{src}] at piece {at}: ayize {:?} vs hf {:?}",
                        &got_p[at..(at + 4).min(got_p.len())],
                        &want_p[at..(at + 4).min(want_p.len())]
                    );
                }
            }
        }
        let got = bpe.encode(&t);
        match &got {
            Ok(g) if *g == want => ok += 1,
            _ => {
                bad += 1;
                if shown < 15 {
                    shown += 1;
                    let at = got
                        .as_ref()
                        .map(|g| g.iter().zip(&want).take_while(|(a, b)| a == b).count())
                        .unwrap_or(0);
                    println!(
                        "MISMATCH [{src}] {:?}",
                        t.chars().take(80).collect::<String>()
                    );
                    match &got {
                        Ok(g) => println!(
                            "  first difference at token {at}: ayize {:?} vs hf {:?}",
                            &g[at..(at + 6).min(g.len())],
                            &want[at..(at + 6).min(want.len())]
                        ),
                        Err(e) => println!("  ayize error: {e}"),
                    }
                }
            }
        }
        if bpe.decode(&want).map(|d| d != t).unwrap_or(true) {
            roundtrip_bad += 1;
        }
    }
    println!(
        "{} cases, {tokens} reference tokens: {ok} identical, {bad} different; decode(hf ids) != text in {roundtrip_bad} ({:.2} s)",
        cases.len(),
        t0.elapsed().as_secs_f64()
    );
    if piece_cases > 0 {
        println!("pre-tokenizer pieces: {piece_cases} cases, {piece_bad} different");
    }
    if bad > 0 || roundtrip_bad > 0 || piece_bad > 0 {
        return Err("BPE validation FAILED".into());
    }
    println!("BPE vs HF: PASS");
    Ok(())
}
