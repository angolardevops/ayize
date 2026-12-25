//! Tokenizer **BPE byte-level** (o formato `tokenizer.json` do HuggingFace, usado por
//! GPT-2 e Llama-3). Lê o vocabulário e as *merges*, faz a pré-tokenização que o ficheiro
//! declara (a do GPT-2 ou a do Llama-3; qualquer outra é recusada), o mapeamento
//! byte→unicode, e aplica as *merges* por ordem de rank — o algoritmo exato do
//! `tokenizers`/GPT-2, incluindo o `ignore_merges` do Llama-3. As classes `\p{L}`/`\p{N}`/`\s`
//! das regexes vêm de [`crate::unicode_tables`], geradas a partir do Oniguruma do `tokenizers`.
//! Sem dependências (parser JSON próprio). Não aplica o `post_processor` (o BOS do Llama-3).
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
use crate::unicode_tables;
use std::collections::HashMap;

pub struct Bpe {
    vocab: HashMap<String, u32>,
    decoder: HashMap<u32, String>,
    ranks: HashMap<(String, String), usize>,
    byte_to_char: [char; 256],
    char_to_byte: HashMap<char, u8>,
    /// `added_tokens` (conteúdo, id), do mais longo para o mais curto.
    added: Vec<(String, u32)>,
    /// Que regex de pré-tokenização o `tokenizer.json` declara.
    pretok: PreTok,
    /// `model.ignore_merges` (Llama-3): uma *piece* que já está inteira no vocabulário vira
    /// esse id sem passar pelas *merges* — o resultado pode diferir do BPE puro.
    ignore_merges: bool,
}

/// Os pré-tokenizadores reconhecidos. Qualquer outro é recusado no carregamento: aplicar o
/// do GPT-2 a um tokenizer que declara outra regex dava ids errados sem erro nenhum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreTok {
    /// `ByteLevel` com `use_regex: true` (GPT-2, RoBERTa, …).
    Gpt2,
    /// `Split` com a regex do Llama-3 + `ByteLevel` sem regex.
    Llama3,
}

/// A regex de pré-tokenização do Llama-3 (e 3.1/3.2/3.3), tal como vem no `tokenizer.json`.
pub const LLAMA3_PATTERN: &str = r"(?i:'s|'t|'re|'ve|'m|'ll|'d)|[^\r\n\p{L}\p{N}]?\p{L}+|\p{N}{1,3}| ?[^\s\p{L}\p{N}]+[\r\n]*|\s*[\r\n]+|\s+(?!\S)|\s+";

/// `ByteLevel` sem prefixo de espaço, com ou sem a regex do GPT-2.
fn is_byte_level(p: &Json, use_regex: bool) -> bool {
    matches!(p.get("type"), Some(Json::Str(t)) if t == "ByteLevel")
        && !matches!(p.get("add_prefix_space"), Some(Json::Bool(true)))
        && match p.get("use_regex") {
            Some(Json::Bool(b)) => *b == use_regex,
            None => use_regex, // o `tokenizers` assume `true`
            _ => false,
        }
}

fn parse_pretok(p: Option<&Json>) -> Result<PreTok, String> {
    let unsupported = || {
        "tokenizer.json: unsupported `pre_tokenizer` (only the GPT-2 ByteLevel and the Llama-3 Split+ByteLevel are)"
            .to_string()
    };
    let p = match p {
        None | Some(Json::Null) => return Ok(PreTok::Gpt2),
        Some(p) => p,
    };
    if is_byte_level(p, true) {
        return Ok(PreTok::Gpt2);
    }
    let seq = match (p.get("type"), p.get("pretokenizers")) {
        (Some(Json::Str(t)), Some(Json::Array(v))) if t == "Sequence" && v.len() == 2 => v,
        _ => return Err(unsupported()),
    };
    let split = &seq[0];
    let pattern_ok = matches!(
        split.get("pattern").and_then(|x| x.get("Regex")),
        Some(Json::Str(r)) if r == LLAMA3_PATTERN
    );
    let split_ok = matches!(split.get("type"), Some(Json::Str(t)) if t == "Split")
        && pattern_ok
        && matches!(split.get("behavior"), Some(Json::Str(b)) if b == "Isolated")
        && !matches!(split.get("invert"), Some(Json::Bool(true)));
    if split_ok && is_byte_level(&seq[1], false) {
        Ok(PreTok::Llama3)
    } else {
        Err(unsupported())
    }
}

