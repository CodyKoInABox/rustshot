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

use flate2::{Compress, Compression, FlushCompress, Status};

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
/// Raw (unfiltered) bytes per band. Smaller bands balance uneven content
/// better, larger bands lose less history across band edges.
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

/// Compression settings for [`encode_png`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Settings {
    /// zlib level in 1..=9.
    pub level: u8,
    /// Worker cap, clamped to the number of bands. The output does not depend on it.
    pub threads: usize,
    pub filtering: Filtering,
}

/// Encodes 8-bit pixels as a PNG tagged sRGB (perceptual).
#[must_use]
pub fn encode_png(width: u32, height: u32, pixels: Pixels<'_>, settings: Settings) -> Vec<u8> {
    let Settings { level, threads, .. } = settings;
    let source_stride = width as usize * pixels.source_bytes();
    let stride = width as usize * pixels.stored_bytes();
    let rows = height as usize;
    assert_eq!(
        pixels.samples().len(),
        source_stride * rows,
        "pixel buffer size mismatch"
    );

    let band_rows = (BAND_BYTES / stride.max(1)).clamp(1, rows.max(1));
    let band_count = rows.div_ceil(band_rows).max(1);
    let workers = threads.clamp(1, band_count);

    let results: Mutex<Vec<Option<Band>>> = Mutex::new((0..band_count).map(|_| None).collect());
    let next = AtomicUsize::new(0);
    let work = || loop {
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
        );
        results.lock().unwrap_or_else(|e| e.into_inner())[index] = Some(band);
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

    let bands = results.into_inner().unwrap_or_else(|e| e.into_inner());
    let mut zlib = Vec::with_capacity(
        bands
            .iter()
            .flatten()
            .map(|b| b.deflate.len())
            .sum::<usize>()
            + 6,
    );
    zlib.extend_from_slice(&zlib_header(level));
    let mut adler = 1_u32;
    for band in bands.into_iter().flatten() {
        zlib.extend_from_slice(&band.deflate);
        adler = adler32_combine(adler, band.adler, band.raw_len);
    }
    zlib.extend_from_slice(&adler.to_be_bytes());

    let mut out = Vec::with_capacity(zlib.len() + zlib.len() / IDAT_MAX * 12 + 128);
    out.extend_from_slice(PNG_SIGNATURE);
    let mut ihdr = [0_u8; 13];
    ihdr[..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = pixels.color_type();
    write_chunk(&mut out, *b"IHDR", &ihdr);
    write_chunk(&mut out, *b"sRGB", &[0]);
    for chunk in zlib.chunks(IDAT_MAX) {
        write_chunk(&mut out, *b"IDAT", chunk);
    }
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
) -> Band {
    let Settings {
        level, filtering, ..
    } = settings;
    let bpp = pixels.stored_bytes();
    let stride = width * bpp;
    let mut filtered = Vec::with_capacity(rows.len() * (stride + 1));
    let mut scratch = FilterScratch::new(stride);
    let mut previous = vec![0_u8; stride];
    let mut current = vec![0_u8; stride];
    // The row above the band was not filtered here, but it is the filter's reference.
    let first = rows.start;
    if first > 0 {
        load_row(pixels, width, first - 1, &mut previous);
    }
    for row in rows.clone() {
        load_row(pixels, width, row, &mut current);
        scratch.filter_row(filtering, bpp, &previous, &current, &mut filtered);
        std::mem::swap(&mut previous, &mut current);
    }

    let mut compressor = Compress::new(Compression::new(u32::from(level)), false);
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
    let adler = {
        let mut hasher = simd_adler32::Adler32::new();
        hasher.write(&filtered);
        hasher.finish()
    };
    Band {
        deflate,
        adler,
        raw_len: filtered.len(),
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

fn zlib_header(level: u8) -> [u8; 2] {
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
            level,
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
        for level in 1..=9 {
            let [cmf, flg] = zlib_header(level);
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
                level: 1,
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
}
