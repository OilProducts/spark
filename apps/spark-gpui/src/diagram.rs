//! Inline Mermaid snapshots. Only raster pixels leave the renderer.
use crate::Button;
use gpui::{
    App, AppContext as _, Entity, EntityId, ImageSource, InteractiveElement as _, IntoElement,
    ObjectFit, ParentElement as _, RenderImage, SharedString, StatefulInteractiveElement as _,
    Styled as _, StyledImage as _, Window, div, img, px,
};
use gpui_component::{
    ActiveTheme as _, Sizable as _, WindowExt as _,
    button::ButtonVariants as _,
    dialog::{DialogClose, DialogFooter},
    h_flex,
    text::{MarkdownNode, MarkdownParseContext, MarkdownPlugin, markdown_ast},
    v_flex,
};
use merman::{
    Renderer,
    model::resources::{InputResourceLimitId as Input, InputResourcePolicy},
    svg::{RenderResourcePolicy, ResourceLimitId as Limit},
    theme::{Appearance, BuiltinPreset},
};
use resvg::{tiny_skia, usvg};
use std::{collections::VecDeque, sync::Arc};

const MAX_BYTES: usize = 16 * 1024;

// usvg keeps .notdef (glyph 0) when no bundled font covers a character.
fn missing_glyph(group: &usvg::Group) -> bool {
    group.children().iter().any(|node| match node {
        usvg::Node::Group(group) => missing_glyph(group),
        usvg::Node::Text(text) => text
            .layouted()
            .iter()
            .flat_map(|span| &span.positioned_glyphs)
            .any(|glyph| glyph.id.0 == 0),
        _ => false,
    })
}

fn preview(source: &str, dark: bool) -> Option<RenderImage> {
    if source.len() > MAX_BYTES {
        return None;
    }
    let lower = source.to_ascii_lowercase();
    if [
        "<script",
        "javascript:",
        "file://",
        "url(",
        "http://",
        "https://",
    ]
    .iter()
    .any(|token| lower.contains(token))
    {
        return None;
    }
    let input = InputResourcePolicy::default()
        .with_limit(Input::MaxSourceBytes, MAX_BYTES)
        .ok()?
        .with_limit(Input::MaxModelItems, 256)
        .ok()?
        .with_limit(Input::MaxModelNestingDepth, 12)
        .ok()?
        .with_limit(Input::MaxModelTextBytes, MAX_BYTES)
        .ok()?;
    let render = RenderResourcePolicy::default()
        .with_limit(Limit::MaxSvgBytes, 1024 * 1024)
        .ok()?
        .with_limit(Limit::MaxLayoutWorkUnits, 500_000)
        .ok()?
        .with_limit(Limit::MaxPreparedTextRetainedBytes, 1024 * 1024)
        .ok()?;
    let appearance = if dark {
        Appearance::Dark
    } else {
        Appearance::Light
    };
    let svg = Renderer::builder()
        .fast_defaults()
        .with_theme_preset(BuiltinPreset::Monograph, Some(appearance))
        .with_input_resource_policy(input)
        .with_render_resource_policy(render)
        .build()
        .ok()?
        .render_svg(source)
        .ok()?;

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
    let fonts = options.fontdb_mut();
    fonts.load_font_data(latex_rust::STIX_TWO_TEXT_OTF.to_vec());
    fonts.load_font_data(latex_rust::STIX_TWO_MATH_OTF.to_vec());
    fonts.set_sans_serif_family(latex_rust::STIX_TWO_TEXT_NAME);
    fonts.set_monospace_family(latex_rust::STIX_TWO_TEXT_NAME);
    fonts.set_serif_family(latex_rust::STIX_TWO_TEXT_NAME);
    let tree = usvg::Tree::from_str(svg.svg(), &options).ok()?;
    if missing_glyph(tree.root()) {
        return None;
    }
    // Fit the bitmap budget before allocating, preserving the aspect ratio.
    let size = tree.size();
    let scale = 2_f32.min(2400. / size.width()).min(1600. / size.height());
    // Below this, 16 px labels are under 4 px even at full bitmap size.
    if scale < 0.25 {
        return None;
    }
    let size = size.scale_by(scale)?.to_int_size();
    let (width, height) = (size.width(), size.height());
    let mut pixels = tiny_skia::Pixmap::new(width, height)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixels.as_mut(),
    );
    // GPUI expects BGRA.
    for pixel in pixels.data_mut().as_chunks_mut::<4>().0 {
        gpui::swap_rgba_pa_to_bgra(pixel);
    }
    let bitmap = image::RgbaImage::from_raw(width, height, pixels.take())?;
    Some(RenderImage::new([image::Frame::new(bitmap)]))
}

