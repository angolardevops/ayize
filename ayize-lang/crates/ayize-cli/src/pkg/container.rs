//! Onde o programa fica dentro do executável do `ayize build`, em cada formato (AEP-0034, Fase 1).
//!
//! O formato decide-se pelos bytes do runtime, nunca pela máquina onde isto corre: um Mac gera o `.exe`,
//! e um Linux gera o executável de macOS, sem ferramentas desses sistemas.
//!
//! - **ELF** (e o que não for conhecido): anexado ao fim. O kernel ignora o que vem depois dos segmentos.
//! - **Mach-O**: numa secção, `__AYIZE,__payload`, e com a assinatura refeita. Anexado também corre, mas o
//!   `codesign` rejeita o ficheiro e não o volta a assinar, e sem isso não há notarização.
//! - **WebAssembly**: num segmento de dados, que o runtime WASI põe na memória (ver o módulo `wasm`). Um
//!   programa WASI não sabe onde está o seu ficheiro.
//! - **PE**: anexado, e procurado antes da tabela de certificados, que o `signtool` põe no fim.
//!
//! O bloco é sempre `payload | trailer`, e o trailer diz o tamanho e a versão (ver `payload.rs`).

use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    MachO,
    Pe,
    Wasm,
    Other,
}

fn kind(head: &[u8]) -> Kind {
    match head {
        [0xcf, 0xfa, 0xed, 0xfe, ..] => Kind::MachO,
        [b'M', b'Z', ..] => Kind::Pe,
        [0, b'a', b's', b'm', ..] => Kind::Wasm,
        _ => Kind::Other,
    }
}

/// Junta `block` ao executável `runtime`, que não pode já trazer um programa.
pub fn embed(mut runtime: Vec<u8>, block: &[u8], name: &str) -> Result<Vec<u8>, String> {
    match kind(&runtime) {
        Kind::MachO => macho::embed(&runtime, block, name),
        Kind::Wasm => wasm::embed(&runtime, block),
        Kind::Pe => {
            // Num .exe já assinado, o bloco ficaria depois dos certificados, onde ninguém o procura.
            if certificates(&mut std::io::Cursor::new(&runtime)).is_some_and(|(at, size)| at != 0 && size != 0) {
                return Err("the Windows runtime is already signed; sign the built program instead".into());
            }
            // O `signtool` alinha a tabela de certificados a 8 bytes: com o fim já alinhado, o trailer
            // fica encostado a ela, e o `block_range` encontra-o.
            let total = runtime.len() + block.len();
            runtime.resize(runtime.len() + (total.next_multiple_of(8) - total), 0);
            runtime.extend_from_slice(block);
            Ok(runtime)
        }
        Kind::Other => {
            runtime.extend_from_slice(block);
            Ok(runtime)
        }
    }
}

/// A zona do ficheiro em cujo FIM está o bloco, se houver um. Lê só os cabeçalhos: isto corre em todos os
/// arranques do `ayize`.
pub fn block_zone(f: &mut (impl Read + Seek)) -> Option<Range<u64>> {
    let len = f.seek(SeekFrom::End(0)).ok()?;
    let head = read_at(f, 0, 64.min(len))?;
    match kind(&head) {
        Kind::MachO => {
            let size = u64::from(u32_at(&head, 20)?);
            let cmds = read_at(f, 32, size.min(len.checked_sub(32)?))?;
            macho::payload_section(&cmds).filter(|r| r.start <= r.end && r.end <= len)
        }
        Kind::Pe => {
            let (at, size) = certificates(f)?;
            Some(0..if at != 0 && size != 0 && at <= len { at } else { len })
        }
        Kind::Wasm | Kind::Other => Some(0..len),
    }
}

