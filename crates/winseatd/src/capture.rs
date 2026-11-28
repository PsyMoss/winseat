//! Pictures, OS-independent part: the RGB image type, downscaling, the `wait_idle` fingerprint
//! and PNG encoding (decoding on Linux, where `grim` hands us a PNG). Taking the picture is the
//! backend's job (`winos::capture`: PrintWindow without focusing; Linux: `grim` of the seat).

use anyhow::{Context, Result};

/// 8-bit RGB pixels, rows top to bottom, no padding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// Shrink so that the longer side is at most `max_side` (area averaging). Returns the image and
/// the scale factor (output / input, 1.0 when nothing changed). Never enlarges.
pub fn downscale(img: RgbImage, max_side: u32) -> (RgbImage, f64) {
    let long = img.width.max(img.height);
    if max_side == 0 || long <= max_side {
        return (img, 1.0);
    }
    let scale = max_side as f64 / long as f64;
    let nw = ((img.width as f64 * scale).round() as u32).clamp(1, max_side);
    let nh = ((img.height as f64 * scale).round() as u32).clamp(1, max_side);
    let (w, h) = (img.width as u64, img.height as u64);
    let mut out = vec![0u8; nw as usize * nh as usize * 3];
    for dy in 0..nh as u64 {
        let y0 = dy * h / nh as u64;
        let y1 = ((dy + 1) * h / nh as u64).max(y0 + 1).min(h);
        for dx in 0..nw as u64 {
            let x0 = dx * w / nw as u64;
            let x1 = ((dx + 1) * w / nw as u64).max(x0 + 1).min(w);
            let mut sum = [0u64; 3];
            for y in y0..y1 {
                let row = (y * w) as usize * 3;
                for x in x0..x1 {
                    let i = row + x as usize * 3;
                    sum[0] += img.data[i] as u64;
                    sum[1] += img.data[i + 1] as u64;
                    sum[2] += img.data[i + 2] as u64;
                }
            }
            let n = (y1 - y0) * (x1 - x0);
            let o = (dy as usize * nw as usize + dx as usize) * 3;
            for c in 0..3 {
                out[o + c] = ((sum[c] + n / 2) / n) as u8;
            }
        }
    }
    (RgbImage { width: nw, height: nh, data: out }, nw as f64 / img.width as f64)
}

/// Cheap fingerprint for `wait_idle`: FNV-1a over the size and the pixels with the 3 low bits
/// dropped (ignores tiny noise such as dithering; a blinking caret can still register).
pub fn fingerprint(img: &RgbImage) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |b: u8| {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    for b in img.width.to_le_bytes().into_iter().chain(img.height.to_le_bytes()) {
        eat(b);
    }
    for &b in &img.data {
        eat(b >> 3);
    }
    h
}

/// Encode as PNG (fast compression: screenshots are sent often).
pub fn encode_png(img: &RgbImage) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, img.width, img.height);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut writer = enc.write_header().context("PNG header")?;
        writer.write_image_data(&img.data).context("PNG data")?;
        writer.finish().context("PNG finish")?;
    }
    Ok(out)
}

/// Decode a PNG (any color type / depth) into 8-bit RGB; alpha is dropped.
#[cfg(any(target_os = "linux", test))]
pub fn decode_png(bytes: &[u8]) -> Result<RgbImage> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().context("PNG header")?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).context("PNG data")?;
    if info.color_type == png::ColorType::Indexed {
        anyhow::bail!("PNG palette was not expanded");
    }
    // Gray 1, gray+alpha 2, RGB 3, RGBA 4.
    let channels = info.color_type.samples();
    if info.bit_depth != png::BitDepth::Eight {
        anyhow::bail!("PNG bit depth {:?} was not normalized to 8", info.bit_depth);
    }
    let (w, h) = (info.width as usize, info.height as usize);
    let mut data = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        let row = &buf[y * info.line_size..y * info.line_size + w * channels];
        for px in row.chunks_exact(channels) {
            match channels {
                1 | 2 => data.extend_from_slice(&[px[0], px[0], px[0]]),
                _ => data.extend_from_slice(&px[..3]),
            }
        }
    }
    Ok(RgbImage { width: info.width, height: info.height, data })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downscale_keeps_aspect_and_averages() {
        let img = RgbImage { width: 4, height: 2, data: (0..24).map(|i| if i % 6 < 3 { 0 } else { 200 }).collect() };
        let (out, scale) = downscale(img, 2);
        assert_eq!((out.width, out.height), (2, 1));
        assert!((scale - 0.5).abs() < 1e-9);
        assert_eq!(out.data, vec![100, 100, 100, 100, 100, 100]);
    }

    #[test]
    fn downscale_never_enlarges() {
        let img = RgbImage { width: 3, height: 3, data: vec![7; 27] };
        let (out, scale) = downscale(img.clone(), 1000);
        assert_eq!(out, img);
        assert_eq!(scale, 1.0);
    }

    #[test]
    fn fingerprint_ignores_noise_and_sees_changes() {
        let a = RgbImage { width: 2, height: 1, data: vec![16, 16, 16, 200, 200, 200] };
        let mut noisy = a.clone();
        noisy.data[0] = 17;
        let mut changed = a.clone();
        changed.data[0] = 80;
        let other_size = RgbImage { width: 1, height: 2, data: a.data.clone() };
        assert_eq!(fingerprint(&a), fingerprint(&noisy));
        assert_ne!(fingerprint(&a), fingerprint(&changed));
        assert_ne!(fingerprint(&a), fingerprint(&other_size));
    }

    #[test]
    fn png_has_signature() {
        let img = RgbImage { width: 2, height: 2, data: vec![9; 12] };
        let png = encode_png(&img).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    }

    #[test]
    fn png_round_trip() {
        let img = RgbImage { width: 3, height: 2, data: (0..18).map(|i| (i * 13) as u8).collect() };
        let back = decode_png(&encode_png(&img).unwrap()).unwrap();
        assert_eq!(back, img);
        // RGBA (what grim writes) loses only the alpha.
        let mut rgba = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut rgba, 1, 1);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[1, 2, 3, 4]).unwrap();
        }
        assert_eq!(decode_png(&rgba).unwrap().data, vec![1, 2, 3]);
        assert!(decode_png(b"not a png").is_err());
    }
}
