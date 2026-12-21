//! Tokenizer **SentencePiece** (`tokenizer.model`, o protobuf do Google usado pelos
//! Llama-1/2 e Mistral). Suporta o modelo **BPE** com `byte_fallback` (a configuração
//! dos Llama): parseia o protobuf (pieces + scores + normalizer_spec), normaliza
//! (prefixo-fantasma + escape de espaços → `▁`), aplica o merge BPE **por score** e
//! resolve bytes desconhecidos via `<0xXX>`. Sem dependências (leitor protobuf próprio).
//!
//! É a contraparte do `bpe` (HuggingFace byte-level) para a família SentencePiece.

use std::collections::HashMap;

pub struct SpmTokenizer {
    /// piece string → id.
    vocab: HashMap<String, i32>,
    /// id → (piece, score).
    pieces: Vec<(String, f32)>,
    /// byte (0..256) → id do piece `<0xXX>` (byte_fallback).
    byte_id: [Option<i32>; 256],
    unk_id: i32,
    add_dummy_prefix: bool,
    remove_extra_ws: bool,
    escape_ws: bool,
}

const WS: char = '\u{2581}'; // ▁ (lower one-eighth block) — o meta-espaço do SentencePiece

impl SpmTokenizer {
    /// Carrega de um `tokenizer.model` (bytes do protobuf `ModelProto`).
    pub fn from_model(bytes: &[u8]) -> Result<Self, String> {
        let mut pieces: Vec<(String, f32)> = Vec::new();
        let mut types: Vec<i32> = Vec::new();
        let mut add_dummy_prefix = true;
        let mut remove_extra_ws = false;
        let mut escape_ws = true;
        let mut p = Pb { b: bytes, pos: 0 };
        while let Some((field, wire)) = p.tag()? {
            match (field, wire) {
                (1, 2) => {
                    // pieces (repeated SentencePiece)
                    let (piece, score, ty) = parse_piece(p.bytes()?)?;
                    pieces.push((piece, score));
                    types.push(ty);
                }
                (3, 2) => parse_normalizer(p.bytes()?, &mut add_dummy_prefix, &mut remove_extra_ws, &mut escape_ws)?,
                (_, w) => p.skip(w)?,
            }
        }
        if pieces.is_empty() {
            return Err("spm: nenhum piece no modelo".into());
        }
        let mut vocab = HashMap::with_capacity(pieces.len());
        let mut byte_id: [Option<i32>; 256] = [None; 256];
        let mut unk_id = 0i32;
        for (id, ((piece, _), ty)) in pieces.iter().zip(&types).enumerate() {
            let id = id as i32;
            vocab.insert(piece.clone(), id);
            match ty {
                2 => unk_id = id,                          // UNKNOWN
                6 => {                                      // BYTE: piece "<0xXX>"
                    if let Some(b) = parse_byte_piece(piece) {
                        byte_id[b as usize] = Some(id);
                    }
                }
                _ => {}
            }
        }
        Ok(SpmTokenizer { vocab, pieces, byte_id, unk_id, add_dummy_prefix, remove_extra_ws, escape_ws })
    }

    pub fn vocab_size(&self) -> usize {
        self.pieces.len()
    }

    /// Texto → ids (sem BOS/EOS — adiciona-os o chamador se precisar).
    pub fn encode(&self, text: &str) -> Vec<i32> {
        // Como a `sentencepiece`: texto vazio → nenhum id (sem o `▁` do prefixo-fantasma).
        if text.is_empty() {
            return Vec::new();
        }
        let norm = self.normalize(text);
        // símbolos iniciais: um por carácter.
        let mut syms: Vec<String> = norm.chars().map(|c| c.to_string()).collect();
        // merge BPE agglomerativo POR SCORE: a cada passo, funde o par adjacente cuja
        // concatenação é um piece, escolhendo o de MAIOR score (empate → mais à esquerda).
        loop {
            let mut best: Option<(f32, usize)> = None;
            for i in 0..syms.len().saturating_sub(1) {
                let cand = format!("{}{}", syms[i], syms[i + 1]);
                if let Some(&id) = self.vocab.get(&cand) {
                    let score = self.pieces[id as usize].1;
                    if best.is_none_or(|(bs, _)| score > bs) {
                        best = Some((score, i));
                    }
                }
            }
            match best {
                Some((_, i)) => {
                    syms[i] = format!("{}{}", syms[i], syms[i + 1]);
                    syms.remove(i + 1);
                }
                None => break,
            }
        }
        // resolve para ids; símbolos sem piece → byte_fallback (`<0xXX>`) ou `<unk>`.
        let mut ids = Vec::new();
        for sym in &syms {
            if let Some(&id) = self.vocab.get(sym) {
                ids.push(id);
            } else {
                for b in sym.bytes() {
                    match self.byte_id[b as usize] {
                        Some(id) => ids.push(id),
                        None => ids.push(self.unk_id),
                    }
                }
            }
        }
        ids
    }

