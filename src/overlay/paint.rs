//! Display lists for incremental repaints of the editor overlay.
//!
//! The editor is drawn by one paint routine that calls a handful of drawing
//! primitives (fill a rectangle, draw a line, draw text, blit a frame, ...).
//! Each frame the routine runs twice:
//!
//! 1. In *record* mode every primitive notes one [PaintOp] (a hash of its
//!    arguments plus the pixels it can touch) and paints nothing.
//! 2. The new display list is compared with the previous frame's. Pixels that
//!    no differing operation touches come out the same, so only the union of
//!    the differing operations' bounds needs repainting.
//! 3. The routine runs again with that union as the [clip]. Every primitive
//!    writes only inside the clip and produces exactly the pixels an unclipped
//!    draw would, so the buffer ends up equal to a full repaint.
//!
//! The mode lives in thread-locals so the drawing helpers keep their plain
//! `(buffer, width, height, ...)` signatures; the overlay paints on one thread.

use std::{
    cell::{Cell, RefCell},
    hash::{DefaultHasher, Hash, Hasher},
};

/// A half-open pixel rectangle: `left <= x < right`, `top <= y < bottom`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Clip {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Clip {
    /// No clipping at all.
    pub const EVERYTHING: Self = Self {
        left: i32::MIN,
        top: i32::MIN,
        right: i32::MAX,
        bottom: i32::MAX,
    };

    /// The rectangle with these edges, or `None` when it is empty.
    pub fn from_edges(left: i32, top: i32, right: i32, bottom: i32) -> Option<Self> {
        (right > left && bottom > top).then_some(Self {
            left,
            top,
            right,
            bottom,
        })
    }

    /// The rectangle at `(x, y)` of this size, or `None` when it is empty.
    pub fn from_rect(x: i32, y: i32, width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        Self::from_edges(x, y, x.saturating_add(width), y.saturating_add(height))
    }

    /// The whole `width` x `height` buffer.
    pub fn screen(width: u32, height: u32) -> Option<Self> {
        Self::from_edges(
            0,
            0,
            i32::try_from(width).unwrap_or(i32::MAX),
            i32::try_from(height).unwrap_or(i32::MAX),
        )
    }

    pub fn intersect(self, other: Self) -> Option<Self> {
        Self::from_edges(
            self.left.max(other.left),
            self.top.max(other.top),
            self.right.min(other.right),
            self.bottom.min(other.bottom),
        )
    }

    pub fn intersects(self, other: Self) -> bool {
        self.intersect(other).is_some()
    }

    pub fn contains(self, other: Self) -> bool {
        self.left <= other.left
            && self.top <= other.top
            && self.right >= other.right
            && self.bottom >= other.bottom
    }

    /// The parts of this rectangle outside `other`, as up to four disjoint
    /// rectangles (a band above, a band below, then the sides in between).
    pub fn subtract(self, other: Self) -> [Option<Self>; 4] {
        let Some(shared) = self.intersect(other) else {
            return [Some(self), None, None, None];
        };
        [
            Self::from_edges(self.left, self.top, self.right, shared.top),
            Self::from_edges(self.left, shared.bottom, self.right, self.bottom),
            Self::from_edges(self.left, shared.top, shared.left, shared.bottom),
            Self::from_edges(shared.right, shared.top, self.right, shared.bottom),
        ]
    }

    pub fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    pub fn width(self) -> i32 {
        self.right.saturating_sub(self.left)
    }

    pub fn height(self) -> i32 {
        self.bottom.saturating_sub(self.top)
    }
}

/// One recorded drawing call.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PaintOp {
    /// Hash of the primitive's kind and every argument that affects its pixels.
    key: u64,
    /// Every pixel the call may write (and, for `reads`, read).
    bounds: Clip,
    /// The call reads other pixels of the buffer, not just the one it writes
    /// (pixelation averages blocks), so it must be repainted whole or not at all.
    reads: bool,
    /// Set for calls that paint exactly `bounds` with content that depends on
    /// nothing else but this value (a source copy, say). When two frames hold
    /// such calls with the same slot but different bounds, only the parts of the
    /// rectangles that are not shared can differ.
    slot: Option<u64>,
}

thread_local! {
    static PAINT_CLIP: Cell<Clip> = const { Cell::new(Clip::EVERYTHING) };
    static RECORDED: RefCell<Option<Vec<PaintOp>>> = const { RefCell::new(None) };
}

/// The rectangle the drawing primitives may currently write to.
pub(super) fn clip() -> Clip {
    PAINT_CLIP.get()
}

