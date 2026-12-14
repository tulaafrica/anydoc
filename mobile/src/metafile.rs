//! Windows metafiles (WMF/EMF) on a phone.
//!
//! Neither Android nor iOS can draw a metafile, so shipping one to the app only
//! costs memory: the bytes are sealed, decrypted to a data URI and handed to a
//! decoder that rejects them, and the reader sees "Image unavailable" anyway. A
//! 20 MB WMF in a Word report took a 2 GB phone up ~300 MB this way.
//!
//! Most big metafiles in office documents are not drawings at all: they wrap a
//! single bitmap (a scanned map, a photo pasted through an old Office build),
//! often next to an EMF+ duplicate of the same picture. When one bitmap covers
//! most of the picture's frame, it IS the picture: we decode it, scale it to at
//! most [`MAX_EDGE`] px on the long side and send it as a PNG. Anything else is
//! a real vector drawing, which the app cannot render, so its bytes are not
//! sent at all (the image block stays, and the app shows its placeholder).

use std::io::Write;

/// Long-edge cap for a bitmap taken out of a metafile. A phone shows a picture
/// at most ~1,100 px wide even on a dense screen; 1600 keeps zoom headroom.
pub const MAX_EDGE: u32 = 1600;

/// Refuse to decode anything larger: a hostile header must not make us
/// allocate gigabytes (64 Mpx = 192 MB of RGB).
const MAX_PIXELS: u64 = 64 * 1024 * 1024;

/// A bitmap counts as "the picture" when its destination covers at least this
/// share of the metafile's frame.
const MIN_COVERAGE: f64 = 0.5;

pub fn is_metafile(media_type: &str) -> bool {
    matches!(media_type, "image/wmf" | "image/x-wmf" | "image/emf" | "image/x-emf")
}

/// The metafile's picture as a PNG, when its content is essentially one
/// bitmap; `None` for a vector drawing or anything we cannot read.
pub fn raster_png(media_type: &str, bytes: &[u8]) -> Option<Vec<u8>> {
    let (info, bits) =
        if media_type.ends_with("wmf") { wmf_bitmap(bytes)? } else { emf_bitmap(bytes)? };
    Some(encode_png(&rasterize(&DibRows::new(info, bits)?, MAX_EDGE)))
}

// ------------------------------------------------------------- readers ----

fn u16_at(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(d.get(at..at + 2)?.try_into().ok()?))
}

fn i16_at(d: &[u8], at: usize) -> Option<i16> {
    u16_at(d, at).map(|v| v as i16)
}