type Snapshot = Option<Result<Arc<RenderImage>, ()>>;

#[derive(Default)]
struct Cache(VecDeque<(SharedString, bool, Entity<Snapshot>)>);
impl gpui::Global for Cache {}

fn snapshot(source: SharedString, dark: bool, cx: &mut App) -> Entity<Snapshot> {
    // Keep the exact source as key, so a hash collision can never show another message.
    let cache = &mut cx.default_global::<Cache>().0;
    if let Some(i) = cache
        .iter()
        .position(|(s, d, _)| *d == dark && *s == source)
    {
        let entry = cache.remove(i).unwrap();
        cache.push_front(entry);
        return cache[0].2.clone();
    }
    let state = cx.new(|cx| {
        cx.on_release(|value: &mut Snapshot, cx| {
            if let Some(Ok(image)) = value.take() {
                cx.drop_image(image, None);
            }
        })
        .detach();
        None
    });
    let cache = &mut cx.default_global::<Cache>().0;
    cache.push_front((source.clone(), dark, state.clone()));
    cache.truncate(12);
    let weak = state.downgrade();
    cx.spawn(async move |cx| {
        #[cfg(not(target_family = "wasm"))]
        let result = cx
            .background_executor()
            .spawn(async move { preview(&source, dark) })
            .await;
        #[cfg(target_family = "wasm")]
        let result = {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(16))
                .await;
            preview(&source, dark)
        };
        let _ = weak.update(cx, |value, cx| {
            *value = Some(result.map(Arc::new).ok_or(()));
            cx.notify();
        });
    })
    .detach();
    state
}

pub(super) struct Mermaid(pub EntityId);

impl MarkdownPlugin for Mermaid {
    fn name(&self) -> &str {
        "mermaid"
    }
    fn is_block(&self) -> bool {
        true
    }
    fn parse(
        &self,
        node: &markdown_ast::Node,
        _: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let markdown_ast::Node::Code(code) = node else {
            return None;
        };
        (code.lang.as_deref() == Some("mermaid") && code.value.len() <= MAX_BYTES)
            .then(|| MarkdownNode::new(self.name(), ()).text(code.value.clone()))
    }

    fn render(&self, node: &MarkdownNode, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let source = SharedString::from(node.as_text().to_owned());
        let dark = cx.theme().is_dark();
        let text = self.0;
        let offset = node.source_range().unwrap_or_default().start;
        let id = format!("mermaid:{text:?}:{offset}:{dark}:{}", node.as_text());
        let state = window.use_keyed_state(id, cx, |_, cx| {
            let image = snapshot(source.clone(), dark, cx);
            let observer = cx.observe(&image, move |_, _, cx| App::notify(cx, text));
            (image, false, observer)
        });
        let (image, code, _) = state.read(cx);
        let image = image
            .read(cx)
            .as_ref()
            .and_then(|v| v.as_ref().ok())
            .cloned();
        let mut header = h_flex().gap_1().justify_end();
        if let Some(bitmap) = image.clone() {
            let original = source.clone();
            let expand = Button::new("expand")
                .ghost()
                .xsmall()
                .label("Expand")
                .on_click(move |_, w, cx| open(original.clone(), bitmap.clone(), w, cx));
            let label = if *code { "Diagram" } else { "Code" };
            let toggle = state.clone();
            let switch = Button::new("toggle")
                .ghost()
                .xsmall()
                .label(label)
                .on_click(move |_, _, cx| {
                    toggle.update(cx, |item, cx| {
                        item.1 = !item.1;
                        App::notify(cx, text);
                    })
                });
            header = header.child(expand).child(switch);
        }
        let theme = cx.theme();
        let copy =
            crate::transcript::copy_button("copy", source.to_string(), theme.muted_foreground);
        let mut card = v_flex()
            .id(("mermaid", offset))
            .w_full()
            .min_w_0()
            .p_2()
            .border_1()
            .rounded_md()
            .border_color(theme.border)
            .bg(theme.background)
            .child(header.child(copy));
        if let Some(image) = image.filter(|_| !*code) {
            card = card.child(picture(
                source,
                image.clone(),
                px((image.size(0).height.0 as f32 / 2.).clamp(100., 360.)),
                #[cfg(target_family = "wasm")]
                None,
            ));
        } else {
            card = card.child(
                div()
                    .id("source")
                    .overflow_x_scroll()
                    .font_family(theme.mono_font_family.clone())
                    .text_sm()
                    .whitespace_nowrap()
                    .child(source),
            );
        }
        card
    }
}

