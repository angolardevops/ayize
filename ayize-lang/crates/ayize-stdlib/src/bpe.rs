//! Tokenizer **BPE byte-level** (o formato `tokenizer.json` do HuggingFace, usado por
//! GPT-2/Llama-3/…). Lê o vocabulário e as *merges*, faz a pré-tokenização GPT-2, o
//! mapeamento byte→unicode, e aplica as *merges* por ordem de rank — o algoritmo exato
//! do `tokenizers`/GPT-2. Sem dependências (parser JSON próprio).
//!
//! Os `added_tokens` do `tokenizer.json` (ex.: `<|endoftext|>` no GPT-2) são reconhecidos
//! como unidades atómicas por [`Bpe::encode`], como faz o `tokenizers` por omissão. Para
//! texto não confiável há [`Bpe::encode_ordinary`], que os trata como texto comum — sem ele,
//! um utilizador podia escrever `<|endoftext|>` e injectar o token de controlo. As flags
//! `lstrip`/`rstrip`/`single_word` dos `added_tokens` não são aplicadas (o GPT-2 e o
//! Llama-3 não as usam); um `tokenizer.json` que as active é recusado no carregamento.
//!
//! É o último elo da interop: com o `gpt`/`llama` a inferir sobre *ids*, isto faz a
//! ponte texto↔ids de um tokenizer real do ecossistema.

use crate::json::{self, Json};
use std::collections::HashMap;

pub struct Bpe {
    vocab: HashMap<String, u32>,
    decoder: HashMap<u32, String>,
    ranks: HashMap<(String, String), usize>,
    byte_to_char: [char; 256],
    char_to_byte: HashMap<char, u8>,
    /// `added_tokens` (conteúdo, id), do mais longo para o mais curto.
    added: Vec<(String, u32)>,
}

impl Bpe {
    /// Carrega de uma string `tokenizer.json` (HuggingFace fast tokenizer, modelo BPE).
    pub fn from_json(src: &str) -> Result<Self, String> {
        let j = json::parse(src)?;
        let model = j.get("model").ok_or("tokenizer.json: falta `model`")?;
        if let Some(Json::Str(t)) = model.get("type") {
            if t != "BPE" {
                return Err(format!("tokenizer: só o modelo BPE é suportado (este é `{t}`)"));
            }
        }
        let vocab_obj = match model.get("vocab") {
            Some(Json::Object(o)) => o,
            _ => return Err("tokenizer.json: falta `model.vocab`".into()),
        };
        let mut vocab = HashMap::with_capacity(vocab_obj.len());
        let mut decoder = HashMap::with_capacity(vocab_obj.len());
        for (k, v) in vocab_obj {
            let id = match v {
                Json::Int(n) => *n as u32,
                Json::Num(n) => *n as u32,
                _ => continue,
            };
            vocab.insert(k.clone(), id);
            decoder.insert(id, k.clone());
        }
        let merges = match model.get("merges") {
            Some(Json::Array(a)) => a,
            _ => return Err("tokenizer.json: falta `model.merges`".into()),
        };
        let mut ranks = HashMap::with_capacity(merges.len());
        for (rank, m) in merges.iter().enumerate() {
            let (a, b) = match m {
                // formato novo: ["a", "b"]; formato antigo: "a b".
                Json::Array(p) if p.len() == 2 => (json_str(&p[0])?, json_str(&p[1])?),
                Json::Str(s) => {
                    let mut it = s.splitn(2, ' ');
                    (it.next().unwrap_or("").to_string(), it.next().unwrap_or("").to_string())
                }
                _ => continue,
            };
            ranks.entry((a, b)).or_insert(rank);
        }
        let mut added = Vec::new();
        if let Some(Json::Array(list)) = j.get("added_tokens") {
            for t in list {
                let content = match t.get("content") {
                    Some(Json::Str(s)) if !s.is_empty() => s.clone(),
                    _ => return Err("tokenizer.json: `added_tokens` entry without `content`".into()),
                };
                let id = match t.get("id") {
                    Some(Json::Int(n)) if *n >= 0 => *n as u32,
                    _ => return Err(format!("tokenizer.json: added token `{content}` without a valid `id`")),
                };
                for flag in ["lstrip", "rstrip", "single_word"] {
                    if matches!(t.get(flag), Some(Json::Bool(true))) {
                        return Err(format!(
                            "tokenizer.json: added token `{content}` uses `{flag}`, which is not supported"
                        ));
                    }
                }
                decoder.entry(id).or_insert_with(|| content.clone());
                added.push((content, id));
            }
        }
        added.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
        let (byte_to_char, char_to_byte) = byte_level_maps();
        Ok(Bpe { vocab, decoder, ranks, byte_to_char, char_to_byte, added })
    }

