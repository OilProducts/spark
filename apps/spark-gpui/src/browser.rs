//! Browser history follows the visible workspace. Navigating a link only uses
//! existing view actions, never a machine switch or a request to a URL in a link.
use super::*;
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = window, js_name = sparkSignIn)]
    pub(super) async fn sign_in() -> JsValue;
}

#[wasm_bindgen(module = "/src/browser.mjs")]
extern "C" {
    fn watch(wake: JsValue);
    fn sync(
        view: &str,
        env: Option<&str>,
        project: Option<&str>,
        id: Option<&str>,
        applied: bool,
    ) -> Option<String>;
}

#[derive(Deserialize)]
struct Link {
    view: String,
    project: Option<String>,
    id: Option<String>,
}

pub(super) fn observe(home: bool, w: &mut Window, cx: &mut Context<Spark>) {
    if home {
        let root = cx.weak_entity();
        let mut app = w.to_async(cx);
        let wake = Closure::<dyn FnMut(bool)>::new(move |home_link| {
            let _ = root.update_in(&mut app, |v, w, cx| {
                if let Some(peer) = v.mounted_workspace() {
                    peer.update(cx, |_, cx| cx.notify());
                } else if v.suspended && home_link {
                    // A legacy reader has no workspace of its own to handle Back.
                    v.back_from_machines(w, cx);
                } else {
                    cx.notify();
                }
            });
        });
        watch(wake.into_js_value());
    }
    cx.observe_in(&cx.entity(), w, |v, _, w, cx| {
        if !v.suspended
            && v.peer_on_resume.is_none()
            && let Some(request) = v.browser_place(false)
            && let Ok(link) = serde_json::from_str(&request)
        {
            if w.has_active_dialog(cx) {
                w.close_dialog(cx);
            }
            if v.open_link(link, w, cx) {
                v.browser_place(true);
            }
        }
    })
    .detach();
}

impl Spark {
    fn browser_place(&self, applied: bool) -> Option<String> {
        let env = self.api.remote.as_ref().map(|r| r.machine.as_str());
        let (view, selection) = match self.visible_panel() {
            Panel::Board => ("board", None),
            Panel::Settings | Panel::Machines | Panel::ServerSettings(_) => ("settings", None),
            _ if self.overlay == Some(Overlay::Settings) => ("settings", None),
            _ => match self.page {
                BasePage::Overview => ("overview", None),
                BasePage::Triggers => (
                    "triggers",
                    self.triggers
                        .selected
                        .as_ref()
                        .map(|(project, id)| (project.as_str(), id.as_str())),
                ),
                BasePage::Chat => (
                    "chats",
                    self.selected()
                        .filter(|(_, chat)| chat.registration.is_none())
                        .map(|(id, chat)| (chat.project_path.as_str(), id)),
                ),
            },
        };
        sync(
            view,
            env,
            selection.map(|s| s.0),
            selection.map(|s| s.1),
            applied,
        )
    }

    // False means the requested selection needs the initial server data.
    fn open_link(&mut self, link: Link, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let project = |path: Option<String>| {
            path.or_else(|| self.selected().map(|(_, c)| c.project_path.clone()))
                .or_else(|| {
                    self.projects
                        .iter()
                        .find(|p| p.is_default)
                        .map(|p| p.project_path.clone())
                })
        };
        match link.view.as_str() {
            // A legacy role names a project, never a particular chat.
            "project" => {
                let Some(path) = project(link.project) else {
                    return false;
                };
                self.open_overview(w, cx);
                self.sidebar.reveal(&path);
                self.sidebar.open = narrow_window(w);
            }
            "chats" => {
                if !self.overview.summaries {
                    return false;
                }
                let chat = if let Some(id) = link.id {
                    if self.deleting_chat(&id)
                        || !self.chats.get(&id).is_some_and(|c| {
                            c.local() && link.project.is_none_or(|p| p == c.project_path)
                        })
                    {
                        w.push_notification(Notification::warning("Chat unavailable."), cx);
                        return true;
                    }
                    Some(id)
                } else {
                    self.active.clone().or_else(|| self.first_chat_in(None))
                };
                if let Some(id) = chat {
                    self.leave_overlays(cx);
                    self.select(id, w, cx);
                    self.return_from_panel(w, cx);
                } else {
                    self.open_overview(w, cx);
                }
            }
            "board" => {
                if self.projects.is_empty() {
                    return false;
                }
                self.open_board(w, cx);
            }
            "triggers" => {
                let key = if let Some(id) = link.id {
                    let Some(path) = project(link.project) else {
                        return false;
                    };
                    Some((path, id))
                } else {
                    None
                };
                self.open_triggers(key, w, cx);
            }
            "settings" => self.open_settings(w, cx),
            _ => self.open_overview(w, cx),
        }
        true
    }
}

