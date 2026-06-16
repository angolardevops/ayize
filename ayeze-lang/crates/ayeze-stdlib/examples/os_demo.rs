//! Demonstra o módulo `os`: ambiente, cwd e subprocessos (saída real).
//! Corre com: cargo run -p ayeze-stdlib --example os_demo

use ayeze_stdlib::os;

fn main() {
    os::set_env("AYEZE_DEMO", "ligado");
    println!("AYEZE_DEMO = {:?}", os::env("AYEZE_DEMO"));
    println!("cwd        = {}", os::cwd().unwrap());
    println!("args[0]    = {}", os::args().first().cloned().unwrap_or_default());

    // subprocesso: captura code/stdout/stderr
    let out = os::exec("echo", &["olá", "do", "subprocesso"]).unwrap();
    println!("\nexec echo -> code={}, ok={}", out.code, out.ok());
    println!("stdout: {}", out.stdout.trim());

    let fail = os::exec("false", &[]).unwrap();
    println!("exec false -> code={}, ok={}", fail.code, fail.ok());
}
