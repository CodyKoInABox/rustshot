//! Headless micro-benchmarks for RustShot's hot pixel paths.
//!
//! Run with `cargo run --release --example perf_bench`. Pass `--quick` for
//! fewer iterations (CI) and `--markdown` for a Markdown table. Timings are
//! medians of wall-clock samples on synthetic screenshot-like content.

use std::{hint::black_box, time::Instant};

use rustshot::{
    annotation::{flatten, Annotation, Color, Point, StrokeStyle},
    dib,
    encode::{
        encode, encode_clipboard_png, png_threads, EncodeOptions, OutputFormat, PngCompression,
    },
    frame::{Frame, PhysicalPoint, PhysicalRect},
    png_parallel::{encode_png, Compression, Filtering, Pixels, Settings},
    raster::{self, Rect},
};

const BRIGHTNESS: u8 = 42;

/// The clipboard PNG before it was banded: png crate, fdeflate, Sub filter, RGBA.
fn legacy_clipboard_png(frame: &Frame) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, frame.width(), frame.height());
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    encoder.set_filter(png::Filter::Sub);
    encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(frame.rgba()).unwrap();
    writer.finish().unwrap();
    out
}

fn build_dib(frame: &Frame, threads: usize) -> Vec<u8> {
    let mut output = vec![0_u8; dib::packed_len(frame).unwrap()];
    dib::write_packed_with_threads(frame, &mut output, threads).unwrap();
    output
}

/// Pre-optimization overlay dimming, kept for before/after comparisons.
fn legacy_dim(buffer: &mut [u32], rgba: &[u8], brightness: u8) {
    for (destination, pixel) in buffer.iter_mut().zip(rgba.as_chunks::<4>().0) {
        let red = u32::from(pixel[0]) * u32::from(brightness) / 100;
        let green = u32::from(pixel[1]) * u32::from(brightness) / 100;
        let blue = u32::from(pixel[2]) * u32::from(brightness) / 100;
        *destination = (red << 16) | (green << 8) | blue;
    }
}

/// Pre-optimization per-pixel indexed region copy.
fn legacy_blit_region(buffer: &mut [u32], rgba: &[u8], width: usize, rect: Rect) {
    for y in rect.y..rect.bottom() {
        for x in rect.x..rect.right() {
            let index = y * width + x;
            let pixel = &rgba[index * 4..index * 4 + 4];
            buffer[index] =
                (u32::from(pixel[0]) << 16) | (u32::from(pixel[1]) << 8) | u32::from(pixel[2]);
        }
    }
}

fn screenshot_like(width: u32, height: u32) -> Frame {
    let (w, h) = (width as usize, height as usize);
    let mut rgba = vec![0_u8; w * h * 4];
    let mut state = 0x9e37_79b9_u32;
    for y in 0..h {
        for x in 0..w {
            let offset = (y * w + x) * 4;
            // Flat UI panels with a soft gradient and sparse "text" noise.
            let panel = ((x / 320) + (y / 180)) % 4;
            let base = [240_u8, 225, 60, 30][panel];
            let mut pixel = [base, base, base.wrapping_add((y / 8) as u8), 255];
            if (y / 14) % 3 == 0 && (x / 7) % 9 != 0 {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                if state.is_multiple_of(5) {
                    pixel = [20, 20, 20, 255];
                }
            }
            rgba[offset..offset + 4].copy_from_slice(&pixel);
        }
    }
    Frame::new(PhysicalPoint::new(0, 0), width, height, rgba).expect("valid synthetic frame")
}

