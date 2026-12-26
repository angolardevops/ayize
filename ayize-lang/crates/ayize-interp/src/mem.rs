//! Contagem de bytes vivos do processo (AEP-0032 F2): `live_bytes` e `peak_bytes` de
//! `runtime.stats()`.
//!
//! PORQUÊ um alocador: é a única fonte exacta e portável dos bytes que o programa tem agora
//! (o RSS do SO inclui páginas que o alocador já devolveu e não conta as que ainda não tocou).
//!
//! O **limite de memória** (`AYIZE_MEMLIMIT`, F4) usa a mesma contagem, em duas camadas:
//!
//! 1. [`check`], que o avaliador chama antes de cada statement. Passar o limite é um erro normal
//!    (E0585), com traceback e com os `defer` a correr.
//! 2. O alocador, para uma operação nativa que sozinha passe o limite por muito, sem statements
//!    pelo meio (ler um ficheiro enorme). Não há por onde devolver um erro, e desenrolar a stack a
//!    partir de um alocador é comportamento indefinido: escreve o E0585 e termina o processo.
//!
//! A folga entre as duas ([`slack`]) existe para a primeira ter vez: sem ela, era sempre uma
//! alocação a passar o limite e o programa nunca via o erro com traceback.
//!
//! Só conta quando o binário o instala como `#[global_allocator]` (o `ayize` fá-lo) e chama
//! [`mark_installed`]. Uma biblioteca que embebe o interpretador sem o instalar vê `nil` nas
//! duas chaves, em vez de um zero que pareceria uma medição.
//!
//! Custo: dois acessos atómicos `Relaxed` por alocação (um `fetch_add` e uma leitura do pico, que só
//! passa a `fetch_max` quando o pico sobe). Medido no A/B da F2 (AEP-0032). Depois de o programa usar
//! várias threads ([`going_parallel`]), um `fetch_add` num contador que quase nunca é partilhado.

use std::alloc::{GlobalAlloc, Layout};
#[cfg(not(target_env = "musl"))]
use std::alloc::System;
use crate::codes::Code;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, AtomicU8, Ordering};

/// Os bytes vivos já publicados: o total é este mais o que está em [`SHARDS`] (ver [`total`]).
static LIVE: AtomicIsize = AtomicIsize::new(0);

/// Quanto um contador parcial junta antes de o somar a `LIVE`. É também o atraso, por contador,
/// com que o limite de memória vê o que foi pedido: 16 MiB com todos cheios, a folga mínima ([`slack`]).
const BATCH: isize = 64 << 10;

/// Um contador parcial, sozinho na sua linha de cache (128 bytes nos Apple Silicon).
#[repr(align(128))]
struct Shard(AtomicIsize);

/// PORQUÊ não um só contador: cada alocação escreve nele, e com várias threads a alocar ao mesmo
/// tempo a linha de cache andava de núcleo em núcleo. Um `parallel.map` em 12 núcleos demorava 5 vezes
/// mais, só por causa disso. As threads repartem-se por estes; mais threads do que contadores
/// partilham-nos, e a soma continua certa. Ficam em `static`, e não na thread, para não se perder a
/// conta de uma que termina.
static SHARDS: [Shard; 1 << SHARD_BITS] = [const { Shard(AtomicIsize::new(0)) }; 1 << SHARD_BITS];
const SHARD_BITS: u32 = 8;

/// O contador desta thread, escolhido pelo endereço da stack: cada thread tem a sua, e não é preciso
/// ler um `thread_local!` em cada alocação. Duas threads podem calhar no mesmo, ou uma mudar de
/// contador a meio: só muda a velocidade.
#[inline]
fn shard() -> &'static AtomicIsize {
    let here = 0u8;
    // As stacks distam múltiplos de 1 MiB; a multiplicação espalha-os pelos bits de cima.
    let mib = (std::ptr::addr_of!(here) as u64) >> 20;
    &SHARDS[(mib.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - SHARD_BITS)) as usize].0
}

/// O que o alocador faz além do caminho simples: uma combinação de [`PARALLEL`] e [`COUNTING`].
///
/// PORQUÊ um só átomo para as duas perguntas: cada alocação do programa lê-o, e contar alocações não
/// pode custar nada a quem não está a medir.
static MODE: AtomicU8 = AtomicU8::new(0);
/// O programa já pediu trabalho em várias threads? Antes disso, os contadores partidos só custavam o
/// cálculo de qual usar (3 a 5 % num programa sequencial).
const PARALLEL: u8 = 1;
/// Está a decorrer um [`count_allocs`] (o `ayize bench`).
const COUNTING: u8 = 2;