fn picture(
    source: SharedString,
    image: Arc<RenderImage>,
    height: gpui::Pixels,
    #[cfg(target_family = "wasm")] dialog: Option<&'static str>,
) -> impl IntoElement {
    let item = div()
        .id("picture")
        .role(gpui::Role::Image)
        .aria_label(source.clone())
        .flex()
        .w_full()
        .h(height)
        .child(
            img(ImageSource::Render(image))
                .size_full()
                .min_h_0()
                .min_w_0()
                .object_fit(ObjectFit::Contain),
        );
    #[cfg(target_family = "wasm")]
    return crate::browser::Control {
        item,
        label: source,
        disabled: false,
        kind: crate::browser::Kind::Image(dialog),
        row: None,
        reading: None,
        track: gpui::InteractiveElement::track_focus,
    };
    #[cfg(not(target_family = "wasm"))]
    item
}

fn open(source: SharedString, image: Arc<RenderImage>, window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |dialog, window, _| {
        let title = "Mermaid diagram";
        let dialog =
            dialog
                .title(title)
                .centered()
                .close_button(false)
                .footer(
                    DialogFooter::new().child(DialogClose::new().trigger(|button| {
                        let button = button.label("Close");
                        #[cfg(target_family = "wasm")]
                        return crate::browser::Control {
                            item: button,
                            label: "Close".into(),
                            disabled: false,
                            kind: crate::browser::Kind::Dialog(title),
                            row: None,
                            reading: None,
                            track: gpui_component::button::Button::track_focus,
                        };
                        #[cfg(not(target_family = "wasm"))]
                        button
                    })),
                );
        let viewport = window.viewport_size();
        dialog.width(viewport.width * 0.9).child(picture(
            source.clone(),
            image.clone(),
            (viewport.height - px(160.)).max(px(1.)),
            #[cfg(target_family = "wasm")]
            Some(title),
        ))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagram_labels() {
        // Sample only label interiors, excluding rules and outlines. In particular
        // the sequence badges, class rows and ER types need a monospace mapping.
        type Region = (usize, usize, usize, usize);
        let cases: &[(&str, &[Region])] = &[
            (
                "flowchart LR\nsubgraph Studio\nsubgraph Print\nA[Sketch] --> B[Proof]\nend\nB --> C[Publish]\nend\nstyle B fill:#4a6480,color:#fff",
                &[(590, 165, 690, 218)],
            ),
            (
                "sequenceDiagram\nNote over Ada,Ben: Review\nloop Daily\nAda->>Ben: Draft\nalt Ready\nBen-->>Ada: Ship\nelse Later\nBen-->>Ada: Edit\nend\nend",
                &[(214, 238, 286, 273), (234, 405, 293, 438)],
            ),
            (
                "stateDiagram-v2\nstate Active {\nIdle --> Busy\n}\nnote right of Active : Working",
                &[(486, 195, 620, 244)],
            ),
            (
                "classDiagram\nclass Library {\n+List~Book~ books\n+checkout() Book\n}",
                &[(34, 105, 283, 146), (34, 182, 272, 224)],
            ),
            (
                "erDiagram\nBOOK {\nstring title\nint pages\n}",
                &[(28, 98, 116, 140), (28, 164, 106, 202)],
            ),
            (
                "gantt\ndateFormat YYYY-MM-DD\nDraft :2026-01-01, 4d",
                &[(757, 106, 841, 135)],
            ),
            (
                "pie\n\"Draft\" : 40\n\"Ready\" : 60",
                &[(910, 388, 1015, 432)],
            ),
            (
                "mindmap\n  root((Studio))\n    Print\n    Design",
                &[(322, 50, 420, 105)],
            ),
            (
                "gitGraph\n  commit id: \"Draft\"\n  branch review\n  commit id: \"Edit\"",
                &[(52, 24, 120, 52)],
            ),
        ];
        for &(source, labels) in cases {
            for dark in [false, true] {
                let image = preview(source, dark).unwrap();
                let size = image.size(0);
                assert!(size.width.0 <= 2400 && size.height.0 <= 1600);
                let stride = size.width.0 as usize * 4;
                let bytes = image.as_bytes(0).unwrap();
                for &(x, y, right, bottom) in labels {
                    let values = (y..bottom).flat_map(|row| {
                        bytes[row * stride + x * 4..row * stride + right * 4]
                            .iter()
                            .step_by(4)
                    });
                    let contrast = values.clone().max().unwrap() - values.min().unwrap();
                    assert!(contrast > 70, "{source} at {x},{y} dark={dark}");
                }
            }
        }
    }

    #[gpui::test]
    fn mermaid_cache_shares_pending_success_and_failure_by_theme(cx: &mut gpui::TestAppContext) {
        let (light, dark, invalid) = cx.update(|cx| {
            let source = SharedString::from("flowchart LR\nA-->B");
            let light = snapshot(source.clone(), false, cx);
            assert_eq!(light, snapshot(source.clone(), false, cx));
            (
                light,
                snapshot(source, true, cx),
                snapshot("bad".into(), false, cx),
            )
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let pixels = |entry: &Entity<Snapshot>| {
                entry
                    .read(cx)
                    .as_ref()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .as_bytes(0)
                    .unwrap()
                    .to_vec()
            };
            assert_ne!(pixels(&light), pixels(&dark));
            assert!(matches!(invalid.read(cx), Some(Err(()))));
            assert_eq!(invalid, snapshot("bad".into(), false, cx));
        });
    }

    #[test]
    fn diagram_supported_labels_and_layouts() {
        for source in [
            "flowchart LR\n%% 星\nA[\"→ ⚠️ Café\"] --> B",
            "sequenceDiagram\nApp->>Profile: load",
            "sequenceDiagram\nClient->>HTTP: GET",
            "gantt\ndateFormat YYYY-MM-DD\nsection Studio\nPlan :2026-01-01, 5d\nSketch :2026-01-06, 5d\nReview :2026-01-11, 3d\nRevise :2026-01-14, 6d\nPrint :2026-01-20, 7d\nShip :2026-01-27, 4d",
        ] {
            assert!(preview(source, false).is_some(), "{source}");
        }
    }

    #[test]
    fn diagram_fallback() {
        let chain = (0..=120)
            .map(|i| format!("N{i}"))
            .collect::<Vec<_>>()
            .join(" --> ");
        let group = (0..300)
            .map(|i| format!("N{i}"))
            .collect::<Vec<_>>()
            .join(" & ");
        for source in [
            format!("flowchart TD\n{}", "subgraph S\n".repeat(28)),
            format!("flowchart TD\n{}", "subgraph S\n".repeat(3000)),
            format!("graph LR\n{group} --> {group}"),
            " ".repeat(MAX_BYTES + 1),
            format!("flowchart LR\n{chain}"),
            "graph TD; A[星]-->B".into(),
            "flowchart LR\nA[Done ✅] --> B".into(),
            "flowchart LR\nA[مرحبا] --> B".into(),
            "flowchart LR\nA[한글] --> B".into(),
            "flowchart LR\nA[\"#26143;\"] --> B".into(),
            "flowchart LR\nA[\"&#26143;\"] --> B".into(),
            "flowchart LR\nA[https://example.test]".into(),
            "flowchart LR\nA[http://example.test]".into(),
            "graph TD; A-->".into(),
            "graph LR\nA[<script>alert(1)</script>]".into(),
            "flowchart LR\nclick A \"javascript:alert(1)\"".into(),
            "flowchart LR\nA[file:///tmp/x]".into(),
            "flowchart LR\nstyle A fill:url(https://example.test)".into(),
        ] {
            assert!(preview(&source, false).is_none(), "{source}");
        }
    }
}
