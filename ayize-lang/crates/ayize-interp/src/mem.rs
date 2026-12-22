//! Contagem de bytes vivos do processo (AEP-0032 F2): `live_bytes` e `peak_bytes` de
//! `runtime.stats()`.
//!
//! PORQUÊ um alocador: é a única fonte exacta e portável dos bytes que o programa tem agora
//! (o RSS do SO inclui páginas que o alocador já devolveu e não conta as que ainda não tocou).
//! Também é a base do `AYIZE_MEMLIMIT` da F4.
//!
//! Só conta quando o binário o instala como `#[global_allocator]` (o `ayize` fá-lo) e chama
//! [`mark_installed`]. Uma biblioteca que embebe o interpretador sem o instalar vê `nil` nas
//! duas chaves, em vez de um zero que pareceria uma medição.
//!
//! Custo: dois acessos atómicos `Relaxed` por alocação (um `fetch_add` e uma leitura do pico,
//! que só passa a `fetch_max` quando o pico sobe). Medido no A/B da F2 (AEP-0032).

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

static LIVE: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicIsize = AtomicIsize::new(0);
static INSTALLED: AtomicBool = AtomicBool::new(false);

/// O alocador do sistema com contagem de bytes vivos e do pico.
pub struct Counting;

#[inline]
fn grow(n: isize) {
    let now = LIVE.fetch_add(n, Ordering::Relaxed) + n;
    if now > PEAK.load(Ordering::Relaxed) {
        PEAK.fetch_max(now, Ordering::Relaxed);
    }
}

// SAFETY: delega todas as operações no alocador do sistema com o mesmo `Layout`; só soma e
// subtrai os tamanhos em contadores atómicos, sem alocar nem tocar na memória devolvida.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        // SAFETY: o contrato de `GlobalAlloc::alloc` é o do chamador, passado tal e qual.
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            grow(l.size() as isize);
        }
        p
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        // SAFETY: como em `alloc`.
        let p = unsafe { System.alloc_zeroed(l) };
        if !p.is_null() {
            grow(l.size() as isize);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, Ordering::Relaxed);
        // SAFETY: `p` e `l` vêm de uma alocação nossa (contrato de `GlobalAlloc::dealloc`).
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        // SAFETY: o contrato de `GlobalAlloc::realloc` é o do chamador, passado tal e qual.
        let q = unsafe { System.realloc(p, l, n) };
        if !q.is_null() {
            grow(n as isize - l.size() as isize);
        }
        q
    }
}

/// Diz ao interpretador que o binário instalou [`Counting`] como alocador global.
pub fn mark_installed() {
    INSTALLED.store(true, Ordering::Relaxed);
}

/// Bytes vivos agora no processo inteiro (todas as threads); `None` sem o alocador.
pub fn live_bytes() -> Option<u64> {
    INSTALLED.load(Ordering::Relaxed).then(|| LIVE.load(Ordering::Relaxed).max(0) as u64)
}

/// O máximo de `live_bytes` desde o arranque; `None` sem o alocador.
pub fn peak_bytes() -> Option<u64> {
    INSTALLED.load(Ordering::Relaxed).then(|| PEAK.load(Ordering::Relaxed).max(0) as u64)
}