/// Called first by every drawing primitive. While recording it notes the call
/// and returns `true`, and the primitive must return without painting.
/// `bounds` is `None` for a call that draws nothing.
pub(super) fn record_op(bounds: Option<Clip>, reads: bool, key: impl Hash) -> bool {
    RECORDED.with_borrow_mut(|recorded| {
        let Some(ops) = recorded else {
            return false;
        };
        if let Some(bounds) = bounds {
            let mut hasher = DefaultHasher::new();
            key.hash(&mut hasher);
            ops.push(PaintOp {
                key: hasher.finish(),
                bounds,
                reads,
                slot: None,
            });
        }
        true
    })
}

/// [record_op] for a call that paints exactly `bounds` with content identified
/// by `slot` (see [PaintOp]'s `slot`).
pub(super) fn record_rect_op(bounds: Option<Clip>, slot: impl Hash) -> bool {
    RECORDED.with_borrow_mut(|recorded| {
        let Some(ops) = recorded else {
            return false;
        };
        if let Some(bounds) = bounds {
            let mut slot_hasher = DefaultHasher::new();
            slot.hash(&mut slot_hasher);
            let slot = slot_hasher.finish();
            let mut hasher = DefaultHasher::new();
            (slot, bounds.left, bounds.top, bounds.right, bounds.bottom).hash(&mut hasher);
            ops.push(PaintOp {
                key: hasher.finish(),
                bounds,
                reads: false,
                slot: Some(slot),
            });
        }
        true
    })
}

/// Restores the previous paint mode even if painting panics.
struct ModeGuard {
    clip: Clip,
}

impl Drop for ModeGuard {
    fn drop(&mut self) {
        PAINT_CLIP.set(self.clip);
        RECORDED.set(None);
    }
}

/// Runs `paint` as a display list into `ops` (cleared first, so its
/// allocation is reused) without touching any pixels.
pub(super) fn record(mut ops: Vec<PaintOp>, paint: impl FnOnce()) -> Vec<PaintOp> {
    ops.clear();
    let _guard = ModeGuard { clip: clip() };
    RECORDED.set(Some(ops));
    paint();
    RECORDED.take().unwrap_or_default()
}

/// Runs `paint` writing only the pixels inside `area`.
pub(super) fn paint_clipped(area: Clip, paint: impl FnOnce()) {
    let _guard = ModeGuard {
        clip: PAINT_CLIP.replace(area),
    };
    paint();
}

/// Most rectangles a [Damage] keeps apart; more are merged.
const MAX_DAMAGE_RECTS: usize = 8;

/// A few rectangles that together cover every pixel to repaint, so a change at
/// each end of the toolbar does not repaint everything between them.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Damage {
    rects: [Option<Clip>; MAX_DAMAGE_RECTS],
    /// Pixels two rectangles may waste before merging them stops paying off; see
    /// [acceptable_waste].
    merge_free: i64,
}

impl Damage {
    pub fn everything(area: Option<Clip>) -> Self {
        let mut damage = Self::default();
        damage.rects[0] = area;
        damage
    }

    pub fn rects(&self) -> impl Iterator<Item = Clip> + '_ {
        self.rects.iter().flatten().copied()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.rects().next().is_none()
    }

    #[cfg(test)]
    /// Total pixels repainted (overlaps counted twice, as they are painted twice).
    pub fn area(&self) -> i64 {
        self.rects()
            .map(|rect| i64::from(rect.width()) * i64::from(rect.height()))
            .sum()
    }

    #[cfg(test)]
    /// One rectangle around all of the damage.
    pub fn bounding(&self) -> Option<Clip> {
        self.rects().reduce(Clip::union)
    }

    /// The damage inside `area` only.
    pub fn intersect(mut self, area: Clip) -> Self {
        for rect in &mut self.rects {
            *rect = rect.and_then(|rect| rect.intersect(area));
        }
        self
    }

    fn add(&mut self, area: Clip) {
        let cheapest = self
            .rects
            .iter()
            .enumerate()
            .filter_map(|(index, rect)| Some((index, merge_waste(*rect.as_ref()?, area))))
            .min_by_key(|(_, waste)| *waste);
        let free = self.rects.iter().position(Option::is_none);
        match (cheapest, free) {
            (Some((index, waste)), _)
                if waste <= acceptable_waste(self.rects[index], area, self.merge_free) =>
            {
                self.merge_into(index, area);
            }
            (_, Some(slot)) => self.rects[slot] = Some(area),
            (Some((index, _)), None) => self.merge_into(index, area),
            (None, None) => unreachable!("an empty damage has free slots"),
        }
    }

    /// Grows rectangle `index` by `area`, then folds in any other
    /// rectangle that is now cheap to merge.
    fn merge_into(&mut self, index: usize, area: Clip) {
        let Some(rect) = self.rects[index] else {
            return;
        };
        let mut grown = rect.union(area);
        self.rects[index] = None;
        loop {
            let cheap = self.rects.iter().position(|other| {
                other.is_some_and(|other| {
                    merge_waste(grown, other)
                        <= acceptable_waste(Some(grown), other, self.merge_free)
                })
            });
            match cheap {
                Some(other) => {
                    grown = grown.union(self.rects[other].take().expect("checked above"));
                }
                None => break,
            }
        }
        self.rects[index] = Some(grown);
    }
}

