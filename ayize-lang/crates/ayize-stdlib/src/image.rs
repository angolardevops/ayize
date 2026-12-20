//! Imagens RGB — computação visual (visão, multimodal, datasets de imagem para
//! LLMs). Sem dependências externas: escreve **PNG real e válido** (qualquer
//! visualizador abre) via blocos DEFLATE *stored* + CRC-32 + Adler-32, faz I/O
//! PPM (P6) para round-trip, e converte para tensor normalizado (`to_tensor`) —
//! a ponte para `nn`/`autograd`, base de modelos multimodais.
use crate::codes::{err, Code};

/// Uma imagem RGB de 8 bits por canal, em ordem row-major (`y*width + x`).
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    /// `width * height` píxeis, cada um `[r, g, b]`.
    pub pixels: Vec<[u8; 3]>,
}

/// Teto de píxeis de uma imagem (2²⁸ ≈ 268 M px ≈ 805 MB de RGB). Acima disto a
/// criação é `Err` em vez de abortar o processo por falta de memória.
pub const MAX_PIXELS: usize = 1 << 28;

/// Nº de píxeis `w×h`, verificado (sem overflow, dentro de `MAX_PIXELS`).
fn checked_pixels(w: usize, h: usize) -> Result<usize, String> {
    match w.checked_mul(h) {
        Some(n) if n <= MAX_PIXELS => Ok(n),
        _ => Err(err(Code::E0602, format!("image dimensions {w}x{h} are too large (max {MAX_PIXELS} pixels)"))),
    }
}

impl Image {
    /// Cria uma imagem preta, verificando as dimensões (`Err` se `w×h` transbordar ou
    /// exceder `MAX_PIXELS`).
    pub fn try_new(width: usize, height: usize) -> Result<Self, String> {
        let n = checked_pixels(width, height)?;
        Ok(Image { width, height, pixels: vec![[0, 0, 0]; n] })
    }

    fn check_xy(&self, x: usize, y: usize) -> Result<usize, String> {
        if x >= self.width || y >= self.height {
            return Err(err(Code::E0602, format!("pixel ({x}, {y}) is outside the {}x{} image", self.width, self.height)));
        }
        Ok(y * self.width + x)
    }

    /// Lê o píxel em `(x, y)`; `Err` fora dos limites.
    pub fn try_get(&self, x: usize, y: usize) -> Result<[u8; 3], String> {
        Ok(self.pixels[self.check_xy(x, y)?])
    }

    /// Escreve o píxel em `(x, y)`; `Err` fora dos limites.
    pub fn try_set(&mut self, x: usize, y: usize, rgb: [u8; 3]) -> Result<(), String> {
        let i = self.check_xy(x, y)?;
        self.pixels[i] = rgb;
        Ok(())
    }

    /// `resize_nearest` verificado: `Err` se a origem estiver vazia e o destino não
    /// (não há píxel a amostrar), ou se o destino for grande demais.
    pub fn try_resize_nearest(&self, w: usize, h: usize) -> Result<Image, String> {
        checked_pixels(w, h)?;
        if (self.width == 0 || self.height == 0) && w * h > 0 {
            return Err(err(Code::E0602, format!("cannot resize an empty {}x{} image to {w}x{h}", self.width, self.height)));
        }
        Ok(self.resize_nearest(w, h))
    }

    /// `crop` verificado: `Err` se a região sair da imagem.
    pub fn try_crop(&self, x: usize, y: usize, w: usize, h: usize) -> Result<Image, String> {
        let fits = x.checked_add(w).is_some_and(|r| r <= self.width) && y.checked_add(h).is_some_and(|b| b <= self.height);
        if !fits {
            return Err(err(
                Code::E0602,
                format!("crop region {w}x{h} at ({x}, {y}) is outside the {}x{} image", self.width, self.height),
            ));
        }
        Ok(self.crop(x, y, w, h))
    }

    /// Cria uma imagem preenchida a preto.
    pub fn new(width: usize, height: usize) -> Self {
        Image { width, height, pixels: vec![[0, 0, 0]; width * height] }
    }

    /// Lê o píxel em `(x, y)` (sem verificação de limites — `x < width`, `y < height`).
    pub fn get(&self, x: usize, y: usize) -> [u8; 3] {
        self.pixels[y * self.width + x]
    }

    /// Escreve o píxel em `(x, y)`.
    pub fn set(&mut self, x: usize, y: usize, rgb: [u8; 3]) {
        self.pixels[y * self.width + x] = rgb;
    }

    /// Converte para tons de cinzento (luminância ITU-R BT.601), em-lugar.
    pub fn to_grayscale(&self) -> Image {
        let pixels = self
            .pixels
            .iter()
            .map(|&[r, g, b]| {
                let y = (0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64).round() as u8;
                [y, y, y]
            })
            .collect();
        Image { width: self.width, height: self.height, pixels }
    }

