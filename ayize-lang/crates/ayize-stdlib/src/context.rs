//! `Context` — cancelamento e deadline propagáveis (estilo `context.Context` do Go).
//! Essencial para serving concorrente: um pedido leva um contexto; se for cancelado
//! (cliente desligou) ou exceder o prazo, todo o trabalho a jusante o vê e pára.
//!
//! É clonável e partilha o estado de cancelamento (via `Arc`): cancelar uma cópia
//! cancela todas. O prazo usa o relógio monotónico do `time`.
//!
//! O `Context` não sabe nada do escalonador nem de sockets: quem espera num recurso regista
//! uma acção em [`Context::on_cancel`] (o interpretador fecha o canal de `ctx.done()`), ou
//! consulta [`Context::deadline`]/[`Context::is_done`] em fatias (as operações de I/O, ver
//! `net::with_ctx`). Assim o cancelamento chega a quem espera em vez de ser só uma flag.

use crate::time::{self, Duration, Instant};
use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Acção a correr uma vez, quando o contexto é cancelado.
type Hook = Box<dyn FnOnce() + Send>;

struct Shared {
    cancelled: AtomicBool,
    hooks: Mutex<Vec<Hook>>,
    /// O canal de `ctx.done()`, guardado aqui para que todas as chamadas (e todas as cópias)
    /// devolvam o MESMO canal, como no Go: um `select` num ciclo não cria um canal por volta.
    /// É `Any` porque o tipo do canal vive no interpretador.
    done: Mutex<Option<Arc<dyn Any + Send + Sync>>>,
    /// Pode ser cancelado por algo FORA do programa (um sinal do SO). Quem espera no
    /// `done()` de um contexto assim não está em deadlock: o sinal pode ainda chegar.
    external: AtomicBool,
}

/// Um contexto com cancelamento e prazo opcionais. Cópias partilham o estado.
#[derive(Clone)]
pub struct Context {
    shared: Arc<Shared>,
    start: Instant,
    timeout: Option<Duration>,
}

impl std::fmt::Debug for Context {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Context({})", self.err().unwrap_or("active"))
    }
}

/// Duas cópias do MESMO contexto (partilham o estado) são iguais.
impl PartialEq for Context {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }
}
impl Eq for Context {}

impl Context {
    fn new(timeout: Option<Duration>) -> Self {
        let shared = Shared { cancelled: AtomicBool::new(false), hooks: Mutex::new(Vec::new()), done: Mutex::new(None), external: AtomicBool::new(false) };
        Context { shared: Arc::new(shared), start: time::now(), timeout }
    }

    /// Contexto raiz: nunca cancelado, sem prazo.
    pub fn background() -> Self {
        Self::new(None)
    }

    /// Contexto com prazo: fica "done" quando `timeout` decorrer (ou se cancelado).
    pub fn with_timeout(timeout: Duration) -> Self {
        Self::new(Some(timeout))
    }

    /// Cancela este contexto (e todas as suas cópias) e corre, uma vez, as acções registadas.
    pub fn cancel(&self) {
        if self.shared.cancelled.swap(true, Ordering::SeqCst) {
            return; // já cancelado: as acções já correram
        }
        let hooks = std::mem::take(&mut *self.shared.hooks.lock().unwrap_or_else(|e| e.into_inner()));
        for h in hooks {
            h();
        }
    }

    /// Regista `f` para correr quando o contexto for cancelado — já, se já estiver. Não corre
    /// quando o PRAZO passa: quem precisa disso usa [`deadline`](Self::deadline).
    pub fn on_cancel(&self, f: impl FnOnce() + Send + 'static) {
        let mut hooks = self.shared.hooks.lock().unwrap_or_else(|e| e.into_inner());
        if self.shared.cancelled.load(Ordering::SeqCst) {
            drop(hooks);
            f();
        } else {
            hooks.push(Box::new(f));
        }
    }

    /// Marca o contexto como cancelável de fora do programa (ver `Shared::external`).
    pub fn mark_external(&self) {
        self.shared.external.store(true, Ordering::SeqCst);
    }