/// Onde está a tabela de certificados de um PE32+, e o tamanho (zeros se não está assinado).
fn certificates(f: &mut (impl Read + Seek)) -> Option<(u64, u64)> {
    let pe = u64::from(u32_at(&read_at(f, 0, 64)?, 0x3c)?);
    // Assinatura (4) + cabeçalho COFF (20) + cabeçalho opcional; os certificados são a 5.ª entrada das
    // directorias, que começam no byte 112.
    let entry = read_at(f, pe + 24 + 112 + 4 * 8, 8)?;
    Some((u64::from(u32_at(&entry, 0)?), u64::from(u32_at(&entry, 4)?)))
}

fn read_at(f: &mut (impl Read + Seek), at: u64, n: u64) -> Option<Vec<u8>> {
    f.seek(SeekFrom::Start(at)).ok()?;
    let mut b = vec![0u8; usize::try_from(n).ok()?];
    f.read_exact(&mut b).ok()?;
    Some(b)
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

pub mod wasm {
    //! Um módulo WebAssembly: o bloco é mais um segmento de dados, logo a seguir à memória inicial, que cresce
    //! para o receber. Um segundo segmento escreve o endereço e o tamanho dele em `AYIZE_PAYLOAD`, uma variável
    //! que o runtime exporta (ver `build.rs`).
    //!
    //! PORQUÊ depois da memória inicial: o alocador da libc conta só com a memória que o linker lhe deu
    //! (`__heap_end`), e a que pede a mais vem a seguir ao que já existe. Ninguém escreve por cima do bloco.

    const PAGE: u64 = 65536;
    /// O nome da variável exportada.
    const SLOT: &[u8] = b"AYIZE_PAYLOAD";
    // Os números das secções que interessam.
    const MEMORY: u8 = 5;
    const GLOBAL: u8 = 6;
    const EXPORT: u8 = 7;
    const DATA: u8 = 11;
    const DATA_COUNT: u8 = 12;

    /// `[endereço, tamanho]` do bloco. Zeros num runtime sem programa.
    #[cfg(target_family = "wasm")]
    #[no_mangle]
    #[used]
    pub static AYIZE_PAYLOAD: [std::sync::atomic::AtomicU32; 2] = [const { std::sync::atomic::AtomicU32::new(0) }; 2];

    /// O bloco deste módulo, se tiver um.
    #[cfg(target_family = "wasm")]
    pub fn own_block() -> Option<&'static [u8]> {
        let [at, len] = [0, 1].map(|i| AYIZE_PAYLOAD[i].load(std::sync::atomic::Ordering::Relaxed) as usize);
        // SAFETY: só o `embed` escreve estes dois números, no segmento que o runtime WASI copia para a memória
        // antes de o programa começar, e descrevem o outro segmento. Essa zona fica fora da memória que o
        // alocador conhece (ver a nota do módulo), por isso ninguém a altera nem a liberta.
        (at != 0).then(|| unsafe { std::slice::from_raw_parts(at as *const u8, len) })
    }

    fn bad(what: &str) -> String {
        format!("corrupt WebAssembly runtime ({what})")
    }

    /// Lê de `b`, avançando.
    struct Reader<'a>(&'a [u8]);

    impl<'a> Reader<'a> {
        fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }

        fn byte(&mut self) -> Option<u8> {
            self.bytes(1).map(|b| b[0])
        }

        /// Um inteiro em LEB128, sem sinal, até 64 bits.
        fn uint(&mut self) -> Option<u64> {
            let mut v = 0u64;
            for shift in (0..64).step_by(7) {
                let b = self.byte()?;
                v |= u64::from(b & 0x7f) << shift;
                if b & 0x80 == 0 {
                    return Some(v);
                }
            }
            None
        }

        fn len(&mut self) -> Option<usize> {
            self.uint().and_then(|n| usize::try_from(n).ok())
        }

        /// `i32.const N; end`, o valor inicial de uma variável. O número tem sinal; um endereço lê-se sem ele.
        fn i32_const(&mut self) -> Option<u32> {
            if self.byte()? != 0x41 {
                return None;
            }
            let (mut v, mut shift) = (0i64, 0);
            loop {
                let b = self.byte()?;
                v |= i64::from(b & 0x7f) << shift;
                shift += 7;
                if b & 0x80 == 0 {
                    if b & 0x40 != 0 {
                        v |= -1i64 << shift;
                    }
                    break;
                }
                if shift > 28 {
                    return None;
                }
            }
            (self.byte()? == 0x0b).then_some(v as u32)
        }
    }

    fn put_uint(out: &mut Vec<u8>, mut v: u64) {
        while v >= 0x80 {
            out.push(v as u8 | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }

    /// Um segmento activo na memória 0.
    fn put_segment(out: &mut Vec<u8>, at: u32, data: &[u8]) {
        out.extend([0x00, 0x41]);
        let mut v = i64::from(at as i32); // o `i32.const` tem sinal
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if (v == 0 && b & 0x40 == 0) || (v == -1 && b & 0x40 != 0) {
                out.push(b);
                break;
            }
            out.push(b | 0x80);
        }
        out.push(0x0b);
        put_uint(out, data.len() as u64);
        out.extend_from_slice(data);
    }

    /// As secções do módulo, pela ordem em que estão.
    fn sections(module: &[u8]) -> Option<Vec<(u8, &[u8])>> {
        let mut r = Reader(module);
        if r.bytes(8)? != b"\0asm\x01\0\0\0" {
            return None;
        }
        let mut v = Vec::new();
        while !r.0.is_empty() {
            let id = r.byte()?;
            let n = r.len()?;
            v.push((id, r.bytes(n)?));
        }
        Some(v)
    }

    /// O endereço de [`SLOT`]: a exportação diz qual é a variável global, e o valor dela é o endereço.
    fn slot_address(exports: &[u8], globals: &[u8]) -> Option<u32> {
        let mut r = Reader(exports);
        let mut index = None;
        for _ in 0..r.uint()? {
            let n = r.len()?;
            let name = r.bytes(n)?;
            let kind = r.byte()?;
            let i = r.uint()?;
            if name == SLOT && kind == 3 {
                index = Some(i);
            }
        }
        // Os índices contam primeiro as globais importadas, que um módulo WASI não tem.
        let (index, mut r) = (index?, Reader(globals));
        let count = r.uint()?;
        for i in 0..count {
            r.bytes(2)?; // tipo e mutabilidade
            let value = r.i32_const()?;
            if i == index {
                return Some(value);
            }
        }
        None
    }

    pub fn embed(module: &[u8], block: &[u8]) -> Result<Vec<u8>, String> {
        let sections = sections(module).ok_or_else(|| bad("sections"))?;
        let find = |id| sections.iter().find(|(i, _)| *i == id).map(|(_, b)| *b);
        let slot = find(EXPORT)
            .zip(find(GLOBAL))
            .and_then(|(e, g)| slot_address(e, g))
            .ok_or_else(|| bad("no place for the program"))?;

        // Uma só memória, sem máximo: é o que o linker faz sem memória partilhada.
        let memory = || {
            let mut r = Reader(find(MEMORY)?);
            (r.uint()? == 1 && r.byte()? == 0).then(|| r.uint()).flatten()
        };
        let pages = memory().ok_or_else(|| bad("memory"))?;
        let at = pages.checked_mul(PAGE).and_then(|n| u32::try_from(n).ok()).ok_or_else(|| bad("memory"))?;
        let len = u32::try_from(block.len()).map_err(|_| "the program is too large for WebAssembly".to_string())?;
        let pages = pages + u64::from(len).div_ceil(PAGE);
        if pages > PAGE {
            return Err("the program is too large for WebAssembly".into());
        }

        let mut out = module[..8].to_vec();
        for (id, body) in &sections {
            let mut new = Vec::new();
            match *id {
                MEMORY => {
                    new.extend([1, 0]);
                    put_uint(&mut new, pages);
                }
                DATA_COUNT => {
                    let n = Reader(body).uint().ok_or_else(|| bad("data count"))?;
                    put_uint(&mut new, n + 2);
                }
                DATA => {
                    let mut r = Reader(body);
                    let n = r.uint().ok_or_else(|| bad("data"))?;
                    new.reserve(body.len() + block.len() + 64);
                    put_uint(&mut new, n + 2);
                    new.extend_from_slice(r.0);
                    put_segment(&mut new, at, block);
                    put_segment(&mut new, slot, &[at.to_le_bytes(), len.to_le_bytes()].concat());
                }
                _ => new.extend_from_slice(body),
            }
            out.push(*id);
            put_uint(&mut out, new.len() as u64);
            out.extend(new);
        }
        if find(DATA).is_none() {
            return Err(bad("data"));
        }
        Ok(out)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn section(id: u8, body: &[u8]) -> Vec<u8> {
            let mut v = vec![id];
            put_uint(&mut v, body.len() as u64);
            v.extend(body);
            v
        }

        /// Um módulo mínimo: 2 páginas, a variável no endereço 1024, e um segmento de dados.
        fn module() -> Vec<u8> {
            let mut export = vec![1, SLOT.len() as u8];
            export.extend(SLOT);
            export.extend([3, 1]); // global n.º 1
            let mut m = b"\0asm\x01\0\0\0".to_vec();
            m.extend(section(MEMORY, &[1, 0, 2]));
            m.extend(section(GLOBAL, &[2, 0x7f, 1, 0x41, 0x10, 0x0b, 0x7f, 0, 0x41, 0x80, 0x08, 0x0b]));
            m.extend(section(EXPORT, &export));
            m.extend(section(DATA_COUNT, &[1]));
            m.extend(section(DATA, &[1, 0, 0x41, 0x08, 0x0b, 2, 0xaa, 0xbb]));
            m
        }

        /// A memória como um runtime a deixa: cada segmento copiado para o seu endereço.
        fn memory(m: &[u8]) -> (u64, Vec<u8>) {
            let s = sections(m).unwrap();
            let body = |id| s.iter().find(|(i, _)| *i == id).unwrap().1;
            let pages = Reader(&body(MEMORY)[2..]).uint().unwrap();
            let mut mem = vec![0u8; (pages * PAGE) as usize];
            let mut r = Reader(body(DATA));
            let n = r.uint().unwrap();
            assert_eq!(Reader(body(DATA_COUNT)).uint(), Some(n));
            for _ in 0..n {
                assert_eq!(r.byte(), Some(0));
                let at = r.i32_const().unwrap() as usize;
                let len = r.len().unwrap();
                mem[at..at + len].copy_from_slice(r.bytes(len).unwrap());
            }
            assert!(r.0.is_empty());
            (pages, mem)
        }

        #[test]
        fn o_programa_fica_depois_da_memoria_inicial() {
            for size in [1usize, 65536, 200_000] {
                let block: Vec<u8> = (0..size).map(|i| i as u8).collect();
                let out = embed(&module(), &block).unwrap();
                assert_eq!(out, embed(&module(), &block).unwrap());
                let (pages, mem) = memory(&out);
                assert_eq!(pages, 2 + (size as u64).div_ceil(PAGE));
                let word = |at: usize| u32::from_le_bytes(mem[at..at + 4].try_into().unwrap()) as usize;
                let (at, len) = (word(1024), word(1028));
                assert_eq!((at, len), (2 * 65536, size));
                assert_eq!(&mem[at..at + len], &block[..]);
                assert_eq!(&mem[8..10], &[0xaa, 0xbb]); // os dados do runtime continuam lá
            }
        }

        /// Um runtime cortado ou estragado é um erro, não um pânico.
        #[test]
        fn um_runtime_estragado_e_recusado() {
            let good = module();
            for i in 0..good.len() {
                assert!(embed(&good[..i], b"x").is_err(), "{i}");
                let mut bad = good.clone();
                bad[i] ^= 0xff;
                let _ = embed(&bad, b"x");
            }
        }

        #[test]
        fn enderecos_acima_de_2_gib() {
            for at in [0u32, 63, 64, 1024, 0x7fff_ffff, 0x8000_0000, 0xffff_0000] {
                let mut out = Vec::new();
                put_segment(&mut out, at, b"z");
                assert_eq!(Reader(&out[1..]).i32_const(), Some(at));
            }
        }
    }
}