    /// ids → texto (inverte o ▁→espaço e o prefixo-fantasma; junta bytes do fallback).
    pub fn decode(&self, ids: &[i32]) -> Result<String, String> {
        let mut bytes: Vec<u8> = Vec::new();
        for &id in ids {
            if id < 0 || id as usize >= self.pieces.len() {
                return Err(format!("spm: id {id} fora do vocabulário"));
            }
            // se for um piece de byte, emite o byte cru; senão, os bytes do piece.
            if let Some(b) = parse_byte_piece(&self.pieces[id as usize].0) {
                // confirma que é mesmo o piece de byte (e não um piece normal "<0xAB>")
                if self.byte_id[b as usize] == Some(id) {
                    bytes.push(b);
                    continue;
                }
            }
            bytes.extend_from_slice(self.pieces[id as usize].0.as_bytes());
        }
        // Lossy: ids arbitrários (ex.: a saída de um modelo) podem gerar bytes que não
        // formam UTF-8 válido — como os tokenizers reais, decodifica com U+FFFD em vez
        // de rebentar (o erro seria do modelo, não do tokenizer).
        let mut s = String::from_utf8_lossy(&bytes).into_owned();
        s = s.replace(WS, " ");
        if self.add_dummy_prefix {
            if let Some(rest) = s.strip_prefix(' ') {
                s = rest.to_string();
            }
        }
        Ok(s)
    }

    /// Normalização do SentencePiece (subset Llama: normalizer `identity`): prefixo-
    /// fantasma + colapso opcional de espaços + escape de espaço para `▁`.
    fn normalize(&self, text: &str) -> String {
        let mut t = text.to_string();
        if self.remove_extra_ws {
            // colapsa runs de espaços e remove líderes/finais (como o SP).
            let collapsed: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
            t = collapsed;
        }
        if self.add_dummy_prefix {
            t = format!(" {t}");
        }
        if self.escape_ws {
            t = t.replace(' ', &WS.to_string());
        }
        t
    }
}

fn parse_byte_piece(piece: &str) -> Option<u8> {
    // formato "<0xAB>"
    let inner = piece.strip_prefix("<0x")?.strip_suffix('>')?;
    u8::from_str_radix(inner, 16).ok()
}

// ── protobuf mínimo ──────────────────────────────────────────────────────────