    /// `true` se algo fora do programa (um sinal) ainda o pode cancelar.
    pub fn is_external(&self) -> bool {
        self.shared.external.load(Ordering::SeqCst) && !self.cancelled()
    }

    /// O instante em que o prazo acaba (`None` sem prazo).
    pub fn deadline(&self) -> Option<std::time::Instant> {
        self.timeout.map(|t| self.start.as_std() + t.as_std())
    }

    /// O canal de `done()` já criado, ou cria-o com `make` (uma vez por contexto).
    pub fn done_slot<T: Any + Send + Sync>(&self, make: impl FnOnce() -> Arc<T>) -> Arc<T> {
        let mut slot = self.shared.done.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = slot.as_ref().and_then(|v| v.clone().downcast::<T>().ok()) {
            return v;
        }
        let v = make();
        *slot = Some(v.clone());
        v
    }

    fn cancelled(&self) -> bool {
        self.shared.cancelled.load(Ordering::SeqCst)
    }

    /// O contexto terminou? (cancelado OU prazo excedido.)
    pub fn is_done(&self) -> bool {
        self.cancelled() || self.timeout.is_some_and(|t| self.start.elapsed() >= t)
    }

    /// A razão do término, ou `None` se ainda ativo. Cancelamento tem prioridade.
    pub fn err(&self) -> Option<&'static str> {
        if self.cancelled() {
            Some("context cancelled")
        } else if self.timeout.is_some_and(|t| self.start.elapsed() >= t) {
            Some("context deadline exceeded")
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_nunca_termina() {
        let ctx = Context::background();
        assert!(!ctx.is_done() && ctx.err().is_none());
    }

    #[test]
    fn cancelar_propaga_para_as_copias() {
        let ctx = Context::background();
        let copia = ctx.clone();
        ctx.cancel(); // cancela o original
        assert!(copia.is_done()); // a cópia vê o cancelamento (Arc partilhado)
        assert_eq!(copia.err(), Some("context cancelled"));
    }

    #[test]
    fn prazo_zero_termina_logo() {
        let ctx = Context::with_timeout(Duration::from_millis(0));
        assert!(ctx.is_done());
        assert_eq!(ctx.err(), Some("context deadline exceeded"));
    }

    #[test]
    fn prazo_futuro_ainda_ativo() {
        let ctx = Context::with_timeout(Duration::from_secs(3600));
        assert!(!ctx.is_done() && ctx.err().is_none());
    }

    #[test]
    fn on_cancel_corre_uma_vez_e_ja_se_cancelado() {
        use std::sync::atomic::AtomicUsize;
        let n = Arc::new(AtomicUsize::new(0));
        let ctx = Context::background();
        let (a, b) = (n.clone(), n.clone());
        ctx.clone().on_cancel(move || {
            a.fetch_add(1, Ordering::SeqCst);
        });
        ctx.cancel();
        ctx.cancel(); // segunda vez: nada
        assert_eq!(n.load(Ordering::SeqCst), 1);
        ctx.on_cancel(move || {
            b.fetch_add(10, Ordering::SeqCst);
        }); // já cancelado: corre já
        assert_eq!(n.load(Ordering::SeqCst), 11);
    }

    #[test]
    fn done_slot_e_partilhado_pelas_copias() {
        let ctx = Context::background();
        let a = ctx.done_slot(|| Arc::new(7u32));
        let b = ctx.clone().done_slot(|| Arc::new(8u32));
        assert!(Arc::ptr_eq(&a, &b) && *b == 7);
        assert_eq!(ctx, ctx.clone());
        assert_ne!(ctx, Context::background());
    }

    #[test]
    fn deadline_e_o_inicio_mais_o_prazo() {
        assert!(Context::background().deadline().is_none());
        let c = Context::with_timeout(Duration::from_secs(5));
        assert!(c.deadline().unwrap() > std::time::Instant::now());
    }

    #[test]
    fn cancelamento_tem_prioridade_sobre_prazo() {
        let ctx = Context::with_timeout(Duration::from_secs(3600));
        ctx.cancel();
        assert_eq!(ctx.err(), Some("context cancelled"));
    }
}
