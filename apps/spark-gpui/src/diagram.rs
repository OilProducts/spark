//! Render a snapshot on demand, keeping the original code block and Copy intact.
use gpui::{
    App, ImageSource, InteractiveElement as _, ObjectFit, ParentElement as _, RenderImage,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Window, img, px,
};
use gpui_component::{
    ActiveTheme as _, WindowExt as _,
    dialog::{DialogClose, DialogFooter},
};
use mmdflux::{OutputFormat, RenderConfig, SvgThemeConfig};
use resvg::{tiny_skia, usvg};
use std::sync::Arc;

fn preview(source: &str, dark: bool) -> Option<RenderImage> {
    // ponytail: keep synchronous layout small on Wasm. Exclude configuration,
    // fan-out shorthand and graph formats other than the two supported here.
    if source.len() > 1024
        || source.split(['\n', ';']).count() > 32
        || source.contains('&')
        || source.contains("%%")
        || !matches!(
            source.trim().split_once(char::is_whitespace)?.0,
            "graph" | "flowchart" | "sequenceDiagram"
        )
    {
        return None;
    }
    // Missing STIX glyphs would leave a diagram with incomplete labels.
    if !source.is_ascii() {
        let font = latex_rust::MathFont::stix_two_text().ok()?;
        if source
            .chars()
            .any(|c| !c.is_ascii() && font.glyph(c).is_err())
        {
            return None;
        }
    }
    // The renderer can silently omit unsupported statements in permissive mode.
    let status: serde_json::Value =
        serde_json::from_str(&mmdflux::validate_diagram(source)).ok()?;
    if status["valid"] != true || !status["diagnostics"].is_null() {
        return None;
    }
    let config = RenderConfig {
        svg_theme: Some(SvgThemeConfig {
            name: Some(if dark { "github-dark" } else { "github-light" }.into()),
            line: dark.then(|| "#94acd3".into()),
            border: dark.then(|| "#7286a5".into()),
            surface: dark.then(|| "#273342".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let svg = mmdflux::render_diagram(source, OutputFormat::Svg, &config).ok()?;

    // Use the same embedded face on both platforms. Disable usvg's default
    // file and data URL resolvers even though the SVG is generated locally.
    let mut options = usvg::Options {
        font_family: latex_rust::STIX_TWO_TEXT_NAME.into(),
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_string: Box::new(|_, _| None),
            resolve_data: Box::new(|_, _, _| None),
        },
        ..Default::default()
    };
    options
        .fontdb_mut()
        .load_font_data(latex_rust::STIX_TWO_TEXT_OTF.to_vec());
    options
        .fontdb_mut()
        .set_sans_serif_family(latex_rust::STIX_TWO_TEXT_NAME);
    let tree = usvg::Tree::from_str(&svg, &options).ok()?;
    let size = tree.size().to_int_size();
    if size.width() > 1200 || size.height() > 800 {
        return None;
    }
    let (width, height) = (size.width() * 2, size.height() * 2);
    let mut pixels = tiny_skia::Pixmap::new(width, height)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(2., 2.),
        &mut pixels.as_mut(),
    );
    // GPUI expects BGRA.
    for pixel in pixels.data_mut().as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let bitmap = image::RgbaImage::from_raw(width, height, pixels.take())?;
    Some(RenderImage::new([image::Frame::new(bitmap)]))
}

pub(super) fn open(source: gpui::SharedString, window: &mut Window, cx: &mut App) {
    let diagram = preview(&source, cx.theme().is_dark()).map(Arc::new);
    window.open_dialog(cx, move |dialog, window, _| {
        let dialog = dialog.centered().close_button(false).footer(
            DialogFooter::new().child(DialogClose::new().trigger(|button| button.label("Close"))),
        );
        let Some(image) = &diagram else {
            return dialog
                .title("Preview unavailable")
                .child("Try a short Mermaid flowchart or sequence diagram.");
        };
        let size = image.size(0);
        let width = px(size.width.0 as f32 / 2.);
        let height = px(size.height.0 as f32 / 2.);
        let image = image.clone();
        dialog
            .title("Mermaid diagram")
            .width((width + px(60.)).max(px(360.)))
            .child(
                gpui::div()
                    .id("mermaid")
                    .role(gpui::Role::Image)
                    .aria_label(source.clone())
                    .w_full()
                    .h(height.min(window.viewport_size().height - px(160.)))
                    .child(
                        img(ImageSource::Render(image.clone()))
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    ),
            )
            .on_close(move |_, w, cx| cx.drop_image(image.clone(), Some(w)))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_small_mermaid_diagrams_only() {
        for source in [
            "graph TD; A-->B",
            "flowchart LR\nA[Path] --> B{Open?}\nB -->|Yes| C[North]\nB -->|No| D[East]",
            "sequenceDiagram\nSam->>Kim: Ready?\nKim-->>Sam: Yes!",
        ] {
            for dark in [true, false] {
                let img = preview(source, dark).expect(source);
                assert!(
                    img.as_bytes(0)
                        .unwrap()
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|pixel| pixel[3] > 0)
                );
            }
        }
        for source in [
            "not a diagram",
            "graph TD",
            "sequenceDiagram",
            "graph TD; A[星]-->B",
            "graph TD\nA -->",
            "graph TD\nA & B --> C",
            "sequenceDiagram\nthis is not a message",
            "%%{init: {}}%%\ngraph TD; A-->B",
            &format!("graph LR; A[{}]-->B", "a".repeat(1024)),
            &format!("graph LR; {}", "A-->B; ".repeat(33)),
        ] {
            assert!(preview(source, true).is_none(), "{source}");
        }
    }
}
