// Port of FONIX-GEN1/Fonix/services/visual-memory/photo-codec.js.
//
// Photo handling: reading the JPEG EXIF Orientation tag and rotating a raw
// RGBA bitmap are ported in full. Resizing and JPEG encoding need Electron's
// nativeImage (a native image codec), so encodeMemoryPhoto / thumbnailDataUrl
// honestly answer codec_unavailable instead of pretending to encode.

use serde_json::{json, Value};

/// Itni bari file parhi hi nahi jati (40 MB).
pub const MAX_INPUT_BYTES: usize = 40 * 1024 * 1024;
pub const MEMORY_MAX_SIDE: usize = 1600;
pub const MEMORY_QUALITY: u8 = 85;
pub const THUMB_SIDE: usize = 360;
pub const THUMB_QUALITY: u8 = 78;

// ── EXIF Orientation ───────────────────────────────────────────────────────

/// JPEG ke andar EXIF ka Orientation (1–8). Na mile to 1.
pub fn read_exif_orientation(buf: &[u8]) -> u8 {
    if buf.len() < 4 || buf[0] != 0xff || buf[1] != 0xd8 {
        return 1;
    }
    let mut at = 2usize;
    while at + 4 <= buf.len() {
        if buf[at] != 0xff {
            return 1;
        }
        let marker = buf[at + 1];
        // Bhara hua 0xFF (padding) chhor do.
        if marker == 0xff {
            at += 1;
            continue;
        }
        // Tasveer ka data shuru (SOS) ya khatam (EOI) — EXIF is se pehle hi hota hai.
        if marker == 0xda || marker == 0xd9 {
            return 1;
        }
        let length = u16::from_be_bytes([buf[at + 2], buf[at + 3]]) as usize;
        if length < 2 || at + 2 + length > buf.len() {
            return 1;
        }
        if marker == 0xe1 && length >= 16 && &buf[at + 4..at + 10] == b"Exif\0\0" {
            return orientation_from_tiff(buf, at + 10, at + 2 + length);
        }
        at += 2 + length;
    }
    1
}

fn orientation_from_tiff(buf: &[u8], start: usize, end: usize) -> u8 {
    let end = end.min(buf.len());
    if start + 8 > end {
        return 1;
    }
    let little = match &buf[start..start + 2] {
        b"II" => true,
        b"MM" => false,
        _ => return 1,
    };
    let u16_at = |off: usize| -> u16 {
        if off + 2 > end {
            return 0;
        }
        let pair = [buf[off], buf[off + 1]];
        if little { u16::from_le_bytes(pair) } else { u16::from_be_bytes(pair) }
    };
    let u32_at = |off: usize| -> usize {
        if off + 4 > end {
            return 0;
        }
        let quad = [buf[off], buf[off + 1], buf[off + 2], buf[off + 3]];
        (if little { u32::from_le_bytes(quad) } else { u32::from_be_bytes(quad) }) as usize
    };
    if u16_at(start + 2) != 0x2a {
        return 1;
    }
    let ifd = start.saturating_add(u32_at(start + 4));
    if ifd + 2 > end {
        return 1;
    }
    let count = u16_at(ifd);
    for i in 0..count as usize {
        let entry = ifd + 2 + i * 12;
        if entry + 12 > end {
            return 1;
        }
        if u16_at(entry) != 0x0112 {
            continue;
        }
        // SHORT (3): qeemat value ke pehle do bytes mein.
        let value = if u16_at(entry + 2) == 3 { u16_at(entry + 8) } else { 1 };
        return if (1..=8).contains(&value) { value as u8 } else { 1 };
    }
    1
}

// ── Pixel ghumana ──────────────────────────────────────────────────────────

pub struct Bitmap {
    pub data: Vec<u8>,
    pub width: usize,
    pub height: usize,
}

