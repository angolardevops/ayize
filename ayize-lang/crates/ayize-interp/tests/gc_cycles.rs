//! AEP-0032 F1 (P-MEM-1): os ciclos da auditoria (B1) ficam com 0 bytes vivos depois de
//! `runtime.gc()`.
//!
//! Como se mede: um alocador global que conta os bytes vivos do processo. Cada programa corre
//! duas vezes com o mesmo N; a primeira aquece o que é preguiçoso (thread-locals, capacidades
//! de vectores internos). Os bytes que a SEGUNDA corrida deixa vivos depois de voltar são a fuga
//! dessa corrida. Com o colector tem de ser 0; sem ele, os mesmos programas deixam bytes vivos
//! proporcionais a N (o teste prova que mede o que diz).
//!
//! Um só `#[test]`: o alocador é global ao processo, e testes em paralelo somariam ruído.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering};

struct Counting;

static LIVE: AtomicIsize = AtomicIsize::new(0);

// SAFETY: delega no alocador do sistema sem mudar o layout; só soma e subtrai os tamanhos.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as isize, Ordering::Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, Ordering::Relaxed);
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as isize, Ordering::Relaxed);
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        LIVE.fetch_add(n as isize - l.size() as isize, Ordering::Relaxed);
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static A: Counting = Counting;

const N: usize = 300;

/// Os programas de ciclo da auditoria (evidence/audit-memory.md), mais os dois da motivação do
/// AEP-0032 (struct que guarda uma closure que a captura; dois nós que se apontam) e um ciclo
/// misto lista → struct → lista. `{body}` corre N vezes num `while`.
const CASES: &[(&str, &str)] = &[
    ("list self", "let xs = [1, 2, 3, i]\n xs.push(xs)"),
    ("map self", "let m = {\"v\": i}\n m[\"self\"] = m"),
    ("struct self", "let n = Node { next: nil, v: i }\n n.next = n"),
    (
        "recursive closure",
        "let mut f = nil\n f = fn(x) => if x <= 0 { 0 } else { f(x - 1) }\n f(3)",
    ),
    ("struct holds closure", "let h = Node { next: nil, v: i }\n h.next = fn() => h.v"),
    (
        "two nodes",
        "let a = Node { next: nil, v: i }\n let b = Node { next: a, v: i }\n a.next = b",
    ),
    ("list-struct", "let s = Node { next: [], v: i }\n s.next.push(s)"),
    // Por dentro de objectos da stdlib.
    ("deque self", "let d = deque.new()\n d.push_back(d)"),
    ("heap item", "let h = heap.min()\n h.push([h], i)"),
    ("heap key fn", "let mut h = nil\n h = heap.min(fn(x) => if h == nil { x } else { x + i })\n h.push(1)"),
    ("lazy iterator", "let mut it = nil\n it = iter.from([1, 2]).map(fn(x) => if it == nil { x } else { x + i }).take(1)\n it.next()"),
    ("iter scan", "let mut it = nil\n it = iter.from([1, 2]).scan(fn(a, x) => if it == nil { x } else { a + x + i }, 0).take(1)\n it.next()"),
    ("iter flat_map", "let mut it = nil\n it = iter.from([1, 2]).flat_map(fn(x) => if it == nil { [x] } else { [x, x + i] }).take(1)\n it.next()"),
    ("iter iterate", "let mut it = nil\n it = iter.iterate(fn(x) => if it == nil { x } else { x + i }, 1)\n it.next()"),
    ("partial", "let mut g = nil\n g = func.partial(fn(a, b) => if b <= 0 { a + i } else { g(b - 1) }, 1)\n g(2)"),
    ("compose", "let mut g = nil\n g = func.compose(fn(x) => x + i, fn(x) => if x <= 0 { x } else { g(x - 1) })\n g(2)"),
    ("agent tool", "let mut t = nil\n t = agent.tool(\"t\", \"d\", fn(x) => [x, i, t])"),
    // Uma worker reconstrói `helper` (recursiva) num escopo que se contém.
    ("parallel worker", "parallel.map([1], fn(x) => helper(x))"),
];

fn program(body: &str, gc: bool, n: usize) -> String {
    let (imp, call) = if gc { ("import runtime\n", "runtime.gc()") } else { ("", "0") };
    format!(
        "{imp}import deque\nimport heap\nimport iter\nimport func\nimport agent\nimport parallel\n\
         fn helper(x) {{ return if x <= 0 {{ 0 }} else {{ helper(x - 1) }} }}\n\
         struct Node {{ next: any  v: int }}\n\
         fn main() {{\n\
         let mut i = 0\n\
         while i < {n} {{\n {body}\n i = i + 1\n }}\n\
         return {call}\n\
         }}\n"
    )
}