impl Bpe {
    /// Carrega de uma string `tokenizer.json` (HuggingFace fast tokenizer, modelo BPE).
    pub fn from_json(src: &str) -> Result<Self, String> {
        let j = json::parse(src)?;
        let model = j.get("model").ok_or("tokenizer.json: missing `model`")?;
        if let Some(Json::Str(t)) = model.get("type") {
            if t != "BPE" {
                return Err(format!("tokenizer: only the BPE model is supported (this one is `{t}`)"));
            }
        }
        let vocab_obj = match model.get("vocab") {
            Some(Json::Object(o)) => o,
            _ => return Err("tokenizer.json: missing `model.vocab`".into()),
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
            _ => return Err("tokenizer.json: missing `model.merges`".into()),
        };
        for k in ["continuing_subword_prefix", "end_of_word_suffix", "dropout"] {
            // `""` é o mesmo que ausente (o `save_pretrained` do GPT-2 grava assim).
            if !matches!(model.get(k), None | Some(Json::Null)) && !matches!(model.get(k), Some(Json::Str(x)) if x.is_empty()) {
                return Err(format!("tokenizer.json: `model.{k}` is not supported"));
            }
        }
        let ignore_merges = matches!(model.get("ignore_merges"), Some(Json::Bool(true)));
        if !matches!(j.get("normalizer"), None | Some(Json::Null)) {
            return Err("tokenizer.json: a `normalizer` is not supported".into());
        }
        let pretok = parse_pretok(j.get("pre_tokenizer"))?;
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
        Ok(Bpe { vocab, decoder, ranks, byte_to_char, char_to_byte, added, pretok, ignore_merges })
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
    /// tokenizado como texto comum. Pré-tokeniza (com a regex que o `tokenizer.json` declara),
    /// converte cada *piece* em chars byte-level, aplica as *merges* e mapeia para ids.
    pub fn encode_ordinary(&self, text: &str) -> Result<Vec<u32>, String> {
        let mut ids = Vec::new();
        for piece in self.pre_tokenize(text) {
            let mut symbols: Vec<String> =
                piece.bytes().map(|b| self.byte_to_char[b as usize].to_string()).collect();
            if self.ignore_merges {
                if let Some(&id) = self.vocab.get(&symbols.concat()) {
                    ids.push(id);
                    continue;
                }
            }
            self.merge(&mut symbols);
            for sym in symbols {
                match self.vocab.get(&sym) {
                    Some(&id) => ids.push(id),
                    None => return Err(format!("tokenizer: token `{sym}` is not in the vocabulary")),
                }
            }
        }
        Ok(ids)
    }

    /// ids → texto (inverte o byte-level: chars → bytes → UTF-8).
    pub fn decode(&self, ids: &[u32]) -> Result<String, String> {
        let mut bytes = Vec::new();
        for &id in ids {
            let s = self.decoder.get(&id).ok_or_else(|| format!("tokenizer: id {id} is out of vocabulary"))?;
            for ch in s.chars() {
                let b = *self.char_to_byte.get(&ch).ok_or("tokenizer: char inesperado no decode")?;
                bytes.push(b);
            }
        }
        // Lossy: ids arbitrários (saída de um modelo) podem dar bytes não-UTF-8 — como
        // os tokenizers reais, decodifica com U+FFFD em vez de rebentar.
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// As *pieces* em que o texto é cortado antes do BPE (útil para validar contra o
    /// `pre_tokenize_str` do `tokenizers`).
    pub fn pre_tokenize(&self, text: &str) -> Vec<String> {
        match self.pretok {
            PreTok::Gpt2 => gpt2_split(text),
            PreTok::Llama3 => llama3_split(text),
        }
    }

    pub fn pre_tokenizer(&self) -> PreTok {
        self.pretok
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
        _ => Err("tokenizer: a merge is not a string".into()),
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
        let ch = char::from_u32(*c).expect("valid code point");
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
    let is_l = unicode_tables::is_letter;
    let is_n = unicode_tables::is_number;
    let is_s = unicode_tables::is_space;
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

/// Pré-tokenizador do Llama-3: um scanner que reproduz [`LLAMA3_PATTERN`] alternativa a
/// alternativa, pela ordem da regex (a primeira que casa ganha, como no Oniguruma):
///
/// 1. `(?i:'s|'t|'re|'ve|'m|'ll|'d)`: contrações, sem distinguir maiúsculas;
/// 2. `[^\r\n\p{L}\p{N}]?\p{L}+`: letras, com um carácter líder opcional (espaço, tab,
///    pontuação) que não seja letra, número nem CR/LF;
/// 3. `\p{N}{1,3}`: números em grupos de até 3 dígitos;
/// 4. ` ?[^\s\p{L}\p{N}]+[\r\n]*`: pontuação, com espaço líder e as quebras de linha
///    a seguir;
/// 5. `\s*[\r\n]+`: espaços até à última quebra de linha do run;
/// 6. `\s+(?!\S)`: espaços, deixando o último para a *piece* seguinte;
/// 7. `\s+`.
fn llama3_split(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let is_l = unicode_tables::is_letter;
    let is_n = unicode_tables::is_number;
    let is_s = unicode_tables::is_space;
    let is_nl = |c: char| c == '\r' || c == '\n';
    let other = |c: char| !is_s(c) && !is_l(c) && !is_n(c);
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        let c = chars[i];
        let at = |k: usize| chars.get(k).copied();
        let end = 'm: {
            // 1. contrações.
            if c == '\'' {
                let a = at(i + 1).map(|x| x.to_ascii_lowercase());
                let b = at(i + 2).map(|x| x.to_ascii_lowercase());
                match (a, b) {
                    (Some('s' | 't' | 'm' | 'd'), _) => break 'm i + 2,
                    (Some('r'), Some('e')) | (Some('v'), Some('e')) | (Some('l'), Some('l')) => break 'm i + 3,
                    _ => {}
                }
            }
            // 2. letras com líder opcional.
            let letters_from = if is_l(c) {
                Some(i)
            } else if !is_nl(c) && !is_n(c) && at(i + 1).is_some_and(is_l) {
                Some(i + 1)
            } else {
                None
            };
            if let Some(mut j) = letters_from {
                while j < n && is_l(chars[j]) {
                    j += 1;
                }
                break 'm j;
            }
            // 3. até 3 números.
            if is_n(c) {
                let mut j = i;
                while j < n && j < i + 3 && is_n(chars[j]) {
                    j += 1;
                }
                break 'm j;
            }
            // 4. pontuação (com espaço líder) e as quebras de linha que se lhe seguem.
            let punct_from = if other(c) {
                Some(i)
            } else if c == ' ' && at(i + 1).is_some_and(other) {
                Some(i + 1)
            } else {
                None
            };
            if let Some(mut j) = punct_from {
                while j < n && other(chars[j]) {
                    j += 1;
                }
                while j < n && is_nl(chars[j]) {
                    j += 1;
                }
                break 'm j;
            }
            // Daqui em diante `c` é espaço: o run vai de `i` a `k`.
            let mut k = i;
            while k < n && is_s(chars[k]) {
                k += 1;
            }
            // 5. até à última quebra de linha do run.
            if let Some(p) = (i..k).rev().find(|&p| is_nl(chars[p])) {
                break 'm p + 1;
            }
            // 6. `\s+(?!\S)`: o run todo no fim do texto; senão, menos o último.
            if k == n || k - 1 > i {
                break 'm if k == n { k } else { k - 1 };
            }
            // 7. `\s+`.
            k
        };
        out.push(chars[i..end].iter().collect());
        i = end;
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


    /// Um tokenizer mínimo escrito à mão: `a b c` com uma só *merge* (`a b`) e `abc` no vocabulário.
    fn tiny(ignore_merges: bool, pre_tokenizer: &str, normalizer: &str) -> String {
        format!(
            r#"{{"normalizer":{normalizer},"pre_tokenizer":{pre_tokenizer},"added_tokens":[],
            "model":{{"type":"BPE","ignore_merges":{ignore_merges},
            "vocab":{{"a":0,"b":1,"c":2,"ab":3,"abc":4}},"merges":["a b"]}}}}"#
        )
    }

    fn llama3_pretok() -> String {
        let pat = LLAMA3_PATTERN.replace('\\', "\\\\");
        format!(
            r#"{{"type":"Sequence","pretokenizers":[{{"type":"Split","pattern":{{"Regex":"{pat}"}},"behavior":"Isolated","invert":false}},{{"type":"ByteLevel","add_prefix_space":false,"trim_offsets":true,"use_regex":false}}]}}"#
        )
    }

    #[test]
    fn ignore_merges_usa_a_piece_inteira_se_estiver_no_vocabulario() {
        // Só com a merge `a b`, o BPE puro dá `ab` + `c`; com `ignore_merges` (Llama-3), `abc`.
        let bpe = Bpe::from_json(&tiny(false, "null", "null")).unwrap();
        assert_eq!(bpe.encode("abc").unwrap(), vec![3, 2]);
        let bpe = Bpe::from_json(&tiny(true, "null", "null")).unwrap();
        assert_eq!(bpe.encode("abc").unwrap(), vec![4]);
    }

    #[test]
    fn pre_tokenizer_llama3_corta_como_o_huggingface() {
        // Pieces de `pre_tokenize_str` do tokenizer.json do Llama-3 (tokenizers 0.22.2).
        let bpe = Bpe::from_json(&tiny(true, &llama3_pretok(), "null")).unwrap();
        assert_eq!(bpe.pre_tokenizer(), PreTok::Llama3);
        let cases: [(&str, &[&str]); 3] = [
            (
                "I'M here's 1234567!\r\n\n  x",
                &["I", "'M", " here", "'s", " ", "123", "456", "7", "!\r\n\n", " ", " x"],
            ),
            ("  hello\tworld?!\n\nfoo   ", &[" ", " hello", "\tworld", "?!\n\n", "foo", "   "]),
            // As marcas combinantes do devanágari não são `\p{L}`; o numeral romano é `\p{N}`.
            ("हिन्दी Ⅻ 3.14", &["ह", "िन", "्द", "ी", " ", "Ⅻ", " ", "3", ".", "14"]),
        ];
        for (text, want) in cases {
            assert_eq!(bpe.pre_tokenize(text), want, "{text:?}");
        }
    }

    #[test]
    fn pre_tokenizer_ou_normalizer_desconhecidos_sao_recusados() {
        let other = r#"{"type":"Whitespace"}"#;
        assert!(Bpe::from_json(&tiny(false, other, "null")).err().unwrap_or_default().contains("pre_tokenizer"));
        let regex = llama3_pretok().replace("{1,3}", "+");
        assert!(Bpe::from_json(&tiny(false, &regex, "null")).err().unwrap_or_default().contains("pre_tokenizer"));
        let prefix = r#"{"type":"ByteLevel","add_prefix_space":true,"use_regex":true}"#;
        assert!(Bpe::from_json(&tiny(false, prefix, "null")).is_err());
        let nfc = r#"{"type":"NFC"}"#;
        assert!(Bpe::from_json(&tiny(false, "null", nfc)).err().unwrap_or_default().contains("normalizer"));
    }

    #[test]
    fn classes_unicode_sao_as_do_oniguruma_e_nao_as_do_rust() {
        use crate::unicode_tables::{is_letter, is_number, is_space};
        assert!(is_letter('ह') && is_letter('é') && is_letter('中'));
        assert!(!is_letter('\u{93F}') && '\u{93F}'.is_alphabetic()); // vogal devanágari: Mc
        assert!(is_number('Ⅻ') && !is_letter('Ⅻ') && 'Ⅻ'.is_alphabetic()); // Nl
        assert!(is_number('7') && is_number('½') && !is_number('a'));
        assert!(is_space(' ') && is_space('\u{3000}') && is_space('\u{85}') && !is_space('\u{200B}'));
    }
}
