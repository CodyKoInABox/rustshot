//! Platform-independent dialog layout in dialog units.
//!
//! One dialog unit (DLU) is a quarter of the font's average character width
//! horizontally and an eighth of its height vertically, so a layout described
//! in DLUs scales with the font and the monitor DPI. The Windows front end
//! converts the resulting rectangles to pixels and creates native controls in
//! the order produced here, which is also the keyboard tab order.

/// Space between the dialog edge and its content.
pub const MARGIN: i32 = 7;
/// Horizontal padding inside a group box.
pub const GROUP_SIDE: i32 = 8;
/// Space reserved for a group box caption.
pub const GROUP_TOP: i32 = 12;
/// Padding below the last row of a group box.
pub const GROUP_BOTTOM: i32 = 7;
/// Vertical space between rows.
pub const ROW_GAP: i32 = 4;
/// Horizontal space between neighbouring controls.
pub const COLUMN_GAP: i32 = 6;
/// Vertical space between sections.
pub const SECTION_GAP: i32 = 5;

/// Visual and behavioural class of one control.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    /// Static label. A mnemonic moves focus to the next control.
    Label,
    /// Wrapped static help text spanning the given number of lines.
    Hint(u8),
    /// Single-line text field.
    Edit(EditStyle),
    /// Drop-down list.
    Combo,
    /// Auto check box.
    Check,
    /// Push button.
    Button,
    /// Push button activated by Enter.
    DefaultButton,
    /// Empty space that only reserves width.
    Spacer,
}

/// Flavour of a text field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EditStyle {
    /// Editable text.
    Normal,
    /// Digits only.
    Number,
    /// Displays a value the user cannot type into.
    ReadOnly,
}

impl Kind {
    /// Height in dialog units.
    #[must_use]
    pub const fn height(self) -> i32 {
        match self {
            Self::Label | Self::Check => 10,
            Self::Hint(lines) => 10 * lines as i32,
            Self::Edit(_) | Self::Combo => 14,
            Self::Button | Self::DefaultButton => 15,
            Self::Spacer => 0,
        }
    }

    /// Whether the control takes part in Tab navigation.
    #[must_use]
    pub const fn is_tab_stop(self) -> bool {
        matches!(
            self,
            Self::Edit(_) | Self::Combo | Self::Check | Self::Button | Self::DefaultButton
        )
    }
}

/// Horizontal extent of a cell.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Width {
    /// Exact width in dialog units.
    Fixed(i32),
    /// Share of the width left after fixed cells and gaps.
    Fill,
}

/// One control in a row.
#[derive(Clone, Copy, Debug)]
pub struct Cell {
    /// Control identifier, or 0 when code never looks the control up.
    pub id: i32,
    pub kind: Kind,
    /// Caption or initial text. An ampersand marks the mnemonic.
    pub text: &'static str,
    pub width: Width,
}

impl Cell {
    #[must_use]
    pub const fn new(id: i32, kind: Kind, text: &'static str, width: Width) -> Self {
        Self {
            id,
            kind,
            text,
            width,
        }
    }
}

/// Cells laid out left to right and centred vertically in the row.
#[derive(Clone, Debug, Default)]
pub struct Row(pub Vec<Cell>);

/// Titled group box with rows inside.
#[derive(Clone, Debug)]
pub struct Group {
    pub title: &'static str,
    pub rows: Vec<Row>,
}

/// Top-level piece of a dialog.
#[derive(Clone, Debug)]
pub enum Section {
    Group(Group),
    /// A row outside any group, such as the button row.
    Row(Row),
}

/// Complete dialog description.
#[derive(Clone, Debug)]
pub struct Spec {
    /// Client width in dialog units.
    pub width: i32,
    pub sections: Vec<Section>,
}

/// Rectangle in dialog units.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    #[must_use]
    pub const fn right(self) -> i32 {
        self.x + self.w
    }

    #[must_use]
    pub const fn bottom(self) -> i32 {
        self.y + self.h
    }

    /// Whether the two rectangles share any area.
    #[must_use]
    pub const fn overlaps(self, other: Self) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }
}

/// A control with its position.
#[derive(Clone, Copy, Debug)]
pub struct Placed {
    pub cell: Cell,
    pub rect: Rect,
}

