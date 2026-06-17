//! Mini-GPT: embedding → atenção CAUSAL → head → cross-entropy, treinado a prever
//! o próximo token de uma sequência. Prova o coração de um LM autoregressivo.
//! Corre com: cargo run -p ayize-stdlib --example gpt_demo

use ayize_stdlib::autograd as ag;
use ayize_stdlib::linalg::{self, Tensor};
use ayize_stdlib::model::{causal_attention, Embedding, Linear};
use ayize_stdlib::optim::Adam;
use ayize_stdlib::random::Rng;

fn main() {
    // sequência "abcabc" → ids; o modelo aprende a prever o token seguinte.
    let seq = [0usize, 1, 2, 0, 1, 2];
    let inputs = &seq[..seq.len() - 1]; // [a,b,c,a,b]
    let targets: Vec<usize> = seq[1..].to_vec(); // [b,c,a,b,c]
    let (vocab, d) = (3usize, 16usize);

    let mut rng = Rng::new(1);
    let emb = Embedding::new(vocab, d, &mut rng);
    let head = Linear::new(d, vocab, &mut rng);
    let mut params = emb.params();
    params.extend(head.params());
    let mut opt = Adam::new(params, 0.05);

    println!("mini-GPT (embedding → atenção causal → head):");
    for step in 0..=400 {
        opt.zero_grad();
        let e = emb.forward(inputs); // [5, d]
        let a = causal_attention(&e, &e, &e); // só vê o passado
        let logits = head.forward(&a); // [5, vocab]
        let loss = ag::cross_entropy(&logits, &targets);
        if step % 100 == 0 {
            println!("  step {step:>3}: loss = {:.5}", loss.value().data[0]);
        }
        ag::backward(&loss);
        opt.step();
    }

    // predições autoregressivas
    let e = emb.forward(inputs);
    let logits = head.forward(&causal_attention(&e, &e, &e)).value();
    let preds: Vec<usize> = (0..inputs.len())
        .map(|i| linalg::argmax(&Tensor::vector(logits.data[i * vocab..(i + 1) * vocab].to_vec())))
        .collect();
    println!("entrada  = {inputs:?}");
    println!("predição = {preds:?}  alvo = {targets:?}");
    assert_eq!(preds, targets, "o mini-GPT devia ter memorizado a sequência");
    println!("✓ o mini-GPT aprendeu a prever o próximo token");
}