struct Pb<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Pb<'a> {
    fn varint(&mut self) -> Result<u64, String> {
        let mut out = 0u64;
        let mut shift = 0u32;
        loop {
            let byte = *self.b.get(self.pos).ok_or("spm: protobuf truncado")?;
            self.pos += 1;
            out |= ((byte & 0x7f) as u64) << shift;
            if byte & 0x80 == 0 {
                return Ok(out);
            }
            shift += 7;
            if shift >= 64 {
                return Err("spm: varint demasiado longo".into());
            }
        }
    }
    fn tag(&mut self) -> Result<Option<(u64, u8)>, String> {
        if self.pos >= self.b.len() {
            return Ok(None);
        }
        let t = self.varint()?;
        Ok(Some((t >> 3, (t & 7) as u8)))
    }
    fn bytes(&mut self) -> Result<&'a [u8], String> {
        let n = self.varint()? as usize;
        let end = self.pos.checked_add(n).filter(|&e| e <= self.b.len()).ok_or("spm: comprimento fora dos limites")?;
        let s = &self.b[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    fn fixed32(&mut self) -> Result<u32, String> {
        let end = self.pos.checked_add(4).filter(|&e| e <= self.b.len()).ok_or("spm: fixed32 truncado")?;
        let c = &self.b[self.pos..end];
        self.pos = end;
        Ok(u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
    }
    fn skip(&mut self, wire: u8) -> Result<(), String> {
        match wire {
            0 => {
                self.varint()?;
            }
            1 => self.pos = self.pos.checked_add(8).filter(|&e| e <= self.b.len()).ok_or("spm: eof")?,
            2 => {
                self.bytes()?;
            }
            5 => self.pos = self.pos.checked_add(4).filter(|&e| e <= self.b.len()).ok_or("spm: eof")?,
            other => return Err(format!("spm: wire type {other} não suportado")),
        }
        Ok(())
    }
}

/// `SentencePiece { piece=1 (string), score=2 (float), type=3 (enum) }`.
fn parse_piece(bytes: &[u8]) -> Result<(String, f32, i32), String> {
    let mut p = Pb { b: bytes, pos: 0 };
    let mut piece = String::new();
    let mut score = 0.0f32;
    let mut ty = 1i32; // NORMAL por omissão
    while let Some((field, wire)) = p.tag()? {
        match (field, wire) {
            (1, 2) => piece = String::from_utf8_lossy(p.bytes()?).into_owned(),
            (2, 5) => score = f32::from_bits(p.fixed32()?),
            (3, 0) => ty = p.varint()? as i32,
            (_, w) => p.skip(w)?,
        }
    }
    Ok((piece, score, ty))
}

/// `NormalizerSpec { name=1, add_dummy_prefix=3, remove_extra_whitespaces=4, escape_whitespaces=5 }`.
fn parse_normalizer(bytes: &[u8], add_dummy: &mut bool, remove_ws: &mut bool, escape_ws: &mut bool) -> Result<(), String> {
    let mut p = Pb { b: bytes, pos: 0 };
    while let Some((field, wire)) = p.tag()? {
        match (field, wire) {
            (3, 0) => *add_dummy = p.varint()? != 0,
            (4, 0) => *remove_ws = p.varint()? != 0,
            (5, 0) => *escape_ws = p.varint()? != 0,
            (_, w) => p.skip(w)?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_iguala_sentencepiece() {
        // Valida encode BIT-A-BIT contra a lib `sentencepiece` (Google): fixture
        // tokenizer.model (BPE + byte_fallback, normalizer identity) + ids de referência,
        // incl. byte_fallback (acentos) e dígitos.
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/spm");
        let model = std::fs::read(format!("{dir}/tokenizer.model")).expect("tokenizer.model");
        let tok = SpmTokenizer::from_model(&model).unwrap();
        let ref_txt = std::fs::read_to_string(format!("{dir}/ref.txt")).expect("ref.txt");
        let lines: Vec<&str> = ref_txt.lines().collect();
        let mut cases = 0;
        for pair in lines.chunks(2) {
            if pair.len() < 2 {
                break;
            }
            let text = pair[0];
            let expected: Vec<i32> = pair[1].split_whitespace().map(|x| x.parse().unwrap()).collect();
            let got = tok.encode(text);
            assert_eq!(got, expected, "encode difere do sentencepiece para {text:?}");
            assert_eq!(tok.decode(&got).unwrap(), text, "round-trip falhou para {text:?}");
            cases += 1;
        }
        assert!(cases >= 5, "deviam ser ≥5 casos, foram {cases}");
    }

    #[test]
    fn texto_vazio_da_zero_ids_como_a_sentencepiece() {
        // A `sentencepiece` devolve `[]` para "", não o `▁` do prefixo-fantasma; um espaço
        // sozinho continua a dar um id.
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/spm");
        let model = std::fs::read(format!("{dir}/tokenizer.model")).expect("tokenizer.model");
        let tok = SpmTokenizer::from_model(&model).unwrap();
        assert!(tok.encode("").is_empty());
        assert!(!tok.encode(" ").is_empty());
        assert_eq!(tok.decode(&[]).unwrap(), "");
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
        // Corrompe os bytes do protobuf `tokenizer.model` (truncagem/bit-flip) e atira
        // bytes aleatórios a `from_model`; se carregar, codifica/descodifica. ZERO pânicos.
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let mut panics: Vec<String> = Vec::new();

        let texts = ["", "a", "Hello", "  spaces  ", "café", "123"];
        let run = |bytes: Vec<u8>, texts: &[&str]| {
            let owned: Vec<String> = texts.iter().map(|s| s.to_string()).collect();
            std::panic::catch_unwind(move || {
                if let Ok(tok) = SpmTokenizer::from_model(&bytes) {
                    for t in &owned {
                        let ids = tok.encode(t);
                        let _ = tok.decode(&ids);
                    }
                    // ids arbitrários no decode (saída de um "modelo" hostil).
                    let _ = tok.decode(&[-1, 0, 1, i32::MAX, i32::MIN]);
                }
            })
        };

        let valid = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/spm/tokenizer.model")).expect("tokenizer.model");

        // (1) bytes totalmente aleatórios (incl. comprimento 0).
        let mut r = Sm(0x55);
        for _ in 0..2000 {
            let len = r.below(96) as usize;
            let bytes: Vec<u8> = (0..len).map(|_| r.byte()).collect();
            if run(bytes, &texts).is_err() {
                panics.push("random".into());
            }
        }
        // (2) truncagens da fixture (passos largos p/ manter rápido).
        for i in (0..=valid.len()).step_by(53) {
            if run(valid[..i].to_vec(), &texts).is_err() {
                panics.push(format!("trunc {i}"));
            }
        }
        // (3) bit-flips da fixture.
        let mut r = Sm(0x66);
        for _ in 0..1500 {
            let mut b = valid.clone();
            for _ in 0..(1 + r.below(8)) {
                let idx = r.below(b.len() as u64) as usize;
                b[idx] ^= 1 << (r.below(8) as u8);
            }
            if run(b, &texts).is_err() {
                panics.push("bit-flip".into());
            }
        }

        std::panic::set_hook(prev);
        assert!(panics.is_empty(), "SPM tokenizer entrou em pânico para: {panics:?}");
    }
}
