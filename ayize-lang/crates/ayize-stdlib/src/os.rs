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
pub fn exec_timeout(cmd: &str, args: &[&str], timeout: f64) -> std::io::Result<ExecOutput> {
    use std::io::Read;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    if timeout <= 0.0 || timeout.is_nan() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "exec timeout must be > 0 seconds"));
    }
    let mut child = Command::new(cmd)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_handle = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(p) = out_pipe.as_mut() {
            let _ = p.read_to_string(&mut s);
        }
        s
    });
    let err_handle = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(p) = err_pipe.as_mut() {
            let _ = p.read_to_string(&mut s);
        }
        s
    });

    let deadline = Instant::now() + Duration::from_secs_f64(timeout);
    let status = loop {
        match child.try_wait()? {
            Some(st) => break st,
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = out_handle.join();
                    let _ = err_handle.join();
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!("`{cmd}` exceeded the {timeout}s timeout and was killed"),
                    ));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    };
    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();
    Ok(ExecOutput { code: status.code().unwrap_or(-1), stdout, stderr })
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
