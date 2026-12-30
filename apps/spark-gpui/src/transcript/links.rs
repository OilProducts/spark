//! Local destinations copy as text. Web images load only on request.
use super::*;
use gpui::{RenderImage, WeakEntity};
use reqwest::Url;

fn image_limit(viewport: gpui::Pixels, sidebar: gpui::Pixels) -> gpui::Pixels {
    ((viewport - sidebar) * 0.65).min(px(460.))
}

fn valid(raw: &str) -> bool {
    !raw.is_empty() && raw.trim() == raw && !raw.contains(char::is_control)
}

pub(super) fn web_url(raw: &str) -> Option<Url> {
    let (scheme, _) = raw.split_once("://")?;
    if !valid(raw) || !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
    {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    url.has_host().then_some(url)
}

fn image_url(raw: &str) -> Option<Url> {
    // A URL with userinfo can add an Authorization header to the request.
    web_url(raw).filter(|url| url.username().is_empty() && url.password().is_none())
}

fn path(raw: &str) -> bool {
    if !valid(raw) || raw.starts_with('#') || raw.starts_with("//") || raw.starts_with(r"\\") {
        return false;
    }
    let Some((prefix, rest)) = raw.split_once(':') else {
        return true;
    };
    // An absolute drive path is not a URL scheme. A colon later in a path
    // can also introduce a line number, as in src/main.rs:12.
    (prefix.len() == 1 && rest.starts_with(['/', '\\']))
        || !prefix.starts_with(|c: char| c.is_ascii_alphabetic())
        || !prefix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
}

// As with sent files, keep one preview. Switching or closing it drops the
// pending task. Notifying the text view also remeasures its transcript row.
pub(super) struct Preview {
    text: WeakEntity<TextViewState>,
    offset: usize,
    url: Url,
    result: Image,
    _release: Subscription,
}

enum Image {
    Loading { _task: gpui::Task<()> },
    Loaded(Arc<RenderImage>),
    Failed,
}

impl Transcript {
    pub(crate) fn close_images(&mut self, cx: &mut App) {
        self.close_image(cx);
        if let Some(thread) = &self.thread {
            thread.pane.update(cx, |pane, cx| pane.close_image(cx));
        }
    }

    pub(crate) fn close_image(&mut self, cx: &mut App) {
        if let Some(old) = self.web_image.take() {
            if let Image::Loaded(image) = old.result {
                cx.drop_image(image, None);
            }
            let _ = old.text.update(cx, TextViewState::invalidate_inline_layout);
        }
    }

    fn load_image(
        &mut self,
        text: WeakEntity<TextViewState>,
        offset: usize,
        url: Url,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = text.upgrade() else { return };
        self.close_image(cx);
        let target = url.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = crate::attachments::web_image(target).await;
            let _ = this.update(cx, |view, cx| {
                if let Some(preview) = &mut view.web_image {
                    preview.result = match result {
                        Ok(image) => Image::Loaded(Arc::new(image)),
                        Err(_) => Image::Failed,
                    };
                    let _ = preview
                        .text
                        .update(cx, TextViewState::invalidate_inline_layout);
                }
            });
        });
        let _ = text.update(cx, TextViewState::invalidate_inline_layout);
        self.web_image = Some(Preview {
            text,
            offset,
            url,
            result: Image::Loading { _task: task },
            _release: cx.observe_release(&owner, |view, _, cx| view.close_image(cx)),
        });
    }
}

pub(super) struct Links {
    pub view: WeakEntity<Transcript>,
    pub text: WeakEntity<TextViewState>,
}

// mdast's plain text skips images, including those inside a link.
fn label(node: &markdown_ast::Node) -> String {
    if let Some(children) = node.children() {
        return children.iter().map(label).collect();
    }
    let alt = match node {
        markdown_ast::Node::Image(img) => &img.alt,
        markdown_ast::Node::ImageReference(img) => &img.alt,
        _ => return node.to_string(),
    };
    if alt.trim().is_empty() {
        "[image]".into()
    } else {
        format!("[image: {alt}]")
    }
}

impl MarkdownPlugin for Links {
    fn name(&self) -> &str {
        "spark-links"
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        _: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        // Intercept *all* images before GPUI can create an automatic ImageNode.
        let target = match node {
            markdown_ast::Node::Image(img) => img.url.as_str(),
            markdown_ast::Node::ImageReference(_) => "",
            markdown_ast::Node::Link(link) if path(&link.url) => link.url.as_str(),
            _ => return None,
        };
        Some(MarkdownNode::new(self.name(), target.to_owned()).text(label(node)))
    }

