//! O formato `pprof` (AEP-0033 F4) do perfil de `ayize run --profile`: o que o `go tool pprof` lê.
//!
//! PORQUÊ à mão: do protobuf só são precisos inteiros e campos com tamanho, uma dezena de linhas; uma
//! dependência e um passo de geração de código custavam mais. O esquema é o `profile.proto` do
//! google/pprof, e os números dos campos abaixo são os de lá.
//!
//! O ficheiro sai sem gzip, que o formato permite.

use std::collections::BTreeMap;

/// Uma mensagem protobuf em construção.
#[derive(Default)]
struct Msg(Vec<u8>);

impl Msg {
    fn varint(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.0.push(v as u8 | 0x80);
            v >>= 7;
        }
        self.0.push(v as u8);
    }
    /// Um campo inteiro (tipo de fio 0).
    fn int(mut self, field: u64, v: u64) -> Self {
        self.varint(field << 3);
        self.varint(v);
        self
    }
    /// Um campo com tamanho (tipo de fio 2): texto ou outra mensagem.
    fn bytes(mut self, field: u64, b: &[u8]) -> Self {
        self.varint(field << 3 | 2);
        self.varint(b.len() as u64);
        self.0.extend_from_slice(b);
        self
    }
    /// Uma lista de inteiros (*packed*).
    fn ints(self, field: u64, vs: impl IntoIterator<Item = u64>) -> Self {
        let mut packed = Msg::default();
        vs.into_iter().for_each(|v| packed.varint(v));
        self.bytes(field, &packed.0)
    }
}

/// Codifica as pilhas (*folded*: `main;processa;parse` → amostras) num `perftools.profiles.Profile`.
/// Como o perfil de CPU do Go, cada amostra leva o número de tiques e o tempo que representam.
pub(crate) fn encode(stacks: &BTreeMap<String, u64>, hz: u32) -> Vec<u8> {
    let period = 1_000_000_000 / u64::from(hz.max(1));
    // `string_table`: a posição 0 tem de ser a string vazia.
    let mut strings = vec!["", "samples", "count", "cpu", "nanoseconds"];
    let value_type = |ty, unit| Msg::default().int(1, ty).int(2, unit).0;
    let cpu = value_type(3, 4);

    let mut out = Msg::default().bytes(1, &value_type(1, 2)).bytes(1, &cpu);
    // Uma função e um sítio por nome, com o mesmo id, que começa em 1.
    let mut ids: BTreeMap<&str, u64> = BTreeMap::new();
    for (stack, &n) in stacks {
        // Da folha para a raiz, ao contrário das *folded stacks*.
        let locations: Vec<u64> = stack
            .split(';')
            .rev()
            .map(|name| {
                let next = ids.len() as u64 + 1;
                *ids.entry(name).or_insert(next)
            })
            .collect();
        let sample = Msg::default().ints(1, locations).ints(2, [n, n.saturating_mul(period)]);
        out = out.bytes(2, &sample.0);
    }
    for (name, &id) in &ids {
        let line = Msg::default().int(1, id);
        out = out.bytes(4, &Msg::default().int(1, id).bytes(4, &line.0).0);
        out = out.bytes(5, &Msg::default().int(1, id).int(2, strings.len() as u64).0);
        strings.push(name);
    }
    for s in &strings {
        out = out.bytes(6, s.as_bytes());
    }
    out.bytes(11, &cpu).int(12, period).0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varints_como_no_protobuf() {
        // os exemplos da documentação do protobuf: 150 no campo 1, "testing" no campo 2.
        assert_eq!(Msg::default().int(1, 150).0, [0x08, 0x96, 0x01]);
        assert_eq!(Msg::default().bytes(2, b"testing").0, *b"\x12\x07testing");
        assert_eq!(Msg::default().ints(6, [3, 270, 86942]).0, [0x32, 0x06, 0x03, 0x8E, 0x02, 0x9E, 0xA7, 0x05]);
        assert_eq!(Msg::default().int(1, u64::MAX).0.len(), 11);
    }

    #[test]
    fn o_mesmo_perfil_da_os_mesmos_bytes() {
        let stacks = BTreeMap::from([("main;f".to_string(), 3), ("main;g;f".to_string(), 1)]);
        let a = encode(&stacks, 100);
        assert_eq!(a, encode(&stacks, 100));
        // a primeira amostra: `f` (id 1), `main` (id 2); 3 tiques, 30 ms.
        let sample = Msg::default().ints(1, [1, 2]).ints(2, [3, 30_000_000]).0;
        assert!(a.windows(sample.len()).any(|w| w == sample));
        // cada nome entra uma vez na tabela de strings.
        assert_eq!(a.windows(6).filter(|w| w == b"\x32\x04main").count(), 1);
    }
}
