//! Platform-independent pixel kernels for the overlay presentation buffer.
//!
//! Presentation pixels are softbuffer words in `0x00RRGGBB` form, while
//! captured frames are tightly packed RGBA8. Every kernel works one row at a
//! time on whole 32-bit pixels so the compiler can vectorize the inner loop. The two hottest
//! row kernels also have an AVX2 build, picked at run time.

#![allow(unsafe_code)]

/// Reciprocal used to divide a channel product (at most 255 * 100) by 100.
///
/// `(product * DIV100_MUL) >> DIV100_SHIFT` equals `product / 100` for every
/// product up to 25,500; a unit test checks the whole range.
const DIV100_MUL: u32 = 5243;
const DIV100_SHIFT: u32 = 19;

/// A non-negative, half-open pixel rectangle inside a presentation buffer.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

impl Rect {
    /// Converts signed edges to a rectangle clipped to `width` x `height`.
    ///
    /// Returns `None` when nothing of the rectangle is visible.
    #[must_use]
    pub fn from_edges_clipped(
        left: i64,
        top: i64,
        right: i64,
        bottom: i64,
        width: usize,
        height: usize,
    ) -> Option<Self> {
        let clip = |value: i64, limit: usize| -> usize {
            usize::try_from(value.max(0))
                .unwrap_or(usize::MAX)
                .min(limit)
        };
        let (x0, x1) = (clip(left, width), clip(right, width));
        let (y0, y1) = (clip(top, height), clip(bottom, height));
        (x1 > x0 && y1 > y0).then_some(Self {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        })
    }

    #[must_use]
    pub const fn right(self) -> usize {
        self.x + self.width
    }

    #[must_use]
    pub const fn bottom(self) -> usize {
        self.y + self.height
    }

    /// The smallest rectangle containing both rectangles.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Self {
            x,
            y,
            width: self.right().max(other.right()) - x,
            height: self.bottom().max(other.bottom()) - y,
        }
    }
}

/// Converts one little-endian RGBA8 word to a softbuffer `0x00RRGGBB` pixel.
#[inline(always)]
#[must_use]
pub const fn rgba_word_to_xrgb(word: u32) -> u32 {
    ((word & 0xff) << 16) | (word & 0xff00) | ((word >> 16) & 0xff)
}

/// Multiplier for `scale_channel`: one multiply and shift per channel.
const fn brightness_multiplier(brightness: u8) -> u32 {
    let brightness = if brightness > 100 { 100 } else { brightness };
    brightness as u32 * DIV100_MUL
}

#[inline(always)]
const fn scale_channel(value: u32, multiplier: u32) -> u32 {
    (value * multiplier) >> DIV100_SHIFT
}

#[inline(always)]
fn convert_row_plain(destination: &mut [u32], source: &[u8]) {
    for (pixel, rgba) in destination.iter_mut().zip(source.as_chunks::<4>().0) {
        *pixel = rgba_word_to_xrgb(u32::from_le_bytes(*rgba));
    }
}

/// The same loop compiled with AVX2, which has the 32-bit multiply and the byte shuffle
/// the plain x86-64 baseline lacks, so the row kernels vectorize properly.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn convert_row_avx2(destination: &mut [u32], source: &[u8]) {
    convert_row_plain(destination, source);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn dim_row_avx2(destination: &mut [u32], source: &[u8], multiplier: u32) {
    dim_row_plain(destination, source, multiplier);
}

fn convert_row(destination: &mut [u32], source: &[u8]) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: the CPU supports AVX2, which was just checked.
        return unsafe { convert_row_avx2(destination, source) };
    }
    convert_row_plain(destination, source);
}

fn dim_row(destination: &mut [u32], source: &[u8], multiplier: u32) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: the CPU supports AVX2, which was just checked.
        return unsafe { dim_row_avx2(destination, source, multiplier) };
    }
    dim_row_plain(destination, source, multiplier);
}

#[inline(always)]
fn dim_row_plain(destination: &mut [u32], source: &[u8], multiplier: u32) {
    for (pixel, rgba) in destination.iter_mut().zip(source.as_chunks::<4>().0) {
        let word = u32::from_le_bytes(*rgba);
        let red = scale_channel(word & 0xff, multiplier);
        let green = scale_channel((word >> 8) & 0xff, multiplier);
        let blue = scale_channel((word >> 16) & 0xff, multiplier);
        *pixel = (red << 16) | (green << 8) | blue;
    }
}

fn for_each_row(
    buffer: &mut [u32],
    rgba: &[u8],
    width: usize,
    rect: Rect,
    mut row: impl FnMut(&mut [u32], &[u8]),
) {
    debug_assert!(rect.right() <= width);
    for y in rect.y..rect.bottom() {
        let start = y * width + rect.x;
        let Some(destination) = buffer.get_mut(start..start + rect.width) else {
            return;
        };
        let Some(source) = rgba.get(start * 4..(start + rect.width) * 4) else {
            return;
        };
        row(destination, source);
    }
}