    /// Texto → ids, como o `tokenizers` por omissão: os `added_tokens` (ex.: `<|endoftext|>`)
    /// que aparecem no texto viram o seu id; o resto passa pelo BPE. Para texto de utilizadores,
    /// usa [`Bpe::encode_ordinary`].
    pub fn encode(&self, text: &str) -> Result<Vec<u32>, String> {
        let mut ids = Vec::new();
        let mut rest = text;
        while !rest.is_empty() {
            // A ocorrência mais à esquerda; em empate, o token mais longo (vêm ordenados).
            let hit = self
                .added
                .iter()
                .filter_map(|(c, id)| rest.find(c.as_str()).map(|at| (at, c.len(), *id)))
                .min_by_key(|&(at, len, _)| (at, std::cmp::Reverse(len)));
            match hit {
                Some((at, len, id)) => {
                    ids.extend(self.encode_ordinary(&rest[..at])?);
                    ids.push(id);
                    rest = &rest[at + len..];
                }
                None => {
                    ids.extend(self.encode_ordinary(rest)?);
                    break;
                }
            }
        }
        Ok(ids)
    }

    /// Texto → ids **sem** reconhecer os `added_tokens`: `<|endoftext|>` escrito no texto é
    /// tokenizado como texto comum. Pré-tokeniza (GPT-2), converte cada *piece* em chars
    /// byte-level, aplica as *merges* e mapeia para ids.
    pub fn encode_ordinary(&self, text: &str) -> Result<Vec<u32>, String> {
        let mut ids = Vec::new();
        for piece in gpt2_split(text) {
            let mut symbols: Vec<String> =
                piece.bytes().map(|b| self.byte_to_char[b as usize].to_string()).collect();
            self.merge(&mut symbols);
            for sym in symbols {
                match self.vocab.get(&sym) {
                    Some(&id) => ids.push(id),
                    None => return Err(format!("tokenizer: token `{sym}` não está no vocabulário")),
                }
            }
        }
        Ok(ids)
    }

