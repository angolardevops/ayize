//! Sistema operativo: ambiente, argumentos, diretório de trabalho e subprocessos.
//!
//! É a base de qualquer ferramenta de DevOps/CLI. `env` devolve `Option` (o `?string`
//! da Ayize): uma variável pode não existir — e o tipo di-lo. `exec` corre um
//! subprocesso e captura `code`/`stdout`/`stderr` (estilo `os/exec` do Go).

use std::process::Command;

/// O valor de uma variável de ambiente, ou `None` se não estiver definida.
pub fn env(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

/// Define (ou sobrepõe) uma variável de ambiente no processo atual.
pub fn set_env(key: &str, val: &str) {
    // Justificação: alterar o ambiente afeta todo o processo; o chamador é
    // responsável por o fazer antes de criar threads que o leiam.
    unsafe { std::env::set_var(key, val) };
}

/// Todas as variáveis de ambiente como pares `(chave, valor)`.
pub fn vars() -> Vec<(String, String)> {
    std::env::vars().collect()
}

/// Os argumentos da linha de comando (inclui o nome do programa em `[0]`).
pub fn args() -> Vec<String> {
    std::env::args().collect()
}

/// O diretório de trabalho atual.
pub fn cwd() -> std::io::Result<String> {
    Ok(std::env::current_dir()?.to_string_lossy().into_owned())
}

/// O resultado de correr um subprocesso.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecOutput {
    /// Código de saída (0 = sucesso). `-1` se o processo foi terminado por sinal.
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl ExecOutput {
    /// Sucesso = código de saída 0.
    pub fn ok(&self) -> bool {
        self.code == 0
    }
}

/// Corre `cmd` com `args`, espera, e captura `code`/`stdout`/`stderr`.
/// Devolve `Err` apenas se o comando não pôde sequer ser lançado (ex.: não existe).
pub fn exec(cmd: &str, args: &[&str]) -> std::io::Result<ExecOutput> {
    ayize_target::need(ayize_target::Feature::Processes)?;
    let out = Command::new(cmd).args(args).output()?;
    Ok(ExecOutput {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

/// Como `exec`, mas mata o processo se não terminar em `timeout` segundos e
/// devolve um erro `TimedOut` explícito (nunca corre indefinidamente em silêncio).
/// O stdout/stderr são drenados por threads dedicadas para evitar bloqueio por
/// enchimento dos *pipes* enquanto se espera.
///
/// O prazo cobre TAMBÉM a drenagem dos pipes: um processo em segundo plano lançado pelo
/// comando (`sh -c "daemon &"`) herda o stdout e mantinha-o aberto — `exec(..., 0.5)`
/// demorava o tempo de vida desse neto (auditoria 2026-12). Agora, esgotado o prazo, devolve
/// `TimedOut` e as threads de leitura são abandonadas (terminam quando o neto fechar o pipe;
/// o neto não é morto — tal como no Go sem `Setpgid`).
pub fn exec_timeout(cmd: &str, args: &[&str], timeout: f64) -> std::io::Result<ExecOutput> {
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    if !timeout.is_finite() || timeout <= 0.0 || timeout > 1.0e9 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "exec timeout must be a finite number of seconds > 0",
        ));
    }
    ayize_target::need(ayize_target::Feature::Processes)?;
    let deadline = Instant::now() + Duration::from_secs_f64(timeout);
    let mut child = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let (tx_out, rx_out) = mpsc::channel();
    let (tx_err, rx_err) = mpsc::channel();
    spawn_drain(child.stdout.take(), tx_out);
    spawn_drain(child.stderr.take(), tx_err);

    let timed_out = |what: &str| {
        std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("`{cmd}` exceeded the {timeout}s timeout {what}"),
        )
    };
    let status = loop {
        match child.try_wait()? {
            Some(st) => break st,
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(timed_out("and was killed"));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    };
    let left = || deadline.saturating_duration_since(Instant::now());
    let stdout = rx_out
        .recv_timeout(left())
        .map_err(|_| timed_out("(its output stayed open: a background process kept it)"))?;
    let stderr = rx_err
        .recv_timeout(left())
        .map_err(|_| timed_out("(its output stayed open: a background process kept it)"))?;
    Ok(ExecOutput { code: status.code().unwrap_or(-1), stdout, stderr })
}

/// Drena um pipe numa thread e envia o texto (bytes inválidos → U+FFFD, nunca descartados:
/// o `read_to_string` anterior perdia TODO o output se não fosse UTF-8).
fn spawn_drain<R: std::io::Read + Send + 'static>(pipe: Option<R>, tx: std::sync::mpsc::Sender<String>) {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut buf);
        }
        let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_round_trip_e_ausente_e_none() {
        set_env("AYIZE_OS_TEST", "42");
        assert_eq!(env("AYIZE_OS_TEST").as_deref(), Some("42"));
        // uma variável que de certeza não existe → None (o `?string` vazio).
        assert_eq!(env("AYIZE_VAR_QUE_NAO_EXISTE_123"), None);
    }

    #[test]
    fn args_tem_pelo_menos_o_programa() {
        assert!(!args().is_empty());
    }

    #[test]
    fn cwd_existe() {
        assert!(!cwd().unwrap().is_empty());
    }

    #[test]
    fn exec_timeout_mata_processo_lento() {
        // `sleep 5` com timeout de 0.3s tem de devolver TimedOut (não correr 5s).
        let t0 = std::time::Instant::now();
        let r = exec_timeout("sleep", &["5"], 0.3);
        let elapsed = t0.elapsed();
        assert!(r.is_err());
        assert_eq!(r.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
        assert!(elapsed.as_secs_f64() < 2.0, "devia matar perto dos 0.3s, demorou {elapsed:?}");
    }

    #[test]
    fn exec_timeout_cobre_neto_que_segura_o_pipe() {
        // regressão (auditoria 2026-12): com timeout 0.5s demorava 6s (o `sleep &` herdava o pipe).
        let t0 = std::time::Instant::now();
        let r = exec_timeout("sh", &["-c", "sleep 6 & echo inicio"], 0.5);
        assert!(t0.elapsed().as_secs_f64() < 2.0, "demorou {:?}", t0.elapsed());
        assert_eq!(r.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    }

    #[test]
    fn exec_timeout_preserva_output_nao_utf8() {
        let out = exec_timeout("printf", &["a\\377b"], 5.0).unwrap();
        assert_eq!(out.stdout, "a\u{FFFD}b");
    }

    #[test]
    fn exec_timeout_recusa_valores_invalidos() {
        for t in [0.0, -1.0, f64::NAN, f64::INFINITY, 1.0e30] {
            assert!(exec_timeout("true", &[], t).is_err(), "{t}");
        }
    }

    #[test]
    fn exec_timeout_deixa_terminar_a_tempo() {
        let out = exec_timeout("echo", &["ok"], 5.0).unwrap();
        assert_eq!(out.code, 0);
        assert_eq!(out.stdout.trim(), "ok");
    }

    #[test]
    fn exec_captura_stdout_e_codigo() {
        let out = exec("echo", &["ayize"]).unwrap();
        assert!(out.ok());
        assert_eq!(out.code, 0);
        assert_eq!(out.stdout.trim(), "ayize");
    }

    #[test]
    fn exec_reporta_codigo_de_falha() {
        // `false` sai sempre com código 1.
        let out = exec("false", &[]).unwrap();
        assert!(!out.ok());
        assert_eq!(out.code, 1);
    }

    #[test]
    fn exec_comando_inexistente_e_erro() {
        assert!(exec("comando_que_nao_existe_de_certeza_xyz", &[]).is_err());
    }
}
