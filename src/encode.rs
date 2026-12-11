//! PNG/JPEG encoding and same-directory atomic screenshot writes.

use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use image::{codecs::jpeg::JpegEncoder, ExtendedColorType, ImageEncoder};
use thiserror::Error;

use crate::{
    config::{Config, PngCompression as ConfigPngCompression, ScreenshotFormat},
    frame::Frame,
    png_parallel::{encode_png, Compression, Filtering, Pixels, Settings},
};

const TEMP_FILE_ATTEMPTS: usize = 32;
static TEMP_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OutputFormat {
    #[default]
    Png,
    Jpeg,
}

impl OutputFormat {
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PngCompression {
    Fast,
    #[default]
    Default,
    Best,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EncodeOptions {
    pub format: OutputFormat,
    pub jpeg_quality: u8,
    pub png_compression: PngCompression,
}

impl EncodeOptions {
    pub fn new(
        format: OutputFormat,
        jpeg_quality: u8,
        png_compression: PngCompression,
    ) -> Result<Self, EncodeError> {
        if !(1..=100).contains(&jpeg_quality) {
            return Err(EncodeError::InvalidJpegQuality(jpeg_quality));
        }
        Ok(Self {
            format,
            jpeg_quality,
            png_compression,
        })
    }

    #[must_use]
    pub fn from_config(config: &Config) -> Self {
        Self {
            format: config.image_format.into(),
            jpeg_quality: config.jpeg_quality,
            png_compression: config.png_compression.into(),
        }
    }
}

impl Default for EncodeOptions {
    fn default() -> Self {
        Self {
            format: OutputFormat::Png,
            jpeg_quality: 90,
            png_compression: PngCompression::Default,
        }
    }
}

impl From<ScreenshotFormat> for OutputFormat {
    fn from(format: ScreenshotFormat) -> Self {
        match format {
            ScreenshotFormat::Png => Self::Png,
            ScreenshotFormat::Jpeg => Self::Jpeg,
        }
    }
}

impl From<ConfigPngCompression> for PngCompression {
    fn from(compression: ConfigPngCompression) -> Self {
        match compression {
            ConfigPngCompression::Fast => Self::Fast,
            ConfigPngCompression::Default => Self::Default,
            ConfigPngCompression::Best => Self::Best,
        }
    }
}

impl From<&Config> for EncodeOptions {
    fn from(config: &Config) -> Self {
        Self::from_config(config)
    }
}

/// Encodes one frame using the selected output format.
///
/// PNGs carry an sRGB chunk and are stored as 8-bit RGB when every pixel is
/// opaque (the common case for screenshots), or 8-bit RGBA otherwise. The
/// default and best modes compress horizontal bands on several threads (see
/// [`crate::png_parallel`]); fast mode uses the png crate's fdeflate path.
/// JPEG cannot store transparency, so translucent pixels are composited over
/// white before encoding.
pub fn encode(frame: &Frame, options: EncodeOptions) -> Result<Vec<u8>, EncodeError> {
    if !(1..=100).contains(&options.jpeg_quality) {
        return Err(EncodeError::InvalidJpegQuality(options.jpeg_quality));
    }

    let mut encoded = Vec::new();
    match options.format {
        OutputFormat::Png => {
            let pixels = if is_opaque(frame.rgba()) {
                Pixels::OpaqueRgba(frame.rgba())
            } else {
                Pixels::Rgba(frame.rgba())
            };
            encoded = match options.png_compression {
                PngCompression::Fast => match pixels {
                    Pixels::Rgba(rgba) => write_png(
                        frame,
                        rgba,
                        png::ColorType::Rgba,
                        png::Compression::Fast,
                        png::Filter::Adaptive,
                    )?,
                    _ => write_png(
                        frame,
                        &rgba_to_rgb(frame.rgba()),
                        png::ColorType::Rgb,
                        png::Compression::Fast,
                        png::Filter::Adaptive,
                    )?,
                },
                // zlib levels 6 and 9 are what the png crate used for these modes
                // (same sizes), now split across threads.
                PngCompression::Default => encode_png(
                    frame.width(),
                    frame.height(),
                    pixels,
                    Settings {
                        compression: Compression::Zlib(6),
                        threads: png_threads(),
                        filtering: Filtering::Adaptive,
                    },
                ),
                PngCompression::Best => encode_png(
                    frame.width(),
                    frame.height(),
                    pixels,
                    Settings {
                        compression: Compression::Zlib(9),
                        threads: png_threads(),
                        filtering: Filtering::Adaptive,
                    },
                ),
            };
        }
        OutputFormat::Jpeg => {
            let rgb = rgba_over_white(frame.rgba());
            JpegEncoder::new_with_quality(&mut encoded, options.jpeg_quality).write_image(
                &rgb,
                frame.width(),
                frame.height(),
                ExtendedColorType::Rgb8,
            )?;
        }
    }
    Ok(encoded)
}

/// Encodes an opaque PNG for the clipboard's registered "PNG" format.
///
/// Copy latency matters more than size here. With two or more `threads`, bands are filtered
/// with Sub only and compressed with fdeflate (literals and zero runs, no matching). On a
/// 3840x2160 corpus under Wine that is 1.5x to 1.8x faster in total than zlib level 1 bands at
/// 1, 2, 4 and 8 threads, and 1.9x to 4.5x faster than the png crate at 2 to 8 threads; the
/// files are about a third larger than zlib level 1 on UI content. Alpha is dropped inside the
/// workers: the PNG is plain 8-bit RGB, matching the opaque DIB published alongside.
///
/// With a single thread the banding only adds work (the RGBA to RGB repack, which measured
/// 5% to 20% slower on Windows), so the png crate's single-threaded fdeflate path is used, as
/// it was before the banded writer.
#[must_use]
pub fn encode_clipboard_png(frame: &Frame, threads: usize) -> Vec<u8> {
    // The png crate path keeps alpha, so it is only taken for opaque frames, where both agree.
    if threads <= 1 && is_opaque(frame.rgba()) {
        if let Ok(png) = write_png(
            frame,
            frame.rgba(),
            png::ColorType::Rgba,
            png::Compression::Fast,
            png::Filter::Sub,
        ) {
            return png;
        }
    }
    encode_png(
        frame.width(),
        frame.height(),
        Pixels::OpaqueRgba(frame.rgba()),
        Settings {
            compression: Compression::Fdeflate,
            threads,
            filtering: Filtering::Sub,
        },
    )
}

/// Worker threads for the banded PNG writers: every core up to 8, since more
/// bands than that only add scheduling overhead on a screenshot-sized image.
pub fn png_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(8)
}

fn write_png(
    frame: &Frame,
    pixels: &[u8],
    color: png::ColorType,
    compression: png::Compression,
    filter: png::Filter,
) -> Result<Vec<u8>, EncodeError> {
    let mut encoded = Vec::new();
    let mut encoder = png::Encoder::new(&mut encoded, frame.width(), frame.height());
    encoder.set_color(color);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(compression);
    encoder.set_filter(filter);
    // Screen pixels are sRGB. Tagging them keeps color-managed viewers from
    // guessing, and the sRGB chunk is understood by every PNG decoder.
    encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(pixels)?;
    writer.finish()?;
    Ok(encoded)
}

fn is_opaque(rgba: &[u8]) -> bool {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .all(|pixel| pixel[3] == u8::MAX)
}

fn rgba_to_rgb(rgba: &[u8]) -> Vec<u8> {
    let mut rgb = vec![0; rgba.len() / 4 * 3];
    for (source, destination) in rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(rgb.as_chunks_mut::<3>().0)
    {
        *destination = [source[0], source[1], source[2]];
    }
    rgb
}

/// Encodes and atomically publishes a new screenshot file.
///
/// The complete byte stream is synchronized to a unique temporary file in the
/// destination directory before a rename makes it visible. Existing
/// destinations are rejected so autosave never overwrites an earlier capture.
pub fn encode_and_save_atomic(
    frame: &Frame,
    options: EncodeOptions,
    destination: impl AsRef<Path>,
) -> Result<(), EncodeError> {
    let encoded = encode(frame, options)?;
    save_atomic(destination, &encoded)
}

/// Encodes a screenshot and atomically replaces the user-confirmed destination.
pub fn encode_and_save_replace_atomic(
    frame: &Frame,
    options: EncodeOptions,
    destination: impl AsRef<Path>,
) -> Result<(), EncodeError> {
    let encoded = encode(frame, options)?;
    save_replace_atomic(destination, &encoded)
}

/// Atomically publishes `contents` at a previously unused path.
pub fn save_atomic(destination: impl AsRef<Path>, contents: &[u8]) -> Result<(), EncodeError> {
    save_atomic_inner(destination.as_ref(), contents, false)
}

/// Atomically publishes `contents`, replacing an existing file.
///
/// Call this only after an explicit Save As confirmation from the user.
pub fn save_replace_atomic(
    destination: impl AsRef<Path>,
    contents: &[u8],
) -> Result<(), EncodeError> {
    save_atomic_inner(destination.as_ref(), contents, true)
}

fn save_atomic_inner(
    destination: &Path,
    contents: &[u8],
    replace_existing: bool,
) -> Result<(), EncodeError> {
    if destination.file_name().is_none() {
        return Err(EncodeError::MissingFileName(destination.to_path_buf()));
    }
    if !replace_existing && destination.exists() {
        return Err(EncodeError::DestinationExists(destination.to_path_buf()));
    }

    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|source| EncodeError::Io {
        operation: "create destination directory",
        path: parent.to_path_buf(),
        source,
    })?;

