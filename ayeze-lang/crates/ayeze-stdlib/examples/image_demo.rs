//! Computação visual: gera um gradiente, grava um PNG real e mostra a ponte
//! para tensor (entrada de uma rede de visão). Corre com:
//!   cargo run -p ayeze-stdlib --example image_demo

use ayeze_stdlib::image::Image;

fn main() {
    // ── Desenha um gradiente RGB 64×64 ──
    let n = 64;
    let mut img = Image::new(n, n);
    for y in 0..n {
        for x in 0..n {
            let r = (x * 255 / (n - 1)) as u8;
            let g = (y * 255 / (n - 1)) as u8;
            img.set(x, y, [r, g, 128]);
        }
    }

    // ── Grava um PNG real (abre em qualquer visualizador) ──
    let png = img.to_png();
    std::fs::write("gradiente.png", &png).unwrap();
    println!("PNG gravado em gradiente.png: {} bytes (assinatura {:?}…)", png.len(), &png[..4]);

    // ── Pipeline típico de visão: cinzento → redimensiona → tensor normalizado ──
    let small = img.to_grayscale().resize_nearest(8, 8);
    let t = small.to_tensor();
    println!(
        "8×8×3 → tensor de {} valores em [0,1]; primeiro píxel = {:.3}",
        t.len(),
        t[0]
    );
    println!("(é exactamente a entrada de uma CNN — image → nn → autograd)");

    // ── Round-trip PPM (prova de I/O sem perdas) ──
    let back = Image::from_ppm(&img.to_ppm()).unwrap();
    println!("PPM round-trip idêntico: {}", back == img);
}
