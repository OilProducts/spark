//! Typeset Markdown math locally. Only the outlines produced by latex-rust reach GPUI.
use gpui::{
    App, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    StatefulInteractiveElement as _, Styled as _, Window, div, svg,
};
use gpui_component::{
    ActiveTheme as _,
    text::{
        InlineElement, InlineRenderContext, MarkdownNode, MarkdownParseContext, MarkdownPlugin,
        markdown_ast,
    },
};
use latex_rust::{
    Dim, MathFont, MathStyle, SvgImage, SvgOptions, layout, parse, render_svg_with_metrics,
};
use std::sync::OnceLock;

pub(super) enum Math {
    Inline,
    Display,
}

fn em(points: &Dim) -> f32 {
    f32::from_bits(points.to_ieee32_bits()) / 12.0
}

fn typeset(value: &str, style: MathStyle) -> Option<SvgImage> {
    // Chat text is untrusted. Skip definitions, environments (including user-sized
    // column counts) and explicit dimensions before macro expansion and layout.
    if value.len() > 1024
        || [
            r"\def",
            r"\gdef",
            r"\let",
            r"\newcommand",
            r"\renewcommand",
            r"\providecommand",
            r"\DeclareMathOperator",
            r"\begin",
            r"\rule",
            r"\raisebox",
            r"\genfrac",
            r"\above",
            r"\kern",
            r"\mkern",
            r"\mskip",
            r"\hspace",
            r"\vspace",
            r"\mspace",
        ]
        .iter()
        .any(|command| value.contains(command))
    {
        return None;
    }
    static FONT: OnceLock<Option<MathFont>> = OnceLock::new();
    let font = FONT
        .get_or_init(|| MathFont::stix_two_math().ok())
        .as_ref()?;
    let tree = layout(&parse(value).ok()?, font, style).ok()?;
    let image = render_svg_with_metrics(&tree, font, &SvgOptions::new()).ok()?;
    // Inline objects can't wrap. Keep oversized expressions selectable as source.
    let width = em(&image.width_pt);
    let height = em(&image.height_pt);
    (width > 0. && width <= 16. && height > 0. && height <= 10.).then_some(image)
}

fn formula(image: &SvgImage, size: Pixels, color: Hsla) -> impl IntoElement {
    // GPUI rejects an inline object if rounding its height drops it below the baseline.
    svg()
        .debug_selector(|| "math".into())
        .data(image.svg.as_bytes())
        .w((size * em(&image.width_pt)).ceil())
        .h((size * em(&image.height_pt)).ceil())
        .text_color(color)
        .flex_none()
}

impl MarkdownPlugin for Math {
    fn name(&self) -> &str {
        "spark-math"
    }

    fn is_block(&self) -> bool {
        matches!(self, Self::Display)
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let (value, style) = match (self, node) {
            (Self::Inline, markdown_ast::Node::InlineMath(m)) => (&m.value, MathStyle::Text),
            (Self::Display, markdown_ast::Node::Math(m)) if m.meta.is_none() => {
                (&m.value, MathStyle::Display)
            }
            _ => return None,
        };
        let raw = cx.node_source(node)?;
        // Leave prices and unfinished streamed fences alone.
        if !raw.starts_with("$$")
            || raw.starts_with("$$$")
            || (self.is_block() && raw.lines().last()?.trim() != "$$")
        {
            return None;
        }
        Some(
            MarkdownNode::new(self.name(), typeset(value, style)?)
                .text(raw.to_owned())
                .accessibility_label(format!("Formula {value}")),
        )
    }

    fn render(&self, node: &MarkdownNode, window: &mut Window, cx: &mut App) -> impl IntoElement {
        div()
            .id(("math", node.source_range().unwrap_or_default().start))
            .role(gpui::Role::Math)
            .aria_label(node.accessibility_name().to_owned())
            .w_full()
            .flex()
            .justify_center()
            .children(
                node.data::<SvgImage>()
                    .map(|image| formula(image, window.rem_size(), cx.theme().foreground)),
            )
    }

    fn render_inline(
        &self,
        node: &MarkdownNode,
        ctx: &InlineRenderContext,
        _: &mut Window,
        _: &mut App,
    ) -> Option<InlineElement> {
        let image = node.data::<SvgImage>()?;
        Some(
            InlineElement::new(formula(image, ctx.font_size(), ctx.text_style().color))
                .with_baseline(ctx.font_size() * em(&image.baseline_pt)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_math_stays_as_source() {
        for source in [
            r"\newcommand{\n}{x}\n",
            r"\begin{alignat}{3} a & b \end{alignat}",
            r"\rule{12pt}{2pt}",
            r"\href{https://example.invalid}{link}",
            r"\frac{1}{",
            &"x".repeat(80),
            &"x ".repeat(513),
        ] {
            assert!(typeset(source, MathStyle::Text).is_none(), "{source}");
        }
    }
}
