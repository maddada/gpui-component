//! Ghostex fork: one or two letters drawn over the icon of an inline mark, as an
//! account's letters sit on its agent's logo.

use gpui::{
    AnyElement, App, Bounds, FontWeight, Hsla, IntoElement as _, ParentElement as _, Pixels,
    SharedString, Styled as _, TextAlign, TextRun, TransformationMatrix, Window, div, font, point,
    svg,
};

/// The letters of a mark and how strong the icon stays under them.
#[derive(Clone, Debug, PartialEq)]
pub struct MarkLetters {
    pub text: SharedString,
    pub font_family: SharedString,
    pub font_size: Pixels,
    pub font_weight: FontWeight,
    pub icon_opacity: f32,
}

impl MarkLetters {
    /// The mark as an element, `size` wide and high.
    pub(crate) fn element(&self, path: SharedString, size: Pixels, color: Hsla) -> AnyElement {
        div()
            .relative()
            .flex_shrink_0()
            .size(size)
            .flex()
            .items_center()
            .justify_center()
            .child(
                svg()
                    .absolute()
                    .inset_0()
                    .path(path)
                    .size(size)
                    .text_color(color.opacity(self.icon_opacity)),
            )
            .child(
                div()
                    .relative()
                    .whitespace_nowrap()
                    .font_family(self.font_family.clone())
                    .font_weight(self.font_weight)
                    .text_size(self.font_size)
                    .line_height(self.font_size)
                    .text_color(color)
                    .child(self.text.clone()),
            )
            .into_any_element()
    }

    /// Paints the mark in `bounds`.
    pub(crate) fn paint(
        &self,
        path: SharedString,
        bounds: Bounds<Pixels>,
        color: Hsla,
        window: &mut Window,
        cx: &mut App,
    ) {
        _ = window.paint_svg(
            bounds,
            path,
            None,
            TransformationMatrix::unit(),
            color.opacity(self.icon_opacity),
            cx,
        );
        let mut face = font(self.font_family.clone());
        face.weight = self.font_weight;
        let run = TextRun {
            len: self.text.len(),
            font: face,
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line =
            window
                .text_system()
                .shape_line(self.text.clone(), self.font_size, &[run], None);
        let origin = point(
            bounds.origin.x + (bounds.size.width - line.width) / 2.,
            bounds.origin.y + (bounds.size.height - self.font_size) / 2.,
        );
        _ = line.paint(origin, self.font_size, TextAlign::Left, None, window, cx);
    }
}