fn pixels(rect: Clip) -> i64 {
    i64::from(rect.width()) * i64::from(rect.height())
}

/// Pixels a merged rectangle would repaint that neither rectangle needs.
fn merge_waste(a: Clip, b: Clip) -> i64 {
    pixels(a.union(b)) - pixels(a) - pixels(b) + a.intersect(b).map_or(0, pixels)
}

/// Merging is worth it while it wastes less than another clipped paint pass
/// costs, or a quarter of what is repainted anyway. A pass walks every drawing
/// call, so its cost grows with the call count; `merge_free` is that cost in
/// pixels. An L-shaped change along two edges of a large region stays two
/// rectangles instead of becoming the whole region.
fn acceptable_waste(rect: Option<Clip>, area: Clip, merge_free: i64) -> i64 {
    let needed = rect.map_or(0, pixels) + pixels(area);
    (needed / 4).max(merge_free)
}

/// Pixels a clipped pass costs per drawing call walked: a pass over the editor's
/// ~300 calls costs about as much as painting 30,000 pixels (measured with the
/// `editor_frame_cost` benchmark).
const MERGE_FREE_PIXELS_PER_CALL: i64 = 100;

/// How far ahead [damage] looks for the point where two display lists agree again.
const RESYNC_WINDOW: usize = 64;

