//! O perfil por amostragem de `ayize run --profile` (AEP-0033 F1).
//!
//! **Como mede.** Uma thread faz de relógio: só avança o contador `TICKS`, `hz` vezes por
//! segundo. Quem amostra é a própria tarefa. Antes de cada mudança da sua pilha (um statement novo, a
//! entrada e a saída de uma função), compara `TICKS` com o último valor que viu e, se andou, atribui a
//! diferença à pilha que esteve activa até ali. A pilha é constante entre duas dessas mudanças, por
//! isso a atribuição é exacta, mesmo quando uma chamada nativa longa engole vários tiques.
//!
//! PORQUÊ assim, e não um sinal ou uma thread que lê a pilha de outra: não há corridas nem `unsafe`,
//! funciona no Windows, e com o perfil desligado custa uma comparação por statement.
//!
//! **O que conta.** O tempo em que a tarefa corre. O tempo parado (canal, `sleep`, I/O, à espera do
//! token) salta-se: [`flush`] fecha a conta antes de a tarefa largar o token e [`resume`] recomeça-a
//! quando volta. Uma computação nativa pesada, que corre fora do token (`conc::heavy`), conta.

use crate::task_ctx::{self, Frame, TaskCtx};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Os tiques decorridos desde o início do perfil (sempre 0 sem perfil).
static TICKS: AtomicU64 = AtomicU64::new(0);

/// "Esta tarefa ainda não olhou para o relógio": o primeiro olhar não conta nada.
pub(crate) const UNSEEN: u64 = u64::MAX;

/// As frames de cada ponta que se guardam de uma pilha mais funda que o dobro disto. Sem um limite,
/// uma recursão com 10 000 níveis dava uma linha de dezenas de KB por amostra, e todas distintas.
const DEEP_END: usize = 100;

/// O formato do ficheiro do perfil.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    /// *Folded stacks*: uma linha por pilha (`flamegraph.pl`, `inferno`, speedscope).
    Folded,
    /// O protobuf do `go tool pprof`.
    Pprof,
}

struct Session {
    out: std::fs::File,
    path: PathBuf,
    hz: u32,
    format: Format,
    /// Pilha em *folded stacks* → tiques. `BTreeMap`: a saída sai ordenada.
    stacks: BTreeMap<String, u64>,
}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);

fn session() -> std::sync::MutexGuard<'static, Option<Session>> {
    SESSION.lock().unwrap_or_else(|p| p.into_inner())
}

/// Liga o perfil, `hz` amostras por segundo. Cria já o ficheiro, para um caminho impossível falhar
/// antes de o programa correr e não depois.
pub fn start(path: &Path, hz: u32, format: Format) -> io::Result<()> {
    let hz = hz.max(1);
    let out = std::fs::File::create(path)?;
    let t0 = Instant::now();
    std::thread::Builder::new().name("ayize-profile".into()).spawn(move || loop {
        std::thread::sleep(Duration::from_secs(1) / hz);
        // Pelo tempo decorrido e não pelo número de voltas: um `sleep` que se atrasa não perde tiques.
        TICKS.store((t0.elapsed().as_secs_f64() * f64::from(hz)) as u64, Ordering::Relaxed);
    })?;
    *session() = Some(Session { out, path: path.to_path_buf(), hz, format, stacks: BTreeMap::new() });
    Ok(())
}

/// O que [`finish`] escreveu.
pub struct Summary {
    pub path: PathBuf,
    pub samples: u64,
    pub hz: u32,
}

/// Fecha o perfil e escreve o ficheiro: uma linha `main;processa;parse 1234` por pilha. `None` se não
/// há perfil ligado, ou se já foi escrito.
pub fn finish() -> Option<io::Result<Summary>> {
    flush();
    let s = session().take()?;
    let bytes = match s.format {
        Format::Folded => s.stacks.iter().map(|(stack, n)| format!("{stack} {n}\n")).collect::<String>().into_bytes(),
        Format::Pprof => crate::pprof::encode(&s.stacks, s.hz),
    };
    let samples = s.stacks.values().sum();
    let Session { mut out, path, hz, .. } = s;
    Some(out.write_all(&bytes).map(|()| Summary { path, samples, hz }))
}

/// Atribui à pilha actual os tiques desde a última vez que a tarefa olhou. Chama-se ANTES de a pilha
/// mudar.
#[inline]
pub(crate) fn tick(t: &TaskCtx) {
    let now = TICKS.load(Ordering::Relaxed);
    if now != t.profile_seen.get() {
        sample(t, now);
    }
}

#[cold]
#[inline(never)]
fn sample(t: &TaskCtx, now: u64) {
    let seen = t.profile_seen.replace(now);
    if seen == UNSEEN || now <= seen {
        return;
    }
    let stack = folded(&t.frames.borrow());
    if let Some(s) = session().as_mut() {
        *s.stacks.entry(stack).or_insert(0) += now - seen;
    }
}

/// [`tick`] para quem não tem o `TaskCtx` à mão: antes de a tarefa largar o token.
pub(crate) fn flush() {
    task_ctx::with(tick);
}

/// A tarefa (re)começa a correr: o que passou enquanto esteve parada não é dela.
pub(crate) fn resume() {
    task_ctx::with(|t| t.profile_seen.set(TICKS.load(Ordering::Relaxed)));
}

/// A pilha no formato *folded*: os nomes das funções, da raiz para a folha, separados por `;`.
///
/// A raiz é a função da tarefa (`main`, ou a do `spawn`), sem o número da tarefa: um servidor com 10 000
/// ligações quer ver um handler, e não 10 000 pilhas iguais.
fn folded(frames: &[Frame]) -> String {
    let name = |f: &Frame| if f.0.is_empty() { "<lambda>".to_string() } else { f.0.to_string() };
    let names: Vec<String> = match frames.len() {
        // Antes da primeira função: construir o ambiente e carregar os módulos.
        0 => vec!["<startup>".into()],
        n if n > 2 * DEEP_END => frames[..DEEP_END]
            .iter()
            .map(name)
            .chain(["...".to_string()])
            .chain(frames[n - DEEP_END..].iter().map(name))
            .collect(),
        _ => frames.iter().map(name).collect(),
    };
    names.join(";")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(n: usize) -> Vec<Frame> {
        (0..n).map(|i| (std::rc::Rc::from(format!("f{i}")), 1, 0..0)).collect()
    }

    #[test]
    fn pilha_em_folded_stacks() {
        assert_eq!(folded(&[]), "<startup>");
        assert_eq!(folded(&[("main".into(), 3, 0..0), ("".into(), 4, 0..0)]), "main;<lambda>");
        assert_eq!(folded(&frames(200)).split(';').count(), 200);
        let deep = folded(&frames(10_000));
        assert_eq!(deep.split(';').count(), 201);
        assert!(deep.starts_with("f0;f1;") && deep.contains(";f99;...;f9900;") && deep.ends_with(";f9999"));
    }
}
