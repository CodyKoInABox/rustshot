//! Multi-threaded PNG writer for the default and best save modes.
//!
//! The png crate compresses one zlib stream on one thread, which makes a 4K
//! screenshot take hundreds of milliseconds at the default level. Here the
//! image is cut into horizontal bands of rows. Each band is filtered
//! (adaptive, same per-row heuristic as libpng) and deflated on its own
//! thread, ending in a sync flush so the raw deflate streams concatenate on a
//! byte boundary. The zlib header and trailer are added once, with the Adler-32
//! of the whole filtered image combined from the per-band checksums. The result
//! is an ordinary PNG with one zlib stream, readable by every decoder.
//!
//! The only cost is that a band cannot reference pixels from the band above
//! (a few hundred bytes per band on typical screenshots).

use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
    thread,
};

use flate2::{Compress, FlushCompress, Status};

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
/// Raw (unfiltered) bytes per band. Smaller bands balance uneven content
/// better, larger bands lose less history across band edges.
/// Filtered bytes handed to fdeflate at a time, small enough to stay in cache.
const FDEFLATE_CHUNK: usize = 64 * 1024;

const BAND_BYTES: usize = 1 << 20;
/// Longest IDAT chunk written. Any size up to 2^31-1 is legal; this keeps
/// streaming decoders happy.
const IDAT_MAX: usize = 256 * 1024;
const ADLER_BASE: u32 = 65_521;

/// Pixel samples handed to [`encode_png`], and the color type they are stored as.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Pixels<'a> {
    /// Packed 8-bit RGB, stored as RGB.
    Rgb(&'a [u8]),
    /// Packed 8-bit RGBA, stored as RGBA.
    Rgba(&'a [u8]),
    /// Packed 8-bit RGBA whose alpha is ignored, stored as RGB. The alpha
    /// drop happens inside the band workers, so there is no separate repack.
    OpaqueRgba(&'a [u8]),
}

impl Pixels<'_> {
    const fn samples(&self) -> &[u8] {
        match self {
            Pixels::Rgb(samples) | Pixels::Rgba(samples) | Pixels::OpaqueRgba(samples) => samples,
        }
    }

    /// Bytes per pixel in the source buffer.
    const fn source_bytes(&self) -> usize {
        match self {
            Pixels::Rgb(_) => 3,
            Pixels::Rgba(_) | Pixels::OpaqueRgba(_) => 4,
        }
    }

    /// Bytes per pixel in the PNG.
    const fn stored_bytes(&self) -> usize {
        match self {
            Pixels::Rgb(_) | Pixels::OpaqueRgba(_) => 3,
            Pixels::Rgba(_) => 4,
        }
    }

    const fn color_type(&self) -> u8 {
        match self {
            Pixels::Rgb(_) | Pixels::OpaqueRgba(_) => 2,
            Pixels::Rgba(_) => 6,
        }
    }
}

/// How each row picks its PNG filter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Filtering {
    /// Tries None, Sub, Up, Average and Paeth and keeps the one with the
    /// smallest sum of absolute residuals (libpng's heuristic). Best size.
    Adaptive,
    /// Always Sub. Much cheaper, and a fine pairing with a fast deflate level.
    Sub,
}

/// The deflate engine for [`encode_png`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Compression {
    /// zlib (miniz_oxide) at a level in 1..=9.
    Zlib(u8),
    /// fdeflate's ultra-fast mode: one fixed Huffman table with literals and zero runs only. Roughly
    /// twice as fast as zlib level 1 per thread, but larger files on most content, so it
    /// suits few cores where the threads cannot make up the difference.
    Fdeflate,
}

/// Compression settings for [`encode_png`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Settings {
    pub compression: Compression,
    /// Worker cap, clamped to the number of bands. The output does not depend on it.
    pub threads: usize,
    pub filtering: Filtering,
}

/// Encodes 8-bit pixels as a PNG tagged sRGB (perceptual).
#[must_use]
pub fn encode_png(width: u32, height: u32, pixels: Pixels<'_>, settings: Settings) -> Vec<u8> {
    encode_png_with_band_bytes(width, height, pixels, settings, BAND_BYTES)
}

