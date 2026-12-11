//! Device-independent bitmap (DIB) serialization for clipboard export.
//!
//! The layout is the most widely understood one: a 40-byte
//! `BITMAPINFOHEADER`, `BI_RGB`, 32 bits per pixel, bottom-up rows, and
//! opaque BGRA pixels. Top-down DIBs and `BI_BITFIELDS` color masks are valid
//! but many clipboard consumers mishandle them (flipped or shifted images, or
//! a transparent paste), so neither is used here.

use thiserror::Error;

use crate::frame::Frame;

/// Size of `BITMAPINFOHEADER`.
pub const INFO_HEADER_SIZE: usize = 40;
const BYTES_PER_PIXEL: usize = 4;
const BI_RGB: u32 = 0;

#[derive(Debug, Error, Eq, PartialEq)]
pub enum DibError {
    #[error("image is too large for a clipboard bitmap")]
    TooLarge,
    #[error("bitmap buffer has {actual} bytes, expected {expected}")]
    BufferLength { expected: usize, actual: usize },
}

/// Bytes needed for the header plus pixels of `frame` as a packed DIB.
pub fn packed_len(frame: &Frame) -> Result<usize, DibError> {
    let pixels = frame.rgba().len();
    // biSizeImage and the signed dimensions must fit their 32-bit fields.
    u32::try_from(pixels).map_err(|_| DibError::TooLarge)?;
    i32::try_from(frame.width()).map_err(|_| DibError::TooLarge)?;
    i32::try_from(frame.height()).map_err(|_| DibError::TooLarge)?;
    pixels
        .checked_add(INFO_HEADER_SIZE)
        .ok_or(DibError::TooLarge)
}

/// Writes `frame` as a packed `CF_DIB` payload into `output`.
///
/// `output` must be exactly [`packed_len`] bytes. Alpha is always written as
/// 255: screenshots are opaque, and apps that read the fourth byte as alpha
/// would otherwise paste a transparent image.
pub fn write_packed(frame: &Frame, output: &mut [u8]) -> Result<(), DibError> {
    let expected = packed_len(frame)?;
    if output.len() != expected {
        return Err(DibError::BufferLength {
            expected,
            actual: output.len(),
        });
    }
    let (header, pixels) = output.split_at_mut(INFO_HEADER_SIZE);
    header.copy_from_slice(&info_header(frame));

    // Rows are 4-byte aligned already at 32 bpp, so the stride needs no padding.
    let stride = frame.stride();
    for (source_row, destination_row) in frame
        .rgba()
        .chunks_exact(stride)
        .zip(pixels.chunks_exact_mut(stride).rev())
    {
        for (rgba, bgra) in source_row
            .as_chunks::<BYTES_PER_PIXEL>()
            .0
            .iter()
            .zip(destination_row.as_chunks_mut::<BYTES_PER_PIXEL>().0)
        {
            let value = u32::from_le_bytes(*rgba);
            // Little-endian RGBA -> BGRA: swap the red and blue bytes and
            // force alpha to 255.
            let swapped = ((value & 0xff) << 16) | (value & 0xff00) | ((value >> 16) & 0xff);
            *bgra = (swapped | 0xff00_0000).to_le_bytes();
        }
    }
    Ok(())
}

fn info_header(frame: &Frame) -> [u8; INFO_HEADER_SIZE] {
    let image_size = frame.rgba().len() as u32;
    let mut header = [0_u8; INFO_HEADER_SIZE];
    let fields: [(usize, &[u8]); 7] = [
        (0, &(INFO_HEADER_SIZE as u32).to_le_bytes()), // biSize
        (4, &(frame.width() as i32).to_le_bytes()),    // biWidth
        // A positive height means bottom-up rows, the layout every reader supports.
        (8, &(frame.height() as i32).to_le_bytes()), // biHeight
        (12, &1_u16.to_le_bytes()),                  // biPlanes
        (14, &32_u16.to_le_bytes()),                 // biBitCount
        (16, &BI_RGB.to_le_bytes()),                 // biCompression
        (20, &image_size.to_le_bytes()),             // biSizeImage
    ];
    // biXPelsPerMeter, biYPelsPerMeter, biClrUsed and biClrImportant stay zero.
    for (offset, bytes) in fields {
        header[offset..offset + bytes.len()].copy_from_slice(bytes);
    }
    header
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::PhysicalPoint;

    fn read_u32(bytes: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
    }

    fn read_i32(bytes: &[u8], offset: usize) -> i32 {
        i32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
    }

    fn read_u16(bytes: &[u8], offset: usize) -> u16 {
        u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
    }

    fn packed(frame: &Frame) -> Vec<u8> {
        let mut output = vec![0xaa; packed_len(frame).unwrap()];
        write_packed(frame, &mut output).unwrap();
        output
    }

    #[test]
    fn header_is_a_bottom_up_bi_rgb_bitmapinfoheader() {
        let frame = Frame::new(PhysicalPoint::new(-5, 7), 3, 2, vec![0; 24]).unwrap();
        let bytes = packed(&frame);

        assert_eq!(bytes.len(), 40 + 24);
        assert_eq!(read_u32(&bytes, 0), 40, "biSize");
        assert_eq!(read_i32(&bytes, 4), 3, "biWidth");
        assert_eq!(read_i32(&bytes, 8), 2, "biHeight is positive (bottom-up)");
        assert_eq!(read_u16(&bytes, 12), 1, "biPlanes");
        assert_eq!(read_u16(&bytes, 14), 32, "biBitCount");
        assert_eq!(read_u32(&bytes, 16), 0, "biCompression is BI_RGB");
        assert_eq!(read_u32(&bytes, 20), 24, "biSizeImage");
        assert!(bytes[24..40].iter().all(|byte| *byte == 0));
    }

    #[test]
    fn pixels_are_opaque_bgra_with_the_last_row_first() {
        // Row 0: red, green. Row 1: blue (translucent), white (transparent).
        let rgba = vec![
            255, 0, 0, 255, 0, 255, 0, 128, //
            0, 0, 255, 10, 255, 255, 255, 0,
        ];
        let frame = Frame::new(PhysicalPoint::default(), 2, 2, rgba).unwrap();
        let bytes = packed(&frame);

        assert_eq!(
            &bytes[INFO_HEADER_SIZE..],
            &[
                255, 0, 0, 255, 255, 255, 255, 255, // bottom row first
                0, 0, 255, 255, 0, 255, 0, 255,
            ]
        );
    }

    #[test]
    fn rejects_a_wrongly_sized_buffer() {
        let frame = Frame::new(PhysicalPoint::default(), 1, 1, vec![1, 2, 3, 4]).unwrap();
        let mut output = vec![0; INFO_HEADER_SIZE + 3];
        assert_eq!(
            write_packed(&frame, &mut output),
            Err(DibError::BufferLength {
                expected: INFO_HEADER_SIZE + 4,
                actual: INFO_HEADER_SIZE + 3
            })
        );
    }
}
