//! Encodeur / décodeur Rust pur pour le format d'image couleur FLAM `.lif` (LIFF).
//! Basé sur la spécification open-source MIT `o-daneel/lif` (dérivée de QOI en RGB565 / RGBA5658).

use anyhow::{bail, Result};
use image::{DynamicImage, RgbImage};

const LIF_MAGIC: &[u8; 4] = b"liff";
const LIF_CHANNELS_RGB565: u8 = 0xA2;
const LIF_HEADER_SIZE: usize = 13;
const LIF_PADDING: [u8; 8] = [0, 0, 0, 0, 0, 0, 0, 1];

const LIF_OP_INDEX: u8 = 0x00;
const LIF_OP_DIFF: u8 = 0x40;
const LIF_OP_LUMA: u8 = 0x80;
const LIF_OP_RUN: u8 = 0xC0;
const LIF_OP_RGB: u8 = 0xFE;
const LIF_OP_RGBA: u8 = 0xFF;
const LIF_MASK_2: u8 = 0xC0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
struct LifPx {
    r: u8, // 0..31 (5 bits)
    g: u8, // 0..63 (6 bits)
    b: u8, // 0..31 (5 bits)
    a: u8, // 0..255 (8 bits)
}

impl LifPx {
    #[inline]
    fn from_rgba8888(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            r: ((r as u32 * 32) / 256) as u8,
            g: ((g as u32 * 64) / 256) as u8,
            b: ((b as u32 * 32) / 256) as u8,
            a,
        }
    }

    #[inline]
    fn hash(self) -> usize {
        ((self.r as usize) * 7 + (self.g as usize) * 5 + (self.b as usize) * 3) & 63
    }

    #[inline]
    fn write_rgb565_le(self, out: &mut Vec<u8>) {
        // Byte 1: green (b2 b1 b0) | blue (b4..b0)
        out.push((self.g << 5) | (self.b & 0x1F));
        // Byte 2: red (b4..b0) | green (b5 b4 b3)
        out.push((self.r << 3) | ((self.g >> 3) & 0x07));
    }
}

/// Encode un tampon RGBA8888 (`width * height * 4` octets) au format couleur FLAM `.lif`.
pub fn encode_rgba_to_lif(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    if width == 0 || height == 0 {
        bail!("Dimensions d'image LIF invalides ({}x{}).", width, height);
    }
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| anyhow::anyhow!("Dépassement de taille image LIF."))?;
    let expected_len = pixel_count
        .checked_mul(4)
        .ok_or_else(|| anyhow::anyhow!("Dépassement de tampon RGBA."))?;
    if rgba.len() != expected_len {
        bail!(
            "Tampon RGBA de taille incorrecte : attendu {}, reçu {}.",
            expected_len,
            rgba.len()
        );
    }

    let mut out = Vec::with_capacity(LIF_HEADER_SIZE + pixel_count * 2 + LIF_PADDING.len());
    out.extend_from_slice(LIF_MAGIC);
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&height.to_be_bytes());
    out.push(LIF_CHANNELS_RGB565);

    let mut index = [LifPx::default(); 64];
    let mut px_prev = LifPx {
        r: 0,
        g: 0,
        b: 0,
        a: 255,
    };
    let mut run: u8 = 0;

    for (i, chunk) in rgba.chunks_exact(4).enumerate() {
        let px = LifPx::from_rgba8888(chunk[0], chunk[1], chunk[2], chunk[3]);
        let is_last = i + 1 == pixel_count;

        if px == px_prev {
            run += 1;
            if run == 62 || is_last {
                out.push(LIF_OP_RUN | (run - 1));
                run = 0;
            }
        } else {
            if run > 0 {
                out.push(LIF_OP_RUN | (run - 1));
                run = 0;
            }

            let idx_pos = px.hash();
            if index[idx_pos] == px {
                out.push(LIF_OP_INDEX | (idx_pos as u8));
            } else {
                index[idx_pos] = px;

                if px.a == px_prev.a {
                    let vr = (px.r as i16) - (px_prev.r as i16);
                    let vg = (px.g as i16) - (px_prev.g as i16);
                    let vb = (px.b as i16) - (px_prev.b as i16);
                    let vg_r = vr - vg;
                    let vg_b = vb - vg;

                    if (-2..=1).contains(&vr) && (-2..=1).contains(&vg) && (-2..=1).contains(&vb) {
                        let b = LIF_OP_DIFF
                            | (((vb + 2) as u8) << 4)
                            | (((vg + 2) as u8) << 2)
                            | ((vr + 2) as u8);
                        out.push(b);
                    } else if (-8..=7).contains(&vg_r)
                        && (-32..=31).contains(&vg)
                        && (-8..=7).contains(&vg_b)
                    {
                        out.push(LIF_OP_LUMA | ((vg + 32) as u8));
                        out.push((((vg_b + 8) as u8) << 4) | ((vg_r + 8) as u8));
                    } else {
                        out.push(LIF_OP_RGB);
                        px.write_rgb565_le(&mut out);
                    }
                } else {
                    out.push(LIF_OP_RGBA);
                    px.write_rgb565_le(&mut out);
                    out.push(px.a);
                }
            }
        }

        px_prev = px;
    }

    out.extend_from_slice(&LIF_PADDING);
    Ok(out)
}

