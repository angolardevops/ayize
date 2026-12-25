//! Sinais do SO (`SIGINT`, `SIGTERM`, `SIGHUP`) entregues como eventos normais.
//!
//! PORQUÊ: um servidor precisa de parar com limpeza (deixar acabar os pedidos a meio) quando
//! recebe Ctrl-C ou o `SIGTERM` de um orquestrador. Um handler de sinal só pode fazer coisas
//! async-signal-safe, por isso o handler daqui faz UMA coisa: escreve o número do sinal num
//! pipe (o "self-pipe trick"). Uma thread lê o pipe e chama os subscritores com o lock e as
//! alocações que quiserem.
//!
//! Sem subscritores vivos, um sinal faz o que faria sem nós: a thread repõe o comportamento
//! por omissão e volta a levantar o sinal (Ctrl-C mata o processo). Assim, um
//! `context.with_signal("INT")` já cancelado deixa o segundo Ctrl-C matar o programa, como se
//! espera de um servidor que ficou preso a drenar.
//!
//! Em Windows não há sinais, mas a consola avisa dos mesmos momentos: `INT` é o Ctrl-C (e o Ctrl-Break),
//! `TERM` é o fecho da janela da consola (e, num serviço, o do sistema). `HUP` não tem equivalente e é recusado.
//!
//! Em Unix (Linux, macOS), sem crates: as poucas funções C (`signal`, `pipe`, `write`, `read`,
//! `raise`) têm a mesma assinatura e os três sinais o mesmo número nas duas plataformas.

use std::sync::{Mutex, OnceLock};

/// Os sinais que se podem pedir, pelo nome que a Ayize usa (sem o prefixo `SIG`).
pub const NAMES: &[&str] = &["INT", "TERM", "HUP"];

/// O número de um sinal pelo nome (`"INT"`, `"SIGINT"`, `"int"`…), ou `Err` com os válidos.
pub fn number(name: &str) -> Result<i32, String> {
    let n = name.trim().to_ascii_uppercase();
    let n = n.strip_prefix("SIG").unwrap_or(&n);
    match n {
        "INT" => Ok(2),
        "TERM" => Ok(15),
        "HUP" => Ok(1),
        _ => Err(format!("unknown signal `{name}` (supported: {})", NAMES.join(", "))),
    }
}

/// O nome (sem `SIG`) de um número de [`number`].
pub fn name(num: i32) -> &'static str {
    match num {
        2 => "INT",
        15 => "TERM",
        1 => "HUP",
        _ => "?",
    }
}

/// Um subscritor: recebe o número do sinal e diz se o tratou. `Keep` fica para o próximo,
/// `Done` sai depois deste (um contexto só se cancela uma vez), `Gone` sai sem o ter tratado
/// (o seu dono já não existe).
pub enum Handled {
    Keep,
    Done,
    Gone,
}

type Sub = Box<dyn FnMut(i32) -> Handled + Send>;

struct Subscriber {
    mask: u32,
    f: Sub,
}

struct Registry {
    subs: Vec<Subscriber>,
    /// Sinais com o nosso handler instalado (bit = número do sinal).
    installed: u32,
}

fn registry() -> &'static Mutex<Registry> {
    static R: OnceLock<Mutex<Registry>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(Registry { subs: Vec::new(), installed: 0 }))
}

fn lock() -> std::sync::MutexGuard<'static, Registry> {
    registry().lock().unwrap_or_else(|e| e.into_inner())
}

/// A máscara (bit por número) de uma lista de nomes. `Err` se a lista está vazia ou tem um
/// nome desconhecido.
pub fn mask_of(names: &[String]) -> Result<u32, String> {
    if names.is_empty() {
        return Err(format!("name at least one signal ({})", NAMES.join(", ")));
    }
    let mut m = 0u32;
    for n in names {
        m |= 1 << number(n)?;
    }
    Ok(m)
}