/// Writes `rgba` scaled to `brightness` percent into `buffer` inside `rect`.
///
/// `buffer` and `rgba` share the same `width`; `brightness` above 100 is
/// clamped. Each channel becomes `value * brightness / 100`, rounded down.
pub fn dim_rgba_rect(buffer: &mut [u32], rgba: &[u8], width: usize, rect: Rect, brightness: u8) {
    let multiplier = brightness_multiplier(brightness);
    for_each_row(buffer, rgba, width, rect, |destination, source| {
        dim_row(destination, source, multiplier);
    });
}

/// Dims the whole buffer except `skip`, whose pixels are left untouched.
pub fn dim_rgba_except(
    buffer: &mut [u32],
    rgba: &[u8],
    width: usize,
    height: usize,
    skip: Option<Rect>,
    brightness: u8,
) {
    let full = Rect {
        x: 0,
        y: 0,
        width,
        height,
    };
    let Some(skip) = skip else {
        dim_rgba_rect(buffer, rgba, width, full, brightness);
        return;
    };
    let bands = [
        Rect {
            height: skip.y,
            ..full
        },
        Rect {
            y: skip.bottom(),
            height: height.saturating_sub(skip.bottom()),
            ..full
        },
        Rect {
            y: skip.y,
            width: skip.x,
            height: skip.height,
            ..full
        },
        Rect {
            x: skip.right(),
            y: skip.y,
            width: width.saturating_sub(skip.right()),
            height: skip.height,
        },
    ];
    for band in bands {
        if band.width > 0 && band.height > 0 {
            dim_rgba_rect(buffer, rgba, width, band, brightness);
        }
    }
}

/// Copies `rgba` into `buffer` inside `rect` without dimming.
pub fn copy_rgba_rect(buffer: &mut [u32], rgba: &[u8], width: usize, rect: Rect) {
    for_each_row(buffer, rgba, width, rect, convert_row);
}

/// [blit_rgba] that only writes inside `clip`; pixels there come out exactly as
/// an unclipped blit leaves them.
#[allow(clippy::too_many_arguments)]
pub fn blit_rgba_clipped(
    buffer: &mut [u32],
    buffer_width: usize,
    buffer_height: usize,
    rgba: &[u8],
    rgba_width: usize,
    rgba_height: usize,
    x: usize,
    y: usize,
    clip: Rect,
) {
    let right = (x + rgba_width).min(buffer_width).min(clip.right());
    let bottom = (y + rgba_height).min(buffer_height).min(clip.bottom());
    let left = x.max(clip.x);
    let top = y.max(clip.y);
    if right <= left || bottom <= top {
        return;
    }
    let width = right - left;
    for row in top..bottom {
        let start = row * buffer_width + left;
        let source_start = ((row - y) * rgba_width + (left - x)) * 4;
        let (Some(destination), Some(source)) = (
            buffer.get_mut(start..start + width),
            rgba.get(source_start..source_start + width * 4),
        ) else {
            break;
        };
        convert_row(destination, source);
    }
}

