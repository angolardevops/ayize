//! `Context` — cancelamento e deadline propagáveis (estilo `context.Context` do Go).
//! Essencial para serving concorrente: um pedido leva um contexto; se for cancelado
//! (cliente desligou) ou exceder o prazo, todo o trabalho a jusante o vê e pára.
//!
//! É clonável e partilha o estado de cancelamento (via `Arc`): cancelar uma cópia
//! cancela todas. O prazo usa o relógio monotónico do `time`.

use crate::time::{self, Duration, Instant};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Um contexto com cancelamento e prazo opcionais. Cópias partilham o estado.
#[derive(Clone)]
pub struct Context {
    cancelled: Arc<AtomicBool>,
    start: Instant,
    timeout: Option<Duration>,
}

impl Context {
    /// Contexto raiz: nunca cancelado, sem prazo.
    pub fn background() -> Self {
        Context { cancelled: Arc::new(AtomicBool::new(false)), start: time::now(), timeout: None }
    }

    /// Contexto com prazo: fica "done" quando `timeout` decorrer (ou se cancelado).
    pub fn with_timeout(timeout: Duration) -> Self {
        Context { cancelled: Arc::new(AtomicBool::new(false)), start: time::now(), timeout: Some(timeout) }
    }

    /// Cancela este contexto (e todas as suas cópias).
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    /// O contexto terminou? (cancelado OU prazo excedido.)
    pub fn is_done(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
            || self.timeout.is_some_and(|t| self.start.elapsed() >= t)
    }

    /// A razão do término, ou `None` se ainda ativo. Cancelamento tem prioridade.
    pub fn err(&self) -> Option<&'static str> {
        if self.cancelled.load(Ordering::SeqCst) {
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
    fn cancelamento_tem_prioridade_sobre_prazo() {
        let ctx = Context::with_timeout(Duration::from_secs(3600));
        ctx.cancel();
        assert_eq!(ctx.err(), Some("context cancelled"));
    }
}