/// Alocações e bytes pedidos enquanto `COUNTING` esteve ligado.
static ALLOCS: AtomicU64 = AtomicU64::new(0);
static ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);

/// A partir daqui há várias threads a alocar ao mesmo tempo (`parallel.*`, `http.serve`). Não volta atrás.
pub(crate) fn going_parallel() {
    MODE.fetch_or(PARALLEL, Ordering::Relaxed);
}

#[inline]
fn grow(n: isize) {
    if MODE.load(Ordering::Relaxed) != 0 {
        return grow_special(n);
    }
    grow_simple(n);
}

#[inline]
fn grow_simple(n: isize) {
    let now = LIVE.fetch_add(n, Ordering::Relaxed) + n;
    if now > PEAK.load(Ordering::Relaxed) {
        PEAK.fetch_max(now, Ordering::Relaxed);
    }
}

/// O crescimento com várias threads, ou com as alocações a serem contadas.
#[inline(never)]
fn grow_special(n: isize) {
    let mode = MODE.load(Ordering::Relaxed);
    if mode & COUNTING != 0 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(n.max(0) as u64, Ordering::Relaxed);
    }
    if mode & PARALLEL != 0 {
        count(n);
    } else {
        grow_simple(n);
    }
}

/// Corre `f` e devolve também quantas alocações fez o processo entretanto e quantos bytes pediu.
/// Um `realloc` conta como uma alocação, com os bytes que acrescentou. `None` sem o alocador.
pub(crate) fn count_allocs<R>(f: impl FnOnce() -> R) -> (R, Option<(u64, u64)>) {
    ALLOCS.store(0, Ordering::Relaxed);
    ALLOC_BYTES.store(0, Ordering::Relaxed);
    MODE.fetch_or(COUNTING, Ordering::Relaxed);
    let r = f();
    MODE.fetch_and(!COUNTING, Ordering::Relaxed);
    let n = (ALLOCS.load(Ordering::Relaxed), ALLOC_BYTES.load(Ordering::Relaxed));
    (r, INSTALLED.load(Ordering::Relaxed).then_some(n))
}

#[inline]
fn shrink(n: isize) {
    if MODE.load(Ordering::Relaxed) & PARALLEL != 0 {
        return count(-n);
    }
    LIVE.fetch_sub(n, Ordering::Relaxed);
}

/// Soma `n` (que pode ser negativo) ao contador parcial desta thread. Fora de linha: embutido em cada
/// alocação, custava 2 % a um programa sequencial, que nunca passa aqui.
#[inline(never)]
fn count(n: isize) {
    let c = shard();
    if (c.fetch_add(n, Ordering::Relaxed) + n).abs() >= BATCH {
        publish(c);
    }
}

#[cold]
#[inline(never)]
fn publish(c: &AtomicIsize) {
    let n = c.swap(0, Ordering::Relaxed);
    let now = LIVE.fetch_add(n, Ordering::Relaxed) + n;
    PEAK.fetch_max(now, Ordering::Relaxed);
}

/// Os bytes vivos, com o que ainda não foi publicado.
fn total() -> isize {
    SHARDS.iter().fold(LIVE.load(Ordering::Relaxed), |sum, s| sum + s.0.load(Ordering::Relaxed))
}
static PEAK: AtomicIsize = AtomicIsize::new(0);
static INSTALLED: AtomicBool = AtomicBool::new(false);

/// `LIMIT` sem limite. Também o valor de `HARD`.
const NONE: isize = isize::MAX;
/// O limite pedido, e o tecto que o alocador impõe (`LIMIT` + [`slack`]).
static LIMIT: AtomicIsize = AtomicIsize::new(NONE);
static HARD: AtomicIsize = AtomicIsize::new(NONE);
/// Os bytes vivos depois da última recolha pedida pelo limite.
static AFTER_GC: AtomicIsize = AtomicIsize::new(0);
/// O limite foi passado e o erro já foi dado, sem que a memória tenha descido entretanto.
static EXCEEDED: AtomicBool = AtomicBool::new(false);
/// O processo está a terminar por falta de memória: as alocações da mensagem passam.
static DYING: AtomicBool = AtomicBool::new(false);

