//! Render a snapshot on demand, keeping the original code block and Copy intact.
use gpui::{
    App, ImageSource, InteractiveElement as _, ObjectFit, ParentElement as _, RenderImage,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Window, img, px,
};
use gpui_component::{
    ActiveTheme as _, WindowExt as _,
    dialog::{DialogClose, DialogFooter},
};
use mmdflux::{
    OutputFormat, RenderConfig, SvgThemeConfig, builtins::default_registry, payload::Diagram,
};
use resvg::{tiny_skia, usvg};
use std::sync::Arc;

// mmdflux accepts trailing text on headers and can discard directives without
// warning. Admit only one plain relationship per line and check the edge count.
fn relationship_count(source: &str, kind: &str) -> Option<usize> {
    let mut lines = source.lines().map(str::trim);
    if lines.next()? != kind {
        return None;
    }
    let class = kind == "classDiagram";
    let endpoint = |id: &str| {
        (!class && id == "[*]")
            || (id.starts_with(|c: char| c.is_ascii_alphabetic())
                && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
    };
    let mut count = 0;
    for line in lines.filter(|line| !line.is_empty()) {
        let mut parts = line.splitn(2, ':');
        let mut words = parts.next()?.split_whitespace();
        let (from, arrow, to) = (words.next()?, words.next()?, words.next()?);
        let valid_arrow =
            arrow == "-->" || class && matches!(arrow, "<|--" | "--|>" | "..>" | "*--" | "o--");
        if !endpoint(from) || !valid_arrow || !endpoint(to) || words.next().is_some() {
            return None;
        }
        if let Some(label) = parts.next().map(str::trim)
            && (label.is_empty()
                || !label
                    .chars()
                    .all(|c| c.is_alphanumeric() || " _-.,!?".contains(c)))
        {
            return None;
        }
        count += 1;
    }
    Some(count)
}

fn validated_source(source: &str) -> Option<&str> {
    // Keep configuration and fan-out expansion out of the parser.
    if source.len() > 1024 || source.contains('&') || source.contains("%%") {
        return None;
    }
    let source = source.trim_start();
    let kind = source.split_whitespace().next()?;
    let mut groups = 0;
    let expected_edges = match kind {
        "classDiagram" | "stateDiagram" | "stateDiagram-v2" => {
            Some(relationship_count(source, kind)?)
        }
        "sequenceDiagram" => None,
        "graph" | "flowchart" => {
            // mmdflux 2.6.1 can backtrack recursively on subgraphs and silently
            // discard lines it doesn't recognize, even inside a multiline label.
            let lower = source.to_ascii_lowercase();
            // Bound even malformed or nested starts before invoking the parser.
            groups = lower.matches("subgraph").count();
            if groups > 4
                || lower.lines().map(str::trim_start).any(|line| {
                    line.starts_with("acctitle")
                        || line.starts_with("accdescr")
                        || line
                            .starts_with(|c: char| !(c.is_alphanumeric() || c == '_' || c == ';'))
                })
            {
                return None;
            }
            None
        }
        _ => return None,
    };
    if !source.is_ascii() {
        let font = latex_rust::MathFont::stix_two_text().ok()?;
        for c in source.chars().filter(|c| !c.is_ascii()) {
            // The sequence parser uses byte offsets from a lowercase copy.
            if kind == "sequenceDiagram"
                && c.to_lowercase().map(char::len_utf8).sum::<usize>() != c.len_utf8()
            {
                return None;
            }
            font.glyph(c).ok()?;
        }
    }
    // ponytail: render_diagram reparses the same source. Check the model
    // before layout, since a single statement can create many edges and
    // user styles can supply raw SVG attributes.
    let registry = default_registry();
    let parser = registry.create(registry.detect(source)?)?;
    if !parser.validation_warnings(source).is_empty() {
        return None;
    }
    let supported = match parser.parse(source).ok()?.into_payload().ok()? {
        Diagram::Flowchart(graph) | Diagram::State(graph) | Diagram::Class(graph) => {
            (1..=16).contains(&graph.nodes.len())
                && graph.edges.len() <= 16
                && expected_edges.is_none_or(|count| count == graph.edges.len())
                && graph.subgraphs.len() == groups
                && graph.subgraphs.values().all(|g| {
                    g.parent.is_none()
                        && !g.nodes.is_empty()
                        && g.style.is_empty()
                        && g.class_names.is_empty()
                })
                && graph
                    .nodes
                    .values()
                    .all(|n| n.style.is_empty() && n.class_names.is_empty())
                && graph
                    .edges
                    .iter()
                    .all(|e| e.minlen <= 1 && e.style.is_empty())
        }
        Diagram::Sequence(seq) => {
            (1..=8).contains(&seq.participants.len())
                && seq.events.len() <= 16
                && seq.participant_boxes.iter().all(|b| b.color.is_none())
        }
    };
    supported.then_some(source)
}

fn preview(source: &str, dark: bool) -> Option<RenderImage> {
    let source = validated_source(source)?;
    let config = RenderConfig {
        svg_theme: Some(SvgThemeConfig {
            name: Some(if dark { "github-dark" } else { "github-light" }.into()),
            // GitHub Light's default strokes are faint. Keep borders distinct from
            // text because mmdflux draws actor names across the stick figures.
            line: Some(if dark { "#94acd3" } else { "#1f2328" }.into()),
            border: Some(if dark { "#7286a5" } else { "#59636e" }.into()),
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
    // Fit the bitmap budget before allocating, preserving the aspect ratio.
    let size = tree.size();
    let scale = 2_f32.min(2400. / size.width()).min(1600. / size.height());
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

pub(super) fn open(source: gpui::SharedString, streaming: bool, window: &mut Window, cx: &mut App) {
    let diagram = preview(&source, cx.theme().is_dark()).map(Arc::new);
    window.open_dialog(cx, move |dialog, window, _| {
        let title = match (&diagram, streaming) {
            (None, _) => "Preview unavailable",
            (_, true) => "Mermaid diagram · Reply in progress",
            _ => "Mermaid diagram",
        };
        let dialog = dialog.title(title).centered().close_button(false).footer(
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
        let Some(image) = &diagram else {
            return dialog
                .child("Try a small flowchart, sequence diagram, or one class relationship or state transition per line. Omit styles and comments. Check the source for unfinished lines.");
        };
        let size = image.size(0);
        let width = px(size.width.0 as f32 / 2.);
        let height = px(size.height.0 as f32 / 2.);
        dialog
            .width((width + px(60.)).max(px(360.)))
            .child(
                gpui::div()
                    .id("mermaid")
                    .role(gpui::Role::Image)
                    .aria_label(source.clone())
                    .flex()
                    .w_full()
                    .h(height.min((window.viewport_size().height - px(160.)).max(px(1.))))
                    .child(
                        img(ImageSource::Render(image.clone()))
                            .size_full()
                            .min_h_0()
                            .min_w_0()
                            .object_fit(ObjectFit::Contain),
                    ),
            )
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_small_mermaid_diagrams_only() {
        for source in [
            "\n\ngraph TD; A[stop]-->B[Café]",
            "flowchart LR\nA[stop] --> B{Open?}\nB -->|Yes| C[North]\nB -->|No| D[East]",
            "graph TD\nsubgraph Route\nA[stop]-->B\nend",
            "graph TD\nsubgraph studio[\"Print Studio\"]\nA[stop]-->B\nend",
            "flowchart LR\nsubgraph stop\nA-->B\nend\nsubgraph Exit\nC-->D\nend\nB-->C",
            "stateDiagram-v2\n  [*] --> Idle\n  Idle --> Done : stop\n  Done --> [*]",
            "stateDiagram\nIdle --> Done:stop in subgraph",
            "classDiagram\nGraph *-- Subgraph\nSubgraph --> Node : stop",
            "sequenceDiagram\nSam->>Kim: stop\nKim-->>Sam: Yes!",
        ] {
            for dark in [true, false] {
                let img = preview(source, dark).expect(source);
                // Reorder the same letters so only the label changes, not the layout.
                let other = preview(&source.replace("stop", "post"), dark).unwrap();
                assert_eq!(img.size(0), other.size(0));
                assert!(
                    img.as_bytes(0).unwrap() != other.as_bytes(0).unwrap(),
                    "{source}"
                );
            }
        }
        let mut arrows = std::collections::HashSet::new();
        for arrow in ["-->", "<|--", "--|>", "..>", "*--", "o--"] {
            let diagram = preview(&format!("classDiagram\nTrain {arrow} Car"), true).unwrap();
            assert!(
                arrows.insert(diagram.as_bytes(0).unwrap().to_vec()),
                "{arrow}"
            );
        }
        let tall = preview("graph TD; A-->B-->C-->D-->E-->F-->G-->H-->I", true).unwrap();
        assert_eq!(tall.size(0).height.0, 1600);
        for source in [
            "graph TD; A-->B; style A rx:2",
            "graph TD\nA-->B\nstyle A font-family:monospace",
            "graph TD; A-->B; classDef default fill:red",
            "graph TD; A-->B; linkStyle 0 stroke-width:2",
            "graph TD; A-->B style A rx:2",
            "graph TD; classDef emphasis fill:red; A:::emphasis --> B",
            "graph TD\nA[one\n- two\nthree]-->B",
            "sequenceDiagram\nA->>B: İstanbul",
            "graph TD\nsubgraph Route\nA-->B",
            "graph TD\nsubgraph Route\nsubgraph Street\nA-->B\nend\nend",
            "graph TD\nsubgraph Route\nA-->B\nend\nstyle Route fill:red",
            &format!("graph TD\n{}A-->B", "subgraph Route\n".repeat(32)),
            "graph LR; A------>B",
            "graph LR; A-->B-->C-->D-->E-->F-->G-->H-->I-->J-->K-->L-->M-->N-->O-->P-->Q",
            &format!("graph TD; A{}", "-->A".repeat(17)),
            "sequenceDiagram\nA->>B:x\nC->>D:x\nE->>F:x\nG->>H:x\nI->>A:x",
            &format!("sequenceDiagram\n{}", "A->>B:x\n".repeat(17)),
            "stateDiagram-v2\n[*] --> Idle\nstate Busy {\nIdle --> Active\n}",
            "stateDiagram\nIdle --> Done\nIdle --> Done:::highlight",
            "stateDiagram\nIdle --> Done\nclick --> Done",
            "stateDiagram\nIdle --> Done\nIdle --> Done --> Idle",
            "stateDiagram\nIdle --> Done\nstyle Idle fill:red",
            "stateDiagram\n[*] --> Idle\n__root_start --> Done",
            "stateDiagram\nIdle <--> Done",
            "stateDiagram\nIdle --> Done : stop; Done --> Idle",
            "classDiagram\nsubgraph Route\nCar --> Road\nend",
            "classDiagram\nnamespace Route {\nCar --> Road\n}",
            "classDiagram\nCar <-- Road",
            "classDiagram Car --> Road\nRoad --> City",
            "classDiagram\nCar --> Road\nclass City",
            "classDiagram\nCar --> Road\ndirection --> City",
            "classDiagram\nCar --> Road\nRoad --> City :",
            "classDiagram\nCar --> Road; Road --> City",
            &format!("classDiagram\n{}", "Car --> Road\n".repeat(17)),
            "not a diagram",
            "graph TD",
            "sequenceDiagram",
            "graph TD; A[星]-->B",
            "graph TD\nA -->",
            "graph TD\nA & B --> C",
            "sequenceDiagram\nthis is not a message",
            "%%{init: {}}%%\ngraph TD; A-->B",
            &format!("graph LR; A[{}]-->B", "a".repeat(1024)),
        ] {
            assert!(preview(source, true).is_none(), "{source}");
        }
    }
}
