//! Demonstra `crypto` (CSPRNG do SO) vs `random` (xoshiro, reprodutível).
//! Corre com: cargo run -p ayeze-stdlib --example crypto_demo

use ayeze_stdlib::{crypto, random};

fn main() {
    // crypto: seguro e NÃO reprodutível — para segredos.
    println!("token (128 bits): {}", crypto::token_hex(16).unwrap());
    println!("token (outro):    {}", crypto::token_hex(16).unwrap()); // diferente
    println!("rand_below(6)+1:  {}", crypto::rand_below(6).unwrap() + 1);

    // random: reprodutível a partir da seed — para simulação/ML, NUNCA segredos.
    let mut a = random::Rng::new(42);
    let mut b = random::Rng::new(42);
    println!(
        "\nrandom seed 42 (reprodutível): {} == {} (mesma seed → mesma sequência)",
        a.next_u64(),
        b.next_u64()
    );
}
