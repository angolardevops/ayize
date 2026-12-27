//! Extensões: `ayize foo a b` corre o `ayize-foo` do `PATH` com os argumentos `a b` (AEP-0068 §9).
//!
//! Só se procura no `PATH`, e só nas entradas absolutas: uma entrada relativa ou vazia é a pasta onde se está, e
//! clonar um repositório bastaria para mudar o que `ayize foo` corre.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// Corre a extensão que os argumentos do processo pedem. `None` se o primeiro não for um nome de extensão, ou se
/// não houver nenhuma com esse nome.
pub fn run(args: &[OsString]) -> Option<ExitCode> {
    let (name, rest) = args.split_first()?;
    let path = find(name)?;
    let mut cmd = Command::new(&path);
    cmd.args(rest);
    if let Ok(exe) = std::env::current_exe() {
        cmd.env("AYIZE", exe);
    }
    let e = match start(&mut cmd) {
        Ok(code) => return Some(code),
        Err(e) => e,
    };
    eprintln!("ayize: could not run `{}`: {e}", path.display());
    Some(ExitCode::FAILURE)
}

/// A extensão toma o lugar deste processo: os sinais e o código de saída são os dela.
#[cfg(unix)]
fn start(cmd: &mut Command) -> std::io::Result<ExitCode> {
    use std::os::unix::process::CommandExt;
    Err(cmd.exec())
}

#[cfg(not(unix))]
fn start(cmd: &mut Command) -> std::io::Result<ExitCode> {
    // O código pode não caber num `ExitCode`, que só leva 8 bits.
    std::process::exit(cmd.status()?.code().unwrap_or(1))
}

/// O executável `ayize-<name>`, na primeira pasta do `PATH` que o tenha.
pub fn find(name: &OsStr) -> Option<PathBuf> {
    find_in(name, &std::env::var_os("PATH")?)
}

fn find_in(name: &OsStr, path: &OsStr) -> Option<PathBuf> {
    // Sem separadores nem pontos: o nome não escolhe outra pasta (`ayize ../foo`).
    let name = name.to_str().filter(|n| n.starts_with(|c: char| c.is_ascii_alphanumeric()))?;
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return None;
    }
    let endings: &[&str] = if cfg!(windows) { &[".exe", ".cmd", ".bat"] } else { &[""] };
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| endings.iter().map(move |end| dir.join(format!("ayize-{name}{end}"))))
        .find(|p| is_executable(p))
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(p: &Path) -> bool {
    p.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn o_nome_nao_escolhe_outra_pasta() {
        let dir = std::env::temp_dir().join(format!("ayize_ext_nome_{}", std::process::id()));
        let file = dir.join(if cfg!(windows) { "ayize-foo.exe" } else { "ayize-foo" });
        std::fs::create_dir_all(dir.join("ayize-x")).unwrap();
        std::fs::write(&file, "").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let got: Vec<_> = ["foo", "x/../ayize-foo", "../foo", "foo.exe", "-foo", ""].iter().map(|n| find_in(OsStr::new(n), dir.as_os_str())).collect();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(got, [Some(file), None, None, None, None, None]);
    }
}