fn annotations(width: f32, height: f32) -> Vec<Annotation> {
    let style = StrokeStyle::new(Color::rgba(255, 64, 64, 255), 4.0).unwrap();
    let marker = StrokeStyle::new(Color::rgba(255, 196, 0, 255), 11.0).unwrap();
    let pen: Vec<Point> = (0..400)
        .map(|i| {
            let t = i as f32 / 400.0;
            Point::new(
                width * (0.1 + 0.8 * t),
                height * (0.5 + 0.3 * (t * 12.0).sin()),
            )
        })
        .collect();
    let mut list = vec![
        Annotation::pen(pen.clone(), style).unwrap(),
        Annotation::highlighter(pen, marker).unwrap(),
        Annotation::rectangle(
            Point::new(width * 0.1, height * 0.1),
            Point::new(width * 0.4, height * 0.3),
            style,
        )
        .unwrap(),
        Annotation::ellipse(
            Point::new(width * 0.5, height * 0.1),
            Point::new(width * 0.9, height * 0.4),
            style,
        )
        .unwrap(),
        Annotation::arrow(
            Point::new(width * 0.2, height * 0.9),
            Point::new(width * 0.6, height * 0.6),
            style,
        )
        .unwrap(),
        Annotation::redact(
            Point::new(width * 0.6, height * 0.7),
            Point::new(width * 0.8, height * 0.8),
        )
        .unwrap(),
        Annotation::pixelate(
            Point::new(width * 0.05, height * 0.6),
            Point::new(width * 0.35, height * 0.85),
            12,
        )
        .unwrap(),
    ];
    if let Ok(text) = Annotation::text(
        Point::new(width * 0.3, height * 0.45),
        "Release notes: 1.0.1 fixes the clipboard".to_owned(),
        Color::rgba(40, 205, 90, 255),
        24.0,
        Some(Point::new(width * 0.1, height * 0.2)),
    ) {
        list.push(text);
    }
    list
}

struct Bench {
    quick: bool,
    rows: Vec<(String, String, f64)>,
}

