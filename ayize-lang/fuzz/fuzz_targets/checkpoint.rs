//! Checkpoints (safetensors → tensores; e os conversores HF Llama/GPT-2, que
//! transpõem/cortam com shapes vindos do ficheiro).
#![no_main]
use ayize_stdlib::checkpoint;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // O 1.º byte escolhe a geometria de cabeças do Llama (o resto é o ficheiro).
    let Some((&g, bytes)) = data.split_first() else { return };
    let _ = checkpoint::load_state(bytes);
    let _ = checkpoint::load_gpt2_hf(bytes);
    let n_heads = 1 + (g & 0x7) as usize;
    let n_kv = 1 + ((g >> 3) & 0x3) as usize;
    let head_dim = 1 + (g >> 5) as usize;
    let _ = checkpoint::load_llama_hf(bytes, n_heads, n_kv, head_dim);
});