/// Bitmap (4 byte fi pixel) ko EXIF ke hisaab se seedha karo.
pub fn orient_bitmap(data: &[u8], width: usize, height: usize, orientation: u8) -> Bitmap {
    let o = orientation;
    if o <= 1 || o > 8 {
        return Bitmap { data: data.to_vec(), width, height };
    }
    let swap = o >= 5;
    let out_w = if swap { height } else { width };
    let out_h = if swap { width } else { height };
    let mut out = vec![0u8; out_w * out_h * 4];
    for y2 in 0..out_h {
        for x2 in 0..out_w {
            let (x, y) = match o {
                2 => (width.wrapping_sub(1).wrapping_sub(x2), y2),
                3 => (width.wrapping_sub(1).wrapping_sub(x2), height.wrapping_sub(1).wrapping_sub(y2)),
                4 => (x2, height.wrapping_sub(1).wrapping_sub(y2)),
                5 => (y2, x2),
                6 => (y2, height.wrapping_sub(1).wrapping_sub(x2)),
                7 => (width.wrapping_sub(1).wrapping_sub(y2), height.wrapping_sub(1).wrapping_sub(x2)),
                _ => (width.wrapping_sub(1).wrapping_sub(y2), x2),
            };
            let from = (y * width + x) * 4;
            let to = (y2 * out_w + x2) * 4;
            if from + 4 <= data.len() && to + 4 <= out.len() {
                out[to..to + 4].copy_from_slice(&data[from..from + 4]);
            }
        }
    }
    Bitmap { data: out, width: out_w, height: out_h }
}

pub fn is_jpeg(buf: &[u8]) -> bool {
    buf.len() > 3 && buf[0] == 0xff && buf[1] == 0xd8 && buf[2] == 0xff
}

/// nativeImage ke bagair decode/resize/JPEG nahi ho sakta.
fn decode_upright(buf: &[u8], max_side: usize) -> Value {
    let _ = max_side;
    if buf.is_empty() {
        return json!({ "ok": false, "reason": "empty" });
    }
    if buf.len() > MAX_INPUT_BYTES {
        return json!({ "ok": false, "reason": "too_big" });
    }
    // shortcut: no image codec in this runtime, a real decoder can replace this.
    json!({ "ok": false, "reason": "codec_unavailable" })
}

/// Yaadash ki tasveer: seedhi, lambi taraf max 1600 px, JPEG 85.
pub fn encode_memory_photo(buf: &[u8], max_side: usize, quality: u8) -> Value {
    let decoded = decode_upright(buf, max_side);
    if decoded.get("ok").and_then(Value::as_bool) != Some(true) {
        return decoded;
    }
    let _ = quality;
    json!({ "ok": false, "reason": "codec_unavailable" })
}

/// Album ke liye chhoti tasveer (data: URL).
pub fn thumbnail_data_url(buf: &[u8], side: usize, quality: u8) -> Value {
    let decoded = decode_upright(buf, side);
    if decoded.get("ok").and_then(Value::as_bool) != Some(true) {
        return decoded;
    }
    let _ = quality;
    json!({ "ok": false, "reason": "codec_unavailable" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_exif_jpeg(orientation: u16) -> Vec<u8> {
        let mut buf = vec![0xff, 0xd8];
        // APP1, length covers the length field itself + "Exif\0\0" + TIFF (26).
        buf.extend_from_slice(&[0xff, 0xe1, 0x00, 0x22]);
        buf.extend_from_slice(b"Exif\0\0");
        buf.extend_from_slice(b"II");
        buf.extend_from_slice(&0x2au16.to_le_bytes());
        buf.extend_from_slice(&8u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&0x0112u16.to_le_bytes());
        buf.extend_from_slice(&3u16.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&(orientation as u32).to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf
    }

    #[test]
    fn exif_orientation_is_read() {
        assert_eq!(read_exif_orientation(&tiny_exif_jpeg(6)), 6);
        assert_eq!(read_exif_orientation(&[0xff, 0xd8, 0xff, 0xd9]), 1);
        assert_eq!(read_exif_orientation(b"not a jpeg"), 1);
    }

    #[test]
    fn bitmap_rotates_180() {
        // 2x1: pixel A, pixel B (RGBA).
        let data = vec![1, 2, 3, 4, 5, 6, 7, 8];
        let turned = orient_bitmap(&data, 2, 1, 3);
        assert_eq!(turned.width, 2);
        assert_eq!(turned.height, 1);
        assert_eq!(turned.data, vec![5, 6, 7, 8, 1, 2, 3, 4]);
    }
}