// GPUI web paints a canvas and doesn't install the native AccessKit callbacks.
// Keep the browser nodes exactly as long as the corresponding GPUI elements.
#[wasm_bindgen(module = "/src/browser.mjs")]
extern "C" {
    pub(super) fn begin();
    fn mount(role: &str, dialog: Option<&str>, activate: JsValue) -> JsValue;
    fn unmount(node: &JsValue);
    fn describe(
        node: &JsValue,
        label: &str,
        disabled: bool,
        focused: bool,
        row: Option<usize>,
        pressed: Option<bool>,
        expanded: Option<bool>,
    );
    fn field(
        node: &JsValue,
        label: &str,
        focused: bool,
        empty: bool,
        masked: bool,
        readonly: bool,
        multiline: bool,
    );
    #[wasm_bindgen(js_name = syncInput)]
    pub(super) fn sync_input();
    pub(super) fn editor(opening: Option<&str>, editing: bool, dialog: bool);
    pub(super) fn announce(text: Option<&str>);
}

struct Node {
    element: JsValue,
    focus: gpui::FocusHandle,
}

impl Drop for Node {
    fn drop(&mut self) {
        unmount(&self.element);
    }
}

fn node(
    id: gpui::ElementId,
    role: &'static str,
    dialog: Option<&str>,
    focus: impl FnOnce(&mut App) -> gpui::FocusHandle,
    w: &mut Window,
    cx: &mut App,
) -> Entity<Node> {
    let modal = dialog.is_some();
    w.use_keyed_state(id, cx, |w, cx: &mut Context<Node>| {
        let mut app = w.to_async(cx);
        let weak = cx.weak_entity();
        let activate = Closure::<dyn FnMut(bool)>::new(move |click| {
            let _ = app.update(|w, cx| {
                if w.has_active_dialog(cx) != modal {
                    return;
                }
                let Some(node) = weak.upgrade() else {
                    return;
                };
                let handle = node.read(cx).focus.clone();
                if !handle.is_rendered(w) {
                    return;
                }
                handle.focus(w, cx);
                if click && role == "button" {
                    // A touch keyboard can consume synthetic Enter events sent
                    // through the browser input.
                    let key = gpui::Keystroke::parse("enter").unwrap();
                    w.dispatch_keystroke(key.clone(), cx);
                    w.dispatch_event(
                        gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke: key }),
                        cx,
                    );
                }
            });
        });
        Node {
            element: mount(role, dialog, activate.into_js_value()),
            focus: focus(cx),
        }
    })
}

pub(super) enum Kind {
    Button,
    Pressed(bool),
    Expanded(bool),
    Dialog(&'static str),
    Status,
    Message,
    ToolOutput,
    Image(Option<&'static str>),
}

#[derive(IntoElement)]
pub(super) struct Control<B: InteractiveElement + IntoElement + 'static> {
    pub item: B,
    pub label: gpui::SharedString,
    pub disabled: bool,
    pub kind: Kind,
    pub row: Option<usize>,
    pub reading: Option<gpui::FocusHandle>,
    pub track: fn(B, &gpui::FocusHandle) -> B,
}

impl<B: InteractiveElement + IntoElement + 'static> RenderOnce for Control<B> {
    fn render(mut self, w: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = self
            .item
            .interactivity()
            .element_id
            .clone()
            .expect("named control");
        let output = matches!(self.kind, Kind::ToolOutput | Kind::Image(_));
        let (role, dialog, pressed, expanded) = match self.kind {
            Kind::Image(title) => ("img", title, None, None),
            Kind::Status => ("status", None, None, None),
            Kind::Message | Kind::ToolOutput => ("group", None, None, None),
            Kind::Button => ("button", None, None, None),
            Kind::Dialog(title) => ("button", Some(title), None, None),
            Kind::Pressed(value) => ("button", None, Some(value), None),
            Kind::Expanded(value) => ("button", None, None, Some(value)),
        };
        let state = node(
            id,
            role,
            dialog,
            |cx| cx.focus_handle().tab_stop(!output),
            w,
            cx,
        );
        if let Some(focus) = self.reading
            && focus != state.read(cx).focus
        {
            state.update(cx, |node, _| node.focus = focus);
        }
        let node = state.read(cx);
        describe(
            &node.element,
            &self.label,
            self.disabled,
            if output {
                node.focus.contains_focused(w, cx)
            } else {
                node.focus.is_focused(w)
            },
            self.row,
            pressed,
            expanded,
        );
        (self.track)(self.item, &node.focus)
    }
}

// The component's builder consumes its labels and state. Capture them here,
// before rendering, so panel and chat buttons use the same browser controls.
use gpui_component::button::Button as Component;
pub(super) type Button = Control<Component>;

