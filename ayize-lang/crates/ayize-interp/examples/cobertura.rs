//! Que parte das funções de cada programa o motor de bytecode compila (LE-016, passo 4):
//! `cargo run -p ayize-interp --example cobertura -- conformance/*.az`.

use std::collections::BTreeMap;

fn main() {
    let (mut all, mut compiled) = (0, 0);
    let mut why: BTreeMap<&str, usize> = BTreeMap::new();
    for path in std::env::args().skip(1) {
        let src = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{path}: {e}");
                continue;
            }
        };
        match ayize_interp::vm::coverage(&src) {
            Ok(fns) => {
                for (_, refused) in fns {
                    all += 1;
                    match refused {
                        None => compiled += 1,
                        Some(r) => *why.entry(r).or_default() += 1,
                    }
                }
            }
            Err(e) => eprintln!("{path}: {e}"),
        }
    }
    println!("{compiled} de {all} funções compiladas");
    let mut why: Vec<_> = why.into_iter().collect();
    why.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    for (r, n) in why {
        println!("{n:5}  {r}");
    }
}
