//! O módulo [`green`](crate::green) nos alvos sem tarefas (WebAssembly): não há threads, e um módulo não
//! consegue trocar de stack, que é o que uma corrotina precisa.
//!
//! O escalonador é o mesmo; `main` corre directamente (`Backend::Threads`), e o `Scheduler::spawn` recusa
//! antes de chegar aqui: não há nenhuma corrotina, e `parked` está sempre vazio.

use crate::sched::{Ctx, Sched, Scheduler};
use std::collections::HashMap;
use std::sync::{Arc, Condvar};

pub(crate) struct SendCoroutine;
pub(crate) struct TaskStack;

pub(crate) type Parked = HashMap<usize, SendCoroutine>;

#[derive(Default)]
pub(crate) struct GreenPool {
    pub(crate) parked: Parked,
    pub(crate) waking: usize,
    pub(crate) main_cv: Arc<Condvar>,
}

impl GreenPool {
    pub(crate) fn pooled_stack(&mut self) -> Option<TaskStack> {
        None
    }
}

pub(crate) fn new_stack() -> std::io::Result<TaskStack> {
    Err(std::io::ErrorKind::Unsupported.into())
}

pub(crate) fn stack_refused_msg(e: &std::io::Error) -> String {
    e.to_string()
}

pub(crate) fn new_task(_: TaskStack, _: Arc<Scheduler>, _: usize, _: Box<dyn FnOnce(Ctx) + Send>) -> SendCoroutine {
    SendCoroutine
}

/// Só uma corrotina se suspende, e não há nenhuma.
pub(crate) fn suspend(_yielder: usize) {}

pub(crate) fn ensure_driver(_: &Arc<Scheduler>, _: &mut Sched) {}

pub(crate) fn run_main<F, R>(_: &Arc<Scheduler>, _: F) -> Result<R, String>
where
    F: FnOnce(Ctx) -> R,
{
    crate::sched::no_tasks()?;
    Err("green tasks are not available".into())
}

pub(crate) fn reap(_: Parked) {}
