//! Ghostex fork: where the words of a view end, for a host that puts a control
//! right behind them without it taking part in how they wrap.

use std::{cell::RefCell, cmp::Ordering};

use gpui::{App, Bounds, Entity, Pixels, Point, TextAlign, TextLayout};

use super::{TextViewState, inline::last_row_bounds, node::BlockNode};

/// The last line of the words a [`TextView`](super::TextView) laid out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LastLine {
    /// The line's box in window coordinates, as wide as its words.
    pub bounds: Bounds<Pixels>,
    /// The words end at the box's left edge rather than its right one.
    pub right_to_left: bool,
}

/// The line a leaf laid out last. A plain leaf hands over its layout, since
/// measuring its last row walks every glyph of the paragraph and most views are
/// never asked.
pub(super) enum Line {
    Text(TextLayout, TextAlign),
    /// The last row of an inline flow, its chips and objects included.
    Row(Bounds<Pixels>),
}

impl Line {
    fn bounds(&self) -> Option<Bounds<Pixels>> {
        match self {
            Self::Text(layout, align) => last_row_bounds(layout, *align),
            Self::Row(bounds) => Some(*bounds),
        }
    }
}

thread_local! {
    /// The last leaf laid out in the view being prepainted.
    static LINE: RefCell<Option<Line>> = const { RefCell::new(None) };
    /// The last view's line, while a [`collect_last_line`] runs.
    static COLLECTED: RefCell<Option<Option<LastLine>>> = const { RefCell::new(None) };
}

/// Runs `prepaint`, which prepaints one or more [`TextView`](super::TextView)s,
/// and returns where the words of the last of them end: `None` when it closes
/// with anything but words (a code block, a table, a host's own block).
pub fn collect_last_line<R>(prepaint: impl FnOnce() -> R) -> (R, Option<LastLine>) {
    let outer = COLLECTED.with(|slot| slot.replace(Some(None)));
    let result = prepaint();
    let last_line = COLLECTED.with(|slot| slot.replace(outer)).flatten();
    (result, last_line)
}

/// A leaf of plain text was laid out. Leaves report in document order.
pub(super) fn report_text(layout: &TextLayout, align: TextAlign) {
    LINE.with(|slot| slot.replace(Some(Line::Text(layout.clone(), align))));
}

/// An inline flow was laid out in `fragments`, each a box on one row.
pub(super) fn report_flow(fragments: impl Iterator<Item = Bounds<Pixels>> + Clone) {
    if let Some(row) = last_row(fragments) {
        LINE.with(|slot| slot.replace(Some(Line::Row(row))));
    }
}

/// Prepaints the content of the view `state`, whose box starts at `origin`,
/// and reports its last line.
///
/// GPUI reuses the content's prepaint while nothing in it changed, so the line
/// is kept on the state, with the origin it was laid out from.
pub(super) fn prepaint_view(
    state: &Entity<TextViewState>,
    origin: Point<Pixels>,
    cx: &mut App,
    prepaint: impl FnOnce(&mut App),
) {
    let outer = LINE.with(|slot| slot.take());
    prepaint(cx);
    if let Some(line) = LINE.with(|slot| slot.replace(outer)) {
        state.update(cx, |state, _| state.last_line = Some((line, origin)));
    }
    COLLECTED.with(|slot| {
        if let Some(collected) = slot.borrow_mut().as_mut() {
            *collected = view_line(state.read(cx), origin);
        }
    });
}

fn view_line(state: &TextViewState, origin: Point<Pixels>) -> Option<LastLine> {
    let right_to_left = closing_words(&state.parsed_content.document.blocks)?;
    let (line, laid_out_from) = state.last_line.as_ref()?;
    let bounds = line.bounds()?;
    Some(LastLine {
        bounds: Bounds::new(bounds.origin + origin - *laid_out_from, bounds.size),
        right_to_left,
    })
}

/// The box around the fragments on the lowest row.
fn last_row(fragments: impl Iterator<Item = Bounds<Pixels>> + Clone) -> Option<Bounds<Pixels>> {
    let middle = fragments
        .clone()
        .max_by(|a, b| {
            a.bottom()
                .partial_cmp(&b.bottom())
                .unwrap_or(Ordering::Equal)
        })?
        .center()
        .y;
    fragments
        .filter(|fragment| fragment.top() <= middle && fragment.bottom() >= middle)
        .reduce(|row, fragment| row.union(&fragment))
}

/// The direction of the words `blocks` close with, or `None` when they close
/// with something else.
fn closing_words(blocks: &[BlockNode]) -> Option<bool> {
    let last = blocks
        .iter()
        .rev()
        .find(|block| !matches!(block, BlockNode::Definition { .. }))?;
    match last {
        BlockNode::Paragraph(words) => Some(words.is_right_to_left()),
        BlockNode::Heading { children, .. } => Some(children.is_right_to_left()),
        BlockNode::Root { children, .. }
        | BlockNode::Blockquote { children, .. }
        | BlockNode::List { children, .. }
        | BlockNode::ListItem { children, .. } => closing_words(children),
        _ => None,
    }
}