impl Bench {
    fn run(&mut self, resolution: &str, name: &str, budget: usize, mut f: impl FnMut()) {
        let iterations = if self.quick {
            budget.div_ceil(4).max(3)
        } else {
            budget
        };
        f();
        let mut samples: Vec<f64> = (0..iterations)
            .map(|_| {
                let start = Instant::now();
                f();
                start.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        samples.sort_by(f64::total_cmp);
        let median = samples[samples.len() / 2];
        self.rows
            .push((resolution.to_owned(), name.to_owned(), median));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let quick = args.iter().any(|arg| arg == "--quick");
    let markdown = args.iter().any(|arg| arg == "--markdown");
    let filter = args
        .iter()
        .skip(1)
        .find(|arg| !arg.starts_with("--"))
        .cloned();
    let mut bench = Bench {
        quick,
        rows: Vec::new(),
    };

    for (label, width, height) in [
        ("1080p", 1920_u32, 1080_u32),
        ("1440p", 2560, 1440),
        ("4K", 3840, 2160),
    ] {
        if filter.as_deref().is_some_and(|wanted| wanted != label) {
            continue;
        }
        let source = screenshot_like(width, height);
        let (w, h) = (width as usize, height as usize);
        let rgba = source.rgba();
        let mut buffer = vec![0_u32; w * h];
        let selection = Rect {
            x: w / 5,
            y: h / 5,
            width: w * 3 / 5,
            height: h * 3 / 5,
        };
        let moved = Rect {
            width: selection.width + 4,
            height: selection.height + 3,
            ..selection
        };

        bench.run(
            label,
            "overlay: dim full screen (legacy per-byte /100)",
            40,
            || {
                legacy_dim(black_box(&mut buffer), rgba, BRIGHTNESS);
            },
        );
        bench.run(
            label,
            "overlay: dim full screen (u32 rows, reciprocal)",
            40,
            || {
                raster::dim_rgba_rect(
                    black_box(&mut buffer),
                    rgba,
                    w,
                    Rect {
                        x: 0,
                        y: 0,
                        width: w,
                        height: h,
                    },
                    BRIGHTNESS,
                );
            },
        );
        bench.run(
            label,
            "selection drag frame (legacy: full dim + indexed blit)",
            40,
            || {
                legacy_dim(&mut buffer, rgba, BRIGHTNESS);
                legacy_blit_region(black_box(&mut buffer), rgba, w, moved);
            },
        );
        bench.run(
            label,
            "selection drag frame (new: restore old rect + copy new)",
            40,
            || {
                raster::dim_rgba_rect(&mut buffer, rgba, w, selection.union(moved), BRIGHTNESS);
                raster::copy_rgba_rect(black_box(&mut buffer), rgba, w, moved);
            },
        );
        let crop_rect = PhysicalRect::new(
            PhysicalPoint::new(selection.x as i32, selection.y as i32),
            selection.width as u32,
            selection.height as u32,
        )
        .unwrap();
        let cropped = source.crop(crop_rect).unwrap();
        bench.run(
            label,
            "editor frame (legacy: full dim + indexed blit)",
            40,
            || {
                legacy_dim(&mut buffer, rgba, BRIGHTNESS);
                legacy_blit_region(black_box(&mut buffer), rgba, w, selection);
            },
        );
        bench.run(
            label,
            "editor frame (new: dim around selection + row blit)",
            40,
            || {
                raster::dim_rgba_except(&mut buffer, rgba, w, h, Some(selection), BRIGHTNESS);
                raster::blit_rgba(
                    black_box(&mut buffer),
                    w,
                    h,
                    cropped.rgba(),
                    selection.width,
                    selection.height,
                    selection.x,
                    selection.y,
                );
            },
        );
        bench.run(label, "crop 60% selection (Frame::crop)", 40, || {
            black_box(source.crop(crop_rect).unwrap());
        });
        let marks = annotations(cropped.width() as f32, cropped.height() as f32);
        bench.run(label, "flatten 8 annotations on the selection", 10, || {
            black_box(flatten(&cropped, &marks).unwrap());
        });
        for (name, format, compression) in [
            (
                "encode PNG fast (full screen)",
                OutputFormat::Png,
                PngCompression::Fast,
            ),
            (
                "encode PNG default (full screen)",
                OutputFormat::Png,
                PngCompression::Default,
            ),
            (
                "encode JPEG q90 (full screen)",
                OutputFormat::Jpeg,
                PngCompression::Default,
            ),
        ] {
            let options = EncodeOptions::new(format, 90, compression).unwrap();
            bench.run(label, name, 6, || {
                black_box(encode(&source, options).unwrap());
            });
        }

        bench.run(
            label,
            "copy: editor export (copy of the pixels)",
            20,
            || {
                black_box(source.rgba().to_vec());
            },
        );
        bench.run(label, "copy: editor export (Frame::clone)", 20, || {
            black_box(source.clone());
        });
        bench.run(label, "copy: DIB, 1 thread (before)", 20, || {
            black_box(build_dib(&source, 1));
        });
        bench.run(label, "copy: DIB, 4 threads", 20, || {
            black_box(build_dib(&source, 4));
        });
        bench.run(label, "copy: PNG (before: png crate fdeflate)", 10, || {
            black_box(legacy_clipboard_png(&source));
        });
        for (name, compression) in [
            ("zlib level 1", Compression::Zlib(1)),
            ("fdeflate", Compression::Fdeflate),
        ] {
            for threads in [1_usize, 2, 4, 8] {
                bench.run(
                    label,
                    &format!("copy: PNG banded {name}, {threads} thread(s)"),
                    10,
                    || {
                        black_box(encode_png(
                            source.width(),
                            source.height(),
                            Pixels::OpaqueRgba(source.rgba()),
                            Settings {
                                compression,
                                threads,
                                filtering: Filtering::Sub,
                            },
                        ));
                    },
                );
            }
        }
        bench.run(label, "copy: PNG (banded, all cores)", 10, || {
            black_box(encode_clipboard_png(&source, png_threads()));
        });
        bench.run(label, "copy: DIB + PNG at once (before)", 10, || {
            std::thread::scope(|scope| {
                let png = scope.spawn(|| legacy_clipboard_png(&source));
                black_box(build_dib(&source, 1));
                black_box(png.join().unwrap());
            });
        });
        bench.run(label, "copy: DIB + PNG at once (after)", 10, || {
            std::thread::scope(|scope| {
                let png = scope.spawn(|| encode_clipboard_png(&source, png_threads()));
                black_box(build_dib(&source, 4));
                black_box(png.join().unwrap());
            });
        });
        #[cfg(windows)]
        {
            use rustshot::platform::windows::clipboard::{copy_to_clipboard, CopyOptions};
            let options = CopyOptions {
                include_file: false,
            };
            // The clipboard may be unavailable (no interactive desktop), so probe first.
            if copy_to_clipboard(&source, options).is_ok() {
                bench.run(label, "copy: copy_to_clipboard (real, Windows)", 6, || {
                    copy_to_clipboard(&source, options).unwrap();
                });
            } else {
                eprintln!("clipboard unavailable: skipping the real copy benchmark");
            }
        }
    }

    if markdown {
        println!("| Resolution | Benchmark | Median (ms) |");
        println!("|---|---|---:|");
        for (resolution, name, median) in &bench.rows {
            println!("| {resolution} | {name} | {median:.2} |");
        }
    } else {
        for (resolution, name, median) in &bench.rows {
            println!("{resolution:>6}  {median:>9.2} ms  {name}");
        }
    }
}