fn encode_png_with_band_bytes(
    width: u32,
    height: u32,
    pixels: Pixels<'_>,
    settings: Settings,
    band_bytes: usize,
) -> Vec<u8> {
    let Settings {
        compression,
        threads,
        ..
    } = settings;
    let source_stride = width as usize * pixels.source_bytes();
    let stride = width as usize * pixels.stored_bytes();
    let rows = height as usize;
    assert_eq!(
        pixels.samples().len(),
        source_stride * rows,
        "pixel buffer size mismatch"
    );

    let band_rows = (band_bytes / stride.max(1)).clamp(1, rows.max(1));
    let band_count = rows.div_ceil(band_rows).max(1);
    let workers = threads.clamp(1, band_count);

    let results: Mutex<Vec<Option<Band>>> = Mutex::new((0..band_count).map(|_| None).collect());
    let next = AtomicUsize::new(0);
    let work = || {
        let mut buffer = Vec::new();
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            if index >= band_count {
                break;
            }
            let first = index * band_rows;
            let last = (first + band_rows).min(rows);
            let band = compress_band(
                pixels,
                width as usize,
                first..last,
                settings,
                index + 1 == band_count,
                &mut buffer,
            );
            results.lock().unwrap_or_else(|e| e.into_inner())[index] = Some(band);
        }
    };
    if workers == 1 {
        work();
    } else {
        thread::scope(|scope| {
            for _ in 0..workers - 1 {
                scope.spawn(work);
            }
            work();
        });
    }

    let bands: Vec<Band> = results
        .into_inner()
        .unwrap_or_else(|e| e.into_inner())
        .into_iter()
        .flatten()
        .collect();
    let mut adler = 1_u32;
    for band in &bands {
        adler = adler32_combine(adler, band.adler, band.raw_len);
    }
    let header = zlib_header(compression);
    let trailer = adler.to_be_bytes();
    let pieces = std::iter::once(&header[..])
        .chain(bands.iter().map(|band| &band.deflate[..]))
        .chain(std::iter::once(&trailer[..]));
    let zlib_len = 6 + bands.iter().map(|b| b.deflate.len()).sum::<usize>();

    let mut out = Vec::with_capacity(zlib_len + zlib_len / IDAT_MAX * 12 + 128);
    out.extend_from_slice(PNG_SIGNATURE);
    let mut ihdr = [0_u8; 13];
    ihdr[..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = pixels.color_type();
    write_chunk(&mut out, *b"IHDR", &ihdr);
    write_chunk(&mut out, *b"sRGB", &[0]);
    write_idat_chunks(&mut out, pieces);
    write_chunk(&mut out, *b"IEND", &[]);
    out
}

struct Band {
    deflate: Vec<u8>,
    adler: u32,
    raw_len: usize,
}

fn compress_band(
    pixels: Pixels<'_>,
    width: usize,
    rows: std::ops::Range<usize>,
    settings: Settings,
    is_last: bool,
    buffer: &mut Vec<u8>,
) -> Band {
    let Settings {
        compression,
        filtering,
        ..
    } = settings;
    let stride = width * pixels.stored_bytes();
    let raw_len = rows.len() * (stride + 1);
    match compression {
        Compression::Zlib(level) => {
            // The whole band is filtered first, then deflated in one go.
            buffer.clear();
            buffer.reserve(raw_len);
            filter_band(
                pixels,
                width,
                rows,
                filtering,
                buffer,
                usize::MAX,
                &mut |_| {},
            );
            let deflate = deflate_zlib(buffer, level, is_last);
            let mut hasher = simd_adler32::Adler32::new();
            hasher.write(buffer);
            Band {
                deflate,
                adler: hasher.finish(),
                raw_len,
            }
        }
        Compression::Fdeflate => {
            // Rows are filtered a chunk at a time and deflated while still in cache.
            let mut compressor =
                fdeflate::Compressor::new(SkipHeader::new(Vec::with_capacity(raw_len / 2 + 128)))
                    .expect("in-memory fdeflate cannot fail");
            filter_band(
                pixels,
                width,
                rows,
                filtering,
                buffer,
                FDEFLATE_CHUNK,
                &mut |chunk| {
                    compressor
                        .write_data(chunk)
                        .expect("in-memory fdeflate cannot fail");
                },
            );
            let mut stream = compressor
                .finish()
                .expect("in-memory fdeflate cannot fail")
                .0;
            let trailer = stream.len() - 4;
            let adler = u32::from_be_bytes(stream[trailer..].try_into().expect("four bytes"));
            stream.truncate(trailer);
            Band {
                deflate: splice_fdeflate(stream, is_last),
                adler,
                raw_len,
            }
        }
    }
}