    /// Redimensiona por vizinho-mais-próximo (rápido; bom para data augmentation).
    pub fn resize_nearest(&self, w: usize, h: usize) -> Image {
        let mut out = Image::new(w, h);
        for y in 0..h {
            let sy = y * self.height / h;
            for x in 0..w {
                let sx = x * self.width / w;
                out.set(x, y, self.get(sx, sy));
            }
        }
        out
    }

    /// Recorta a região `[x, x+w) × [y, y+h)`.
    pub fn crop(&self, x: usize, y: usize, w: usize, h: usize) -> Image {
        let mut out = Image::new(w, h);
        for j in 0..h {
            for i in 0..w {
                out.set(i, j, self.get(x + i, y + j));
            }
        }
        out
    }

    /// Achata para um tensor `f32` normalizado a `[0, 1]`, na ordem `[H, W, C]`
    /// (canal mais rápido). É a entrada típica de uma rede de visão.
    pub fn to_tensor(&self) -> Vec<f32> {
        let mut out = Vec::with_capacity(self.width * self.height * 3);
        for &[r, g, b] in &self.pixels {
            out.push(r as f32 / 255.0);
            out.push(g as f32 / 255.0);
            out.push(b as f32 / 255.0);
        }
        out
    }

    // ── PPM (P6 binário) — formato trivial, para round-trip e testes ──

    /// Codifica como PPM P6 (cabeçalho ASCII + bytes RGB em bruto).
    pub fn to_ppm(&self) -> Vec<u8> {
        let mut out = format!("P6\n{} {}\n255\n", self.width, self.height).into_bytes();
        for &[r, g, b] in &self.pixels {
            out.extend_from_slice(&[r, g, b]);
        }
        out
    }

    /// Descodifica um PPM P6. `Err` se o cabeçalho for inválido (mensagem em EN).
    pub fn from_ppm(bytes: &[u8]) -> Result<Image, String> {
        // Lê tokens ASCII do cabeçalho: magic, width, height, maxval.
        let mut pos = 0usize;
        let mut token = || -> Result<String, String> {
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            let start = pos;
            while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if start == pos {
                return Err(err(Code::E0600, "truncated PPM header"));
            }
            Ok(String::from_utf8_lossy(&bytes[start..pos]).into_owned())
        };
        if token()? != "P6" {
            return Err(err(Code::E0601, "not a P6 (binary RGB) PPM"));
        }
        let width: usize = token()?.parse().map_err(|_| err(Code::E0602, "invalid width"))?;
        let height: usize = token()?.parse().map_err(|_| err(Code::E0603, "invalid height"))?;
        let maxval: usize = token()?.parse().map_err(|_| err(Code::E0604, "invalid maxval"))?;
        if maxval != 255 {
            return Err(err(Code::E0605, "only 8-bit PPM (maxval 255) is supported"));
        }
        pos += 1; // único whitespace a separar o cabeçalho dos dados binários
        // dimensões verificadas: `width*height*3` transbordava (4294967296² → Ok).
        let need = checked_pixels(width, height).map_err(|e| err(Code::E0602, format!("invalid PPM size: {e}")))? * 3;
        if bytes.len().saturating_sub(pos) < need {
            return Err(err(Code::E0606, "PPM pixel data truncated"));
        }
        let pixels = bytes[pos..pos + need].chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect();
        Ok(Image { width, height, pixels })
    }

    // ── PNG (real, válido) — DEFLATE *stored*, sem compressão mas conforme ──

    /// Codifica como PNG real (8 bits, RGB). Ficheiro válido para qualquer
    /// visualizador; usa blocos DEFLATE *stored* (sem dependências de compressão).
    pub fn to_png(&self) -> Vec<u8> {
        let mut out = vec![137, 80, 78, 71, 13, 10, 26, 10]; // assinatura PNG

        // IHDR: largura, altura, bit-depth=8, color-type=2 (RGB), resto a 0.
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&(self.width as u32).to_be_bytes());
        ihdr.extend_from_slice(&(self.height as u32).to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        write_chunk(&mut out, b"IHDR", &ihdr);

        // Scanlines filtradas: cada linha leva um byte de filtro (0 = None).
        let mut raw = Vec::with_capacity(self.height * (1 + self.width * 3));
        for y in 0..self.height {
            raw.push(0);
            for x in 0..self.width {
                raw.extend_from_slice(&self.get(x, y));
            }
        }

        write_chunk(&mut out, b"IDAT", &zlib_stored(&raw));
        write_chunk(&mut out, b"IEND", &[]);
        out
    }
}

/// Escreve um chunk PNG: `len(4 BE) | type(4) | data | crc32(type+data)`.
fn write_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_in = kind.to_vec();
    crc_in.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_in).to_be_bytes());
}