/// Regista `f` para os sinais de `mask` e instala o handler deles (uma vez por sinal).
/// `Err` se a plataforma não tem sinais ou o SO recusar.
pub fn subscribe(mask: u32, f: impl FnMut(i32) -> Handled + Send + 'static) -> Result<(), String> {
    imp::start()?;
    let mut g = lock();
    for sig in 0..32 {
        if mask & (1 << sig) != 0 && g.installed & (1 << sig) == 0 {
            imp::install(sig)?;
            g.installed |= 1 << sig;
        }
    }
    g.subs.push(Subscriber { mask, f: Box::new(f) });
    Ok(())
}

/// Entrega `sig` aos subscritores (corre na thread dos sinais). Devolve se alguém o tratou.
fn dispatch(sig: i32) -> bool {
    let mut g = lock();
    let mut handled = false;
    g.subs.retain_mut(|s| {
        if s.mask & (1 << sig) == 0 {
            return true;
        }
        match (s.f)(sig) {
            Handled::Keep => {
                handled = true;
                true
            }
            Handled::Done => {
                handled = true;
                false
            }
            Handled::Gone => false,
        }
    });
    if !handled {
        // Ninguém quer este sinal: o comportamento por omissão volta (e acontece já).
        g.installed &= !(1 << sig);
        drop(g);
        imp::default_and_raise(sig);
    }
    handled
}

#[cfg(unix)]
mod imp {
    use std::io::Read;
    use std::os::fd::FromRawFd;
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::sync::OnceLock;

    extern "C" {
        fn signal(sig: i32, handler: usize) -> usize;
        fn pipe(fds: *mut i32) -> i32;
        fn write(fd: i32, buf: *const u8, n: usize) -> isize;
        fn raise(sig: i32) -> i32;
    }
    const SIG_DFL: usize = 0;
    const SIG_ERR: usize = usize::MAX;

    /// O lado de escrita do pipe (-1 antes de [`start`]). Atómico: o handler lê-o sem lock.
    static WRITE_FD: AtomicI32 = AtomicI32::new(-1);
    static STARTED: OnceLock<Result<(), String>> = OnceLock::new();

    /// O handler: só `write` (async-signal-safe). Um pipe cheio perde o byte — um sinal
    /// repetido em rajada é um só evento, como no Go.
    extern "C" fn on_signal(sig: i32) {
        let fd = WRITE_FD.load(Ordering::Relaxed);
        if fd >= 0 {
            let b = sig as u8;
            // SAFETY: `write` é async-signal-safe; `b` vive na pilha durante a chamada.
            unsafe {
                write(fd, &b, 1);
            }
        }
    }

    /// Cria o pipe e a thread que o lê (uma vez por processo).
    pub fn start() -> Result<(), String> {
        STARTED
            .get_or_init(|| {
                let mut fds = [0i32; 2];
                // SAFETY: `fds` tem espaço para os dois descritores que `pipe` escreve.
                if unsafe { pipe(fds.as_mut_ptr()) } != 0 {
                    return Err(format!("cannot create the signal pipe: {}", std::io::Error::last_os_error()));
                }
                // SAFETY: `fds[0]` acabou de ser criado por `pipe` e passa a ser só deste `File`.
                let mut rd = unsafe { std::fs::File::from_raw_fd(fds[0]) };
                WRITE_FD.store(fds[1], Ordering::SeqCst);
                std::thread::Builder::new()
                    .name("ayize-signals".into())
                    .spawn(move || {
                        let mut b = [0u8; 1];
                        loop {
                            match rd.read(&mut b) {
                                Ok(1) => {
                                    super::dispatch(i32::from(b[0]));
                                }
                                Ok(_) => return,
                                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                                Err(_) => return,
                            }
                        }
                    })
                    .map(|_| ())
                    .map_err(|e| format!("cannot start the signal thread: {e}"))
            })
            .clone()
    }

    pub fn install(sig: i32) -> Result<(), String> {
        // SAFETY: `on_signal` só chama `write`; em Linux (glibc) e macOS `signal` tem a
        // semântica BSD (o handler fica, e as chamadas interrompidas recomeçam).
        if unsafe { signal(sig, on_signal as extern "C" fn(i32) as usize) } == SIG_ERR {
            return Err(format!("cannot handle SIG{}: {}", super::name(sig), std::io::Error::last_os_error()));
        }
        Ok(())
    }