pub fn encode_rgb_image_to_lif(img: &RgbImage) -> Result<Vec<u8>> {
    let (w, h) = img.dimensions();
    let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for p in img.pixels() {
        rgba.extend_from_slice(&[p[0], p[1], p[2], 255]);
    }
    encode_rgba_to_lif(w, h, &rgba)
}

pub fn encode_dynamic_image_to_lif(img: &DynamicImage) -> Result<Vec<u8>> {
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    encode_rgba_to_lif(w, h, rgba.as_raw())
}

/// Redimensionne l'image dans un carré max 104×104 (format miniature bibliothèque FLAM) et l'encode en `.lif`.
pub fn encode_flam_thumbnail_lif(img: &DynamicImage) -> Result<Vec<u8>> {
    let resized = img.resize(104, 104, image::imageops::FilterType::Lanczos3);
    encode_dynamic_image_to_lif(&resized)
}

/// Décode un fichier `.lif` en `(width, height, rgba8888)`.
#[allow(dead_code)]
pub fn decode_lif(data: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    if data.len() < LIF_HEADER_SIZE + LIF_PADDING.len() {
        bail!("Fichier LIF trop court ({} octets).", data.len());
    }
    if &data[0..4] != LIF_MAGIC {
        bail!("Signature LIF invalide (attendu 'liff').");
    }
    let width = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    let height = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
    let channels = data[12];
    if width == 0 || height == 0 || channels != LIF_CHANNELS_RGB565 {
        bail!(
            "En-tête LIF invalide : {}x{}, channels=0x{:02X}.",
            width,
            height,
            channels
        );
    }

    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| anyhow::anyhow!("Dimensions LIF trop grandes."))?;
    let mut out = vec![0u8; pixel_count * 4];
    let mut index = [LifPx::default(); 64];
    let mut px = LifPx {
        r: 0,
        g: 0,
        b: 0,
        a: 255,
    };

    let chunks_end = data.len() - LIF_PADDING.len();
    let mut p = LIF_HEADER_SIZE;
    let mut run: u8 = 0;

    for i in 0..pixel_count {
        if run > 0 {
            run -= 1;
        } else if p < chunks_end {
            let b1 = data[p];
            p += 1;

            if b1 == LIF_OP_RGB {
                if p + 2 > chunks_end {
                    bail!("Fin prématurée dans LIF_OP_RGB.");
                }
                let lo = data[p];
                let hi = data[p + 1];
                p += 2;
                px.b = lo & 0x1F;
                px.g = ((lo >> 5) & 0x07) | ((hi << 3) & 0x38);
                px.r = (hi >> 3) & 0x1F;
            } else if b1 == LIF_OP_RGBA {
                if p + 3 > chunks_end {
                    bail!("Fin prématurée dans LIF_OP_RGBA.");
                }
                let lo = data[p];
                let hi = data[p + 1];
                let a = data[p + 2];
                p += 3;
                px.b = lo & 0x1F;
                px.g = ((lo >> 5) & 0x07) | ((hi << 3) & 0x38);
                px.r = (hi >> 3) & 0x1F;
                px.a = a;
            } else if (b1 & LIF_MASK_2) == LIF_OP_INDEX {
                px = index[(b1 & 0x3F) as usize];
            } else if (b1 & LIF_MASK_2) == LIF_OP_DIFF {
                let db = (((b1 >> 4) & 0x03) as i16) - 2;
                let dg = (((b1 >> 2) & 0x03) as i16) - 2;
                let dr = ((b1 & 0x03) as i16) - 2;
                px.r = (px.r as i16 + dr).rem_euclid(32) as u8;
                px.g = (px.g as i16 + dg).rem_euclid(64) as u8;
                px.b = (px.b as i16 + db).rem_euclid(32) as u8;
            } else if (b1 & LIF_MASK_2) == LIF_OP_LUMA {
                if p + 1 > chunks_end {
                    bail!("Fin prématurée dans LIF_OP_LUMA.");
                }
                let b2 = data[p];
                p += 1;
                let vg = ((b1 & 0x3F) as i16) - 32;
                let db = vg - 8 + (((b2 >> 4) & 0x0F) as i16);
                let dr = vg - 8 + ((b2 & 0x0F) as i16);
                px.r = (px.r as i16 + dr).rem_euclid(32) as u8;
                px.g = (px.g as i16 + vg).rem_euclid(64) as u8;
                px.b = (px.b as i16 + db).rem_euclid(32) as u8;
            } else if (b1 & LIF_MASK_2) == LIF_OP_RUN {
                run = b1 & 0x3F;
            }

            index[px.hash()] = px;
        }

        let base = i * 4;
        out[base] = ((px.r as u16 * 256) / 32) as u8;
        out[base + 1] = ((px.g as u16 * 256) / 64) as u8;
        out[base + 2] = ((px.b as u16 * 256) / 32) as u8;
        out[base + 3] = px.a;
    }

    Ok((width, height, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_valid_header_and_footer() {
        let img = RgbImage::from_pixel(16, 8, image::Rgb([200, 120, 40]));
        let lif = encode_rgb_image_to_lif(&img).unwrap();
        assert_eq!(&lif[0..4], b"liff");
        assert_eq!(u32::from_be_bytes([lif[4], lif[5], lif[6], lif[7]]), 16);
        assert_eq!(u32::from_be_bytes([lif[8], lif[9], lif[10], lif[11]]), 8);
        assert_eq!(lif[12], 0xA2);
        assert_eq!(&lif[lif.len() - 8..], &LIF_PADDING);
        // Une image unie doit compresser très fortement grâce à LIF_OP_RUN
        assert!(lif.len() < 40);
    }

    #[test]
    fn roundtrip_gradient_and_alpha() {
        let w = 64u32;
        let h = 48u32;
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                if y < 12 {
                    // Zone unie -> teste LIF_OP_RUN
                    rgba.extend_from_slice(&[24, 160, 224, 255]);
                } else if y < 28 {
                    // Dégradé fin -> teste LIF_OP_DIFF et LIF_OP_LUMA
                    let r = ((x * 4) % 256) as u8;
                    let g = ((y * 5 + x * 2) % 256) as u8;
                    let b = ((255 - x * 3) % 256) as u8;
                    rgba.extend_from_slice(&[r, g, b, 255]);
                } else if y < 38 {
                    // Palette répétitive -> teste LIF_OP_INDEX
                    let pal: [[u8; 4]; 3] = [
                        [240, 200, 40, 255],
                        [40, 220, 120, 255],
                        [220, 60, 180, 255],
                    ];
                    rgba.extend_from_slice(&pal[(x as usize) % 3]);
                } else {
                    // Alpha variable -> teste LIF_OP_RGBA
                    let a = ((x * 4) % 256) as u8;
                    rgba.extend_from_slice(&[200, 100, 50, a]);
                }
            }
        }

        let encoded = encode_rgba_to_lif(w, h, &rgba).unwrap();
        assert!(encoded.len() < rgba.len());

        let (dw, dh, decoded) = decode_lif(&encoded).unwrap();
        assert_eq!((dw, dh), (w, h));
        assert_eq!(decoded.len(), rgba.len());

        for (src, dst) in rgba.chunks_exact(4).zip(decoded.chunks_exact(4)) {
            let qr = (((src[0] as u32 * 32) / 256) * 256 / 32) as u8;
            let qg = (((src[1] as u32 * 64) / 256) * 256 / 64) as u8;
            let qb = (((src[2] as u32 * 32) / 256) * 256 / 32) as u8;
            assert_eq!(dst, &[qr, qg, qb, src[3]]);
        }
    }
}