/// Filters `rows` into `buffer`. Whenever it holds `flush_at` bytes or more, `sink` receives
/// the bytes and the buffer is emptied; whatever is left at the end goes to `sink` too, except
/// that with `usize::MAX` the whole band stays in `buffer` and `sink` is never called.
fn filter_band(
    pixels: Pixels<'_>,
    width: usize,
    rows: std::ops::Range<usize>,
    filtering: Filtering,
    buffer: &mut Vec<u8>,
    flush_at: usize,
    sink: &mut dyn FnMut(&[u8]),
) {
    let bpp = pixels.stored_bytes();
    let stride = width * bpp;
    let mut flush = |buffer: &mut Vec<u8>, force: bool| {
        if flush_at != usize::MAX && (force || buffer.len() >= flush_at) && !buffer.is_empty() {
            sink(buffer);
            buffer.clear();
        }
    };
    if filtering == Filtering::Sub {
        // Sub needs no row above, so each row is filtered straight into the output. Rows that
        // already have the PNG layout are read in place, the others are repacked first.
        let mut packed = match pixels {
            Pixels::OpaqueRgba(_) => vec![0_u8; stride],
            _ => Vec::new(),
        };
        for row in rows {
            let source = match pixels {
                Pixels::Rgb(samples) | Pixels::Rgba(samples) => {
                    &samples[row * stride..(row + 1) * stride]
                }
                Pixels::OpaqueRgba(_) => {
                    load_row(pixels, width, row, &mut packed);
                    &packed[..]
                }
            };
            buffer.push(1);
            buffer.extend_from_slice(&source[..bpp]);
            buffer.extend(
                source[bpp..]
                    .iter()
                    .zip(source)
                    .map(|(&value, &left)| value.wrapping_sub(left)),
            );
            flush(buffer, false);
        }
    } else {
        let mut scratch = FilterScratch::new(stride);
        let mut previous = vec![0_u8; stride];
        let mut current = vec![0_u8; stride];
        // The row above the band was not filtered here, but it is the filter's reference.
        let first = rows.start;
        if first > 0 {
            load_row(pixels, width, first - 1, &mut previous);
        }
        for row in rows {
            load_row(pixels, width, row, &mut current);
            scratch.filter_row(filtering, bpp, &previous, &current, buffer);
            std::mem::swap(&mut previous, &mut current);
            flush(buffer, false);
        }
    }
    flush(buffer, true);
}

/// A writer that drops the first two bytes (fdeflate's zlib header).
struct SkipHeader(Vec<u8>, usize);

impl SkipHeader {
    fn new(inner: Vec<u8>) -> Self {
        Self(inner, 2)
    }
}