mod macho {
    //! Um Mach-O de 64 bits: juntar um segmento antes do `__LINKEDIT` e voltar a assinar (ad-hoc).
    //!
    //! O `__LINKEDIT` tem de ser o último segmento, com a assinatura no fim. O segmento novo ocupa o lugar
    //! dele, no ficheiro e na memória, e ele avança. Nenhum código aponta para o `__LINKEDIT`: só os
    //! comandos de carga dizem onde estão as suas tabelas, e são esses offsets que se corrigem.

    use super::u32_at;
    use std::ops::Range;

    const SEGMENT: &[u8; 16] = b"__AYIZE\0\0\0\0\0\0\0\0\0";
    const SECTION: &[u8; 16] = b"__payload\0\0\0\0\0\0\0";
    const LC_SEGMENT_64: u32 = 0x19;
    const LC_CODE_SIGNATURE: u32 = 0x1d;
    /// Cabeçalho do segmento (72) mais o de uma secção (80).
    const SEGMENT_CMD: usize = 152;

    /// O logaritmo da página do alvo: 16 KiB em arm64, 4 KiB em x86_64. O linker alinha os segmentos a ela.
    fn page_log2(cpu_type: u32) -> u32 {
        if cpu_type == 0x0100_0007 { 12 } else { 14 }
    }