/// Embrulha `data` num fluxo zlib usando apenas blocos DEFLATE *stored* (BTYPE 00).
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01]; // cabeçalho zlib (CM=8, sem dicionário)
    let chunks: Vec<&[u8]> = if data.is_empty() { vec![&[]] } else { data.chunks(65535).collect() };
    let last = chunks.len() - 1;
    for (i, block) in chunks.iter().enumerate() {
        out.push(if i == last { 1 } else { 0 }); // BFINAL no último, BTYPE=00
        let len = block.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes()); // NLEN = complemento de LEN
        out.extend_from_slice(block);
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

/// CRC-32 (IEEE 802.3, o polinómio do PNG/zip).
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// Adler-32 (a checksum do zlib).
pub fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in data {
        a = (a + byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grayscale_e_tensor() {
        let mut img = Image::new(2, 1);
        img.set(0, 0, [255, 255, 255]); // branco → 1.0
        img.set(1, 0, [0, 0, 0]); // preto → 0.0
        let t = img.to_tensor();
        assert_eq!(t, vec![1.0, 1.0, 1.0, 0.0, 0.0, 0.0]);
        let g = img.to_grayscale();
        assert_eq!(g.get(0, 0), [255, 255, 255]);
        assert_eq!(g.get(1, 0), [0, 0, 0]);
    }

    #[test]
    fn resize_e_crop() {
        let mut img = Image::new(4, 4);
        img.set(0, 0, [10, 20, 30]);
        let small = img.resize_nearest(2, 2);
        assert_eq!(small.width, 2);
        assert_eq!(small.get(0, 0), [10, 20, 30]);
        let c = img.crop(0, 0, 1, 1);
        assert_eq!(c.pixels, vec![[10, 20, 30]]);
    }

    #[test]
    fn ppm_round_trip() {
        let mut img = Image::new(3, 2);
        for (i, p) in img.pixels.iter_mut().enumerate() {
            *p = [i as u8 * 10, i as u8 * 20, i as u8 * 5];
        }
        let bytes = img.to_ppm();
        let back = Image::from_ppm(&bytes).unwrap();
        assert_eq!(img, back);
    }

    #[test]
    fn ppm_rejeita_lixo() {
        assert!(Image::from_ppm(b"P3\n1 1\n255\n0 0 0").is_err()); // P3 != P6
        assert!(Image::from_ppm(b"P6\n").is_err()); // truncado
    }

    #[test]
    fn checksums_conhecidos() {
        // Vectores oficiais para "123456789".
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(adler32(b"123456789"), 0x091e_01de);
    }

    #[test]
    fn png_estrutura_valida() {
        let img = Image::new(2, 2);
        let png = img.to_png();
        // Assinatura PNG.
        assert_eq!(&png[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        // Primeiro chunk é IHDR e o seu CRC confere.
        assert_eq!(&png[12..16], b"IHDR");
        // Percorre todos os chunks, valida cada CRC e confirma que termina em IEND.
        let mut pos = 8;
        let mut last_kind = [0u8; 4];
        while pos < png.len() {
            let len =
                u32::from_be_bytes([png[pos], png[pos + 1], png[pos + 2], png[pos + 3]]) as usize;
            let kind = &png[pos + 4..pos + 8];
            let body = &png[pos + 4..pos + 8 + len]; // type + data
            let crc = u32::from_be_bytes([
                png[pos + 8 + len],
                png[pos + 9 + len],
                png[pos + 10 + len],
                png[pos + 11 + len],
            ]);
            assert_eq!(crc32(body), crc, "CRC do chunk inválido");
            last_kind.copy_from_slice(kind);
            pos += 12 + len;
        }
        assert_eq!(&last_kind, b"IEND");
    }
}

#[cfg(test)]
mod audit_tests {
    use super::*;

    #[test]
    fn audit_limites_sao_err() {
        let mut im = Image::try_new(2, 2).unwrap();
        assert!(im.try_get(5, 5).is_err());
        assert!(im.try_set(2, 0, [1, 2, 3]).is_err());
        assert!(im.try_set(1, 1, [1, 2, 3]).is_ok());
        assert_eq!(im.try_get(1, 1), Ok([1, 2, 3]));
        assert!(im.try_crop(1, 1, 2, 1).is_err());
        assert!(im.try_crop(usize::MAX, 0, 2, 1).is_err());
        assert_eq!(im.try_crop(1, 1, 1, 1).unwrap().pixels, vec![[1, 2, 3]]);
        let empty = Image::try_new(0, 0).unwrap();
        assert!(empty.try_resize_nearest(2, 2).is_err());
        assert!(empty.try_resize_nearest(0, 0).is_ok());
        assert!(Image::try_new(usize::MAX, 2).is_err());
        assert!(Image::try_new(1 << 20, 1 << 20).is_err());
    }

    #[test]
    fn audit_ppm_dimensoes_transbordantes() {
        // antes: 4294967296×4294967296 → width*height*3 transbordava e dava Ok.
        let e = Image::from_ppm(b"P6 4294967296 4294967296 255\n").unwrap_err();
        assert!(e.contains("too large"), "{e}");
        assert!(Image::from_ppm(b"P6 2 2 255\nabc").unwrap_err().contains("truncated"));
    }
}