    /// ids → texto (inverte o byte-level: chars → bytes → UTF-8).
    pub fn decode(&self, ids: &[u32]) -> Result<String, String> {
        let mut bytes = Vec::new();
        for &id in ids {
            let s = self.decoder.get(&id).ok_or_else(|| format!("tokenizer: id {id} fora do vocabulário"))?;
            for ch in s.chars() {
                let b = *self.char_to_byte.get(&ch).ok_or("tokenizer: char inesperado no decode")?;
                bytes.push(b);
            }
        }
        // Lossy: ids arbitrários (saída de um modelo) podem dar bytes não-UTF-8 — como
        // os tokenizers reais, decodifica com U+FFFD em vez de rebentar.
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    pub fn vocab_size(&self) -> usize {
        self.vocab.len()
    }

    /// Aplica as *merges* BPE a uma palavra (sequência de símbolos), exatamente como o
    /// GPT-2: em cada passo, funde TODAS as ocorrências (não sobrepostas, esq.→dir.) do
    /// par com **menor rank**; pára quando nenhum par está nas *merges*.
    fn merge(&self, word: &mut Vec<String>) {
        while word.len() > 1 {
            // par adjacente com menor rank
            let mut best: Option<(usize, usize)> = None; // (rank, índice do par)
            for i in 0..word.len() - 1 {
                if let Some(&r) = self.ranks.get(&(word[i].clone(), word[i + 1].clone())) {
                    if best.is_none_or(|(br, _)| r < br) {
                        best = Some((r, i));
                    }
                }
            }
            let (_, _) = match best {
                Some(b) => b,
                None => break,
            };
            let (first, second) = {
                let (_, i) = best.unwrap();
                (word[i].clone(), word[i + 1].clone())
            };
            // funde todas as ocorrências do par (first, second), esq.→dir.
            let mut new_word: Vec<String> = Vec::with_capacity(word.len());
            let mut i = 0;
            while i < word.len() {
                if i + 1 < word.len() && word[i] == first && word[i + 1] == second {
                    new_word.push(format!("{first}{second}"));
                    i += 2;
                } else {
                    new_word.push(word[i].clone());
                    i += 1;
                }
            }
            *word = new_word;
        }
    }
}

fn json_str(j: &Json) -> Result<String, String> {
    match j {
        Json::Str(s) => Ok(s.clone()),
        _ => Err("tokenizer: merge não é uma string".into()),
    }
}

/// A tabela byte↔unicode do GPT-2 (`bytes_to_unicode`): os bytes imprimíveis mapeiam
/// para si próprios; os restantes (espaço, controlo, …) para `U+0100+n` (ex.: espaço →
/// `Ġ`). Bijeção sobre os 256 bytes — torna o BPE reversível e sem `unk`.
fn byte_level_maps() -> ([char; 256], HashMap<char, u8>) {
    let mut bs: Vec<u32> = (0x21..=0x7e).chain(0xa1..=0xac).chain(0xae..=0xff).collect();
    let mut cs: Vec<u32> = bs.clone();
    let mut n = 0u32;
    for b in 0..256u32 {
        if !bs.contains(&b) {
            bs.push(b);
            cs.push(256 + n);
            n += 1;
        }
    }
    let mut b2c = ['\0'; 256];
    let mut c2b = HashMap::with_capacity(256);
    for (b, c) in bs.iter().zip(cs.iter()) {
        let ch = char::from_u32(*c).expect("ponto de código válido");
        b2c[*b as usize] = ch;
        c2b.insert(ch, *b as u8);
    }
    (b2c, c2b)
}

/// Pré-tokenizador do GPT-2 (o que o `ByteLevel` do `tokenizers` usa). Reproduz, à mão,
/// o padrão `'s|'t|'re|'ve|'m|'ll|'d| ?\p{L}+| ?\p{N}+| ?[^\s\p{L}\p{N}]+|\s+(?!\S)|\s+`
/// (o nosso motor de regex não tem `\p{}`/lookahead, por isso é um scanner dedicado).
fn gpt2_split(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let is_l = |c: char| c.is_alphabetic();
    let is_n = |c: char| c.is_numeric();
    let is_s = |c: char| c.is_whitespace();
    let other = |c: char| !is_s(c) && !is_l(c) && !is_n(c);
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        let c = chars[i];
        // 1. contrações (minúsculas).
        if c == '\'' && i + 1 < n {
            let two: String = chars[i + 1..(i + 3).min(n)].iter().collect();
            let len = if two == "re" || two == "ve" || two == "ll" {
                Some(3)
            } else if matches!(chars[i + 1], 's' | 't' | 'm' | 'd') {
                Some(2)
            } else {
                None
            };
            if let Some(l) = len {
                out.push(chars[i..i + l].iter().collect());
                i += l;
                continue;
            }
        }
        // Determina o início do "run" (com espaço-líder opcional, mas SÓ espaço 0x20).
        let (run_start, cls_idx) = if c == ' ' && i + 1 < n && !is_s(chars[i + 1]) {
            (i, i + 1)
        } else if !is_s(c) {
            (i, i)
        } else {
            // whitespace: `\s+(?!\S)|\s+` — deixa o ÚLTIMO espaço para o token seguinte
            // (que o agrupa via ` ?…`), exceto se o run for até ao fim.
            let mut k = i;
            while k < n && is_s(chars[k]) {
                k += 1;
            }
            let end = if k == n { k } else { k - 1 };
            let end = if end > i { end } else { k }; // run de 1 seguido de não-espaço: emite-o só
            out.push(chars[i..end].iter().collect());
            i = end;
            continue;
        };
        let cc = chars[cls_idx];
        let mut j = cls_idx;
        if is_l(cc) {
            while j < n && is_l(chars[j]) {
                j += 1;
            }
        } else if is_n(cc) {
            while j < n && is_n(chars[j]) {
                j += 1;
            }
        } else {
            while j < n && other(chars[j]) {
                j += 1;
            }
        }
        out.push(chars[run_start..j].iter().collect());
        i = j;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_level_maps_sao_bijecao() {
        let (b2c, c2b) = byte_level_maps();
        for b in 0..=255u8 {
            assert_eq!(c2b[&b2c[b as usize]], b);
        }
        assert_eq!(b2c[0x20], 'Ġ'); // espaço → Ġ (U+0120)
    }

    #[test]
    fn encode_iguala_huggingface() {
        // Valida encode BIT-A-BIT contra a lib `tokenizers` (HuggingFace): fixture
        // tokenizer.json + codificações de referência (incl. contrações, maiúsculas,
        // espaços múltiplos, líder/trailing, tab).
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/bpe");
        let json = std::fs::read_to_string(format!("{dir}/tokenizer.json")).expect("tokenizer.json");
        let tok = Bpe::from_json(&json).unwrap();
        let ref_txt = std::fs::read_to_string(format!("{dir}/ref.txt")).expect("ref.txt");
        let lines: Vec<&str> = ref_txt.lines().collect();
        let mut cases = 0;
        for pair in lines.chunks(2) {
            if pair.len() < 2 {
                break;
            }
            let text = pair[0].replace("\\t", "\t").replace("\\\\", "\\");
            let expected: Vec<u32> = pair[1].split_whitespace().map(|x| x.parse().unwrap()).collect();
            let got = tok.encode(&text).unwrap();
            assert_eq!(got, expected, "encode difere do HF para {text:?}");
            // round-trip: decode(encode(t)) == t
            assert_eq!(tok.decode(&got).unwrap(), text, "round-trip falhou para {text:?}");
            cases += 1;
        }
        assert!(cases >= 8, "deviam ser ≥8 casos validados, foram {cases}");
    }

    /// PRNG determinista (SplitMix64) — sem deps, sem entropia do sistema.
    struct Sm(u64);
    impl Sm {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E3779B97F4A7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
            z ^ (z >> 31)
        }
        fn byte(&mut self) -> u8 {
            self.next() as u8
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    #[test]
    fn fuzz_robustez_sem_panicos() {
        // Corrompe a fixture tokenizer.json (bit-flips/truncagens) e atira JSON aleatório
        // a `from_json`; se carregar, codifica/descodifica textos pequenos. ZERO pânicos.
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let mut panics: Vec<String> = Vec::new();

        let texts = ["", "a", "Hello, world!", "  spaces  ", "don't", "1234", "café ☕"];
        let run = |src: String, texts: &[&str]| {
            let owned: Vec<String> = texts.iter().map(|s| s.to_string()).collect();
            std::panic::catch_unwind(move || {
                if let Ok(tok) = Bpe::from_json(&src) {
                    for t in &owned {
                        if let Ok(ids) = tok.encode(t) {
                            let _ = tok.decode(&ids);
                        }
                    }
                    // ids arbitrários no decode (saída de um "modelo" hostil).
                    let _ = tok.decode(&[0, 1, 99999, u32::MAX]);
                }
            })
        };

        let fixture = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/bpe/tokenizer.json")).expect("tokenizer.json");

        // (1) truncagens da fixture (passos largos p/ manter rápido).
        let bytes = fixture.as_bytes();
        for i in (0..=bytes.len()).step_by(101) {
            if let Ok(s) = std::str::from_utf8(&bytes[..i]) {
                if run(s.to_string(), &texts).is_err() {
                    panics.push(format!("trunc {i}"));
                }
            }
        }
        // (2) bit-flips da fixture (mantendo ASCII para continuar UTF-8).
        let mut r = Sm(0x44);
        for _ in 0..600 {
            let mut b = fixture.as_bytes().to_vec();
            for _ in 0..(1 + r.below(8)) {
                let idx = r.below(b.len() as u64) as usize;
                if b[idx] < 0x80 {
                    b[idx] = (b[idx] ^ (1 << (r.below(7) as u8))) & 0x7f;
                }
            }
            if let Ok(s) = std::str::from_utf8(&b) {
                if run(s.to_string(), &texts).is_err() {
                    panics.push("bit-flip".into());
                }
            }
        }
        // (3) JSON aleatório/estruturalmente-malformado (model.vocab/merges esquisitos).
        for _ in 0..600 {
            let src = format!(
                "{{\"model\":{{\"type\":\"BPE\",\"vocab\":{{\"a\":{},\"b\":{}}},\"merges\":[[\"a\",\"b\"],\"{}\"]}}}}",
                r.next() as i64, r.below(1000), (r.byte() as char)
            );
            if run(src, &texts).is_err() {
                panics.push("structural".into());
            }
        }

        std::panic::set_hook(prev);
        assert!(panics.is_empty(), "BPE tokenizer entrou em pânico para: {panics:?}");
    }

    /// O fixture com um `added_tokens` injectado (o id fica acima do vocabulário).
    fn fixture_with_added(entry: &str) -> String {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/bpe");
        let json = std::fs::read_to_string(format!("{dir}/tokenizer.json")).expect("tokenizer.json");
        let at = json.find("\"added_tokens\"").expect("fixture has added_tokens");
        let open = at + json[at..].find('[').unwrap();
        format!("{}[{entry}]{}", &json[..open], &json[open + json[open..].find(']').unwrap() + 1..])
    }

    #[test]
    fn added_tokens_sao_atomicos_no_encode_e_texto_no_encode_ordinary() {
        let eot = r#"{"id": 5000, "content": "<|eot|>", "special": true, "lstrip": false, "rstrip": false, "single_word": false, "normalized": false}"#;
        let tok = Bpe::from_json(&fixture_with_added(eot)).unwrap();
        let (a, b) = (tok.encode_ordinary("hello ").unwrap(), tok.encode_ordinary(" world").unwrap());
        let mut want = a.clone();
        want.push(5000);
        want.extend(&b);
        assert_eq!(tok.encode("hello <|eot|> world").unwrap(), want);
        assert_eq!(tok.encode("<|eot|><|eot|>").unwrap(), vec![5000, 5000]);
        let ordinary = tok.encode_ordinary("<|eot|>").unwrap();
        assert!(ordinary.len() > 1 && !ordinary.contains(&5000), "{ordinary:?}");
        assert_eq!(tok.decode(&want).unwrap(), "hello <|eot|> world");
    }

    #[test]
    fn added_token_com_lstrip_e_recusado_em_vez_de_ignorado() {
        let e = r#"{"id": 5000, "content": "<|x|>", "lstrip": true}"#;
        let err = Bpe::from_json(&fixture_with_added(e)).err().unwrap();
        assert!(err.contains("lstrip"), "{err}");
    }

}