/// O alocador da musl é lento em programas que alocam muito (medido no AEP-0034): lá usa-se o mimalloc.
#[cfg(target_env = "musl")]
#[allow(non_upper_case_globals)]
static System: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// O alocador do sistema com contagem de bytes vivos e do pico.
pub struct Counting;

// SAFETY: delega todas as operações no `System` com o mesmo `Layout`; só soma e
// subtrai os tamanhos em contadores atómicos, sem alocar nem tocar na memória devolvida.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        guard(l.size());
        // SAFETY: o contrato de `GlobalAlloc::alloc` é o do chamador, passado tal e qual.
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            grow(l.size() as isize);
        }
        p
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        guard(l.size());
        // SAFETY: como em `alloc`.
        let p = unsafe { System.alloc_zeroed(l) };
        if !p.is_null() {
            grow(l.size() as isize);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        shrink(l.size() as isize);
        // SAFETY: `p` e `l` vêm de uma alocação nossa (contrato de `GlobalAlloc::dealloc`).
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        guard(n.saturating_sub(l.size()));
        // SAFETY: o contrato de `GlobalAlloc::realloc` é o do chamador, passado tal e qual.
        let q = unsafe { System.realloc(p, l, n) };
        if !q.is_null() {
            grow(n as isize - l.size() as isize);
        }
        q
    }
}

/// A segunda camada do limite: `n` bytes a mais passam o tecto? Sem limite, é a leitura de um
/// atómico que nunca muda.
#[inline]
fn guard(n: usize) {
    let hard = HARD.load(Ordering::Relaxed);
    if hard != NONE && LIVE.load(Ordering::Relaxed).saturating_add_unsigned(n) > hard {
        refuse(n);
    }
}

#[cold]
#[inline(never)]
fn refuse(n: usize) {
    if DYING.swap(true, Ordering::Relaxed) {
        return; // a própria mensagem, ou outra thread enquanto o processo termina
    }
    eprintln!("error: [{}] {}", Code::E0585.as_str(), exceeded_msg(Some(n)));
    for (name, line) in crate::task_ctx::frames_if_readable() {
        eprintln!("  in {name}, line {line}");
    }
    std::process::exit(1);
}

fn exceeded_msg(asked: Option<usize>) -> String {
    let limit = human(LIMIT.load(Ordering::Relaxed));
    let live = human(total());
    match asked {
        Some(n) => format!(
            "memory limit exceeded: one operation asked for {} more with {live} in use, limit {limit} (AYIZE_MEMLIMIT)",
            human(isize::try_from(n).unwrap_or(NONE))
        ),
        None => format!("memory limit exceeded: {live} in use, limit {limit} (AYIZE_MEMLIMIT)"),
    }
}

fn human(n: isize) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    let mut x = n as f64 / 1024.0;
    let mut u = 0;
    while x >= 1024.0 && u + 1 < UNITS.len() {
        x /= 1024.0;
        u += 1;
    }
    format!("{x:.1} {}", UNITS[u])
}

/// Quanto uma só operação nativa pode passar o limite: um oitavo, e pelo menos 16 MiB.
fn slack(limit: isize) -> isize {
    (limit / 8).max(16 << 20)
}

/// Lê o `AYIZE_MEMLIMIT` e liga o limite. Um valor inválido é um erro: ignorá-lo deixava o
/// programa sem o limite que alguém julga ter posto.
pub fn init_limit_from_env() -> Result<(), String> {
    match std::env::var("AYIZE_MEMLIMIT") {
        Err(std::env::VarError::NotPresent) => Ok(()),
        Err(e) => Err(format!("invalid AYIZE_MEMLIMIT: {e}")),
        Ok(v) if v.trim().is_empty() => Ok(()),
        Ok(v) => {
            let n = parse_size(&v).ok_or_else(|| {
                format!("invalid AYIZE_MEMLIMIT `{v}`: use a number of bytes or a size such as 512MiB, 2GiB or 2GB")
            })?;
            LIMIT.store(n, Ordering::Relaxed);
            HARD.store(n.saturating_add(slack(n)), Ordering::Relaxed);
            Ok(())
        }
    }
}

/// `2GiB`, `512 MB`, `1.5GiB`, `1048576`. `None` se não for um tamanho positivo.
fn parse_size(s: &str) -> Option<isize> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let scale: f64 = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1.0,
        "kib" => 1024.0,
        "mib" => 1024f64.powi(2),
        "gib" => 1024f64.powi(3),
        "tib" => 1024f64.powi(4),
        "kb" => 1e3,
        "mb" => 1e6,
        "gb" => 1e9,
        "tb" => 1e12,
        _ => return None,
    };
    let bytes = num.parse::<f64>().ok()? * scale;
    (bytes >= 1.0 && bytes < NONE as f64).then_some(bytes as isize)
}