/// Os bytes vivos, depois de as threads da corrida acabarem de libertar o que é delas: com
/// `AYIZE_SCHED=green`, a `main` corre noutra thread, que ainda está a sair quando a corrida devolve.
fn live_when_settled() -> isize {
    let mut last = LIVE.load(Ordering::Relaxed);
    let mut same = 0;
    while same < 20 {
        std::thread::sleep(std::time::Duration::from_millis(1));
        let now = LIVE.load(Ordering::Relaxed);
        same = if now == last { same + 1 } else { 0 };
        last = now;
    }
    last
}

/// Bytes que uma corrida de `src` deixa vivos (depois de uma corrida de aquecimento).
fn leaked(src: &str) -> isize {
    let run = || {
        ayize_interp::try_run(src).expect("o programa corre");
        // Os registos `Weak` dos candidatos mortos guardam o `RcBox`: uma recolha final vazia
        // poda-os, para que o número abaixo seja só o que os PROGRAMAS deixaram.
        ayize_interp::gc::collect();
    };
    run();
    let before = live_when_settled();
    run();
    live_when_settled() - before
}

/// Bytes vivos que as `N` iterações a mais acrescentam: corrida com `2N` menos corrida com `N`.
/// Assim fica de fora a fuga constante por corrida, que não depende do laço (o ciclo do escopo
/// global com as funções de topo, ~5–6 KB, libertado à saída do processo — ver o AEP-0032).
fn leaked_per_n(body: &str, gc: bool) -> isize {
    leaked(&program(body, gc, 2 * N)) - leaked(&program(body, gc, N))
}

/// [`leaked_per_n`] com o colector, que tem de dar 0. A thread da `main` pode demorar a sair numa máquina
/// carregada, e os 2,5 KB dela entram numa das medições. Uma fuga repete-se em todas; isso não.
fn leaked_with_gc(body: &str) -> isize {
    (0..5).map(|_| leaked_per_n(body, true)).find(|n| *n == 0).unwrap_or_else(|| leaked_per_n(body, true))
}

#[test]
fn audit_cycles_leave_zero_live_bytes_after_gc() {
    let mut report = Vec::new();
    for (name, body) in CASES {
        ayize_interp::gc::set_enabled(false);
        let without = leaked_per_n(body, false);
        ayize_interp::gc::set_enabled(true);
        let with = leaked_with_gc(body);
        report.push(format!(
            "{name:>22}: sem colector {without:>7} B ({} B/iteração), com colector {with} B",
            without / N as isize
        ));
        assert!(
            without >= (N * 100) as isize,
            "{name}: sem colector devia fugir (≥ 100 B/iteração), fugiu {without} B — o teste não mede o ciclo"
        );
        assert_eq!(with, 0, "{name}: {with} bytes vivos depois de runtime.gc()\n{}", report.join("\n"));
    }

    // O caminho acíclico não muda: nada foge, e o colector não liberta nada.
    // Uma closure guardada ao lado do que usa também não é um ciclo.
    let acyclic = "let f = fn(x) => x + i\n f(1)\n let xs = [[1, 2], [3, i]]\n let p = Node { next: xs, v: i }\n let q = Node { next: p, v: 0 }\n q.v = len(xs)";
    assert_eq!(leaked_with_gc(acyclic), 0, "acíclico com colector");
    let freed = ayize_interp::try_run(&program(acyclic, true, N)).expect("corre");
    assert!(matches!(freed, ayize_interp::value::Value::Int(0)), "o colector não liberta nada acíclico: {freed:?}");
    ayize_interp::gc::set_enabled(false);
    assert_eq!(leaked_per_n(acyclic, false), 0, "acíclico sem colector");
    eprintln!("{}", report.join("\n"));
}

/// Pausa (critério do LE-003): p99 da duração de cada recolha num laço de closures de 400k
/// iterações. Mede-se em release:
/// `cargo test --release -p ayize-interp --test gc_cycles -- --ignored --nocapture`.
#[test]
#[ignore]
fn pause_p99_closure_loop() {
    ayize_interp::gc::set_enabled(true);
    ayize_interp::gc::take_pauses();
    let src = program("let mut f = nil\n f = fn(x) => if x <= 0 { i } else { f(x - 1) }\n f(1)", true, 400_000);
    let t = std::time::Instant::now();
    ayize_interp::try_run(&src).expect("corre");
    let wall = t.elapsed();
    let mut p = ayize_interp::gc::take_pauses();
    p.sort_unstable();
    let q = |f: f64| p[((p.len() as f64 * f).ceil() as usize).clamp(1, p.len()) - 1] as f64 / 1e6;
    let total: u64 = p.iter().sum();
    eprintln!(
        "{{\"runs\": {}, \"p50_ms\": {:.3}, \"p99_ms\": {:.3}, \"max_ms\": {:.3}, \"gc_total_ms\": {:.1}, \"wall_ms\": {:.1}}}",
        p.len(),
        q(0.50),
        q(0.99),
        q(1.0),
        total as f64 / 1e6,
        wall.as_secs_f64() * 1e3
    );
    ayize_interp::gc::set_enabled(false);
    assert!(q(0.99) <= 10.0, "p99 da pausa acima de 10 ms");
}