    fn render(&self, node: &MarkdownNode, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let target = node.data::<String>().unwrap();
        let offset = node.source_range().unwrap_or_default().start;
        // GPUI measures inline objects without a width constraint. Reserve
        // room for indentation and the action beside the label.
        let Some(view) = self.view.upgrade() else {
            return div().into_any_element();
        };
        let transcript = view.read(cx);
        let limit = image_limit(window.viewport_size().width, transcript.sidebar_width);
        let mut row = h_flex().gap_1().child(
            div()
                .max_w((limit - px(90.)).max(px(1.)))
                .whitespace_normal()
                .child(node.as_text().to_owned()),
        );
        if path(target) {
            let path = target.clone();
            let button = Button::new(("copy-path", offset))
                .ghost()
                .xsmall()
                .label("Copy path")
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
                });
            return row
                .child(crate::ui::chat_button(
                    button,
                    format!("Copy path {target}"),
                    false,
                ))
                .into_any_element();
        }
        let Some(mut url) = image_url(target) else {
            return row.into_any_element();
        };
        url.set_fragment(None);
        if transcript.read_only {
            return row.into_any_element();
        }
        let state = transcript
            .web_image
            .as_ref()
            .filter(|p| p.text == self.text && p.offset == offset && p.url == url);
        let mut card = v_flex().gap_1();
        let (label, active) = match state.map(|p| &p.result) {
            None => ("Load image", false),
            Some(Image::Loading { .. }) => ("Cancel", true),
            Some(Image::Failed) => {
                let target = url.to_string();
                let open = Button::new(("open-image", offset))
                    .ghost()
                    .xsmall()
                    .label("Open URL")
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        cx.open_url(&target);
                    });
                card = card.child(
                    h_flex()
                        .gap_1()
                        .text_xs()
                        .child("Image unavailable.")
                        .child(crate::ui::chat_button(
                            open,
                            format!("Open URL {url}"),
                            false,
                        )),
                );
                ("Retry image", false)
            }
            Some(Image::Loaded(image)) => {
                let size = image.size(0);
                let width = px(size.width.0 as f32).min(limit);
                card = card.child(
                    img(ImageSource::Render(image.clone()))
                        .w(width)
                        .h(width * (size.height.0 as f32 / size.width.0 as f32))
                        .object_fit(ObjectFit::Contain)
                        .rounded_md(),
                );
                ("Hide image", true)
            }
        };
        let text = self.text.clone();
        let view = self.view.clone();
        let host = url.origin().ascii_serialization();
        let button = Button::new(("load-image", offset))
            .ghost()
            .xsmall()
            .label(label)
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                let _ = view.update(cx, |view, cx| {
                    if active {
                        view.close_image(cx);
                    } else {
                        view.load_image(text.clone(), offset, url.clone(), cx);
                    }
                });
            });
        row = row.child(crate::ui::chat_button(
            button,
            format!("{label} · {host}"),
            false,
        ));
        card.child(row)
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .max_w(limit)
                    .whitespace_normal()
                    .child(host),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_fit_the_current_workspace() {
        assert_eq!(image_limit(px(600.), px(0.)), px(390.));
        assert_eq!(image_limit(px(800.), px(300.)), px(325.));
        assert_eq!(image_limit(px(1500.), px(300.)), px(460.));
    }

    #[gpui::test]
    fn a_preview_ends_with_its_row_or_chat(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let cx = cx.add_empty_window();
        let app = cx.update(|w, cx| cx.new(|cx| crate::Spark::new(crate::Api::offline(), w, cx)));
        let transcript = app.update(cx, |v, _| {
            v.live = None;
            v.transcript.clone()
        });
        // Check ownership synchronously, before the test executor polls any HTTP.
        for hide_thinking in [true, false] {
            transcript.update(cx, |t, cx| {
                let url = "https://example.invalid/map.png";
                let row = Transcript::new_text("think:r", "Map", cx);
                let text = row.state.downgrade();
                t.texts.insert("think:r".into(), row);
                t.show_thinking = true;
                t.load_image(text, 0, web_url(url).unwrap(), cx);
                assert!(t.web_image.is_some());
                if hide_thinking {
                    t.set_show_thinking(false, false, cx);
                }
            });
            if !hide_thinking {
                app.update(cx, |v, cx| v.reset_chat_state(cx));
            }
            transcript.read_with(cx, |t, _| assert!(t.web_image.is_none()));
        }
    }

    #[test]
    fn copy_destinations_never_navigate() {
        for raw in [
            "/Atlas/file",
            "docs/Gallery plan.md",
            "./a",
            "src/main.rs:42",
            r"C:\art\print.png",
            "D:/layout",
        ] {
            assert!(path(raw) && web_url(raw).is_none(), "{raw}");
        }
        for raw in [
            "",
            " a",
            "a\nb",
            "//host",
            r"\\share",
            "#section",
            "FILE:///tmp/art",
            "data:image/png,hello",
            "javascript:alert(1)",
            "https:example.test",
        ] {
            assert!(!path(raw) && web_url(raw).is_none(), "{raw}");
        }
        for raw in ["https://demo@example.test", "http://demo:code@example.test"] {
            assert!(web_url(raw).is_some() && !path(raw) && image_url(raw).is_none());
        }
        assert!(!path("https://example.test"));
    }
}