    /// `(comando, posição)` de cada comando de carga em `cmds`.
    fn commands(cmds: &[u8], count: usize) -> Result<Vec<(u32, usize)>, String> {
        let bad = || "corrupt Mach-O runtime (load commands)".to_string();
        let (mut at, mut v) = (0usize, Vec::new());
        for _ in 0..count {
            let cmd = u32_at(cmds, at).ok_or_else(bad)?;
            let size = u32_at(cmds, at + 4).ok_or_else(bad)? as usize;
            if size < 8 || at + size > cmds.len() {
                return Err(bad());
            }
            v.push((cmd, at));
            at += size;
        }
        Ok(v)
    }

    fn u64_at(b: &[u8], at: usize) -> Option<u64> {
        Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
    }

    pub fn payload_section(cmds: &[u8]) -> Option<Range<u64>> {
        let mut at = 0;
        while at + 8 <= cmds.len() {
            let size = u32_at(cmds, at + 4)? as usize;
            if size < 8 {
                return None;
            }
            if u32_at(cmds, at)? == LC_SEGMENT_64 && cmds.get(at + 8..at + 24)? == SEGMENT {
                let start = u64::from(u32_at(cmds, at + 72 + 48)?);
                return Some(start..start.checked_add(u64_at(cmds, at + 72 + 40)?)?);
            }
            at += size;
        }
        None
    }