/// O limite de memória em bytes; `None` se não há.
pub fn limit_bytes() -> Option<u64> {
    let l = LIMIT.load(Ordering::Relaxed);
    (l != NONE).then_some(l as u64)
}

/// A primeira camada do limite, antes de cada statement. Sem limite, é a leitura de um atómico.
#[inline]
pub(crate) fn check() -> Result<(), String> {
    let limit = LIMIT.load(Ordering::Relaxed);
    if limit == NONE {
        return Ok(());
    }
    let live = LIVE.load(Ordering::Relaxed);
    if live <= limit - limit / 10 {
        // A memória desceu depois de um erro: a ultrapassagem seguinte é outra, e volta a ter direito a
        // recolha e a erro. Sem isto, uma que saltasse a faixa dos 90 % só parava no alocador.
        if EXCEEDED.load(Ordering::Relaxed) {
            EXCEEDED.store(false, Ordering::Relaxed);
            AFTER_GC.store(0, Ordering::Relaxed);
        }
        return Ok(());
    }
    check_near(limit, live)
}

/// Acima de 90 % do limite: tenta recolher ciclos, e só depois dá o erro.
#[cold]
#[inline(never)]
fn check_near(limit: isize, live: isize) -> Result<(), String> {
    // Uma recolha que nada libertou não se repete até a memória crescer 1/64 do limite: senão, um
    // programa estável a 95 % recolhia em cada statement. Acima do limite repete-se, uma vez.
    let grown = live.saturating_sub(AFTER_GC.load(Ordering::Relaxed)) > limit / 64;
    let already = EXCEEDED.load(Ordering::Relaxed);
    if grown || (live > limit && !already) {
        crate::gc::collect();
        AFTER_GC.store(total(), Ordering::Relaxed);
    }
    if total() <= limit {
        EXCEEDED.store(false, Ordering::Relaxed);
        return Ok(());
    }
    // O erro dá-se uma vez por ultrapassagem. Os `defer` que correm por causa dele também passam
    // aqui, e têm de poder limpar; se em vez disso continuarem a crescer, trava o alocador.
    if EXCEEDED.swap(true, Ordering::Relaxed) {
        return Ok(());
    }
    Err(exceeded_msg(None))
}

/// Diz ao interpretador que o binário instalou [`Counting`] como alocador global.
pub fn mark_installed() {
    INSTALLED.store(true, Ordering::Relaxed);
}

/// Bytes vivos agora no processo inteiro (todas as threads); `None` sem o alocador.
pub fn live_bytes() -> Option<u64> {
    INSTALLED.load(Ordering::Relaxed).then(|| total().max(0) as u64)
}

/// O máximo de `live_bytes` desde o arranque; `None` sem o alocador. Um pico menor do que
/// 64 KiB por thread pode não se ver.
pub fn peak_bytes() -> Option<u64> {
    INSTALLED.load(Ordering::Relaxed).then(|| PEAK.fetch_max(total(), Ordering::Relaxed).max(total()).max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// O que umas threads contam e outras descontam, mesmo já terminadas, dá zero.
    #[test]
    fn a_soma_nao_perde_nada_entre_threads() {
        let before = total();
        let run = |sign: isize| {
            std::thread::scope(|s| {
                for t in 0..100 {
                    s.spawn(move || (0..1000).for_each(|i| count(sign * (i * 7 + t))));
                }
            });
        };
        run(1);
        assert_eq!(total() - before, 100 * 7 * 999 * 500 + 1000 * 4950);
        run(-1);
        assert_eq!(total(), before);
    }

    #[test]
    fn tamanhos() {
        assert_eq!(parse_size("2GiB"), Some(2 << 30));
        assert_eq!(parse_size(" 512 MB "), Some(512_000_000));
        assert_eq!(parse_size("1.5kib"), Some(1536));
        assert_eq!(parse_size("1048576"), Some(1 << 20));
        for bad in ["", "abc", "2X", "-1GiB", "0", "0GiB", "1.2.3MB", "GiB", "99999999999TiB"] {
            assert_eq!(parse_size(bad), None, "{bad}");
        }
        assert_eq!(human(3 << 29), "1.5 GiB");
        assert_eq!(human(512), "0.5 KiB");
    }
}