/// One window to create, in creation (and tab) order.
#[derive(Clone, Copy, Debug)]
pub enum Item {
    Frame { title: &'static str, rect: Rect },
    Control(Placed),
}

impl Item {
    #[must_use]
    pub const fn rect(&self) -> Rect {
        match self {
            Self::Frame { rect, .. } => *rect,
            Self::Control(placed) => placed.rect,
        }
    }
}

/// Positioned dialog.
#[derive(Clone, Debug)]
pub struct Layout {
    pub width: i32,
    pub height: i32,
    pub items: Vec<Item>,
}

impl Layout {
    /// Controls only, in creation order.
    pub fn controls(&self) -> impl Iterator<Item = &Placed> {
        self.items.iter().filter_map(|item| match item {
            Item::Control(placed) => Some(placed),
            Item::Frame { .. } => None,
        })
    }
}

/// Positions every row of `spec`.
#[must_use]
pub fn compute(spec: &Spec) -> Layout {
    let mut items = Vec::new();
    let mut y = MARGIN;
    for (index, section) in spec.sections.iter().enumerate() {
        if index > 0 {
            y += SECTION_GAP;
        }
        match section {
            Section::Group(group) => {
                let frame_top = items.len();
                items.push(Item::Frame {
                    title: group.title,
                    rect: Rect {
                        x: MARGIN,
                        y,
                        w: spec.width - 2 * MARGIN,
                        h: 0,
                    },
                });
                let mut row_y = y + GROUP_TOP;
                let inner_x = MARGIN + GROUP_SIDE;
                let inner_w = spec.width - 2 * (MARGIN + GROUP_SIDE);
                for (row_index, row) in group.rows.iter().enumerate() {
                    if row_index > 0 {
                        row_y += ROW_GAP;
                    }
                    row_y += place_row(row, inner_x, row_y, inner_w, &mut items);
                }
                let bottom = row_y + GROUP_BOTTOM;
                if let Item::Frame { rect, .. } = &mut items[frame_top] {
                    rect.h = bottom - y;
                }
                y = bottom;
            }
            Section::Row(row) => {
                y += place_row(row, MARGIN, y, spec.width - 2 * MARGIN, &mut items);
            }
        }
    }
    Layout {
        width: spec.width,
        height: y + MARGIN,
        items,
    }
}

/// Places one row and returns its height.
fn place_row(row: &Row, x: i32, y: i32, width: i32, items: &mut Vec<Item>) -> i32 {
    let cells = &row.0;
    let height = cells
        .iter()
        .map(|cell| cell.kind.height())
        .max()
        .unwrap_or(0);
    let gaps = COLUMN_GAP * i32::try_from(cells.len().saturating_sub(1)).unwrap_or(0);
    let fixed: i32 = cells
        .iter()
        .map(|cell| match cell.width {
            Width::Fixed(width) => width,
            Width::Fill => 0,
        })
        .sum();
    let fill_count = cells
        .iter()
        .filter(|cell| cell.width == Width::Fill)
        .count();
    let free = (width - fixed - gaps).max(0);
    let mut fills_left = i32::try_from(fill_count).unwrap_or(1);
    let mut free_left = free;
    let mut cursor = x;
    for cell in cells {
        let cell_width = match cell.width {
            Width::Fixed(width) => width,
            Width::Fill => {
                let share = free_left / fills_left.max(1);
                fills_left -= 1;
                free_left -= share;
                share
            }
        };
        let cell_height = cell.kind.height();
        if cell.kind != Kind::Spacer {
            items.push(Item::Control(Placed {
                cell: *cell,
                rect: Rect {
                    x: cursor,
                    y: y + (height - cell_height) / 2,
                    w: cell_width,
                    h: cell_height,
                },
            }));
        }
        cursor += cell_width + COLUMN_GAP;
    }
    height
}

/// Converts dialog units to pixels. `base` is the pixel size of
/// `divisor` units (4 horizontally, 8 vertically), matching `MapDialogRect`.
#[must_use]
pub fn to_pixels(units: i32, base: i32, divisor: i32) -> i32 {
    (units * base + divisor / 2) / divisor
}

/// Mnemonic letter of a caption, lower-cased, if it has one.
#[must_use]
pub fn mnemonic(text: &str) -> Option<char> {
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '&' {
            match chars.next() {
                Some('&') => {}
                Some(next) => return Some(next.to_ascii_lowercase()),
                None => return None,
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(id: i32, kind: Kind, text: &'static str, width: Width) -> Cell {
        Cell::new(id, kind, text, width)
    }

    fn sample() -> Spec {
        Spec {
            width: 200,
            sections: vec![
                Section::Group(Group {
                    title: "One",
                    rows: vec![
                        Row(vec![
                            cell(0, Kind::Label, "&Name:", Width::Fixed(50)),
                            cell(10, Kind::Edit(EditStyle::Normal), "", Width::Fill),
                            cell(11, Kind::Button, "&Go", Width::Fixed(30)),
                        ]),
                        Row(vec![
                            cell(12, Kind::Check, "&A", Width::Fill),
                            cell(13, Kind::Check, "&B", Width::Fill),
                        ]),
                        Row(vec![
                            cell(0, Kind::Spacer, "", Width::Fixed(50)),
                            cell(0, Kind::Hint(2), "help", Width::Fill),
                        ]),
                    ],
                }),
                Section::Row(Row(vec![
                    cell(20, Kind::Button, "&Reset", Width::Fixed(40)),
                    cell(21, Kind::Label, "", Width::Fill),
                    cell(1, Kind::DefaultButton, "&Save", Width::Fixed(40)),
                ])),
            ],
        }
    }

    #[test]
    fn rows_fill_the_available_width_exactly() {
        let layout = compute(&sample());
        let name_row: Vec<_> = layout.controls().take(3).collect();
        let first = name_row[0].rect;
        let last = name_row[2].rect;
        assert_eq!(first.x, MARGIN + GROUP_SIDE);
        assert_eq!(last.right(), layout.width - MARGIN - GROUP_SIDE);
        let checks: Vec<_> = layout
            .controls()
            .filter(|p| p.cell.kind == Kind::Check)
            .collect();
        let total = checks[1].rect.right() - checks[0].rect.x;
        assert_eq!(total, layout.width - 2 * (MARGIN + GROUP_SIDE));
        assert!((checks[0].rect.w - checks[1].rect.w).abs() <= 1);
    }

    #[test]
    fn controls_never_overlap_and_stay_inside_the_dialog() {
        let layout = compute(&sample());
        let controls: Vec<_> = layout.controls().collect();
        for (index, left) in controls.iter().enumerate() {
            assert!(left.rect.x >= 0 && left.rect.right() <= layout.width);
            assert!(left.rect.y >= 0 && left.rect.bottom() <= layout.height);
            for right in &controls[index + 1..] {
                assert!(
                    !left.rect.overlaps(right.rect),
                    "{left:?} overlaps {right:?}"
                );
            }
        }
    }

    #[test]
    fn controls_stay_inside_their_group_frame() {
        let layout = compute(&sample());
        let Item::Frame { rect: frame, .. } = layout.items[0] else {
            panic!("a group starts with its frame");
        };
        for placed in layout.controls().take(6) {
            assert!(placed.rect.x > frame.x && placed.rect.right() < frame.right());
            assert!(placed.rect.y > frame.y && placed.rect.bottom() < frame.bottom());
        }
    }

    #[test]
    fn cells_are_centred_vertically_in_their_row() {
        let layout = compute(&sample());
        let controls: Vec<_> = layout.controls().collect();
        let label = controls[0].rect;
        let edit = controls[1].rect;
        assert_eq!(edit.h, 14);
        assert_eq!(label.y, edit.y + 2);
    }

    #[test]
    fn tab_order_follows_creation_order() {
        let layout = compute(&sample());
        let ids: Vec<i32> = layout
            .controls()
            .filter(|placed| placed.cell.kind.is_tab_stop())
            .map(|placed| placed.cell.id)
            .collect();
        assert_eq!(ids, [10, 11, 12, 13, 20, 1]);
    }

    #[test]
    fn spacers_reserve_width_without_creating_a_control() {
        let layout = compute(&sample());
        let hint = layout
            .controls()
            .find(|placed| matches!(placed.cell.kind, Kind::Hint(_)))
            .expect("hint exists");
        assert_eq!(hint.rect.x, MARGIN + GROUP_SIDE + 50 + COLUMN_GAP);
        assert_eq!(hint.rect.h, 20);
    }

    #[test]
    fn height_grows_with_every_row() {
        let mut spec = sample();
        let before = compute(&spec).height;
        if let Section::Group(group) = &mut spec.sections[0] {
            group
                .rows
                .push(Row(vec![cell(30, Kind::Check, "&C", Width::Fill)]));
        }
        assert_eq!(compute(&spec).height, before + ROW_GAP + 10);
    }

    #[test]
    fn dialog_units_convert_like_map_dialog_rect() {
        assert_eq!(to_pixels(4, 7, 4), 7);
        assert_eq!(to_pixels(8, 15, 8), 15);
        assert_eq!(to_pixels(100, 7, 4), 175);
        // 1 DLU at 150% (base 11 / 22) rounds to the nearest pixel.
        assert_eq!(to_pixels(1, 11, 4), 3);
        assert_eq!(to_pixels(1, 23, 8), 3);
    }

    #[test]
    fn mnemonics_ignore_escaped_ampersands() {
        assert_eq!(mnemonic("&Save"), Some('s'));
        assert_eq!(mnemonic("Rock && &Roll"), Some('r'));
        assert_eq!(mnemonic("Rock && Roll"), None);
        assert_eq!(mnemonic("plain"), None);
    }
}