    pub fn default_and_raise(sig: i32) {
        // SAFETY: repor SIG_DFL e levantar o sinal é o que o processo faria sem nós.
        unsafe {
            signal(sig, SIG_DFL);
            raise(sig);
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::sync::OnceLock;

    #[link(name = "kernel32")]
    extern "system" {
        fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
    }

    /// Corre numa thread que o Windows cria para o evento, por isso pode chamar o `dispatch` directamente.
    /// Devolver 0 passa o evento ao comportamento por omissão, que termina o processo.
    unsafe extern "system" fn on_event(event: u32) -> i32 {
        let sig = match event {
            0 | 1 => 2,      // CTRL_C, CTRL_BREAK
            2 | 6 => 15,     // CTRL_CLOSE, CTRL_SHUTDOWN
            // CTRL_LOGOFF só chega a serviços, e pode ser a saída de outro utilizador.
            _ => return 0,
        };
        if !super::dispatch(sig) {
            return 0;
        }
        if sig == 15 {
            // O Windows termina o processo assim que o handler devolve (e de qualquer forma ao fim de uns
            // segundos): esperar aqui dá ao programa esse tempo para acabar com limpeza.
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
        1
    }

    pub fn start() -> Result<(), String> {
        static STARTED: OnceLock<Result<(), String>> = OnceLock::new();
        STARTED
            .get_or_init(|| {
                // SAFETY: `on_event` tem a assinatura pedida e vive enquanto o processo viver.
                if unsafe { SetConsoleCtrlHandler(Some(on_event), 1) } == 0 {
                    return Err(format!("cannot handle console events: {}", std::io::Error::last_os_error()));
                }
                Ok(())
            })
            .clone()
    }

    pub fn install(sig: i32) -> Result<(), String> {
        if sig == 1 {
            return Err("SIGHUP does not exist on Windows (use INT or TERM)".into());
        }
        Ok(())
    }

    /// Nada a fazer: o `on_event` devolve 0, e o Windows termina o processo.
    pub fn default_and_raise(_sig: i32) {}
}

#[cfg(not(any(unix, windows)))]
mod imp {
    pub fn start() -> Result<(), String> {
        ayize_target::host_supports(ayize_target::Feature::Signals)
            .and_then(|()| Err("signals are not supported on this platform".into()))
    }
    pub fn install(_sig: i32) -> Result<(), String> {
        start()
    }
    pub fn default_and_raise(_sig: i32) {}
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn nomes_e_numeros() {
        assert_eq!(number("INT"), Ok(2));
        assert_eq!(number("sigterm"), Ok(15));
        assert_eq!(number(" Hup "), Ok(1));
        assert!(number("KILL").unwrap_err().contains("supported: INT, TERM, HUP"));
        assert!(mask_of(&[]).is_err());
        assert_eq!(mask_of(&["INT".into(), "TERM".into()]), Ok((1 << 2) | (1 << 15)));
    }

    /// Um SIGHUP levantado no próprio processo chega ao subscritor pela thread dos sinais.
    /// (HUP e não INT: um Ctrl-C a meio dos testes não deve ser engolido por este teste.)
    #[test]
    fn sinal_chega_ao_subscritor() {
        let (tx, rx) = mpsc::channel();
        subscribe(1 << 1, move |s| {
            let _ = tx.send(s);
            Handled::Done
        })
        .unwrap();
        // um segundo subscritor que fica: o HUP seguinte (de outro teste) não mata o processo
        subscribe(1 << 1, |_| Handled::Keep).unwrap();
        extern "C" {
            fn raise(sig: i32) -> i32;
        }
        // SAFETY: o handler do SIGHUP está instalado (acima): o sinal não termina o processo.
        unsafe {
            raise(1);
        }
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(1));
    }
}