fn u32_at(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

fn i32_at(d: &[u8], at: usize) -> Option<i32> {
    u32_at(d, at).map(|v| v as i32)
}

fn covers(dest: (f64, f64), frame: Option<(f64, f64)>) -> bool {
    match frame {
        Some((fw, fh)) if fw > 0.0 && fh > 0.0 => {
            (dest.0.abs() * dest.1.abs()) / (fw * fh) >= MIN_COVERAGE
        }
        // No frame to compare with: a lone bitmap is still the best we have.
        _ => true,
    }
}

/// A packed DIB (header, colour table, pixels in one run) split into its
/// header+table and its pixels.
fn split_packed_dib(dib: &[u8]) -> Option<(&[u8], &[u8])> {
    let header = dib_header(dib)?;
    let info_len = header.info_len();
    if dib.len() < info_len {
        return None;
    }
    Some(dib.split_at(info_len))
}

/// The biggest bitmap in a WMF whose destination covers the picture's frame.
fn wmf_bitmap(d: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut at = 0usize;
    let mut frame: Option<(f64, f64)> = None;
    if d.starts_with(&[0xD7, 0xCD, 0xC6, 0x9A]) {
        // Placeable header: the bounding box in logical units.
        let (l, t, r, b) = (i16_at(d, 6)?, i16_at(d, 8)?, i16_at(d, 10)?, i16_at(d, 12)?);
        frame = Some(((r as f64 - l as f64).abs(), (b as f64 - t as f64).abs()));
        at = 22;
    }
    let header_words = u16_at(d, at + 2)? as usize;
    if header_words < 9 {
        return None;
    }
    at += header_words * 2;

    let mut window: Option<(f64, f64)> = None;
    let mut best: Option<((f64, f64), &[u8], u64)> = None;
    while at + 6 <= d.len() {
        let words = u32_at(d, at)? as usize;
        let function = u16_at(d, at + 4)?;
        if words < 3 || function == 0 {
            break;
        }
        let end = at.checked_add(words.checked_mul(2)?)?;
        if end > d.len() {
            break;
        }
        let p = &d[at + 6..end];
        // Parameters are stored in reverse order; offsets below are into `p`.
        let found = match function {
            // META_SETWINDOWEXT: y, x
            0x020C => {
                window = Some((i16_at(p, 2)? as f64, i16_at(p, 0)? as f64));
                None
            }
            // META_DIBSTRETCHBLT: rop(4) srcH srcW ySrc xSrc destH destW yDest xDest dib
            0x0B41 => Some(((i16_at(p, 14)? as f64, i16_at(p, 12)? as f64), p.get(20..))),
            // META_STRETCHDIB: rop(4) usage srcH srcW ySrc xSrc destH destW yDest xDest dib
            // (usage 1 = palette indices into the DC's palette, which we don't track).
            0x0F43 if u16_at(p, 4)? == 0 => {
                Some(((i16_at(p, 16)? as f64, i16_at(p, 14)? as f64), p.get(22..)))
            }
            // META_DIBBITBLT: rop(4) ySrc xSrc height width yDest xDest dib
            0x0940 => Some(((i16_at(p, 10)? as f64, i16_at(p, 8)? as f64), p.get(16..))),
            _ => None,
        };
        if let Some((dest, Some(dib))) = found
            && let Some(h) = dib_header(dib)
        {
            let pixels = h.width as u64 * h.height.unsigned_abs() as u64;
            if best.as_ref().is_none_or(|b| pixels > b.2) {
                best = Some((dest, dib, pixels));
            }
        }
        at = end;
    }
    let (dest, dib, _) = best?;
    if !covers(dest, window.or(frame)) {
        return None;
    }
    split_packed_dib(dib)
}

/// An EMF bitmap record: its bounds, BITMAPINFO, pixels and pixel count.
type EmfCandidate<'d> = ((f64, f64), &'d [u8], &'d [u8], u64);

/// The biggest bitmap in an EMF whose bounds cover the picture's bounds.
fn emf_bitmap(d: &[u8]) -> Option<(&[u8], &[u8])> {
    if u32_at(d, 0)? != 1 || d.get(40..44)? != b" EMF" {
        return None;
    }
    let rect = |at: usize| -> Option<(f64, f64)> {
        let (l, t, r, b) =
            (i32_at(d, at)?, i32_at(d, at + 4)?, i32_at(d, at + 8)?, i32_at(d, at + 12)?);
        Some(((r as f64 - l as f64).abs() + 1.0, (b as f64 - t as f64).abs() + 1.0))
    };
    let frame = rect(8);
    let mut at = u32_at(d, 4)? as usize;
    let mut best: Option<EmfCandidate> = None;
    while at + 8 <= d.len() {
        let kind = u32_at(d, at)?;
        let size = u32_at(d, at + 4)? as usize;
        if size < 8 || kind == 14 {
            break;
        }
        let end = at.checked_add(size)?;
        if end > d.len() {
            break;
        }
        let rec = &d[at..end];
        // (offBmi, cbBmi, offBits, cbBits) positions per record type.
        let fields = match kind {
            81 => Some(48),      // EMR_STRETCHDIBITS
            76 | 77 => Some(84), // EMR_BITBLT, EMR_STRETCHBLT
            _ => None,
        };
        if let Some(f) = fields {
            let (ob, cb) = (u32_at(rec, f)? as usize, u32_at(rec, f + 4)? as usize);
            let (ox, cx) = (u32_at(rec, f + 8)? as usize, u32_at(rec, f + 12)? as usize);
            if cb > 0 && cx > 0 {
                let info = rec.get(ob..ob.checked_add(cb)?);
                let bits = rec.get(ox..ox.checked_add(cx)?);
                if let (Some(info), Some(bits), Some(bounds)) = (info, bits, rect(at + 8))
                    && let Some(h) = dib_header(info)
                {
                    let pixels = h.width as u64 * h.height.unsigned_abs() as u64;
                    if best.as_ref().is_none_or(|b| pixels > b.3) {
                        best = Some((bounds, info, bits, pixels));
                    }
                }
            }
        }
        at = end;
    }
    let (bounds, info, bits, _) = best?;
    if !covers(bounds, frame) {
        return None;
    }
    Some((info, bits))
}

// ----------------------------------------------------------------- DIBs ----

struct DibHeader {
    header_len: usize,
    width: u32,
    height: i32,
    bit_count: u16,
    compression: u32,
    palette_entries: usize,
    /// 3 for BITMAPCOREHEADER's RGBTRIPLEs, else 4.
    palette_entry_len: usize,
    /// BI_BITFIELDS masks stored after a 40-byte header.
    masks_len: usize,
}

impl DibHeader {
    fn info_len(&self) -> usize {
        self.header_len + self.masks_len + self.palette_entries * self.palette_entry_len
    }
}

fn dib_header(d: &[u8]) -> Option<DibHeader> {
    let header_len = u32_at(d, 0)? as usize;
    let h = if header_len == 12 {
        DibHeader {
            header_len,
            width: u16_at(d, 4)? as u32,
            height: u16_at(d, 6)? as i32,
            bit_count: u16_at(d, 10)?,
            compression: 0,
            palette_entries: 0,
            palette_entry_len: 3,
            masks_len: 0,
        }
    } else if matches!(header_len, 40 | 52 | 56 | 64 | 108 | 124) {
        let width = i32_at(d, 4)?;
        if width <= 0 {
            return None;
        }
        let compression = u32_at(d, 16)?;
        DibHeader {
            header_len,
            width: width as u32,
            height: i32_at(d, 8)?,
            bit_count: u16_at(d, 14)?,
            compression,
            palette_entries: u32_at(d, 32)? as usize,
            palette_entry_len: 4,
            masks_len: if header_len == 40 && compression == 3 { 12 } else { 0 },
        }
    } else {
        return None;
    };
    let mut h = h;
    if h.bit_count <= 8 {
        let max = 1usize << h.bit_count;
        if h.palette_entries == 0 || h.palette_entries > max {
            h.palette_entries = max;
        }
    } else if h.header_len != 12 && h.palette_entries > 256 {
        return None;
    }
    let pixels = h.width as u64 * h.height.unsigned_abs() as u64;
    if h.height == 0 || pixels == 0 || pixels > MAX_PIXELS {
        return None;
    }
    if !matches!(h.bit_count, 1 | 4 | 8 | 24 | 32) {
        return None;
    }
    // Uncompressed only; BITFIELDS only for 32-bit (checked against the masks below).
    if !(h.compression == 0 || (h.compression == 3 && h.bit_count == 32)) {
        return None;
    }
    Some(h)
}

pub(crate) struct Rgb {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// A DIB's pixels, read one top-down RGB row at a time.
struct DibRows<'a> {
    width: usize,
    rows: usize,
    bottom_up: bool,
    bit_count: u16,
    stride: usize,
    palette: Vec<[u8; 3]>,
    bits: &'a [u8],
}

impl<'a> DibRows<'a> {
    fn new(info: &[u8], bits: &'a [u8]) -> Option<Self> {
        let h = dib_header(info)?;
        if h.compression == 3 {
            let masks = (u32_at(info, 40)?, u32_at(info, 44)?, u32_at(info, 48)?);
            if masks != (0x00FF_0000, 0x0000_FF00, 0x0000_00FF) {
                return None;
            }
        }
        let palette_at = h.header_len + h.masks_len;
        let palette: Vec<[u8; 3]> = (0..h.palette_entries)
            .map(|i| {
                let p = palette_at + i * h.palette_entry_len;
                info.get(p..p + 3).map(|c| [c[2], c[1], c[0]])
            })
            .collect::<Option<_>>()?;
        let width = h.width as usize;
        let rows = h.height.unsigned_abs() as usize;
        let stride = (width * h.bit_count as usize).div_ceil(32) * 4;
        if bits.len() < stride.checked_mul(rows)? {
            return None;
        }
        Some(DibRows {
            width,
            rows,
            bottom_up: h.height > 0,
            bit_count: h.bit_count,
            stride,
            palette,
            bits,
        })
    }

    /// Row `y` (0 = top) as RGB into `out` (`width * 3` bytes).
    fn row(&self, y: usize, out: &mut [u8]) {
        let src_row = if self.bottom_up { self.rows - 1 - y } else { y };
        let src = &self.bits[src_row * self.stride..(src_row + 1) * self.stride];
        match self.bit_count {
            24 => {
                for (o, s) in out.chunks_exact_mut(3).zip(src.chunks_exact(3)) {
                    o.copy_from_slice(&[s[2], s[1], s[0]]);
                }
            }
            32 => {
                for (o, s) in out.chunks_exact_mut(3).zip(src.chunks_exact(4)) {
                    o.copy_from_slice(&[s[2], s[1], s[0]]);
                }
            }
            bpp => {
                let bpp = bpp as usize;
                let per_byte = 8 / bpp;
                let mask = (1u8 << bpp) - 1;
                for (x, o) in out.chunks_exact_mut(3).enumerate() {
                    let shift = 8 - bpp * (x % per_byte + 1);
                    let index = ((src[x / per_byte] >> shift) & mask) as usize;
                    o.copy_from_slice(&self.palette.get(index).copied().unwrap_or([0, 0, 0]));
                }
            }
        }
    }
}

/// The DIB as RGB, box-averaged down by a whole factor until its long edge
/// fits `max_edge`. One pass, one source row at a time: the full-size image
/// (8.6 MB for a 1735x1648 photo) is never held.
fn rasterize(dib: &DibRows, max_edge: u32) -> Rgb {
    let (w, h) = (dib.width, dib.rows);
    let k = (w.max(h) as u32).div_ceil(max_edge).max(1) as usize;
    let (nw, nh) = (w.div_ceil(k), h.div_ceil(k));
    let mut data = vec![0u8; nw * nh * 3];
    let mut row = vec![0u8; w * 3];
    if k == 1 {
        for y in 0..h {
            dib.row(y, &mut data[y * w * 3..(y + 1) * w * 3]);
        }
        return Rgb { width: w as u32, height: h as u32, data };
    }
    let mut acc = vec![0u32; nw * 3];
    for oy in 0..nh {
        acc.fill(0);
        let ys = oy * k..((oy + 1) * k).min(h);
        let rows_in = ys.len();
        for y in ys {
            dib.row(y, &mut row);
            for (a, block) in acc.chunks_exact_mut(3).zip(row.chunks(k * 3)) {
                for px in block.chunks_exact(3) {
                    a[0] += px[0] as u32;
                    a[1] += px[1] as u32;
                    a[2] += px[2] as u32;
                }
            }
        }
        let out = &mut data[oy * nw * 3..(oy + 1) * nw * 3];
        for (ox, (o, a)) in out.chunks_exact_mut(3).zip(acc.chunks_exact(3)).enumerate() {
            let n = (rows_in * k.min(w - ox * k)) as u32;
            for c in 0..3 {
                o[c] = ((a[c] + n / 2) / n) as u8;
            }
        }
    }
    Rgb { width: nw as u32, height: nh as u32, data }
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = flate2::Crc::new();
    crc.update(kind);
    crc.update(data);
    out.extend_from_slice(&crc.sum().to_be_bytes());
}

/// PNG row filter: 2 = Up.
const PNG_FILTER: u8 = 2;

/// An 8-bit RGB PNG.
pub(crate) fn encode_png(image: &Rgb) -> Vec<u8> {
    let stride = image.width as usize * 3;
    let mut filtered = Vec::with_capacity((stride + 1) * image.height as usize);
    for y in 0..image.height as usize {
        let row = &image.data[y * stride..(y + 1) * stride];
        filtered.push(PNG_FILTER);
        if y == 0 {
            filtered.extend_from_slice(row);
        } else {
            let prev = &image.data[(y - 1) * stride..y * stride];
            filtered.extend(row.iter().zip(prev).map(|(r, p)| r.wrapping_sub(*p)));
        }
    }
    let mut z = flate2::write::ZlibEncoder::new(
        Vec::with_capacity(filtered.len() / 2),
        flate2::Compression::new(3),
    );
    z.write_all(&filtered).expect("writing to a Vec cannot fail");
    let idat = z.finish().expect("writing to a Vec cannot fail");

    let mut out = Vec::with_capacity(idat.len() + 64);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&image.width.to_be_bytes());
    ihdr.extend_from_slice(&image.height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &idat);
    chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A 24-bit bottom-up DIB of `w`×`h`, pixel (x, y) = (x*40, y*40, 200).
    pub(crate) fn dib24(w: u32, h: u32) -> Vec<u8> {
        let stride = (w as usize * 3).div_ceil(4) * 4;
        let mut d = Vec::new();
        d.extend_from_slice(&40u32.to_le_bytes());
        d.extend_from_slice(&(w as i32).to_le_bytes());
        d.extend_from_slice(&(h as i32).to_le_bytes());
        d.extend_from_slice(&1u16.to_le_bytes());
        d.extend_from_slice(&24u16.to_le_bytes());
        d.extend_from_slice(&[0u8; 24]);
        for row in (0..h).rev() {
            let mut line = Vec::new();
            for x in 0..w {
                line.extend_from_slice(&[200, (row * 40) as u8, (x * 40) as u8]); // B, G, R
            }
            line.resize(stride, 0);
            d.extend_from_slice(&line);
        }
        d
    }

    fn record(function: u16, params: &[u8]) -> Vec<u8> {
        let mut r = Vec::new();
        r.extend_from_slice(&(((params.len() + 6) / 2) as u32).to_le_bytes());
        r.extend_from_slice(&function.to_le_bytes());
        r.extend_from_slice(params);
        r
    }

    /// A placeable WMF of `frame` logical units holding one DIBSTRETCHBLT of `dest`.
    pub(crate) fn wmf(frame: (i16, i16), dest: (i16, i16), dib: &[u8]) -> Vec<u8> {
        let mut d = vec![0xD7, 0xCD, 0xC6, 0x9A, 0, 0];
        for v in [0i16, 0, frame.0, frame.1] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        d.extend_from_slice(&[0u8; 8]);
        // 18-byte header: type 1, 9 words, version 0x300, size, objects, max record, 0
        d.extend_from_slice(&[1, 0, 9, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let mut p = 0x00CC_0020u32.to_le_bytes().to_vec();
        for v in [3i16, 4, 0, 0, dest.1, dest.0, 0, 0] {
            p.extend_from_slice(&v.to_le_bytes());
        }
        p.extend_from_slice(dib);
        if p.len() % 2 == 1 {
            p.push(0);
        }
        d.extend(record(0x0B41, &p));
        d.extend(record(0, &[]));
        d
    }

    fn inflate_rows(png: &[u8]) -> (u32, u32, Vec<u8>) {
        use std::io::Read;
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let w = u32::from_be_bytes(png[16..20].try_into().unwrap());
        let h = u32::from_be_bytes(png[20..24].try_into().unwrap());
        let len = u32::from_be_bytes(png[33..37].try_into().unwrap()) as usize;
        assert_eq!(&png[37..41], b"IDAT");
        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(&png[41..41 + len]).read_to_end(&mut raw).unwrap();
        // Undo the row filters (None, Sub, Up, Average, Paeth).
        let stride = w as usize * 3;
        let mut out = vec![0u8; stride * h as usize];
        for y in 0..h as usize {
            let filter = raw[y * (stride + 1)];
            for i in 0..stride {
                let a = if i >= 3 { out[y * stride + i - 3] } else { 0 };
                let b = if y > 0 { out[(y - 1) * stride + i] } else { 0 };
                let c = if y > 0 && i >= 3 { out[(y - 1) * stride + i - 3] } else { 0 };
                let predictor = match filter {
                    0 => 0,
                    1 => a,
                    2 => b,
                    3 => ((a as u16 + b as u16) / 2) as u8,
                    4 => {
                        let p = a as i16 + b as i16 - c as i16;
                        let (pa, pb, pc) =
                            ((p - a as i16).abs(), (p - b as i16).abs(), (p - c as i16).abs());
                        if pa <= pb && pa <= pc {
                            a
                        } else if pb <= pc {
                            b
                        } else {
                            c
                        }
                    }
                    f => panic!("bad filter {f}"),
                };
                out[y * stride + i] = raw[y * (stride + 1) + 1 + i].wrapping_add(predictor);
            }
        }
        (w, h, out)
    }

    #[test]
    fn a_bitmap_wmf_becomes_a_png_with_the_same_pixels() {
        let png = raster_png("image/wmf", &wmf((3, 4), (3, 4), &dib24(3, 4))).unwrap();
        let (w, h, rgb) = inflate_rows(&png);
        assert_eq!((w, h), (3, 4));
        // Top-left first (the DIB is stored bottom-up), RGB order.
        assert_eq!(&rgb[..3], &[0, 0, 200]);
        assert_eq!(&rgb[rgb.len() - 3..], &[80, 120, 200]);
    }

    #[test]
    fn a_small_bitmap_in_a_bigger_drawing_is_not_the_picture() {
        // A 3x4 icon in a 100x100 frame: a vector drawing with a logo in it.
        assert!(raster_png("image/x-wmf", &wmf((100, 100), (3, 4), &dib24(3, 4))).is_none());
    }

    #[test]
    fn big_bitmaps_are_box_averaged_to_the_long_edge_cap() {
        // 9x4 capped at 4: factor 3, so 3x2 out; each output pixel averages a
        // 3x3 block (the last row of blocks has only one source row).
        let dib = dib24(9, 4);
        let (info, bits) = split_packed_dib(&dib).unwrap();
        let small = rasterize(&DibRows::new(info, bits).unwrap(), 4);
        assert_eq!((small.width, small.height), (3, 2));
        // Top-left block: R = x*40 over x 0..3 -> 40; G = y*40 over y 0..3 -> 40.
        assert_eq!(&small.data[..3], &[40, 40, 200]);
        // Bottom-right block: x 6..9 -> R 280 wraps per byte (6*40=240, 7*40=24, 8*40=64).
        let r = ((240u32 + 24 + 64) as f64 / 3.0).round() as u8;
        assert_eq!(&small.data[small.data.len() - 3..], &[r, 120, 200]);
        // A small picture is left alone.
        let full = rasterize(&DibRows::new(info, bits).unwrap(), MAX_EDGE);
        assert_eq!((full.width, full.height), (9, 4));
    }

    #[test]
    fn garbage_is_refused_not_panicked_on() {
        assert!(raster_png("image/wmf", b"not a metafile").is_none());
        assert!(raster_png("image/emf", &[1, 0, 0, 0, 255, 255, 255, 255]).is_none());
        let mut truncated = wmf((3, 4), (3, 4), &dib24(3, 4));
        truncated.truncate(truncated.len() - 20);
        assert!(raster_png("image/wmf", &truncated).is_none());
    }
}
