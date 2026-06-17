//! Demonstra o módulo `time`: durações, cronómetro e hora UNIX (saída real).
//! Corre com: cargo run -p ayize-stdlib --example time_demo

use ayize_stdlib::time;

fn main() {
    // durações e conversões
    let d = time::Duration::from_millis(1500);
    println!("1500ms = {} s ({} us)", d.secs_f64(), d.micros());

    // cronómetro à volta de trabalho real
    let sw = time::Stopwatch::start();
    let mut acc: u64 = 0;
    for i in 0..5_000_000u64 {
        acc = acc.wrapping_add(i);
    }
    let dt = sw.elapsed();
    println!("somar 5M ints (acc={acc}) demorou {} us", dt.micros());

    println!("agora (unix) = {}", time::unix_secs());
}
