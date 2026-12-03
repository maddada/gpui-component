//! Whole lines a consumer draws as code: a panel behind their rows and a code
//! font for their text, as a chat box shows a fenced block. Presentation only;
//! none of this enters document history.
use std::{ops::Range, rc::Rc};

use gpui::{Context, Font, Hsla, Pixels};

use super::{InputBaseState, InputModeKind};

/// How [`InputBaseState::set_code_panels`] draws its lines.
#[derive(Clone, Debug, PartialEq)]
pub struct CodePanelStyle {
    /// The font the panel's text is laid out, wrapped and drawn in.
    pub font: Font,
    pub background: Hsla,
    pub border: Option<Hsla>,
    pub corner_radius: Pixels,
    /// How far the panel reaches past the text on the left and right, into
    /// the input's own padding.
    pub inset_x: Pixels,
}

impl<M: InputModeKind> InputBaseState<M> {
    /// Draw each range's lines as one code panel. A range is line-aligned: it
    /// starts at its first line's start and ends at its last line's end
    /// (before the newline). `None` or no ranges clears them.
    pub fn set_code_panels(
        &mut self,
        panels: Vec<Range<usize>>,
        style: Option<CodePanelStyle>,
        cx: &mut Context<Self>,
    ) {
        let len = self.text.len();
        let mut panels: Vec<Range<usize>> = panels
            .into_iter()
            .map(|range| range.start.min(len)..range.end.min(len))
            .filter(|range| range.start <= range.end)
            .collect();
        panels.sort_by_key(|range| range.start);
        if style.is_none() {
            panels.clear();
        }
        let panels: Rc<[Range<usize>]> = Rc::from(panels);
        if self.code_panels == panels && self.code_panel_style == style {
            return;
        }
        let font = style.as_ref().map(|style| style.font.clone());
        self.code_panels = panels.clone();
        self.code_panel_style = style;
        self.display_map.set_code_font(panels, font, cx);
        cx.notify();
    }
}