    pub fn embed(rt: &[u8], block: &[u8], name: &str) -> Result<Vec<u8>, String> {
        let bad = |what: &str| format!("unsupported Mach-O runtime ({what})");
        let align = page_log2(u32_at(rt, 4).ok_or_else(|| bad("truncated"))?);
        let page = 1usize << align;
        let count = u32_at(rt, 16).ok_or_else(|| bad("truncated"))? as usize;
        let size = u32_at(rt, 20).ok_or_else(|| bad("truncated"))? as usize;
        let mut cmds = rt.get(32..32 + size).ok_or_else(|| bad("truncated"))?.to_vec();
        let list = commands(&cmds, count)?;

        let (mut first, mut linkedit, mut text, mut signature) = (rt.len(), None, None, None);
        for &(cmd, at) in &list {
            if cmd == LC_CODE_SIGNATURE {
                signature = Some(at);
            }
            if cmd != LC_SEGMENT_64 {
                continue;
            }
            let field = |o: usize| u64_at(&cmds, at + o).ok_or_else(|| bad("segment"));
            match cmds.get(at + 8..at + 24) {
                Some(n) if n == SEGMENT => return Err("the runtime already contains a program".into()),
                Some(b"__LINKEDIT\0\0\0\0\0\0") => linkedit = Some((at, field(24)?, field(40)? as usize, field(48)? as usize)),
                Some(b"__TEXT\0\0\0\0\0\0\0\0\0\0") => text = Some((field(40)?, field(48)?)),
                _ => {}
            }
            // O primeiro byte de conteúdo: até lá, o espaço a seguir aos comandos está livre.
            for s in 0..u32_at(&cmds, at + 64).ok_or_else(|| bad("segment"))? as usize {
                match u32_at(&cmds, at + 72 + 80 * s + 48) {
                    Some(0) => {}
                    Some(o) => first = first.min(o as usize),
                    None => return Err(bad("section")),
                }
            }
        }
        let (le, le_vm, le_off, le_size) = linkedit.ok_or_else(|| bad("no __LINKEDIT"))?;
        let text = text.ok_or_else(|| bad("no __TEXT"))?;
        let extra = SEGMENT_CMD + if signature.is_none() { 16 } else { 0 };
        if 32 + size + extra > first {
            return Err("the runtime has no room for the program in its Mach-O header (it must be linked with \
                        `-headerpad`; use a release of ayize)"
                .into());
        }
        // Tudo o que vem depois da assinatura antiga sai com ela.
        let old_end = match signature {
            Some(at) => u32_at(&cmds, at + 8).ok_or_else(|| bad("signature"))? as usize,
            None => le_off + le_size,
        };
        let tail = rt.get(le_off..old_end).ok_or_else(|| bad("__LINKEDIT"))?;
        let head = rt.get(32 + size + extra..le_off).ok_or_else(|| bad("__LINKEDIT"))?;
        if head.is_empty() || le_off % page != 0 {
            return Err(bad("alignment"));
        }

        let room = block.len().next_multiple_of(page);
        let shift = u32::try_from(room).map_err(|_| "the program is too large for a macOS executable".to_string())?;
        for &(cmd, at) in &list {
            // Os campos de cada comando que são offsets para dentro do `__LINKEDIT`. `LC_REQ_DYLD` é o bit
            // de cima.
            let offsets: &[usize] = match cmd & 0x7fff_ffff {
                0x22 => &[8, 16, 24, 32, 40],           // LC_DYLD_INFO
                0x02 => &[8, 16],                       // LC_SYMTAB
                0x0b => &[32, 40, 48, 56, 64, 72],      // LC_DYSYMTAB
                0x26 | 0x29 | 0x2b | 0x2e | 0x33 | 0x34 | 0x36 => &[8], // function starts, data in code, …
                // Sem offsets: segmentos, dylibs, dylinker, uuid, versões, `main`, rpath, opções do linker.
                0x19 | 0x1d | 0x0c | 0x0d | 0x0e | 0x18 | 0x1b | 0x1c | 0x1f | 0x23 | 0x24 | 0x28 | 0x2a | 0x2d | 0x32 => &[],
                other => return Err(bad(&format!("load command {other:#x}"))),
            };
            for o in offsets {
                let old = u32_at(&cmds, at + o).ok_or_else(|| bad("load command"))?;
                if old != 0 {
                    let new = old.checked_add(shift).ok_or_else(|| bad("too large"))?;
                    cmds[at + o..at + o + 4].copy_from_slice(&new.to_le_bytes());
                }
            }
        }

        let linkedit_at = le_off + room;
        let sig_at = (linkedit_at + tail.len()).next_multiple_of(16);
        let ident = format!("{name}\0");
        let sig_len = signature_len(sig_at, &ident);
        let le_new = sig_at + sig_len - linkedit_at;
        put64(&mut cmds, le + 24, le_vm + room as u64);
        put64(&mut cmds, le + 32, le_new.next_multiple_of(page) as u64);
        put64(&mut cmds, le + 40, linkedit_at as u64);
        put64(&mut cmds, le + 48, le_new as u64);
        let sig32 = |n: usize| u32::try_from(n).map(u32::to_le_bytes).map_err(|_| bad("too large"));
        match signature {
            Some(at) => {
                cmds[at + 8..at + 12].copy_from_slice(&sig32(sig_at)?);
                cmds[at + 12..at + 16].copy_from_slice(&sig32(sig_len)?);
            }
            None => {
                for w in [LC_CODE_SIGNATURE.to_le_bytes(), 16u32.to_le_bytes(), sig32(sig_at)?, sig32(sig_len)?] {
                    cmds.extend_from_slice(&w);
                }
            }
        }
        cmds.splice(le..le, segment(le_vm, room as u64, le_off as u64, block.len() as u64, align));

        let mut out = Vec::with_capacity(sig_at + sig_len);
        out.extend_from_slice(&rt[..32]);
        let n = (count + 1 + usize::from(signature.is_none())) as u32;
        out[16..20].copy_from_slice(&n.to_le_bytes());
        out[20..24].copy_from_slice(&((size + extra) as u32).to_le_bytes());
        out.extend_from_slice(&cmds);
        out.extend_from_slice(head);
        out.extend_from_slice(block);
        out.resize(linkedit_at, 0);
        out.extend_from_slice(tail);
        out.resize(sig_at, 0);
        let sig = sign(&out, &ident, text);
        out.extend_from_slice(&sig);
        out.resize(sig_at + sig_len, 0);
        Ok(out)
    }

