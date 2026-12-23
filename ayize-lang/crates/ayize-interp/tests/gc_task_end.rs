//! Uma tarefa que acaba liberta os ciclos que ainda não tinham sido recolhidos.
//!
//! O registo do colector é da tarefa e morre com ela. Uma tarefa que feche menos ciclos do que o
//! limiar (1000) nunca recolhia, e perdia-os todos: era a fuga do `http.serve` com closures no
//! handler, porque cada ligação é uma tarefa que acaba ao fim de 1000 pedidos.
//!
//! Mede-se com um alocador que conta os bytes vivos do processo (como em `gc_cycles.rs`). Um só
//! `#[test]`: o contador é global, e testes em paralelo somariam ruído.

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
}

#[global_allocator]
static A: Counting = Counting;

/// Ciclos por tarefa: abaixo do limiar do colector, para que nenhuma recolha corra a meio.
const CYCLES: usize = 200;

/// Corre `tasks` tarefas, uma de cada vez, e devolve os bytes que a corrida deixou vivos.
fn leaked(body: &str, tasks: usize) -> isize {
    let src = format!(
        "import runtime\n\
         fn work(done) {{\n\
         let mut i = 0\n\
         while i < {CYCLES} {{\n {body}\n i = i + 1\n }}\n\
         done <- 1\n\
         }}\n\
         fn main() {{\n\
         let done = chan(1)\n\
         let mut t = 0\n\
         while t < {tasks} {{\n spawn work(done)\n let _r = <- done\n t = t + 1\n }}\n\
         runtime.gc()\n\
         }}\n"
    );
    let before = LIVE.load(Ordering::Relaxed);
    ayize_interp::try_run(&src).expect("o programa corre");
    LIVE.load(Ordering::Relaxed) - before
}

#[test]
fn a_finished_task_frees_the_cycles_it_left_behind() {
    ayize_interp::gc::set_enabled(true);
    for (name, body) in [
        ("let closure", "let f = fn(x) => x + i\n f(1)"),
        ("closures in a map", "let f = fn(x) => x + i\n let g = {\"a\": fn(y) => f(y)}\n let k = g[\"a\"]\n k(1)"),
        ("list self", "let xs = [i]\n xs.push(xs)"),
    ] {
        leaked(body, 50); // aquece o que é preguiçoso (thread-locals, stacks, caches)
        let few = leaked(body, 50);
        let many = leaked(body, 250);
        // 200 tarefas a mais fecham 40 000 ciclos a mais. Com a fuga eram dezenas de MB.
        let per_cycle = (many - few) as f64 / (200 * CYCLES) as f64;
        assert!(per_cycle < 1.0, "{name}: {per_cycle:.1} bytes vivos por ciclo depois de as tarefas acabarem");
    }
}