impl std::io::Write for SkipHeader {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let skip = self.1.min(bytes.len());
        self.1 -= skip;
        self.0.extend_from_slice(&bytes[skip..]);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Copies row `row` into `out` in the stored layout (dropping alpha when asked).
fn load_row(pixels: Pixels<'_>, width: usize, row: usize, out: &mut [u8]) {
    match pixels {
        Pixels::Rgb(samples) => {
            out.copy_from_slice(&samples[row * width * 3..(row + 1) * width * 3]);
        }
        Pixels::Rgba(samples) => {
            out.copy_from_slice(&samples[row * width * 4..(row + 1) * width * 4]);
        }
        Pixels::OpaqueRgba(samples) => {
            let source = &samples[row * width * 4..(row + 1) * width * 4];
            for (rgba, rgb) in source
                .as_chunks::<4>()
                .0
                .iter()
                .zip(out.as_chunks_mut::<3>().0)
            {
                *rgb = [rgba[0], rgba[1], rgba[2]];
            }
        }
    }
}

/// Raw deflate of one band, ending in a sync flush unless it is the last band.
fn deflate_zlib(filtered: &[u8], level: u8, is_last: bool) -> Vec<u8> {
    let mut compressor = Compress::new(flate2::Compression::new(u32::from(level)), false);
    let mut deflate = Vec::with_capacity(filtered.len() / 4 + 64);
    let flush = if is_last {
        FlushCompress::Finish
    } else {
        FlushCompress::Sync
    };
    loop {
        if deflate.capacity() - deflate.len() < 1024 {
            deflate.reserve(deflate.capacity().max(4096));
        }
        let consumed_before = compressor.total_in();
        let status = compressor
            .compress_vec(&filtered[consumed_before as usize..], &mut deflate, flush)
            .expect("in-memory deflate cannot fail");
        let finished = match status {
            Status::StreamEnd => true,
            // A sync flush is complete once all input is consumed and the
            // output buffer was not the limiting factor.
            Status::Ok | Status::BufError => {
                !is_last
                    && compressor.total_in() as usize == filtered.len()
                    && deflate.capacity() > deflate.len()
            }
        };
        if finished {
            break;
        }
    }
    deflate
}

/// Turns one fdeflate band (header and Adler-32 already cut off) into a piece that
/// concatenates with the next band.
///
/// fdeflate writes one dynamic-Huffman block marked final, an end-of-block code and zero
/// padding to a byte. For every band but the last the final flag is cleared and an empty
/// stored block (the marker a zlib sync flush emits) is appended, so the next band starts on a
/// byte boundary. The end-of-block code ends in a 1 bit, so the last set bit of the stream
/// gives the exact padding length, which decides whether the stored block's 3-bit header
/// needs one more byte.
fn splice_fdeflate(mut stream: Vec<u8>, is_last: bool) -> Vec<u8> {
    if is_last {
        return stream;
    }
    debug_assert_eq!(stream[0] & 1, 1, "fdeflate marks its only block final");
    stream[0] &= !1;
    if end_padding_bits(&stream) < 3 {
        stream.push(0);
    }
    stream.extend_from_slice(&[0, 0, 0xff, 0xff]);
    stream
}

/// Zero bits that pad a raw deflate block to a byte boundary.
fn end_padding_bits(stream: &[u8]) -> usize {
    let last = stream
        .iter()
        .rposition(|&byte| byte != 0)
        .expect("the end-of-block code ends in a set bit");
    let bits = last * 8 + (8 - stream[last].leading_zeros() as usize);
    (8 - bits % 8) % 8
}

fn zlib_header(compression: Compression) -> [u8; 2] {
    let level = match compression {
        Compression::Zlib(level) => level,
        // fdeflate's own header: fastest-compression hint.
        Compression::Fdeflate => 0,
    };
    // CMF: deflate with a 32 KiB window. FLG's top bits only hint the level;
    // the low 5 bits make the pair a multiple of 31.
    let cmf = 0x78_u16;
    let hint: u16 = match level {
        0..=1 => 0,
        2..=5 => 1,
        6 => 2,
        _ => 3,
    };
    let mut flg = hint << 6;
    flg += 31 - (cmf * 256 + flg) % 31;
    [cmf as u8, flg as u8]
}

/// Adler-32 of `a` followed by `b`, given each checksum and the length of `b` (zlib's
/// adler32_combine).
fn adler32_combine(first: u32, second: u32, second_len: usize) -> u32 {
    let remainder = (second_len % ADLER_BASE as usize) as u32;
    let mut sum1 = first & 0xffff;
    let mut sum2 = (remainder * sum1) % ADLER_BASE;
    sum1 += (second & 0xffff) + ADLER_BASE - 1;
    sum2 += ((first >> 16) & 0xffff) + ((second >> 16) & 0xffff) + ADLER_BASE - remainder;
    if sum1 >= ADLER_BASE {
        sum1 -= ADLER_BASE;
    }
    if sum1 >= ADLER_BASE {
        sum1 -= ADLER_BASE;
    }
    if sum2 >= ADLER_BASE << 1 {
        sum2 -= ADLER_BASE << 1;
    }
    if sum2 >= ADLER_BASE {
        sum2 -= ADLER_BASE;
    }
    sum1 | (sum2 << 16)
}

/// Writes the concatenation of `pieces` as IDAT chunks of at most `IDAT_MAX` bytes, copying
/// each byte once.
fn write_idat_chunks<'a>(out: &mut Vec<u8>, pieces: impl Iterator<Item = &'a [u8]>) {
    let mut open: Option<usize> = None;
    let finish = |out: &mut Vec<u8>, start: usize| {
        let len = out.len() - start - 8;
        out[start..start + 4].copy_from_slice(&(len as u32).to_be_bytes());
        let crc = crc32fast::hash(&out[start + 4..]);
        out.extend_from_slice(&crc.to_be_bytes());
    };
    for mut piece in pieces {
        while !piece.is_empty() {
            let start = *open.get_or_insert_with(|| {
                let start = out.len();
                out.extend_from_slice(&[0, 0, 0, 0]);
                out.extend_from_slice(b"IDAT");
                start
            });
            let room = IDAT_MAX - (out.len() - start - 8);
            let (now, rest) = piece.split_at(piece.len().min(room));
            out.extend_from_slice(now);
            piece = rest;
            if out.len() - start - 8 == IDAT_MAX {
                finish(out, start);
                open = None;
            }
        }
    }
    if let Some(start) = open {
        finish(out, start);
    }
}