    fn put64(b: &mut [u8], at: usize, v: u64) {
        b[at..at + 8].copy_from_slice(&v.to_le_bytes());
    }

    /// O comando do segmento `__AYIZE`, só de leitura, com a sua secção.
    fn segment(vm: u64, vm_size: u64, off: u64, len: u64, align: u32) -> Vec<u8> {
        let mut c = Vec::with_capacity(SEGMENT_CMD);
        c.extend_from_slice(&LC_SEGMENT_64.to_le_bytes());
        c.extend_from_slice(&(SEGMENT_CMD as u32).to_le_bytes());
        c.extend_from_slice(SEGMENT);
        for v in [vm, vm_size, off, vm_size] {
            c.extend_from_slice(&v.to_le_bytes());
        }
        for v in [1u32, 1, 1, 0] {
            c.extend_from_slice(&v.to_le_bytes()); // protecção máxima e inicial (leitura), secções, flags
        }
        c.extend_from_slice(SECTION);
        c.extend_from_slice(SEGMENT);
        c.extend_from_slice(&vm.to_le_bytes());
        c.extend_from_slice(&len.to_le_bytes());
        for v in [off as u32, align, 0, 0, 0, 0, 0, 0] {
            c.extend_from_slice(&v.to_le_bytes()); // offset, alinhamento (log2), o resto a zero
        }
        c
    }