/// Copies a whole RGBA frame to `(x, y)` in a larger buffer, clipping at its
/// right and bottom edges. Returns the rectangle that was written.
#[allow(clippy::too_many_arguments)]
pub fn blit_rgba(
    buffer: &mut [u32],
    buffer_width: usize,
    buffer_height: usize,
    rgba: &[u8],
    rgba_width: usize,
    rgba_height: usize,
    x: usize,
    y: usize,
) -> Option<Rect> {
    let width = rgba_width.min(buffer_width.saturating_sub(x));
    let height = rgba_height.min(buffer_height.saturating_sub(y));
    if width == 0 || height == 0 {
        return None;
    }
    for row in 0..height {
        let start = (y + row) * buffer_width + x;
        let source_start = row * rgba_width * 4;
        let (Some(destination), Some(source)) = (
            buffer.get_mut(start..start + width),
            rgba.get(source_start..source_start + width * 4),
        ) else {
            break;
        };
        convert_row(destination, source);
    }
    Some(Rect {
        x,
        y,
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whatever kernel the CPU dispatches to must give the plain loop's exact output, on
    /// every row length (the vector loop has a scalar tail).
    #[test]
    fn dispatched_row_kernels_match_the_plain_loops() {
        let rgba: Vec<u8> = (0..4 * 300_usize).map(|i| (i * 37 % 256) as u8).collect();
        for length in [0_usize, 1, 7, 8, 9, 31, 64, 129, 300] {
            let source = &rgba[..length * 4];
            for multiplier in [
                brightness_multiplier(0),
                brightness_multiplier(42),
                brightness_multiplier(100),
            ] {
                let (mut fast, mut plain) = (vec![0_u32; length], vec![0_u32; length]);
                dim_row(&mut fast, source, multiplier);
                dim_row_plain(&mut plain, source, multiplier);
                assert_eq!(fast, plain, "dim, {length} px");
            }
            let (mut fast, mut plain) = (vec![0_u32; length], vec![0_u32; length]);
            convert_row(&mut fast, source);
            convert_row_plain(&mut plain, source);
            assert_eq!(fast, plain, "convert, {length} px");
        }
    }

    /// The previous per-byte overlay dimming, kept as the reference output.
    fn reference_dim(buffer: &mut [u32], rgba: &[u8], brightness: u8) {
        for (destination, pixel) in buffer.iter_mut().zip(rgba.as_chunks::<4>().0) {
            let red = u32::from(pixel[0]) * u32::from(brightness) / 100;
            let green = u32::from(pixel[1]) * u32::from(brightness) / 100;
            let blue = u32::from(pixel[2]) * u32::from(brightness) / 100;
            *destination = (red << 16) | (green << 8) | blue;
        }
    }

    fn sample(width: usize, height: usize) -> Vec<u8> {
        let mut state = 0x2545_f491_u32;
        (0..width * height * 4)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state.to_le_bytes()[0]
            })
            .collect()
    }

    #[test]
    fn reciprocal_division_is_exact_for_every_channel_and_brightness() {
        for brightness in 0..=100_u8 {
            for value in 0..=255_u32 {
                assert_eq!(
                    scale_channel(value, brightness_multiplier(brightness)),
                    value * u32::from(brightness) / 100,
                    "value {value}, brightness {brightness}"
                );
            }
        }
    }

    #[test]
    fn dimming_matches_the_reference_on_sample_buffers() {
        for (width, height) in [(1, 1), (7, 3), (64, 33), (257, 19)] {
            let rgba = sample(width, height);
            for brightness in [0, 1, 42, 99, 100] {
                let mut expected = vec![0; width * height];
                reference_dim(&mut expected, &rgba, brightness);
                let mut actual = vec![0xdead_beef; width * height];
                let full = Rect {
                    x: 0,
                    y: 0,
                    width,
                    height,
                };
                dim_rgba_rect(&mut actual, &rgba, width, full, brightness);
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn dimming_around_a_hole_leaves_only_the_hole_untouched() {
        let (width, height) = (31, 17);
        let rgba = sample(width, height);
        let mut expected = vec![0; width * height];
        reference_dim(&mut expected, &rgba, 42);
        let hole = Rect {
            x: 5,
            y: 3,
            width: 9,
            height: 6,
        };
        let mut actual = vec![7; width * height];
        dim_rgba_except(&mut actual, &rgba, width, height, Some(hole), 42);
        for y in 0..height {
            for x in 0..width {
                let inside = x >= hole.x && x < hole.right() && y >= hole.y && y < hole.bottom();
                let want = if inside { 7 } else { expected[y * width + x] };
                assert_eq!(actual[y * width + x], want, "pixel {x},{y}");
            }
        }
    }

    #[test]
    fn copying_and_blitting_pack_rgb_and_drop_alpha() {
        let (width, height) = (9, 5);
        let rgba = sample(width, height);
        let mut buffer = vec![0; width * height];
        let rect = Rect {
            x: 2,
            y: 1,
            width: 4,
            height: 3,
        };
        copy_rgba_rect(&mut buffer, &rgba, width, rect);
        for y in 0..height {
            for x in 0..width {
                let index = y * width + x;
                let pixel = &rgba[index * 4..index * 4 + 4];
                let packed =
                    (u32::from(pixel[0]) << 16) | (u32::from(pixel[1]) << 8) | u32::from(pixel[2]);
                let inside = x >= rect.x && x < rect.right() && y >= rect.y && y < rect.bottom();
                assert_eq!(buffer[index], if inside { packed } else { 0 });
            }
        }

        let small = sample(4, 4);
        let mut target = vec![0; 6 * 6];
        let written = blit_rgba(&mut target, 6, 6, &small, 4, 4, 3, 4).unwrap();
        assert_eq!(
            written,
            Rect {
                x: 3,
                y: 4,
                width: 3,
                height: 2
            }
        );
        assert_eq!(
            target[4 * 6 + 3],
            rgba_word_to_xrgb(u32::from_le_bytes([small[0], small[1], small[2], small[3]]))
        );
        assert_eq!(blit_rgba(&mut target, 6, 6, &small, 4, 4, 6, 0), None);
    }

    #[test]
    fn rect_clipping_and_union() {
        assert_eq!(Rect::from_edges_clipped(-5, -5, 0, 10, 20, 20), None);
        assert_eq!(
            Rect::from_edges_clipped(-5, 2, 30, 4, 20, 20),
            Some(Rect {
                x: 0,
                y: 2,
                width: 20,
                height: 2
            })
        );
        let a = Rect {
            x: 1,
            y: 1,
            width: 2,
            height: 2,
        };
        let b = Rect {
            x: 5,
            y: 0,
            width: 1,
            height: 1,
        };
        assert_eq!(
            a.union(b),
            Rect {
                x: 1,
                y: 0,
                width: 5,
                height: 3
            }
        );
    }
}
