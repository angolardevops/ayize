//! Valida o tokenizer SentencePiece da Ayize (`spm`) contra a biblioteca original da Google
//! (`sentencepiece`) e, se a referência os tiver, contra os ids do `tokenizers` do HuggingFace:
//! os mesmos ids em todos os casos do corpus, e `decode(ids)` igual ao da `sentencepiece` (que
//! não é sempre o texto: um `▁` escrito no texto volta como espaço).
//!
//! ```text
//! python tools/g2/spm_reference.py <dir com tokenizer.model> <ref.json> [ficheiros...]
//! cargo run --release -p ayize-stdlib --example spm_hf_check -- <dir> <ref.json>
//! ```
//! Sai com código ≠ 0 se algum caso divergir da `sentencepiece`. As divergências face ao HF são
//! contadas à parte e mostradas, mas não fazem falhar: o HF reconhece `<s>`/`</s>`/`<unk>`
//! escritos no texto, e a `sentencepiece` (e a Ayize) não.

use ayize_stdlib::json::{self, Json};
use ayize_stdlib::spm::SpmTokenizer;

fn field<'a>(j: &'a Json, k: &str) -> Result<&'a Json, String> {
    j.get(k).ok_or_else(|| format!("missing `{k}`"))
}

fn text(j: &Json) -> Result<String, String> {
    match j {
        Json::Str(s) => Ok(s.clone()),
        _ => Err("expected a string".into()),
    }
}

fn ids(j: &Json) -> Result<Vec<i32>, String> {
    match j {
        Json::Array(v) => v
            .iter()
            .map(|x| match x {
                Json::Int(i) if *i >= 0 => Ok(*i as i32),
                _ => Err("expected a non-negative integer id".to_string()),
            })
            .collect(),
        _ => Err("expected an array of ids".into()),
    }
}

fn first_diff(got: &[i32], want: &[i32]) -> String {
    let at = got.iter().zip(want).take_while(|(a, b)| a == b).count();
    format!(
        "at token {at}: ayize {:?} vs ref {:?}",
        &got[at..(at + 6).min(got.len())],
        &want[at..(at + 6).min(want.len())]
    )
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        return Err("usage: spm_hf_check <dir> <ref.json>".into());
    }
    let model = std::fs::read(format!("{}/tokenizer.model", args[1])).map_err(|e| e.to_string())?;
    let spm = SpmTokenizer::from_model(&model)?;
    let reference = json::parse(&std::fs::read_to_string(&args[2]).map_err(|e| e.to_string())?)?;
    let cases = match field(&reference, "cases")? {
        Json::Array(c) => c,
        _ => return Err("`cases` must be an array".into()),
    };
    let (mut ok, mut bad, mut tokens, mut roundtrip_bad) = (0usize, 0usize, 0usize, 0usize);
    let (mut hf_cases, mut hf_bad) = (0usize, 0usize);
    let t0 = std::time::Instant::now();
    for c in cases {
        let (src, t, want) = (
            text(field(c, "source")?)?,
            text(field(c, "text")?)?,
            ids(field(c, "ids")?)?,
        );
        tokens += want.len();
        let got = spm.encode(&t);
        if got == want {
            ok += 1;
        } else {
            bad += 1;
            if bad <= 15 {
                println!(
                    "MISMATCH sentencepiece [{src}] {:?}",
                    t.chars().take(80).collect::<String>()
                );
                println!("  {}", first_diff(&got, &want));
            }
        }
        if let Some(h) = c.get("hf_ids") {
            hf_cases += 1;
            let hf = ids(h)?;
            if got != hf {
                hf_bad += 1;
                if hf_bad <= 5 {
                    println!(
                        "differs from HF [{src}] {:?}",
                        t.chars().take(80).collect::<String>()
                    );
                    println!("  {}", first_diff(&got, &hf));
                }
            }
        }
        let want_text = text(field(c, "decoded")?)?;
        if spm.decode(&want).map(|d| d != want_text).unwrap_or(true) {
            roundtrip_bad += 1;
            if roundtrip_bad <= 5 {
                println!(
                    "ROUNDTRIP [{src}] {:?} -> {:?}",
                    t.chars().take(60).collect::<String>(),
                    spm.decode(&want)
                );
            }
        }
    }
    println!(
        "{} cases, {tokens} reference tokens: {ok} identical to sentencepiece, {bad} different; decode(ref ids) != sentencepiece decode in {roundtrip_bad} ({:.2} s)",
        cases.len(),
        t0.elapsed().as_secs_f64()
    );
    if hf_cases > 0 {
        println!("vs HF tokenizers: {hf_cases} cases, {hf_bad} different");
    }
    if bad > 0 || roundtrip_bad > 0 {
        return Err("SPM validation FAILED".into());
    }
    println!("SPM vs sentencepiece: PASS");
    Ok(())
}
