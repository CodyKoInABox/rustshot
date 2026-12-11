//! Tiny 16x16 menu icons drawn in code, so they cost a few hundred bytes of
//! code instead of embedded image files.

/// Icon edge length in pixels.
pub const SIZE: usize = 16;

/// A tint that stays readable on both light and dark menus.
const TINT: [u8; 3] = [0x6f, 0x86, 0xa6];

/// The menu icons RustShot draws.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MenuIcon {
    Region,
    FullScreen,
    Folder,
    Settings,
    Report,
    Quit,
    Repeat,
}

struct Canvas([bool; SIZE * SIZE]);

impl Canvas {
    fn new() -> Self {
        Self([false; SIZE * SIZE])
    }

    fn set(&mut self, x: usize, y: usize) {
        if x < SIZE && y < SIZE {
            self.0[y * SIZE + x] = true;
        }
    }

    fn fill(&mut self, x0: usize, y0: usize, x1: usize, y1: usize) {
        for y in y0..=y1 {
            for x in x0..=x1 {
                self.set(x, y);
            }
        }
    }

    fn outline(&mut self, x0: usize, y0: usize, x1: usize, y1: usize) {
        self.fill(x0, y0, x1, y0);
        self.fill(x0, y1, x1, y1);
        self.fill(x0, y0, x0, y1);
        self.fill(x1, y0, x1, y1);
    }

    fn dashed_outline(&mut self, x0: usize, y0: usize, x1: usize, y1: usize) {
        for x in (x0..=x1).step_by(2) {
            self.set(x, y0);
            self.set(x, y1);
        }
        for y in (y0..=y1).step_by(2) {
            self.set(x0, y);
            self.set(x1, y);
        }
    }

    fn into_rgba(self) -> Vec<u8> {
        let mut rgba = Vec::with_capacity(SIZE * SIZE * 4);
        for on in self.0 {
            rgba.extend_from_slice(&[TINT[0], TINT[1], TINT[2], if on { 0xff } else { 0 }]);
        }
        rgba
    }
}

impl MenuIcon {
    /// Straight RGBA pixels, row by row, `SIZE * SIZE * 4` bytes.
    #[must_use]
    pub fn rgba(self) -> Vec<u8> {
        let mut canvas = Canvas::new();
        match self {
            Self::Region => {
                canvas.dashed_outline(2, 3, 13, 12);
                // Solid corners read as selection handles.
                for (x, y, step_x, step_y) in [
                    (2, 3, 1, 1),
                    (13, 3, -1, 1),
                    (2, 12, 1, -1),
                    (13, 12, -1, -1),
                ] {
                    for i in 0..3 {
                        canvas.set((x + step_x * i) as usize, y as usize);
                        canvas.set(x as usize, (y + step_y * i) as usize);
                    }
                }
            }
            Self::FullScreen => {
                canvas.outline(1, 2, 14, 11);
                canvas.outline(2, 3, 13, 10);
                canvas.fill(7, 12, 8, 13);
                canvas.fill(4, 14, 11, 14);
            }
            Self::Folder => {
                canvas.fill(1, 3, 6, 3);
                canvas.outline(1, 4, 14, 13);
                canvas.fill(1, 6, 14, 6);
            }
            Self::Settings => {
                for (y, knob) in [(3, 4), (8, 10), (13, 6)] {
                    canvas.fill(2, y, 13, y);
                    canvas.fill(knob - 1, y - 1, knob + 1, y + 1);
                }
            }
            Self::Report => {
                canvas.outline(3, 1, 12, 14);
                for y in [5, 8, 11] {
                    canvas.fill(5, y, 10, y);
                }
            }
            Self::Repeat => {
                // A circular arrow: a ring open at the top right, with an arrow head there.
                for y in 0..SIZE {
                    for x in 0..SIZE {
                        let dx = x as f32 - 7.5;
                        let dy = y as f32 - 8.5;
                        let distance = (dx * dx + dy * dy).sqrt();
                        let in_gap = dx > 0.5 && dy < -1.0;
                        if (4.2..=5.9).contains(&distance) && !in_gap {
                            canvas.set(x, y);
                        }
                    }
                }
                // Right-pointing head at the top, where the ring is open.
                for (x, top, bottom) in [(6, 1, 6), (7, 1, 6), (8, 2, 5), (9, 3, 4)] {
                    canvas.fill(x, top, x, bottom);
                }
            }
            Self::Quit => {
                for offset in 0..10 {
                    canvas.fill(3 + offset, 3 + offset, 4 + offset, 3 + offset);
                    canvas.fill(12 - offset, 3 + offset, 13 - offset, 3 + offset);
                }
            }
        }
        canvas.into_rgba()
    }
}

#[cfg(test)]
mod tests {
    use super::{MenuIcon, SIZE};

    const ALL: [MenuIcon; 7] = [
        MenuIcon::Region,
        MenuIcon::FullScreen,
        MenuIcon::Folder,
        MenuIcon::Settings,
        MenuIcon::Report,
        MenuIcon::Quit,
        MenuIcon::Repeat,
    ];

    #[test]
    fn every_icon_has_the_right_size_and_some_ink() {
        for icon in ALL {
            let rgba = icon.rgba();
            assert_eq!(rgba.len(), SIZE * SIZE * 4, "{icon:?}");
            let ink = rgba
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|pixel| pixel[3] == 0xff)
                .count();
            assert!(
                (10..SIZE * SIZE / 2).contains(&ink),
                "{icon:?} has {ink} pixels"
            );
        }
    }

    #[test]
    fn icons_are_distinct() {
        for (index, first) in ALL.iter().enumerate() {
            for second in &ALL[index + 1..] {
                assert_ne!(first.rgba(), second.rgba(), "{first:?} vs {second:?}");
            }
        }
    }
}