    const HASHED_PAGE: usize = 4096;
    const DIRECTORY: usize = 88;

    fn signature_len(code: usize, ident: &str) -> usize {
        (20 + DIRECTORY + ident.len() + 32 * code.div_ceil(HASHED_PAGE)).next_multiple_of(16)
    }

    /// Uma assinatura ad-hoc: o SHA-256 de cada página, sem identidade. É o mínimo que o arm64 exige para
    /// arrancar, e o que o linker da Apple escreve. Os campos são big-endian.
    fn sign(code: &[u8], ident: &str, text: (u64, u64)) -> Vec<u8> {
        let pages = code.len().div_ceil(HASHED_PAGE);
        let hashes = DIRECTORY + ident.len();
        let dir_len = hashes + 32 * pages;
        let mut s = Vec::with_capacity(20 + dir_len);
        let mut w = |vs: &[u32]| vs.iter().for_each(|v| s.extend_from_slice(&v.to_be_bytes()));
        // SuperBlob com um só elemento, o CodeDirectory.
        w(&[0xfade_0cc0, (20 + dir_len) as u32, 1, 0, 20]);
        // versão 0x20400, flags ad-hoc, offsets, 0 slots especiais, páginas, fim do código assinado.
        w(&[0xfade_0c02, dir_len as u32, 0x20400, 0x2, hashes as u32, DIRECTORY as u32, 0, pages as u32, code.len() as u32]);
        s.extend_from_slice(&[32, 2, 0, 12]); // hash de 32 bytes, SHA-256, plataforma, página de 2^12
        s.extend_from_slice(&[0; 24]); // scatter, equipa e o limite de 64 bits, que não se usam
        s.extend_from_slice(&text.0.to_be_bytes());
        s.extend_from_slice(&text.1.to_be_bytes());
        s.extend_from_slice(&1u64.to_be_bytes()); // o binário principal
        s.extend_from_slice(ident.as_bytes());
        for page in code.chunks(HASHED_PAGE) {
            s.extend_from_slice(ring::digest::digest(&ring::digest::SHA256, page).as_ref());
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn zone(b: &[u8]) -> Option<Range<u64>> {
        block_zone(&mut Cursor::new(b.to_vec()))
    }

    #[test]
    fn elf_e_anexado() {
        let out = embed(b"\x7fELFresto".to_vec(), b"BLOCO", "x").unwrap();
        assert_eq!(out, b"\x7fELFrestoBLOCO");
        assert_eq!(zone(&out), Some(0..out.len() as u64));
    }

    /// Um PE assinado depois do build: a tabela de certificados fica no fim, e o bloco antes dela.
    #[test]
    fn pe_assinado_continua_a_ter_o_bloco() {
        let mut pe = vec![0u8; 401];
        pe[..2].copy_from_slice(b"MZ");
        pe[0x3c] = 0x80;
        let mut out = embed(pe, b"BLOCO", "x").unwrap();
        assert_eq!(out.len() % 8, 0);
        assert_eq!(zone(&out), Some(0..out.len() as u64));
        let (end, entry) = (out.len(), 0x80 + 24 + 112 + 32);
        out[entry..entry + 4].copy_from_slice(&(end as u32).to_le_bytes());
        out[entry + 4..entry + 8].copy_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&[0xCE; 16]);
        let z = zone(&out).unwrap();
        assert!(out[..z.end as usize].ends_with(b"BLOCO"));
        assert!(embed(out, b"BLOCO", "x").unwrap_err().contains("already signed"));
    }

    /// Um runtime de Mac Intel tem os segmentos alinhados a 4 KiB, e não a 16 KiB como em arm64.
    #[cfg(target_os = "macos")]
    #[test]
    fn mach_o_das_duas_arquitecturas() {
        let dir = std::env::temp_dir().join(format!("ayize-macho-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ok = |c: &mut std::process::Command| {
            let o = c.output().unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        };
        std::fs::write(dir.join("a.c"), "int main(void) { return 0; }").unwrap();
        for (arch, min) in [("x86_64", "10.12"), ("arm64", "11.0")] {
            let (rt, bin) = (dir.join(arch), dir.join(format!("{arch}-out")));
            ok(std::process::Command::new("cc")
                .args(["-arch", arch, &format!("-mmacosx-version-min={min}"), "-Wl,-headerpad,0x1000", "-o"])
                .arg(&rt)
                .arg(dir.join("a.c")));
            let out = embed(std::fs::read(&rt).unwrap(), b"BLOCO", "x").unwrap();
            let z = zone(&out).unwrap();
            assert_eq!(&out[z.start as usize..z.end as usize], b"BLOCO", "{arch}");
            std::fs::write(&bin, out).unwrap();
            ok(std::process::Command::new("codesign").args(["-v", "--strict"]).arg(&bin));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cabecalhos_estragados_nao_entram_em_panico() {
        for head in [&b"\xcf\xfa\xed\xfe"[..], b"MZ", b"", b"\x7fELF"] {
            for n in [0, 10, 40, 70, 300] {
                for fill in [0u8, 0xff] {
                    let mut b = head.to_vec();
                    b.resize(head.len() + n, fill);
                    let _ = zone(&b);
                    let _ = embed(b, b"BLOCO", "x");
                }
            }
        }
    }
}