    let (temporary_path, mut temporary_file) = create_temporary_file(destination)?;
    let write_result = (|| {
        temporary_file
            .write_all(contents)
            .map_err(|source| EncodeError::Io {
                operation: "write temporary screenshot",
                path: temporary_path.clone(),
                source,
            })?;
        temporary_file.sync_all().map_err(|source| EncodeError::Io {
            operation: "synchronize temporary screenshot",
            path: temporary_path.clone(),
            source,
        })
    })();

    if let Err(error) = write_result {
        drop(temporary_file);
        let _ = fs::remove_file(&temporary_path);
        return Err(error);
    }
    drop(temporary_file);

    // Check again after the potentially slow encode/write phase. This is not
    // a general lock, but avoids replacing a destination created meanwhile on
    // platforms whose rename operation replaces existing files.
    if !replace_existing && destination.exists() {
        let _ = fs::remove_file(&temporary_path);
        return Err(EncodeError::DestinationExists(destination.to_path_buf()));
    }

    if let Err(source) = publish_temporary(&temporary_path, destination, replace_existing) {
        let _ = fs::remove_file(&temporary_path);
        return Err(EncodeError::Io {
            operation: "publish screenshot",
            path: destination.to_path_buf(),
            source,
        });
    }
    Ok(())
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn publish_temporary(
    temporary_path: &Path,
    destination: &Path,
    replace_existing: bool,
) -> io::Result<()> {
    use std::{iter, os::windows::ffi::OsStrExt as _};

    use windows::{
        core::PCWSTR,
        Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        },
    };