fn write_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let mut crc = crc32fast::Hasher::new();
    crc.update(&kind);
    crc.update(data);
    out.extend_from_slice(&crc.finalize().to_be_bytes());
}

/// Per-row candidate buffers for the adaptive filter.
struct FilterScratch {
    candidates: [Vec<u8>; 4],
}

impl FilterScratch {
    fn new(stride: usize) -> Self {
        Self {
            candidates: std::array::from_fn(|_| vec![0; stride]),
        }
    }

    /// Appends the filter type byte and the filtered row that minimizes the
    /// sum of absolute (signed) residuals, libpng's heuristic.
    fn filter_row(
        &mut self,
        filtering: Filtering,
        bpp: usize,
        previous: &[u8],
        current: &[u8],
        out: &mut Vec<u8>,
    ) {
        let [sub, up, average, paeth] = &mut self.candidates;
        // One simple loop per filter so each vectorizes on its own.
        sub[..bpp].copy_from_slice(&current[..bpp]);
        for ((out, &value), &left) in sub[bpp..].iter_mut().zip(&current[bpp..]).zip(current) {
            *out = value.wrapping_sub(left);
        }
        if filtering == Filtering::Sub {
            out.push(1);
            out.extend_from_slice(sub);
            return;
        }
        for ((out, &value), &above) in up.iter_mut().zip(current).zip(previous) {
            *out = value.wrapping_sub(above);
        }
        // The first pixel has no left or up-left neighbour (they read as zero).
        for i in 0..bpp {
            average[i] = current[i].wrapping_sub(previous[i] / 2);
            paeth[i] = current[i].wrapping_sub(previous[i]);
        }
        for i in bpp..current.len() {
            let (left, above, up_left) = (current[i - bpp], previous[i], previous[i - bpp]);
            average[i] = current[i].wrapping_sub(((u16::from(left) + u16::from(above)) / 2) as u8);
            paeth[i] = current[i].wrapping_sub(paeth_predictor(left, above, up_left));
        }
        let mut best_type = 0_u8;
        let mut best_cost = cost(current);
        for (kind, row) in [(1_u8, &*sub), (2, &*up), (3, &*average), (4, &*paeth)] {
            let candidate = cost(row);
            if candidate < best_cost {
                best_cost = candidate;
                best_type = kind;
            }
        }
        out.push(best_type);
        out.extend_from_slice(match best_type {
            0 => current,
            1 => sub,
            2 => up,
            3 => average,
            _ => paeth,
        });
    }
}

fn cost(row: &[u8]) -> u64 {
    // Rows are at most a few tens of KB of u8, so per-chunk u32 sums cannot overflow
    // and let the compiler vectorize the inner loop.
    row.chunks(4096)
        .map(|chunk| {
            chunk
                .iter()
                .map(|&byte| u32::from((byte as i8).unsigned_abs()))
                .sum::<u32>()
        })
        .map(u64::from)
        .sum()
}

