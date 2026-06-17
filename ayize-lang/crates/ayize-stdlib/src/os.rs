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