impl Button {
    pub fn new(id: impl Into<gpui::ElementId>) -> Self {
        Self {
            item: Component::new(id),
            label: Default::default(),
            disabled: false,
            kind: Kind::Button,
            row: None,
            reading: None,
            track: Component::track_focus,
        }
    }

    pub fn label(mut self, label: impl Into<gpui::SharedString>) -> Self {
        let label = label.into();
        if self.label.is_empty() {
            self.label = label.clone();
        }
        self.item = self.item.label(label);
        self
    }

    pub fn accessibility_label(mut self, label: impl Into<gpui::SharedString>) -> Self {
        self.label = label.into();
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.item = self.item.on_click(handler);
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.item = gpui_component::Selectable::selected(self.item, selected);
        self
    }

    pub fn tooltip(mut self, label: impl Into<gpui::SharedString>) -> Self {
        self.item = self.item.tooltip(label);
        self
    }

    pub fn track_focus(mut self, focus: &gpui::FocusHandle) -> Self {
        self.reading = Some(focus.clone());
        self
    }
}

impl<B: InteractiveElement + IntoElement + 'static> Control<B> {
    pub fn aria_selected(mut self, selected: bool) -> Self {
        self.kind = Kind::Pressed(selected);
        self
    }

    pub fn aria_expanded(mut self, expanded: bool) -> Self {
        self.kind = Kind::Expanded(expanded);
        self
    }
}

impl Disableable for Button {
    fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self.item = self.item.disabled(disabled);
        self
    }
}
impl ButtonVariants for Button {
    fn with_variant(mut self, variant: gpui_component::button::ButtonVariant) -> Self {
        self.item = self.item.with_variant(variant);
        self
    }
}
impl Sizable for Button {
    fn with_size(mut self, size: impl Into<gpui_component::Size>) -> Self {
        self.item = self.item.with_size(size);
        self
    }
}
impl InteractiveElement for Button {
    fn interactivity(&mut self) -> &mut gpui::Interactivity {
        self.item.interactivity()
    }
}
impl<B: InteractiveElement + IntoElement + Styled + 'static> Styled for Control<B> {
    fn style(&mut self) -> &mut gpui::StyleRefinement {
        self.item.style()
    }
}
impl<B: InteractiveElement + IntoElement + ParentElement + 'static> ParentElement for Control<B> {
    fn extend(&mut self, elements: impl IntoIterator<Item = gpui::AnyElement>) {
        self.item.extend(elements)
    }
}

use gpui_component::input::{AnyInputState, Input as Single, Textarea as Multi};
pub(super) type Input = Field<Single>;
pub(super) type Textarea = Field<Multi>;

#[derive(IntoElement)]
pub(super) struct Field<T: IntoElement + 'static> {
    item: T,
    state: AnyInputState,
    label: gpui::SharedString,
    readonly: bool,
}

impl<T: IntoElement + 'static> Field<T> {
    pub fn aria_label(mut self, label: impl Into<gpui::SharedString>) -> Self {
        self.label = label.into();
        self
    }
}

impl Input {
    pub fn new(state: &Entity<InputState>) -> Self {
        Self {
            item: Single::new(state),
            state: state.clone().into(),
            label: Default::default(),
            readonly: false,
        }
    }

    pub fn readonly(mut self, readonly: bool) -> Self {
        self.item = self.item.readonly(readonly);
        self.readonly = readonly;
        self
    }
}

impl Sizable for Input {
    fn with_size(mut self, size: impl Into<gpui_component::Size>) -> Self {
        self.item = self.item.with_size(size);
        self
    }
}

impl Textarea {
    pub fn new(state: &Entity<TextareaState>) -> Self {
        Self {
            item: Multi::new(state),
            state: state.clone().into(),
            label: Default::default(),
            readonly: false,
        }
    }

    pub fn readonly(mut self, readonly: bool) -> Self {
        self.item = self.item.readonly(readonly);
        self.readonly = readonly;
        self
    }
    pub fn appearance(mut self, value: bool) -> Self {
        self.item = self.item.appearance(value);
        self
    }
    pub fn bordered(mut self, value: bool) -> Self {
        self.item = self.item.bordered(value);
        self
    }
}

impl<T: IntoElement + 'static> RenderOnce for Field<T> {
    fn render(self, w: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = self.state.focus_handle(cx);
        let focused = focus.is_focused(w);
        let (id, masked) = match &self.state {
            AnyInputState::Input(s) => (s.entity_id(), s.read(cx).presentation().is_masked()),
            AnyInputState::Textarea(s) => (s.entity_id(), false),
            _ => unreachable!(),
        };
        let state = node(
            ("browser-field", id).into(),
            "textbox",
            None,
            |_| focus,
            w,
            cx,
        );
        field(
            &state.read(cx).element,
            &self.label,
            focused,
            focused && self.state.value(cx).is_empty(),
            masked,
            self.readonly,
            self.state.as_textarea().is_some(),
        );
        self.item
    }
}