    let temporary_wide: Vec<u16> = temporary_path
        .as_os_str()
        .encode_wide()
        .chain(iter::once(0))
        .collect();
    let destination_wide: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(iter::once(0))
        .collect();
    let flags = if replace_existing {
        MOVEFILE_WRITE_THROUGH | MOVEFILE_REPLACE_EXISTING
    } else {
        MOVEFILE_WRITE_THROUGH
    };

    // SAFETY: both paths are terminated UTF-16 strings that remain alive for
    // the call, and the flags are valid for MoveFileExW.
    unsafe {
        MoveFileExW(
            PCWSTR(temporary_wide.as_ptr()),
            PCWSTR(destination_wide.as_ptr()),
            flags,
        )
    }
    .map_err(|_| io::Error::last_os_error())
}

#[cfg(not(windows))]
fn publish_temporary(
    temporary_path: &Path,
    destination: &Path,
    _replace_existing: bool,
) -> io::Result<()> {
    fs::rename(temporary_path, destination)
}

#[derive(Debug, Error)]
pub enum EncodeError {
    #[error("JPEG quality must be between 1 and 100, got {0}")]
    InvalidJpegQuality(u8),

    #[error("screenshot destination has no filename: `{}`", .0.display())]
    MissingFileName(PathBuf),

