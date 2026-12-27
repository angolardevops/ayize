//! `ayize ci`: `fmt --check`, `lint` e `test`, com `--locked` (AEP-0068 §8).
//!
//! Cada passo é um `ayize` à parte, para dar exactamente o que daria chamado à mão, e os três correm sempre:
//! quem lê a CI quer ver tudo o que está mal, e não só a primeira coisa.

use std::io::{Read, Write};
use std::process::{Command, Stdio};

/// Corre os passos na pasta actual, que já é a do membro escolhido com `-p`. `Ok(false)`: algum falhou.
pub fn run(edition: Option<&str>, offline: bool) -> Result<bool, String> {
    // Um manifesto que não se lê diz-se uma vez, e não uma por passo.
    crate::Project::open(&crate::pkg::find_project_root().ok_or("not inside a project (no Ayize.toml)")?)?;
    let exe = std::env::current_exe().map_err(|e| format!("could not find the ayize executable: {e}"))?;
    let steps: [(&str, &[&str]); 3] = [("fmt", &["--check"]), ("lint", &["--locked"]), ("test", &["--locked"])];
    let mut failed = Vec::new();
    for (name, flags) in steps {
        // O nome antes de começar: numa CI que fica presa, vê-se em que passo.
        print!("{name:<6} ");
        let _ = std::io::stdout().flush();
        let mut cmd = Command::new(&exe);
        cmd.args(edition.map(|e| format!("--edition={e}"))).arg(name).args(flags);
        if offline && name != "fmt" {
            cmd.arg("--offline");
        }
        let (ok, output) = capture(cmd).map_err(|e| format!("could not run `ayize {name}`: {e}"))?;
        println!("{}", if ok { "ok" } else { "FAILED" });
        if !ok {
            failed.push((name, output));
        }
    }
    if failed.is_empty() {
        return Ok(true);
    }
    let mut out = std::io::stdout().lock();
    for (name, output) in &failed {
        // Uma saída fechada a meio não muda o resultado dos passos.
        let _ = writeln!(out, "\n── {name} ──");
        let _ = out.write_all(output);
    }
    let _ = writeln!(out, "\nayize ci: {} of {} steps failed", failed.len(), steps.len());
    Ok(false)
}

/// Corre `cmd` com stdout e stderr no mesmo canal, para que as linhas fiquem pela ordem em que saíram.
fn capture(mut cmd: Command) -> std::io::Result<(bool, Vec<u8>)> {
    let (mut reader, writer) = std::io::pipe()?;
    let mut child = cmd.stdin(Stdio::null()).stdout(writer.try_clone()?).stderr(writer).spawn()?;
    // O `cmd` guarda o lado de escrita: enquanto existir, a leitura não chega ao fim.
    drop(cmd);
    let mut output = Vec::new();
    let read = reader.read_to_end(&mut output);
    let ok = child.wait()?.success();
    read?;
    Ok((ok, output))
}