/// The pixels that can differ between two frames drawn by the same paint
/// routine, given their display lists; empty when nothing changed.
///
/// A pixel's value is the result of the operations that touch it, applied in
/// order. Operations in the common prefix and suffix of both lists are the same
/// calls in the same order, so a pixel touched only by those is unchanged.
pub(super) fn damage(before: &[PaintOp], after: &[PaintOp]) -> Damage {
    let prefix = before
        .iter()
        .zip(after)
        .take_while(|(old, new)| old == new)
        .count();
    let longest_suffix = before.len().min(after.len()) - prefix;
    let suffix = before
        .iter()
        .rev()
        .zip(after.iter().rev())
        .take(longest_suffix)
        .take_while(|(old, new)| old == new)
        .count();
    let old = &before[prefix..before.len() - suffix];
    let new = &after[prefix..after.len() - suffix];
    // Match equal operations in order and damage only the unmatched ones. Any
    // in-order matching of equal operations keeps the argument above: a pixel
    // touched only by matched operations sees the same calls in the same order.
    let mut damage = Damage {
        merge_free: i64::try_from(after.len()).unwrap_or(i64::MAX / 1024)
            * MERGE_FREE_PIXELS_PER_CALL,
        ..Damage::default()
    };
    let add = |damage: &mut Damage, ops: &[PaintOp]| {
        for op in ops {
            damage.add(op.bounds);
        }
    };
    let (mut i, mut j) = (0, 0);
    while i < old.len() && j < new.len() {
        if old[i] == new[j] {
            i += 1;
            j += 1;
            continue;
        }
        // Resynchronise at the nearest point where the lists agree again:
        // operations inserted, removed or replaced.
        let (skip_old, skip_new) = (1..=RESYNC_WINDOW)
            .find_map(|k| {
                if j + k < new.len() && old[i] == new[j + k] {
                    Some((0, k))
                } else if i + k < old.len() && old[i + k] == new[j] {
                    Some((k, 0))
                } else if i + k < old.len() && j + k < new.len() && old[i + k] == new[j + k] {
                    Some((k, k))
                } else {
                    None
                }
            })
            .unwrap_or((1, 1));
        let (removed, added) = (&old[i..i + skip_old], &new[j..j + skip_new]);
        if removed.len() == added.len() {
            // Calls replaced one for one, between the same two unchanged calls.
            for (before, after) in removed.iter().zip(added) {
                if before.slot.is_some() && before.slot == after.slot {
                    // The same call on another rectangle: pixels in both
                    // rectangles get the same content, so only the rest can change.
                    for rect in before.bounds.subtract(after.bounds).into_iter().flatten() {
                        damage.add(rect);
                    }
                    for rect in after.bounds.subtract(before.bounds).into_iter().flatten() {
                        damage.add(rect);
                    }
                } else {
                    damage.add(before.bounds);
                    damage.add(after.bounds);
                }
            }
        } else {
            add(&mut damage, removed);
            add(&mut damage, added);
        }
        i += skip_old;
        j += skip_new;
    }
    add(&mut damage, &old[i..]);
    add(&mut damage, &new[j..]);
    // An operation that reads its neighbours gives different results when any
    // pixel under it changed, and a clipped repaint would read stale pixels
    // outside the clip, so it is repainted whole.
    loop {
        let mut grown = false;
        for op in after.iter().filter(|op| op.reads) {
            let partly_covered = damage.rects().any(|rect| rect.intersects(op.bounds))
                && !damage.rects().any(|rect| rect.contains(op.bounds));
            if partly_covered {
                damage.add(op.bounds);
                grown = true;
            }
        }
        if !grown {
            return damage;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(key: u64, left: i32, reads: bool) -> PaintOp {
        PaintOp {
            key,
            // Spread along the diagonal so separate calls are far apart.
            bounds: Clip::from_rect(left, left, 10, 10).unwrap(),
            reads,
            slot: None,
        }
    }

    #[test]
    fn identical_lists_have_no_damage() {
        let list = [op(1, 0, false), op(2, 20, false)];
        assert!(damage(&list, &list).is_empty());
        assert!(damage(&[], &[]).is_empty());
    }

    #[test]
    fn appended_operations_only_damage_themselves() {
        let before = [op(1, 0, false), op(9, 100, false)];
        let after = [op(1, 0, false), op(2, 40, false), op(9, 100, false)];
        assert_eq!(
            damage(&before, &after).bounding(),
            Clip::from_rect(40, 40, 10, 10)
        );
    }

    #[test]
    fn changed_operations_damage_old_and_new_bounds() {
        let before = [op(1, 0, false), op(2, 20, false), op(9, 100, false)];
        let after = [op(1, 0, false), op(3, 50, false), op(9, 100, false)];
        assert_eq!(
            damage(&before, &after).bounding(),
            Clip::from_edges(20, 20, 60, 60)
        );
    }

    #[test]
    fn repeated_operations_still_find_the_change() {
        // Prefix and suffix may not overlap even when the lists repeat a call.
        let before = [op(1, 0, false), op(1, 0, false)];
        let after = [op(1, 0, false), op(1, 0, false), op(1, 0, false)];
        assert_eq!(
            damage(&before, &after).bounding(),
            Clip::from_rect(0, 0, 10, 10)
        );
    }

    #[test]
    fn unchanged_operations_between_two_changes_are_not_damaged() {
        let before = [op(1, 0, false), op(5, 200, false), op(2, 400, false)];
        let after = [op(3, 0, false), op(5, 200, false), op(4, 400, false)];
        let expected = [
            Clip::from_rect(0, 0, 10, 10),
            Clip::from_rect(400, 400, 10, 10),
        ];
        assert_eq!(
            damage(&before, &after)
                .rects()
                .map(Some)
                .collect::<Vec<_>>(),
            expected
        );
        // Removing a call and adding another one elsewhere.
        let before = [op(1, 0, false), op(5, 200, false), op(6, 300, false)];
        let after = [op(5, 200, false), op(6, 300, false), op(7, 400, false)];
        let expected = [
            Clip::from_rect(0, 0, 10, 10),
            Clip::from_rect(400, 400, 10, 10),
        ];
        assert_eq!(
            damage(&before, &after)
                .rects()
                .map(Some)
                .collect::<Vec<_>>(),
            expected
        );
    }

    #[test]
    fn many_separate_changes_merge_into_a_few_rectangles() {
        let before: Vec<PaintOp> = (0..10).map(|i| op(i, i as i32 * 100, false)).collect();
        let after: Vec<PaintOp> = (0..10).map(|i| op(i + 50, i as i32 * 100, false)).collect();
        let damage = damage(&before, &after);
        assert!(damage.rects().count() <= MAX_DAMAGE_RECTS);
        assert_eq!(damage.bounding(), Clip::from_edges(0, 0, 910, 910));
    }

    #[test]
    fn two_edges_of_a_rectangle_stay_two_rectangles() {
        let top = PaintOp {
            key: 1,
            bounds: Clip::from_rect(0, 0, 1000, 2).unwrap(),
            reads: false,
            slot: None,
        };
        let right = PaintOp {
            key: 2,
            bounds: Clip::from_rect(990, 0, 10, 600).unwrap(),
            reads: false,
            slot: None,
        };
        let damage = damage(&[], &[top, right]);
        assert_eq!(damage.rects().count(), 2);
        assert!(damage.area() < 10_000);
    }

    fn rect_op(slot: u64, left: i32, top: i32, width: i32, height: i32) -> PaintOp {
        let ops = record(Vec::new(), || {
            record_rect_op(Clip::from_rect(left, top, width, height), slot);
        });
        ops[0]
    }

    #[test]
    fn a_resized_rectangle_call_only_damages_the_rectangles_that_differ() {
        let before = [rect_op(1, 100, 100, 800, 600)];
        let after = [rect_op(1, 100, 100, 803, 604)];
        let damage = damage(&before, &after);
        // Two thin strips (right and bottom), not the 800x600 region.
        assert_eq!(damage.area(), 3 * 604 + 4 * 800);
        assert_eq!(damage.rects().count(), 2);
        // Shrinking again damages the same strips.
        assert_eq!(super::damage(&after, &before).area(), 3 * 604 + 4 * 800);
        // A different slot or a disjoint rectangle damages both whole rectangles.
        let other = [rect_op(2, 100, 100, 803, 604)];
        assert_eq!(
            super::damage(&before, &other).bounding(),
            Clip::from_rect(100, 100, 803, 604)
        );
    }

    #[test]
    fn subtract_splits_into_disjoint_pieces_that_cover_the_difference() {
        let outer = Clip::from_rect(0, 0, 20, 20).unwrap();
        let inner = Clip::from_rect(5, 5, 20, 8).unwrap();
        let pieces: Vec<Clip> = outer.subtract(inner).into_iter().flatten().collect();
        let covered = |x: i32, y: i32| {
            pieces
                .iter()
                .any(|p| x >= p.left && x < p.right && y >= p.top && y < p.bottom)
        };
        for y in -1..22 {
            for x in -1..22 {
                let in_outer = (0..20).contains(&x) && (0..20).contains(&y);
                let in_inner = (5..25).contains(&x) && (5..13).contains(&y);
                assert_eq!(covered(x, y), in_outer && !in_inner, "({x}, {y})");
            }
        }
        for (index, a) in pieces.iter().enumerate() {
            for b in pieces.iter().skip(index + 1) {
                assert!(!a.intersects(*b));
            }
        }
        assert_eq!(
            outer.subtract(Clip::from_rect(50, 50, 5, 5).unwrap())[0],
            Some(outer)
        );
    }

    #[test]
    fn reading_operations_under_the_damage_are_repainted_whole() {
        let wide = PaintOp {
            key: 7,
            bounds: Clip::from_rect(0, 0, 100, 10).unwrap(),
            reads: true,
            slot: None,
        };
        let before = [op(1, 0, false), wide];
        let after = [op(2, 0, false), wide];
        assert_eq!(
            damage(&before, &after).bounding(),
            Clip::from_rect(0, 0, 100, 10)
        );
        // A reading operation elsewhere does not grow the damage.
        let far = PaintOp {
            key: 8,
            bounds: Clip::from_rect(500, 0, 10, 10).unwrap(),
            reads: true,
            slot: None,
        };
        assert_eq!(
            damage(&[op(1, 0, false), far], &[op(2, 0, false), far]).bounding(),
            Clip::from_rect(0, 0, 10, 10)
        );
    }

    #[test]
    fn recording_skips_painting_and_restores_the_mode() {
        let mut painted = false;
        let ops = record(Vec::new(), || {
            if !record_op(Clip::from_rect(1, 2, 3, 4), false, ("fill", 1)) {
                painted = true;
            }
            assert!(record_op(None, false, "nothing"));
        });
        assert!(!painted);
        assert_eq!(ops.len(), 1);
        assert!(!record_op(Clip::from_rect(0, 0, 1, 1), false, 0));
        let area = Clip::from_rect(5, 5, 5, 5).unwrap();
        paint_clipped(area, || assert_eq!(clip(), area));
        assert_eq!(clip(), Clip::EVERYTHING);
    }
}