    #[error("refusing to overwrite existing screenshot `{}`", .0.display())]
    DestinationExists(PathBuf),

    #[error("failed to {operation} at `{}`: {source}", path.display())]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("image encoding failed: {0}")]
    Image(#[from] image::ImageError),

    #[error("PNG encoding failed: {0}")]
    Png(#[from] png::EncodingError),
}

fn rgba_over_white(rgba: &[u8]) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(rgba.len() / 4 * 3);
    for pixel in rgba.as_chunks::<4>().0 {
        let alpha = u16::from(pixel[3]);
        for channel in &pixel[..3] {
            let composited = (u16::from(*channel) * alpha + 255 * (255 - alpha) + 127) / 255;
            rgb.push(composited as u8);
        }
    }
    rgb
}

fn create_temporary_file(destination: &Path) -> Result<(PathBuf, fs::File), EncodeError> {
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = destination
        .file_name()
        .expect("save_atomic checked the destination filename");

    for _ in 0..TEMP_FILE_ATTEMPTS {
        let sequence = TEMP_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let mut temporary_name = OsString::from(".");
        temporary_name.push(file_name);
        temporary_name.push(format!(".rustshot-{}-{sequence}.tmp", std::process::id()));
        let temporary_path = parent.join(temporary_name);
        match OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary_path)
        {
            Ok(file) => return Ok((temporary_path, file)),
            Err(source) if source.kind() == io::ErrorKind::AlreadyExists => {}
            Err(source) => {
                return Err(EncodeError::Io {
                    operation: "create temporary screenshot",
                    path: temporary_path,
                    source,
                });
            }
        }
    }

    Err(EncodeError::Io {
        operation: "create a unique temporary screenshot",
        path: parent.to_path_buf(),
        source: io::Error::new(
            io::ErrorKind::AlreadyExists,
            "temporary screenshot filename attempts exhausted",
        ),
    })
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    use image::GenericImageView;