fn paeth_predictor(left: u8, above: u8, up_left: u8) -> u8 {
    let (a, b, c) = (i16::from(left), i16::from(above), i16::from(up_left));
    let p = a + b - c;
    let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
    if pa <= pb && pa <= pc {
        left
    } else if pb <= pc {
        above
    } else {
        up_left
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(len: usize) -> Vec<u8> {
        let mut state = 0x1234_5678_u32;
        (0..len)
            .map(|i| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                // Mix flat runs and noise so every filter type gets exercised.
                if (i / 97) % 3 == 0 {
                    (i / 13) as u8
                } else {
                    (state >> 24) as u8
                }
            })
            .collect()
    }

    fn settings(level: u8, threads: usize) -> Settings {
        Settings {
            compression: Compression::Zlib(level),
            threads,
            filtering: Filtering::Adaptive,
        }
    }

    fn decode(png: &[u8]) -> (u32, u32, Vec<u8>) {
        let image = image::load_from_memory(png).unwrap();
        (image.width(), image.height(), image.to_rgba8().into_raw())
    }

    #[test]
    fn adler_combine_matches_whole_buffer() {
        let data = noise(200_000);
        let whole = {
            let mut h = simd_adler32::Adler32::new();
            h.write(&data);
            h.finish()
        };
        for split in [0, 1, 65_520, 65_521, 100_000, 199_999, 200_000] {
            let (a, b) = data.split_at(split);
            let sum = |bytes: &[u8]| {
                let mut h = simd_adler32::Adler32::new();
                h.write(bytes);
                h.finish()
            };
            assert_eq!(
                adler32_combine(sum(a), sum(b), b.len()),
                whole,
                "split {split}"
            );
        }
    }

    #[test]
    fn zlib_header_is_valid() {
        assert_eq!(zlib_header(Compression::Fdeflate), [0x78, 0x01]);
        for level in 1..=9 {
            let [cmf, flg] = zlib_header(Compression::Zlib(level));
            assert_eq!(cmf & 0x0f, 8);
            assert_eq!((u16::from(cmf) * 256 + u16::from(flg)) % 31, 0);
        }
    }

    #[test]
    fn multi_band_png_round_trips_for_every_thread_count() {
        // 700 rows of 2000 px RGB = 4.2 MB, which is several bands.
        let (width, height) = (2000_u32, 700_u32);
        let pixels = noise(width as usize * height as usize * 3);
        let expected: Vec<u8> = pixels
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect();
        let mut previous: Option<Vec<u8>> = None;
        for threads in [1, 2, 3, 8] {
            let png = encode_png(width, height, Pixels::Rgb(&pixels), settings(6, threads));
            assert_eq!(decode(&png), (width, height, expected.clone()));
            if let Some(previous) = &previous {
                assert_eq!(previous, &png, "output must not depend on thread count");
            }
            previous = Some(png);
        }
    }

    #[test]
    fn rgba_and_tiny_images_round_trip() {
        for (width, height) in [(1_u32, 1_u32), (2, 1), (1, 5), (37, 11), (300, 3)] {
            let pixels = noise(width as usize * height as usize * 4);
            for level in [1, 6, 9] {
                let png = encode_png(width, height, Pixels::Rgba(&pixels), settings(level, 4));
                assert_eq!(
                    decode(&png),
                    (width, height, pixels.clone()),
                    "{width}x{height} L{level}"
                );
            }
        }
    }

    #[test]
    fn png_crate_reads_every_band_boundary_with_strict_checks() {
        let (width, height) = (1500_u32, 900_u32);
        let pixels = noise(width as usize * height as usize * 4);
        let png = encode_png(width, height, Pixels::Rgba(&pixels), settings(6, 4));
        let mut reader = png::Decoder::new(std::io::Cursor::new(&png))
            .read_info()
            .unwrap();
        let mut buffer = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buffer).unwrap();
        assert_eq!(&buffer[..info.buffer_size()], &pixels[..]);
        reader.finish().unwrap();
    }

    #[test]
    fn opaque_rgba_is_stored_as_rgb_whatever_the_alpha() {
        let (width, height) = (1200_u32, 500_u32);
        let rgba = noise(width as usize * height as usize * 4);
        let rgb: Vec<u8> = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect();
        for filtering in [Filtering::Adaptive, Filtering::Sub] {
            let settings = Settings {
                compression: Compression::Zlib(1),
                threads: 3,
                filtering,
            };
            let from_rgba = encode_png(width, height, Pixels::OpaqueRgba(&rgba), settings);
            let from_rgb = encode_png(width, height, Pixels::Rgb(&rgb), settings);
            assert_eq!(from_rgba, from_rgb, "{filtering:?}");
            let expected: Vec<u8> = rgb
                .chunks(3)
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect();
            assert_eq!(decode(&from_rgba), (width, height, expected));
        }
    }

    /// Content with long zero runs, flat areas and noise, so fdeflate's run coding and literals
    /// both appear in the same band.
    fn runs_and_noise(len: usize, seed: u32) -> Vec<u8> {
        let mut state = seed | 1;
        (0..len)
            .map(|i| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                match (i / 61 + seed as usize) % 4 {
                    0 => 0,
                    1 => (i / 7) as u8,
                    _ => (state >> 24) as u8,
                }
            })
            .collect()
    }

    fn fdeflate_settings(threads: usize) -> Settings {
        Settings {
            compression: Compression::Fdeflate,
            threads,
            filtering: Filtering::Sub,
        }
    }

    #[test]
    fn fdeflate_bands_splice_into_a_valid_stream_for_every_padding() {
        // Tiny bands and many image shapes make the end-of-block code land on every bit
        // offset, so each padding length (0 to 7 bits) is spliced at least once.
        let mut seen = [false; 8];
        for width in 1..=40_u32 {
            for height in [2_u32, 3, 7, 19] {
                let pixels =
                    runs_and_noise(width as usize * height as usize * 3, width * 31 + height);
                let png = encode_png_with_band_bytes(
                    width,
                    height,
                    Pixels::Rgb(&pixels),
                    fdeflate_settings(3),
                    width as usize * 3 * 2,
                );
                let expected: Vec<u8> = pixels
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .flat_map(|p| [p[0], p[1], p[2], 255])
                    .collect();
                assert_eq!(decode(&png), (width, height, expected), "{width}x{height}");
                let mut reader = png::Decoder::new(std::io::Cursor::new(&png))
                    .read_info()
                    .unwrap();
                let mut buffer = vec![0; reader.output_buffer_size().unwrap()];
                reader.next_frame(&mut buffer).unwrap();
                assert_eq!(buffer, pixels);
                reader.finish().unwrap();
                seen[padding_of_first_band(width, &pixels)] = true;
            }
        }
        assert!(seen.iter().all(|&hit| hit), "paddings covered: {seen:?}");
    }

    /// Padding of the first band (two rows) as the encoder produces it.
    fn padding_of_first_band(width: u32, pixels: &[u8]) -> usize {
        let stride = width as usize * 3;
        let mut filtered = Vec::new();
        let mut scratch = FilterScratch::new(stride);
        let zero = vec![0; stride];
        scratch.filter_row(Filtering::Sub, 3, &zero, &pixels[..stride], &mut filtered);
        scratch.filter_row(
            Filtering::Sub,
            3,
            &pixels[..stride],
            &pixels[stride..2 * stride],
            &mut filtered,
        );
        let mut compressor = fdeflate::Compressor::new(SkipHeader::new(Vec::new())).unwrap();
        compressor.write_data(&filtered).unwrap();
        let mut stream = compressor.finish().unwrap().0;
        stream.truncate(stream.len() - 4);
        end_padding_bits(&stream)
    }

    #[test]
    fn fdeflate_output_is_independent_of_thread_count_and_round_trips() {
        let (width, height) = (1800_u32, 800_u32);
        let pixels = runs_and_noise(width as usize * height as usize * 4, 9);
        let expected: Vec<u8> = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect();
        let reference = encode_png(
            width,
            height,
            Pixels::OpaqueRgba(&pixels),
            fdeflate_settings(1),
        );
        assert_eq!(decode(&reference), (width, height, expected));
        for threads in [2, 4, 8] {
            let png = encode_png(
                width,
                height,
                Pixels::OpaqueRgba(&pixels),
                fdeflate_settings(threads),
            );
            assert!(png == reference, "{threads} threads");
        }
    }

    #[test]
    fn fdeflate_handles_all_zero_and_one_pixel_images() {
        for (width, height) in [(1_u32, 1_u32), (64, 64), (2000, 600)] {
            let pixels = vec![0_u8; width as usize * height as usize * 3];
            let png = encode_png(width, height, Pixels::Rgb(&pixels), fdeflate_settings(4));
            let (w, h, rgba) = decode(&png);
            assert_eq!((w, h), (width, height));
            assert!(rgba.as_chunks::<4>().0.iter().all(|p| *p == [0, 0, 0, 255]));
        }
    }
}