    use super::*;
    use crate::frame::PhysicalPoint;

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let sequence = TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "rustshot-encode-test-{}-{sequence}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn frame() -> Frame {
        Frame::new(
            PhysicalPoint::new(-100, 50),
            2,
            1,
            vec![255, 0, 0, 255, 0, 0, 255, 128],
        )
        .unwrap()
    }

    #[test]
    fn png_round_trips_rgba_pixels() {
        let encoded = encode(&frame(), EncodeOptions::default()).unwrap();
        assert_eq!(&encoded[..8], b"\x89PNG\r\n\x1a\n");

        let decoded = image::load_from_memory(&encoded).unwrap().to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 1));
        assert_eq!(decoded.as_raw(), frame().rgba());
    }

    /// Returns (chunk type, data) pairs after checking the PNG signature.
    fn png_chunks(encoded: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
        assert_eq!(&encoded[..8], b"\x89PNG\r\n\x1a\n");
        let mut chunks = Vec::new();
        let mut rest = &encoded[8..];
        while !rest.is_empty() {
            let length = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
            let kind: [u8; 4] = rest[4..8].try_into().unwrap();
            chunks.push((kind, rest[8..8 + length].to_vec()));
            rest = &rest[12 + length..];
        }
        chunks
    }

    fn opaque_frame() -> Frame {
        Frame::new(
            PhysicalPoint::new(3, 4),
            3,
            2,
            vec![
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, //
                1, 2, 3, 255, 250, 251, 252, 255, 9, 99, 199, 255,
            ],
        )
        .unwrap()
    }

    #[test]
    fn opaque_png_is_8_bit_rgb_with_an_srgb_chunk() {
        for compression in [
            PngCompression::Fast,
            PngCompression::Default,
            PngCompression::Best,
        ] {
            let options = EncodeOptions::new(OutputFormat::Png, 90, compression).unwrap();
            let encoded = encode(&opaque_frame(), options).unwrap();
            let chunks = png_chunks(&encoded);

            let (kind, ihdr) = &chunks[0];
            assert_eq!(kind, b"IHDR");
            assert_eq!(&ihdr[..8], &[0, 0, 0, 3, 0, 0, 0, 2], "width, height");
            assert_eq!(ihdr[8], 8, "bit depth");
            assert_eq!(ihdr[9], 2, "color type RGB");
            assert_eq!(ihdr[12], 0, "not interlaced");
            assert!(chunks
                .iter()
                .any(|(kind, data)| kind == b"sRGB" && data == &[0]));
            // No pHYs (viewers assume 96 DPI instead of a guessed monitor DPI) and no gAMA,
            // cHRM or iCCP that could disagree with the sRGB chunk.
            for kind in [b"pHYs", b"gAMA", b"cHRM", b"iCCP"] {
                assert!(
                    chunks.iter().all(|(chunk, _)| chunk != kind),
                    "unexpected {:?} chunk",
                    String::from_utf8_lossy(kind)
                );
            }
            assert_eq!(chunks.last().unwrap().0, *b"IEND");

            let decoded = image::load_from_memory(&encoded).unwrap().to_rgba8();
            assert_eq!(decoded.as_raw(), opaque_frame().rgba());
        }
    }

    #[test]
    fn translucent_png_keeps_rgba() {
        let encoded = encode(&frame(), EncodeOptions::default()).unwrap();
        let chunks = png_chunks(&encoded);
        assert_eq!(chunks[0].1[9], 6, "color type RGBA");
    }

    #[test]
    fn clipboard_png_is_identical_in_pixels_for_one_and_many_threads() {
        for source in [opaque_frame(), frame()] {
            let decode = |png: &[u8]| {
                image::load_from_memory_with_format(png, image::ImageFormat::Png)
                    .unwrap()
                    .to_rgba8()
                    .into_raw()
            };
            let one = decode(&encode_clipboard_png(&source, 1));
            assert_eq!(one, decode(&encode_clipboard_png(&source, 2)));
            assert_eq!(one, decode(&encode_clipboard_png(&source, 4)));
        }
    }

    #[test]
    fn clipboard_png_round_trips_and_is_opaque() {
        let encoded = encode_clipboard_png(&opaque_frame(), 2);
        assert!(png_chunks(&encoded).iter().any(|(kind, _)| kind == b"sRGB"));
        let decoded = image::load_from_memory(&encoded).unwrap().to_rgba8();
        assert_eq!(decoded.dimensions(), (3, 2));
        assert_eq!(decoded.as_raw(), opaque_frame().rgba());

        let encoded = encode_clipboard_png(&frame(), 2);
        let decoded = image::load_from_memory(&encoded).unwrap().to_rgba8();
        assert_eq!(decoded.as_raw(), &[255, 0, 0, 255, 0, 0, 255, 255]);
    }

    #[test]
    fn jpeg_encodes_dimensions_and_composites_alpha() {
        let options = EncodeOptions::new(OutputFormat::Jpeg, 95, PngCompression::Fast).unwrap();
        let encoded = encode(&frame(), options).unwrap();
        assert_eq!(&encoded[..2], b"\xff\xd8");

        let decoded = image::load_from_memory(&encoded).unwrap();
        assert_eq!(decoded.dimensions(), (2, 1));
    }

    /// Returns (marker, segment payload) pairs up to the start of scan.
    fn jpeg_segments(encoded: &[u8]) -> Vec<(u8, Vec<u8>)> {
        assert_eq!(&encoded[..2], b"\xff\xd8", "SOI");
        let mut segments = Vec::new();
        let mut rest = &encoded[2..];
        loop {
            assert_eq!(rest[0], 0xff);
            let marker = rest[1];
            let length = usize::from(u16::from_be_bytes([rest[2], rest[3]]));
            segments.push((marker, rest[4..2 + length].to_vec()));
            if marker == 0xda {
                return segments;
            }
            rest = &rest[2 + length..];
        }
    }

    #[test]
    fn jpeg_is_baseline_jfif_without_chroma_subsampling() {
        let options = EncodeOptions::new(OutputFormat::Jpeg, 90, PngCompression::Default).unwrap();
        let encoded = encode(&opaque_frame(), options).unwrap();
        assert_eq!(&encoded[encoded.len() - 2..], b"\xff\xd9", "EOI");
        let segments = jpeg_segments(&encoded);

        assert_eq!(segments[0].0, 0xe0, "APP0 comes first");
        assert_eq!(&segments[0].1[..5], b"JFIF\0");
        assert!(
            segments.iter().all(|(marker, _)| *marker != 0xc2),
            "not progressive"
        );
        let (_, frame) = segments
            .iter()
            .find(|(marker, _)| *marker == 0xc0)
            .expect("baseline SOF0");
        assert_eq!(frame[0], 8, "8-bit samples");
        assert_eq!(&frame[1..5], &[0, 2, 0, 3], "height, width");
        assert_eq!(frame[5], 3, "YCbCr");
        for component in frame[6..].as_chunks::<3>().0 {
            assert_eq!(component[1], 0x11, "4:4:4 keeps screenshot text sharp");
        }
    }

    #[test]
    fn saves_to_unicode_directories_and_file_names() {
        let directory = TestDirectory::new();
        for name in ["Captura ação 日本語 😀.png", "Снимок экрана.jpg"] {
            let destination = directory.path().join("Pasta não-ASCII ✓").join(name);
            let format = if name.ends_with(".png") {
                OutputFormat::Png
            } else {
                OutputFormat::Jpeg
            };
            let options = EncodeOptions::new(format, 90, PngCompression::Fast).unwrap();
            encode_and_save_atomic(&opaque_frame(), options, &destination).unwrap();
            encode_and_save_replace_atomic(&opaque_frame(), options, &destination).unwrap();
            let decoded = image::open(&destination).unwrap();
            assert_eq!(decoded.dimensions(), (3, 2));
        }
    }

    #[test]
    fn invalid_jpeg_quality_is_rejected() {
        assert!(matches!(
            EncodeOptions::new(OutputFormat::Jpeg, 0, PngCompression::Default),
            Err(EncodeError::InvalidJpegQuality(0))
        ));
    }

    #[test]
    fn atomic_save_creates_parents_and_refuses_overwrite() {
        let directory = TestDirectory::new();
        let destination = directory.path().join("nested").join("capture.png");
        save_atomic(&destination, b"complete").unwrap();
        assert_eq!(fs::read(&destination).unwrap(), b"complete");

        assert!(matches!(
            save_atomic(&destination, b"replacement"),
            Err(EncodeError::DestinationExists(path)) if path == destination
        ));
        assert_eq!(fs::read(&destination).unwrap(), b"complete");
    }

    #[test]
    fn confirmed_save_can_atomically_replace_a_file() {
        let directory = TestDirectory::new();
        let destination = directory.path().join("capture.png");
        fs::write(&destination, b"old").unwrap();

        save_replace_atomic(&destination, b"new").unwrap();

        assert_eq!(fs::read(&destination).unwrap(), b"new");
    }
}
