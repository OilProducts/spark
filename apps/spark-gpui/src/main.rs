// GPUI’s test harness requires native threads and sockets. Browser tests run in Node.
#![cfg(not(all(test, target_family = "wasm")))]
#![cfg_attr(
    all(windows, feature = "desktop", not(debug_assertions)),
    windows_subsystem = "windows"
)]
#![cfg_attr(target_family = "wasm", no_main)]

mod acp_sign_in;
mod acp_sign_in_view;
mod actions;
mod api;
mod attachments;
mod attention;
mod auth;
mod board;
mod board_view;
mod browse;
mod browse_view;
#[cfg(target_family = "wasm")]
mod browser;
mod connect;
mod controls;
#[cfg(all(not(target_family = "wasm"), feature = "desktop"))]
mod desktop;
mod diagram;
#[cfg(all(not(target_family = "wasm"), feature = "dictation"))]
mod dictation;
mod favorites;
mod graph;
mod graph_controls;
mod graph_view;
mod harness_editor;
mod harness_editor_view;
mod harnesses;
mod harnesses_view;
mod history;
mod inbox_view;
mod instructions;
mod instructions_view;
mod keys;
mod machines;
mod manage;
mod math;
mod mode;
mod mode_view;
mod model_settings;
mod models;
#[cfg(not(target_family = "wasm"))]
mod native;
mod native_settings;
mod native_settings_view;
mod overview;
mod overview_view;
mod preferences;
#[cfg(all(not(target_family = "wasm"), feature = "preview"))]
mod preview;
mod questions;
mod read_state;
mod schedule;
mod server_settings;
mod settings;
mod sidebar;
mod slash;
mod slash_view;
mod transcript;
mod trigger_editor;
mod triggers;
mod triggers_view;
mod ui;
mod usage;
mod usage_view;
mod workspace_bar;

use anyhow::{Result, ensure};
use api::Api;
#[cfg(target_family = "wasm")]
use browser::{Button, Input, Textarea};
use gpui::{
    App, Bounds, Context, Entity, FontWeight, Task, TitlebarOptions, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, rgb, size,
};
use gpui_component::{
    Disableable, Root, Sizable, Theme, ThemeMode, WindowExt,
    button::ButtonVariants,
    input::{InputEvent, InputState, TextareaState},
    notification::Notification,
    scroll::ScrollableElement as _,
};
#[cfg(not(target_family = "wasm"))]
use gpui_component::{
    Selectable,
    button::Button,
    input::{Input, Textarea},
};
use history::{Batch, History};
use model_settings::{Model, ModelDiscovery, ModelSettingsView};
use models::{ModelPicker, PickerScope};
use serde::Deserialize;
use serde_json::{Value, json};
use spark_common::settings::ModelSettings;
use std::{collections::HashMap, time::Duration};
use transcript::Transcript;

const APP_ID: &str = if cfg!(feature = "preview") {
    "spark-preview"
} else {
    "spark-desktop"
};
const TITLE: &str = if cfg!(feature = "preview") {
    "Spark Preview"
} else {
    "Spark"
};

#[cfg(not(target_family = "wasm"))]
fn main() -> Result<()> {
    native::run()
}

#[cfg(target_family = "wasm")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn launch(sans: Vec<u8>, bold: Vec<u8>, mono: Vec<u8>) {
    use gpui_platform_web::{CanvasFontFallback, WebBackendPreference, WebPlatform};

    gpui_platform::web_init();
    let platform = WebPlatform::new_with_backend_and_font_fallback(
        true,
        WebBackendPreference::WebGl,
        CanvasFontFallback::EmojiAndCjk,
    );
    run(
        gpui::Application::with_platform(std::rc::Rc::new(platform)),
        Api::browser(),
        vec![sans, bold, mono],
    );
}

fn configure_focus_rings(theme: &mut Theme) {
    // Theme::change reloads these configs. gpui-component paints the band at 50% opacity.
    // ponytail: a future ThemeRegistry reload would replace both configs.
    for config in [&mut theme.light_theme, &mut theme.dark_theme] {
        let colors = &mut std::rc::Rc::make_mut(config).colors;
        colors.ring = colors.foreground.clone();
    }

    // Dark also uses the input edge to tint field backgrounds.
    let colors = &mut std::rc::Rc::make_mut(&mut theme.light_theme).colors;
    colors.input = colors.muted_foreground.clone();
    // Keep the original button fills. GPUI otherwise derives both from the input edge.
    colors.button_hover = Some("neutral-200/50".into());
    colors.button_active = Some("neutral-200/70".into());
}

fn configure_code_colors(theme: &mut Theme) {
    // Selection tints the muted code background without changing the syntax colors.
    if let Some(highlight) = &mut std::rc::Rc::make_mut(&mut theme.dark_theme).highlight {
        let syntax = &mut highlight.syntax;
        for style in [&mut syntax.variable_special, &mut syntax.tag]
            .into_iter()
            .flatten()
        {
            style.color = Some(gpui_component::blue_400());
        }
    }
    if let Some(highlight) = &mut std::rc::Rc::make_mut(&mut theme.light_theme).highlight {
        let syntax = &mut highlight.syntax;
        for (style, color) in [
            (&mut syntax.comment, gpui_component::sky_800()),
            (&mut syntax.attribute, gpui_component::amber_800()),
            (&mut syntax.link_uri, gpui_component::slate_700()),
            (&mut syntax.boolean, gpui_component::red_800()),
            (&mut syntax.constant, gpui_component::red_800()),
            (&mut syntax.variable_special, gpui_component::red_800()),
        ] {
            if let Some(style) = style {
                style.color = Some(color);
            }
        }
    }
}

#[cfg(any(target_os = "macos", test))]
fn mac_menus(cx: &mut App) {
    use gpui::{KeyBinding, Menu, MenuItem, OsAction};
    use gpui_component::input;
    gpui::actions!(spark, [Quit]);
    cx.on_action(|_: &Quit, cx| {
        cx.defer(|cx| {
            for window in cx.windows() {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        })
    });

    cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
    cx.set_menus([
        Menu::new(TITLE).items([
            MenuItem::action("Settings…", settings::OpenSettings),
            MenuItem::separator(),
            MenuItem::action(format!("Quit {TITLE}"), Quit),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", input::Undo, OsAction::Undo),
            MenuItem::os_action("Redo", input::Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", input::Cut, OsAction::Cut),
            MenuItem::os_action("Copy", input::Copy, OsAction::Copy),
            MenuItem::os_action("Paste", input::Paste, OsAction::Paste),
            MenuItem::os_action("Select All", input::SelectAll, OsAction::SelectAll),
        ]),
    ]);
}

fn init_components(cx: &mut App) {
    use gpui::KeyBinding;
    use gpui_component::input;

    gpui_component::init(cx);
    // GPUI chooses clipboard bindings at compile time, but Wasm runs on any host.
    if !cfg!(target_os = "macos") && cx.platform_info().is_mac() {
        cx.bind_keys([
            KeyBinding::new("cmd-c", input::Copy, Some("Root")),
            KeyBinding::new("cmd-c", input::Copy, Some("TextView")),
            KeyBinding::new("cmd-a", input::SelectAll, Some("TextView")),
            KeyBinding::new("cmd-c", input::Copy, Some("Input")),
            KeyBinding::new("cmd-a", input::SelectAll, Some("Input")),
            KeyBinding::new("cmd-x", input::Cut, Some("Input")),
            KeyBinding::new("cmd-v", input::Paste, Some("Input")),
        ]);
    }
}

fn run(
    app: gpui::Application,
    api: Api,
    fonts: Vec<Vec<u8>>,
    #[cfg(target_os = "macos")] shutdown: impl Future<Output = Result<()>> + 'static,
) {
    app.run(move |cx| {
        // gpui-component caches the available fonts when it initializes the theme.
        if !fonts.is_empty() {
            cx.text_system()
                .add_fonts(fonts.into_iter().map(Into::into).collect())
                .expect("Load browser fonts");
        }
        init_components(cx);
        slash::bind_keys(cx);
        settings::bind_keys(cx);
        #[cfg(all(not(target_family = "wasm"), feature = "dictation"))]
        if let Some(home) = &api.home {
            dictation::init(home, cx);
        }
        cx.bind_keys([gpui::KeyBinding::new(
            "enter",
            gpui::NoAction,
            Some("BrowsePath > Input"),
        )]);
        configure_focus_rings(Theme::global_mut(cx));
        configure_code_colors(Theme::global_mut(cx));
        cx.set_quit_mode(gpui::QuitMode::Explicit);
        #[cfg(target_os = "macos")]
        mac_menus(cx);
        let bounds = Bounds::centered(None, size(px(1100.), px(780.)), cx);
        let window = cx.open_window(
            WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some(TITLE.into()),
                    ..Default::default()
                }),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(650.), px(420.))),
                app_id: Some(APP_ID.into()),
                ..Default::default()
            },
            move |window, cx| {
                Theme::change(ThemeMode::from(window.appearance()), None, cx);
                // Refresh relative ages even when no workspace events arrive.
                window
                    .spawn(cx, async |cx| {
                        loop {
                            cx.background_executor()
                                .timer(Duration::from_secs(60))
                                .await;
                            if cx
                                .update(|w, _| {
                                    if w.is_visible() {
                                        w.refresh();
                                    }
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    })
                    .detach();
                let view = cx.new(|cx| Spark::new(api, window, cx));
                // NSApplication termination need not return to the caller of run().
                #[cfg(target_os = "macos")]
                cx.observe_release(&view, move |_, cx| {
                    cx.spawn(async move |cx| {
                        if let Err(error) = shutdown.await {
                            eprintln!("Error stopping Spark: {error:#}");
                        }
                        cx.update(|cx| cx.quit());
                    })
                    .detach();
                })
                .detach();
                #[cfg(target_family = "wasm")]
                attachments::web::watch(window, cx, view.downgrade());
                cx.new(|cx| Root::new(view, window, cx))
            },
        );
        #[cfg(target_family = "wasm")]
        window.detach_and_log_err(cx);
        #[cfg(not(target_family = "wasm"))]
        native::open_window(window, cx);
        cx.activate(true);
    });
}

#[derive(Clone, Default, Deserialize, PartialEq)]
struct Project {
    project_path: String,
    display_name: String,
    created_at: String,
    is_default: bool,
    is_favorite: bool,
    folder_exists: bool,
}

impl Project {
    fn matches(&self, path: &str, registered: &str) -> bool {
        self.folder_exists
            && !registered.is_empty()
            && self.project_path == path
            && self.created_at == registered
    }
}

#[derive(Default, Deserialize)]
struct ChatMetadata {
    #[serde(default)]
    manual_title: bool,
    chat_mode: Option<mode::Mode>,
    settings_revision: Option<i64>,
    instructions: Option<String>,
    #[serde(default)]
    revision: i64,
    #[serde(default)]
    inbox_paused: bool,
    last_user_activity_at: Option<String>,
    created_by_conversation_id: Option<String>,
    created_by_environment_id: Option<String>,
}

#[derive(Default, Deserialize)]
struct Chat {
    #[serde(skip)]
    revision: u64,
    // Only the local placeholder in Draft has a project registration.
    #[serde(skip)]
    registration: Option<String>,
    #[serde(default)]
    scope: String,
    metadata: ChatMetadata,
    created_at: String,
    needs_attention: bool,
    preview: String,
    preview_role: Option<String>,
    title: String,
    handle: String,
    project_path: String,
    updated_at: String,
    running: bool,
}

#[derive(Default)]
struct Draft {
    blank: Option<Box<Chat>>,
    // A write belongs to its draft, even while another chat owns the composer.
    send: Option<Task<()>>,
    // Stop and Retry act on a turn without locking or consuming the draft.
    turn_action: Option<Task<()>>,
    saving_model: Option<Task<()>>,
    error: Option<String>,
    turn_error: Option<String>,
    fork_notice: Option<&'static str>,
    composed_in: Option<mode::Mode>,
    instructions: Option<instructions::Editor>,
    attachments: attachments::Attachments,
    questions: questions::Questions,
    other_questions: HashMap<String, questions::Questions>,
    text: String,
    selections: Vec<(std::ops::Range<usize>, bool)>,
    // A lost HTTP reply can follow a committed send. Reuse its ID on retry.
    retry: Option<(Value, String, Option<mode::Mode>)>,
}

fn draft_id(path: &str) -> String {
    format!(
        "conversation-{}-{}",
        spark_common::project::slugify(path),
        uuid::Uuid::new_v4().simple()
    )
}

fn client_turn_id() -> String {
    format!("turn-{}", uuid::Uuid::new_v4().simple())
}

impl Draft {
    fn turn(
        &self,
        project: &str,
        message: &str,
        requested: Option<mode::Mode>,
    ) -> (Value, String, Option<mode::Mode>) {
        let mut body = json!({"message":message, "project_path":project});
        if let Some(requested) = requested {
            body["chat_mode"] = json!(requested);
        }
        self.attachments.add_to(&mut body);
        let mode = requested.or(self.composed_in);
        let turn = self
            .retry
            .as_ref()
            .filter(|(previous, _, prior)| previous == &body && *prior == mode)
            .map(|(_, turn, _)| turn.clone())
            .unwrap_or_else(client_turn_id);
        (body, turn, mode)
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Panel {
    Browse,
    Board,
    Inbox,
    Manage,
    Machines,
    Auth,
    ModelPicker,
    Graph,
    Triggers,
    Instructions,
    Usage,
    Harnesses,
    Settings,
    ServerSettings(server_settings::Section),
    Overview,
    Chat,
}

impl Panel {
    fn is_chat(self) -> bool {
        matches!(self, Self::Chat | Self::Instructions)
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum BasePage {
    Chat,
    Overview,
    Triggers,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Overlay {
    Settings,
    Board,
    Graph,
    Instructions,
    ServerSettings(server_settings::Section),
}

struct Spark {
    reads: read_state::ReadState,
    favorites: favorites::Favorites,
    preferences: preferences::State,
    sidebar: sidebar::SidebarState,
    inbox: attention::Inbox,
    graph: graph::Graph,
    controls: controls::Controls,
    acp_sign_in: Option<acp_sign_in::SignIn>,
    harnesses: Option<harnesses::Panel>,
    harness_editor: Option<harness_editor::Draft>,
    machines: Option<machines::Machines>,
    switcher: machines::Switcher,
    linked_drafts: machines::LinkedDrafts,
    // Keep drafts and submitted writes on their original entity, even when
    // home and several peers have identical project paths and chat IDs.
    workspaces: HashMap<std::sync::Arc<api::Workspace>, Entity<Spark>>,
    suspended: bool,
    peer_on_resume: Option<transcript::PeerChat>,
    machine_change: Option<machines::Change>,
    #[cfg(all(not(target_family = "wasm"), feature = "desktop"))]
    update_notice: Option<machines::Offer>,
    usage: Option<usage::Usage>,
    page: BasePage,
    overlay: Option<Overlay>,
    instructions_epoch: u64,
    overview: overview::Overview,
    triggers: triggers::Triggers,
    schedule: schedule::Schedule,
    board: board::Board,
    projects: Vec<Project>,
    project_list: Option<Task<()>>,
    project_error: Option<String>,
    path: Entity<InputState>,
    adding: Option<browse::Browser>,
    target: Option<actions::Target>,
    management: manage::Management,
    pending_actions: HashMap<actions::Target, actions::Action>,
    registering: std::collections::HashSet<String>,
    usage_cache: usage::Cache,
    harness_write: harnesses::WriteState,
    summary_revision: u64,
    summary_generation: Option<String>,
    draft_number: usize,
    auth: Option<auth::SignIn>,
    auth_writes: HashMap<auth::Provider, Task<()>>,
    picker: Option<ModelPicker>,
    mode_focus: gpui::FocusHandle,
    composer_focus: gpui::FocusHandle,
    picker_focus: gpui::FocusHandle,
    floating_focus: gpui::FocusHandle,
    workspace_model: Option<ModelSettingsView>,
    utility_model: Option<ModelSettingsView>,
    chat_model: Option<ModelSettingsView>,
    settings_task: Option<Task<()>>,
    discovery: Option<ModelDiscovery>,
    catalog_failed: bool,
    chat_settings_failed: bool,
    workspace_settings_failed: bool,
    model_list: Option<Task<()>>,
    peers_dirty: bool,
    awaiting_live_sync: bool,
    icon: std::sync::Arc<gpui::Image>,
    api: Api,
    chats: HashMap<String, Chat>,
    active: Option<String>,
    drafts: HashMap<String, Draft>,
    keys: keys::HeldKeys,
    slash: slash::Picker,
    #[cfg(all(not(target_family = "wasm"), feature = "dictation"))]
    dictation: dictation::State,
    composer: Entity<TextareaState>,
    compact_caption: bool,
    transcript: Entity<Transcript>,
    sent_task: Option<Task<()>>,
    history: History,
    history_cache: history::HistoryCache,
    history_syncing: bool,
    thinking_clock: Option<Task<()>>,
    live_epoch: u64,
    chat_epoch: u64,
    live: Option<Task<()>>,
    older: Option<Task<()>>,
    earlier_error: Option<String>,
    choosing_project: bool,
    copied_handle: Option<Task<()>>,
    saving_workspace_model: Option<Task<()>>,
    model_epoch: u64,
    chat_settings_task: Option<Task<()>>,
    error: Option<String>,
    disconnected: bool,
}

impl Spark {
    fn new(api: Api, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Message Spark")
                .auto_grow(2, 7)
                .submit_on_enter(true)
        });
        let composer_focus = cx.focus_handle();
        cx.on_focus_out(&composer_focus, window, |v, _, w, cx| {
            if v.slash.open && !v.composer_focus.contains_focused(w, cx) {
                v.slash.reset(false);
                cx.notify();
            }
        })
        .detach();
        cx.subscribe_in(
            &composer,
            window,
            |this, _, event, window, cx| match event {
                // Shift can be released while Enter is still repeating.
                InputEvent::PressEnter { shift: true, .. } => this.keys.hold("enter", cx),
                InputEvent::PressEnter { shift: false, .. } => this.send(window, cx),
                InputEvent::Change => {
                    this.track_draft_mode(cx);
                    this.slash
                        .reset(!this.slash_matches(cx).is_empty() && this.slash_enabled(cx));
                    cx.notify()
                }
                _ => {}
            },
        )
        .detach();
        #[cfg(not(target_family = "wasm"))]
        if api.remote.is_none() {
            keys::guard_paste(window, cx);
        }
        let path =
            cx.new(|cx| InputState::new(window, cx).placeholder("Absolute project folder path"));
        cx.subscribe(&path, |this, _, event, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(browser) = &mut this.adding
                && !browser.submitting
            {
                browser.edited();
                cx.notify();
            }
        })
        .detach();
        // A live update can remove the entire focused subtree. Keep Tab inside
        // GPUI's Root without forwarding further typing into a different input.
        cx.on_focus_lost(window, |view, window, cx| {
            if view.suspended && (view.api.remote.is_some() || view.mounted_workspace().is_some()) {
                return;
            }
            let target = window.focus_lost_restore_target(cx);
            if target.as_ref() == Some(&view.mode_focus) {
                view.mode_focus.focus(window, cx);
                // GPUI suppresses refresh inside the focus-lost draw pass.
                window.defer(cx, |window, _| window.refresh());
            } else if view.floating_focus.is_rendered(window) {
                view.floating_focus.focus(window, cx);
            } else if view.picker_focus.is_rendered(window) {
                view.picker_focus.focus(window, cx);
            }
        })
        .detach();
        cx.observe_self(Self::watch_graph).detach();
        let transcript = cx.new(Transcript::new);
        // Invalidate the cached transcript before drawing, even when the
        // request finishes after the last live event.
        cx.observe_self(|view, cx| {
            let enabled = view.can_retry_turn();
            let images = view.chat_rendered() && view.history_ready() && !view.disconnected;
            let earlier = view.history.before.as_ref().map(|_| transcript::Earlier {
                loading: view.older.is_some(),
                disabled: view.disconnected || view.history_syncing,
                error: view.earlier_error.clone(),
            });
            let transcript = view.transcript.read(cx);
            if transcript.retry_enabled != enabled
                || transcript.earlier != earlier
                || transcript.images != images
            {
                view.transcript.update(cx, |t, cx| {
                    t.images = images;
                    t.retry_enabled = enabled;
                    t.set_earlier(earlier, cx);
                    cx.notify();
                });
            }
        })
        .detach();
        cx.subscribe(&transcript, |view, _, _: &transcript::LoadEarlier, cx| {
            view.earlier(cx)
        })
        .detach();
        cx.subscribe(&transcript, |view, _, event, cx| {
            view.file_action(event, cx)
        })
        .detach();
        cx.subscribe(
            &transcript,
            |view, _, event: &transcript::ToggleThinking, cx| view.toggle_thinking(event.0, cx),
        )
        .detach();
        cx.subscribe_in(
            &transcript,
            window,
            |view, _, retry: &transcript::RetryTurn, w, cx| view.retry_turn(&retry.0, w, cx),
        )
        .detach();
        cx.subscribe(&transcript, |view, _, _: &transcript::ToolOpened, cx| {
            view.load_tool_outputs(cx)
        })
        .detach();
        cx.subscribe_in(&transcript, window, |view, _, peer, window, cx| {
            view.open_peer(peer, window, cx)
        })
        .detach();
        cx.observe_window_activation(window, |_, _, cx| cx.notify())
            .detach();
        if api.remote.is_none() {
            cx.observe_window_appearance(window, |view, window, cx| {
                view.preferences.sync_appearance(window.appearance(), cx)
            })
            .detach();
        }
        cx.observe_window_visibility(window, |_, _, _, cx| cx.notify())
            .detach();
        #[cfg(all(not(target_family = "wasm"), feature = "dictation"))]
        dictation::watch(window, cx);
        let mut this = Self {
            reads: Default::default(),
            favorites: Default::default(),
            preferences: preferences::State::new(&api),
            sidebar: Default::default(),
            projects: Vec::new(),
            project_list: None,
            project_error: None,
            inbox: Default::default(),
            graph: Default::default(),
            controls: Default::default(),
            triggers: Default::default(),
            schedule: Default::default(),
            acp_sign_in: None,
            harnesses: None,
            harness_editor: None,
            machines: None,
            switcher: Default::default(),
            linked_drafts: Default::default(),
            workspaces: Default::default(),
            suspended: false,
            peer_on_resume: None,
            machine_change: None,
            #[cfg(all(not(target_family = "wasm"), feature = "desktop"))]
            update_notice: None,
            usage: None,
            page: BasePage::Overview,
            overlay: None,
            instructions_epoch: 0,
            overview: Default::default(),
            board: board::Board::new(window, cx),
            path,
            adding: None,
            target: None,
            management: Default::default(),
            pending_actions: Default::default(),
            registering: Default::default(),
            usage_cache: Default::default(),
            harness_write: Default::default(),
            summary_revision: 0,
            summary_generation: None,
            draft_number: 0,
            auth: None,
            auth_writes: Default::default(),
            picker: None,
            mode_focus: cx.focus_handle(),
            composer_focus,
            picker_focus: cx.focus_handle(),
            floating_focus: cx.focus_handle(),
            workspace_model: None,
            utility_model: None,
            chat_model: None,
            settings_task: None,
            discovery: None,
            catalog_failed: false,
            chat_settings_failed: false,
            workspace_settings_failed: false,
            model_list: None,
            peers_dirty: false,
            awaiting_live_sync: false,
            icon: gpui::Image::from_bytes(
                gpui::ImageFormat::Png,
                #[cfg(feature = "preview")]
                include_bytes!("../icons/preview/128x128@2x.png").to_vec(),
                #[cfg(not(feature = "preview"))]
                include_bytes!("../icons/32x32.png").to_vec(),
            )
            .into(),
            api,
            keys: Default::default(),
            slash: Default::default(),
            #[cfg(all(not(target_family = "wasm"), feature = "dictation"))]
            dictation: Default::default(),
            composer,
            compact_caption: false,
            chats: HashMap::new(),
            drafts: HashMap::new(),
            active: None,
            transcript,
            sent_task: None,
            history: History::default(),
            history_cache: Default::default(),
            history_syncing: false,
            thinking_clock: None,
            live_epoch: 0,
            chat_epoch: 0,
            live: None,
            older: None,
            earlier_error: None,
            choosing_project: false,
            copied_handle: None,
            saving_workspace_model: None,
            model_epoch: 0,
            chat_settings_task: None,
            error: None,
            disconnected: false,
        };
        if this.api.remote.is_none() {
            // Only the window owner quits. Cancel both live streams before
            // stopping the UI executor, including when a peer is visible.
            cx.on_release(|view, cx| {
                view.live = None;
                for workspace in view.workspaces.values() {
                    workspace.update(cx, |peer, _| {
                        peer.live = None;
                        #[cfg(all(not(target_family = "wasm"), feature = "dictation"))]
                        peer.dictation.leave_draft();
                    });
                }
                #[cfg(not(target_os = "macos"))]
                cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
            })
            .detach();
            #[cfg(target_family = "wasm")]
            {
                this.picker_focus.focus(window, cx);
                this.favorites.reload(&this.api);
                favorites::watch(cx);
            }
            #[cfg(all(not(target_family = "wasm"), feature = "desktop"))]
            this.watch_updates(window, cx);
        }
        #[cfg(target_family = "wasm")]
        browser::observe(this.api.remote.is_none(), window, cx);
        this.connect(cx);
        this
    }

    fn open_peer(
        &mut self,
        peer: &transcript::PeerChat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.chat_visible() || !self.history.loaded() || self.disconnected {
            return;
        }
        self.jump_to_peer(peer, window, cx);
    }

    fn jump_to_peer(
        &mut self,
        peer: &transcript::PeerChat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if peer.machine.is_some() {
            if self.api.remote.is_some() {
                cx.emit(peer.clone());
            } else {
                self.follow_peer(peer.clone(), window, cx);
            }
        } else {
            self.select_peer(peer, window, cx);
        }
    }

    fn select_peer(
        &mut self,
        peer: &transcript::PeerChat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.deleting_chat(&peer.id)
            && self
                .chats
                .get(&peer.id)
                .is_some_and(|chat| peer.matches(chat))
        {
            self.sidebar.reveal(&peer.path);
            self.select(peer.id.clone(), window, cx);
            cx.notify();
        } else {
            Self::peer_unavailable(window, cx);
        }
    }

    fn peer_unavailable(window: &mut Window, cx: &mut Context<Self>) {
        window.push_notification(
            Notification::new()
                .id::<transcript::PeerChat>()
                .content(|_, _, _| {
                    ui::status("peer-unavailable", "Peer chat unavailable.")
                        .text_sm()
                        .into_any_element()
                }),
            cx,
        );
    }

    fn select(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let from_menu = std::mem::take(&mut self.sidebar.open);
        self.peer_on_resume = None;
        let switching = self.active.as_ref() != Some(&id);
        let keep_overlay = self.inbox.open || self.overlay == Some(Overlay::Board);
        if !keep_overlay && (self.overlay.is_some() || !self.chat_visible()) {
            // Avoid reloading the old chat's models when switching straight to another chat.
            if switching
                && self
                    .picker
                    .as_ref()
                    .is_some_and(|p| p.scope != PickerScope::Chat)
            {
                self.picker = None;
                self.discovery = None;
                self.model_list = None;
            }
            self.leave_overlays(cx);
            self.page = BasePage::Chat;
            self.overview.resume_board = false;
            if !switching {
                self.return_from_panel(window, cx);
                return;
            }
        }
        if !switching {
            if from_menu {
                self.return_from_panel(window, cx);
            }
            return;
        }
        if self.model_scope() != self.chat_or_draft(&id).map(|c| c.project_path.clone()) {
            self.discovery = None;
            self.catalog_failed = false;
        }
        self.stash_active_history(cx);
        if let Some(previous) = self.active.replace(id.clone())
            && let Some(draft) = self.drafts.get_mut(&previous)
        {
            let input = self.composer.read(cx);
            draft.text = input.text().to_string();
            if !draft.text.is_empty() {
                draft.selections = input.selections();
            }
            if draft.blank.is_some()
                && draft.send.is_none()
                && draft.saving_model.is_none()
                && draft.error.is_none()
                && draft.text.is_empty()
                && !draft.attachments.has_files()
                && !draft.attachments.pending()
            {
                self.drafts.remove(&previous);
            }
        }
        let draft = self.drafts.entry(id).or_default();
        let selections = std::mem::take(&mut draft.selections);
        self.composer.update(cx, |input, cx| {
            // A completed send or command may have cleared the draft while away.
            let restore = !draft.text.is_empty();
            input.set_value(std::mem::take(&mut draft.text), window, cx);
            if restore {
                input.set_selections(selections, cx);
                // GPUI scrolls against the previous draft's layout. Let the new
                // layout clamp the caret row into view instead.
                if let Some(height) = input.line_height() {
                    let row = input
                        .display_map()
                        .offset_to_display_row(input.cursor(), false);
                    input.set_scroll_offset(gpui::point(px(0.), -height * row as f32), cx);
                }
            }
        });
        // History can switch between nonempty drafts with the same chat title.
        #[cfg(target_family = "wasm")]
        browser::sync_input();
        // set_value is silent. File operations may have finished while away.
        self.track_draft_mode(cx);
        self.switch_chat(window, cx);
        if self.chat_visible() {
            self.return_from_panel(window, cx);
        }
    }

    fn message_label(&self) -> String {
        let machine = self.api.remote.as_ref().map_or("local", |r| &r.machine);
        let title = self
            .selected()
            .filter(|(_, c)| c.registration.is_none())
            .map_or("New chat", |(_, c)| c.title.as_str());
        format!("Message Spark · {title} · {machine}")
    }

    fn selected(&self) -> Option<(&str, &Chat)> {
        let id = self.active.as_deref()?;
        Some((id, self.chat_or_draft(id)?))
    }

    fn chat_or_draft(&self, id: &str) -> Option<&Chat> {
        self.chats
            .get(id)
            .or_else(|| self.drafts.get(id)?.blank.as_deref())
    }

    fn draft_available(&self, chat: &Chat) -> bool {
        chat.registration.as_ref().is_none_or(|stamp| {
            !self.disconnected
                && self.overview.summaries
                && !self.awaiting_live_sync
                && !self.removing_project(&chat.project_path)
                && self.project_error.is_none()
                && self
                    .projects
                    .iter()
                    .any(|p| p.matches(&chat.project_path, stamp))
        })
    }

    fn blank_current(&self, id: &str, stamp: &str) -> bool {
        self.drafts
            .get(id)
            .and_then(|d| d.blank.as_deref())
            .is_some_and(|c| {
                c.registration.as_deref() == Some(stamp)
                    && self
                        .projects
                        .iter()
                        .any(|p| p.matches(&c.project_path, stamp))
            })
    }

    fn foreground_panel(&self) -> Panel {
        if self.inbox.open {
            Panel::Inbox
        } else if self.usage.is_some() {
            Panel::Usage
        } else {
            self.visible_panel()
        }
    }

    // Sidebar, browser history and the Board feed stay on the underlying page.
    fn visible_panel(&self) -> Panel {
        if self.adding.is_some() {
            Panel::Browse
        } else if self.overlay == Some(Overlay::Board) {
            Panel::Board
        } else if self.machines.is_some() {
            Panel::Machines
        } else if self.target.is_some() {
            Panel::Manage
        } else if self.auth.is_some() {
            Panel::Auth
        } else if self
            .picker
            .as_ref()
            .is_some_and(|p| p.scope != PickerScope::Chat)
        {
            Panel::ModelPicker
        } else if self.overlay == Some(Overlay::Graph) {
            Panel::Graph
        } else if self.overlay == Some(Overlay::Instructions) {
            Panel::Instructions
        } else if let Some(Overlay::ServerSettings(section)) = self.overlay {
            Panel::ServerSettings(section)
        } else if self.harnesses.is_some() {
            Panel::Harnesses
        } else if self.overlay == Some(Overlay::Settings) {
            Panel::Settings
        } else {
            self.base_panel()
        }
    }

    fn rendered_panel(&self) -> Panel {
        match self.visible_panel() {
            Panel::Browse | Panel::Manage | Panel::Instructions => self.base_panel(),
            page => page,
        }
    }

    // Keep image state with the mounted chat. Input and downloads require the foreground.
    fn chat_rendered(&self) -> bool {
        !self.suspended && self.rendered_panel().is_chat()
    }

    fn base_panel(&self) -> Panel {
        match self.page {
            BasePage::Triggers => Panel::Triggers,
            BasePage::Overview => Panel::Overview,
            BasePage::Chat => Panel::Chat,
        }
    }

    fn panel_is(&self, panel: Panel) -> bool {
        !self.suspended
            && (self.foreground_panel() == panel
                || panel == Panel::Board && self.visible_panel() == panel)
    }

    fn chat_visible(&self) -> bool {
        !self.suspended && self.foreground_panel().is_chat()
    }

    fn overview_visible(&self) -> bool {
        self.panel_is(Panel::Overview)
    }

    fn clear_popovers(&mut self) {
        self.usage = None;
        self.inbox.open = false;
        self.inbox.replying = None;
        self.inbox.notice = None;
    }

    fn prepare_popover(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.visible_panel(),
            Panel::Browse
                | Panel::Manage
                | Panel::ModelPicker
                | Panel::Instructions
                | Panel::Triggers
        ) {
            self.leave_overlays(cx);
        } else {
            self.switcher.open = false;
            self.sidebar.open = false;
            self.clear_popovers();
            self.close_chat_picker(cx);
        }
    }

    /// Exit any open overlay or tool panel and disarm an active schedule edit
    /// or confirmation while preserving the underlying base page (including the
    /// Triggers inspector), drafts, board state, and an active ACP sign-in.
    fn leave_overlays(&mut self, cx: &mut Context<Self>) {
        self.switcher.open = false;
        self.sidebar.open = false;
        self.peer_on_resume = None;
        self.adding = None;
        self.harnesses = None;
        if self
            .acp_sign_in
            .as_ref()
            .is_some_and(|s| s.phase == acp_sign_in::Phase::Choose)
        {
            self.acp_sign_in = None;
        }
        self.machines = None;
        self.clear_popovers();
        self.clear_management();
        self.auth = None;
        self.close_models(cx);
        self.overview.choosing = false;
        if self.page == BasePage::Triggers {
            self.schedule.leave(cx);
        }
        match self.overlay.take() {
            Some(Overlay::Board) => self.board.cancel_read(),
            Some(Overlay::Graph) => self.controls.close(),
            Some(Overlay::Instructions) => self.instructions_epoch += 1,
            Some(Overlay::Settings | Overlay::ServerSettings(_)) | None => {}
        }
    }

    fn composer_draft(&self) -> Option<(&str, &Draft)> {
        let (id, _) = self.selected()?;
        let draft = self.drafts.get(id)?;
        // Keep focus (and the Enter key-up) through /new's initial live window.
        (draft.blank.is_some() || self.history.loaded()).then_some((id, draft))
    }

    fn reload_button(window: &mut Window, cx: &mut Context<Self>) -> Button {
        let reload = window
            .use_keyed_state("reload-focus", cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        Button::new("reload")
            .small()
            .label("Reload")
            .track_focus(&reload)
            .on_click(cx.listener(move |view, _, window, cx| {
                if view.chat_visible()
                    && let Some(d) = view.active.as_ref().and_then(|id| view.drafts.get_mut(id))
                {
                    d.error = None;
                    d.turn_error = None;
                }
                view.connect(cx);
                // The retry can finish before the button unmounts. Preserve other controls.
                if view.chat_visible() && reload.is_focused(window) {
                    view.return_from_panel(window, cx);
                }
            }))
    }

    fn return_from_panel(&self, w: &mut Window, cx: &mut Context<Self>) {
        if self.suspended {
            return;
        }
        if self.chat_visible() && self.composer_draft().is_some() {
            self.composer.update(cx, |s, cx| s.focus(w, cx));
        } else {
            self.picker_focus.focus(w, cx);
        }
        cx.notify();
    }

    fn handle_panel_escape(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.is_held || event.keystroke.key != "escape" || event.keystroke.modifiers.modified()
        {
            return;
        }
        let handled = match self.foreground_panel() {
            _ if self.switcher.open => {
                self.switcher.open = false;
                cx.notify();
                true
            }
            _ if self.sidebar.open => {
                self.sidebar.open = false;
                self.return_from_panel(window, cx);
                true
            }
            Panel::Browse => {
                self.cancel_browse(self.adding.as_ref().unwrap().epoch, window, cx);
                true
            }
            Panel::Harnesses => {
                let p = self.harnesses.as_ref().unwrap();
                if p.login
                    && let Some(s) = &self.acp_sign_in
                {
                    self.acp_action(s.epoch, acp_sign_in::Action::Back, window, cx);
                } else if self.harness_editor.is_some() {
                    self.edit_harness(p.epoch, harness_editor::Edit::Cancel, window, cx);
                } else {
                    self.close_harnesses(p.epoch, window, cx);
                }
                true
            }
            Panel::ModelPicker | Panel::Chat | Panel::Instructions if self.picker.is_some() => {
                self.cancel_models(window, cx);
                true
            }
            Panel::Chat if self.choosing_project => {
                self.choosing_project = false;
                self.return_from_panel(window, cx);
                true
            }
            Panel::Chat
                if self
                    .transcript
                    .update(cx, |t, cx| t.shortcut("escape", window, cx)) =>
            {
                true
            }
            Panel::Instructions
                if self
                    .transcript
                    .update(cx, |t, cx| t.close_open_find(window, cx)) =>
            {
                true
            }
            Panel::Chat if self.api.remote.is_some() && window.focused_input(cx).is_some() => {
                self.picker_focus.focus(window, cx);
                true
            }
            Panel::Board => {
                if self.board.choosing && !self.board.project_path.is_empty() {
                    self.board.choosing = false;
                    cx.notify();
                } else if self.board.page != board::Page::List {
                    self.board_page(board::Page::List, self.board.epoch, window, cx);
                } else {
                    self.close_board(window, cx);
                }
                true
            }
            Panel::Inbox => {
                if self.inbox.replying.take().is_some() {
                    self.picker_focus.focus(window, cx);
                    cx.notify();
                } else {
                    self.close_inbox(window, cx);
                }
                true
            }
            Panel::Machines if self.mounted_workspace().is_none() => {
                self.back_from_machines(window, cx);
                true
            }
            Panel::Manage => {
                self.close_management(window, cx);
                true
            }
            Panel::Auth => {
                self.close_auth(window, cx);
                true
            }
            Panel::Graph => {
                if self.controls.confirming() {
                    self.control_action(
                        self.controls.epoch,
                        crate::controls::Action::Cancel,
                        window,
                        cx,
                    );
                } else if self.controls.open {
                    self.controls.close();
                    self.picker_focus.focus(window, cx);
                    cx.notify();
                } else if self.graph.choosing {
                    self.graph.choosing = false;
                    cx.notify();
                } else {
                    self.close_graph(window, cx);
                }
                true
            }
            Panel::Triggers => {
                if self.schedule.page != schedule::Page::Inspector {
                    self.schedule_action(self.schedule.epoch, schedule::Action::Back, window, cx);
                } else if self.triggers.selected.is_some() {
                    self.open_triggers(None, window, cx);
                } else {
                    self.close_triggers(window, cx);
                }
                true
            }
            Panel::Instructions => {
                self.instructions_action(
                    self.instructions_epoch,
                    instructions::Action::Done,
                    window,
                    cx,
                );
                true
            }
            Panel::Usage => {
                self.close_usage(window, cx);
                true
            }
            Panel::Settings => {
                self.close_settings(window, cx);
                true
            }
            Panel::ServerSettings(_) => {
                self.open_settings(window, cx);
                true
            }
            Panel::Overview if self.overview.choosing => {
                self.overview.choosing = false;
                cx.notify();
                true
            }
            _ => false,
        };
        // The parent owns the connection, not the linked workspace’s navigation.
        if handled || self.api.remote.is_some() {
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    /// Full window resynchronization: resets workspace and active-chat state
    /// and opens a cursorless live stream for a full snapshot.
    fn connect(&mut self, cx: &mut Context<Self>) {
        self.peer_on_resume = None;
        self.history_cache.clear();
        self.reset_chat_state(cx);
        self.error = None;
        self.disconnected = false;
        self.summary_generation = None;
        self.overview.summaries = false;
        self.triggers.reset_reads();
        self.machines = None;
        self.board.close_inspection();
        self.schedule.reset_topic();
        self.project_list = None;
        self.inbox.read = None;
        self.graph.reset_feeds();
        self.controls.invalidate();
        self.clear_management();
        self.auth = None;
        self.picker = None;
        self.invalidate_usage(None);
        self.settings_task = None;
        self.workspace_model = None;
        self.workspace_settings_failed = false;
        self.overview.server_settings.clear();
        self.utility_model = None;
        self.discovery = None;
        self.peers_dirty = false;
        self.refresh_switcher(cx);
        self.open_live(None, cx);
        cx.notify();
    }

    fn history_ready(&self) -> bool {
        self.history.loaded() && !self.history_syncing
    }

    fn history_identity(&self, id: &str) -> Option<history::HistoryIdentity> {
        let chat = self.chats.get(id)?;
        let generation = self.summary_generation.as_ref()?;
        (!chat.handle.is_empty()).then(|| history::HistoryIdentity {
            project_path: chat.project_path.clone(),
            created_at: chat.created_at.clone(),
            handle: chat.handle.clone(),
            generation: generation.clone(),
        })
    }

    fn resumable_history(&self) -> Option<(&str, history::HistoryIdentity, u64)> {
        let id = self.active.as_deref()?;
        let identity = self.history_identity(id)?;
        let revision = self.history.cursor_revision?;
        (self.history.generation.as_ref() == Some(&identity.generation))
            .then_some((id, identity, revision))
    }

    fn stash_active_history(&mut self, cx: &App) {
        let Some((id, identity, _)) = self.resumable_history() else {
            return;
        };
        let id = id.to_owned();
        let mut history = std::mem::take(&mut self.history);
        history.scroll = self.transcript.read(cx).scroll_position(cx);
        self.history_cache.put(id, identity, history);
    }

    fn restore_cached_history(&mut self, cx: &mut Context<Self>) -> Option<(String, u64)> {
        let id = self.active.as_deref()?;
        let identity = self.history_identity(id)?;
        let history = self.history_cache.take(id, &identity)?;
        let revision = history.cursor_revision?;
        self.history = history;
        self.history_syncing = true;
        self.show(true, cx);
        if let Some(position) = self.history.scroll.take() {
            self.transcript
                .update(cx, |t, cx| t.restore_scroll(position, cx));
        }
        Some((identity.generation, revision))
    }

    /// Reset only active-chat state while preserving valid window-wide state.
    fn reset_chat_state(&mut self, cx: &mut Context<Self>) {
        #[cfg(all(not(target_family = "wasm"), feature = "dictation"))]
        self.dictation.leave_draft();
        self.chat_epoch += 1;
        self.close_chat_picker(cx);
        self.slash.reset(false);
        self.instructions_epoch += 1;
        self.clear_previews(cx);
        self.transcript.update(cx, |t, _| t.close_tools());
        self.history = History::default();
        self.history_syncing = false;
        self.sync_progress(cx);
        self.inbox.question = None;
        self.chat_model = None;
        self.chat_settings_failed = false;
        self.chat_settings_task = None;
        self.model_list = None;
        self.older = None;
        self.earlier_error = None;
        self.choosing_project = false;
        self.copied_handle = None;
    }

    fn resume_live(&mut self, cx: &mut Context<Self>) {
        let cursor = self
            .resumable_history()
            .map(|(_, identity, revision)| (identity.generation, revision));
        self.history_syncing = cursor.is_some();
        self.open_live(cursor, cx);
    }

    fn open_live(&mut self, conversation_cursor: Option<(String, u64)>, cx: &mut Context<Self>) {
        if self.suspended {
            return;
        }
        // A replacement subscription may have missed the probe's completion.
        if let Some(s) = &mut self.acp_sign_in
            && s.phase == acp_sign_in::Phase::Checking
        {
            s.invalidate();
        }
        self.live_epoch += 1;
        self.awaiting_live_sync = self.summary_generation.is_some();
        let epoch = self.live_epoch;
        #[cfg(target_family = "wasm")]
        let home = self.api.remote.is_none();
        let scope = self.active.clone();
        let request = self.api.live(
            self.selected()
                .map(|(id, chat)| (id, chat.project_path.as_str())),
            conversation_cursor.as_ref().map(|(g, r)| (g.as_str(), *r)),
            self.summary_generation
                .as_deref()
                .filter(|_| self.overview.summaries)
                .map(|g| (g, self.summary_revision)),
        );
        // Replacing the task closes the old SSE subscription and its in-flight page.
        self.live = Some(cx.spawn(async move |this, cx| {
            let result = api::listen(request, |frame| {
                this.update_in(cx, |view, window, cx| {
                    if view.live_epoch != epoch || view.active != scope {
                        return Ok(());
                    }
                    if view.disconnected {
                        view.disconnected = false;
                        view.error = None;
                        cx.notify();
                    }
                    view.receive(frame, window, cx)
                })?
            })
            .await;
            if api::reconnect(&result) {
                let _ = this.update(cx, |view, cx| {
                    if view.live_epoch == epoch && view.active == scope {
                        view.disconnected = true;
                        view.error = Some("Connection lost. Reconnecting…".into());
                        view.history.clear_transient();
                        view.sync_progress(cx);
                        cx.notify();
                    }
                });
                // This delay belongs to the subscription. Switching chats,
                // Reload and leaving a workspace cancel it with the old stream.
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if view.live_epoch == epoch && view.active == scope {
                        view.resume_live(cx);
                    }
                });
                return;
            }
            if let Err(error) = result {
                // An expired owner session needs a new cookie. Reconnect in this
                // window so drafts survive. A peer's 401 belongs to its link.
                #[cfg(target_family = "wasm")]
                let error = if home
                    && error
                        .downcast_ref::<reqwest::Error>()
                        .and_then(reqwest::Error::status)
                        == Some(reqwest::StatusCode::UNAUTHORIZED)
                {
                    if browser::sign_in().await.is_truthy() {
                        let _ = this.update(cx, |view, cx| view.connect(cx));
                        return;
                    }
                    anyhow::anyhow!("Session ended. Choose Reload to sign in again.")
                } else {
                    error
                };
                let _ = this.update(cx, |view, cx| {
                    if view.live_epoch == epoch && view.active == scope {
                        view.awaiting_live_sync = false;
                        view.history_syncing = false;
                        view.error = Some(error.to_string());
                        view.disconnected = true;
                        view.machines = None;
                        view.clear_previews(cx);
                        view.invalidate_usage(None);
                        view.history.clear_transient();
                        view.sync_progress(cx);
                        view.controls.invalidate();
                        view.clear_management();
                        cx.notify();
                    }
                });
            }
        }));
    }

    /// Switch the active chat on the single live stream using the summary
    /// cursor and, for visited chats, the cached conversation cursor so the
    /// transcript appears immediately while reconciling in the background.
    fn switch_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        gpui_base::TextSelection::clear(window, cx);
        if self.disconnected || self.summary_generation.is_none() {
            self.connect(cx);
            return;
        }
        self.reset_chat_state(cx);
        self.error = None;
        let conversation_cursor = self.restore_cached_history(cx);
        self.open_live(conversation_cursor, cx);
        cx.notify();
    }

    /// Refresh cursorless workspace and active-chat resources after a live
    /// stream has subscribed on the server, closing the switch/reconnect gap.
    fn refresh_after_subscribe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(peer) = self.peer_on_resume.take()
            && self.overview_visible()
            && !window.has_active_dialog(cx)
        {
            let epoch = self.live_epoch;
            self.select_peer(&peer, window, cx);
            if self.live_epoch != epoch {
                // The new chat subscription will refresh its own resources.
                return;
            }
        }
        self.usage_changed(None, cx);
        self.load_projects(cx);
        self.load_preferences(cx);
        self.load_settings(cx);
        self.load_harnesses(false, cx);
        self.load_models(false, cx);
    }

    fn sync_visible_feeds(&mut self, cx: &mut Context<Self>) {
        if self.disconnected {
            return;
        }
        if self.peers_dirty
            && (self.page == BasePage::Overview || self.visible_panel() == Panel::Graph)
        {
            self.peers_dirty = false;
            self.load_peers(cx);
        }
    }

    // Validate before replacing the previous summary or advancing its cursor.
    // A peer reset or a reused ID must never reassign an open draft.
    fn checked_batch(&self, data: Value) -> Result<Batch> {
        let batch: Batch = serde_json::from_value(data)?;
        if let Some(remote) = &self.api.remote {
            ensure!(
                batch.generation == remote.generation,
                "Remote data changed. Return and reopen the workspace."
            );
            for row in &batch.rows {
                if row.kind == "conversation" && !row.deleted {
                    ensure!(
                        row.id == row.conversation_id && api::valid_segment(&row.id),
                        "Invalid remote chat ID."
                    );
                    if let Some(previous) = self.chats.get(&row.id) {
                        ensure!(
                            row.payload["project_path"] == previous.project_path
                                && row.payload["handle"] == previous.handle
                                && row.payload["created_at"] == previous.created_at,
                            "Remote chat replaced. Return and check the machine."
                        );
                    }
                }
            }
        }
        Ok(batch)
    }

    fn receive(
        &mut self,
        mut frame: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let Some(payload) = frame.get_mut("payload").map(Value::take) else {
            anyhow::bail!("Missing event payload")
        };
        match frame["type"].as_str() {
            Some("peers.changed") => {
                self.peers_dirty = true;
                self.sync_visible_feeds(cx);
                if payload["attention_changed"] == true {
                    self.refresh_inbox(cx);
                }
            }
            Some("resync_required") if frame["resource"]["kind"] == "peers" => {
                self.controls.invalidate();
                self.peers_dirty = true;
                self.sync_visible_feeds(cx);
                self.refresh_inbox(cx)
            }
            Some("trigger.snapshot") => {
                self.schedule.reset_topic();
                let mut payload = payload;
                self.triggers.apply(Ok(payload
                    .get_mut("triggers")
                    .map(Value::take)
                    .unwrap_or_default()));
                self.check_definitions(cx);
            }
            Some("trigger.upsert" | "trigger.delete") => self.refresh_triggers(cx),
            Some("resync_required") if frame["resource"]["kind"] == "trigger" => {
                self.refresh_triggers(cx)
            }
            Some("projects.changed") => {
                self.load_projects(cx);
                self.refresh_triggers(cx);
            }
            Some("resync_required") if frame["resource"]["kind"] == "projects" => {
                self.load_projects(cx);
                self.refresh_triggers(cx);
            }
            Some("harness.checked") => {
                if let Some(s) = &mut self.acp_sign_in
                    && s.phase == acp_sign_in::Phase::Checking
                {
                    s.checked |= payload["provider"] == format!("acp:{}", s.id);
                    return Ok(());
                }
                self.load_models(false, cx);
                // Only the selected ACP default depends on this probe.
                if payload["provider"].as_str().is_some_and(|id| {
                    id.starts_with("acp:")
                        && self
                            .chat_model
                            .as_ref()
                            .and_then(|m| m.effective.as_ref())
                            .and_then(|m| m.provider.as_deref())
                            == Some(id)
                }) {
                    self.load_chat_settings(cx);
                }
                self.check_harnesses(false, cx);
            }
            Some("settings.changed") if payload["section"] == "preferences" => {
                self.load_preferences(cx)
            }
            Some("settings.changed") => {
                if payload["section"] == "triggers" {
                    self.schedule.reset_topic();
                    self.triggers.generation += 1;
                    return Ok(());
                }
                if payload["scope"] == "workspace" {
                    self.load_workspace_settings(cx);
                    if payload["section"] == "models" {
                        self.model_epoch += 1;
                    }
                    if payload["section"] == "agents"
                        && let Some(s) = &mut self.acp_sign_in
                    {
                        s.invalidate();
                    }
                    self.load_harnesses(false, cx);
                }
                if payload["scope"] == "conversation" {
                    if self.selected().is_some_and(|(_, chat)| {
                        frame["project_path"].is_null()
                            || frame["project_path"] == chat.project_path
                    }) {
                        self.load_chat_settings(cx);
                    }
                } else if matches!(
                    payload["section"].as_str(),
                    Some("agents" | "models" | "codex" | "claude_code")
                ) {
                    self.load_chat_settings(cx);
                }
                if matches!(
                    payload["section"].as_str(),
                    Some("agents" | "codex" | "claude_code")
                ) {
                    self.usage_changed(
                        match payload["section"].as_str() {
                            Some("codex") => Some("codex"),
                            Some("claude_code") => Some("claude"),
                            _ => None,
                        },
                        cx,
                    );
                    self.load_models(false, cx);
                }
            }
            Some("resync_required") if frame["resource"]["kind"] == "settings" => {
                self.usage_changed(None, cx);
                self.model_epoch += 1;
                self.load_preferences(cx);
                self.schedule.reset_topic();
                self.triggers.generation += 1;
                self.load_settings(cx);
                self.load_harnesses(false, cx);
                self.load_models(false, cx);
            }
            Some("conversations.snapshot" | "conversations.changes") => {
                let batch = self.checked_batch(payload)?;
                self.summary_revision = batch.watermark.parse()?;
                let previous = self.selected().map(|(_, c)| c.project_path.clone());
                self.check_management(&batch);
                if frame["type"] == "conversations.changes"
                    && batch.rows.iter().any(|r| {
                        r.deleted
                            || r.payload["needs_attention"] == true
                            || self.chats.get(&r.id).is_some_and(|c| c.needs_attention)
                    })
                {
                    self.refresh_inbox(cx);
                }
                let snapshot = frame["type"] == "conversations.snapshot";
                let initial_sync = std::mem::take(&mut self.awaiting_live_sync);
                if snapshot {
                    self.summary_generation = Some(batch.generation.clone());
                    self.overview.summaries = true;
                    self.chats.clear();
                    self.history_cache.clear();
                } else if batch.rows.is_empty() {
                    if initial_sync {
                        self.refresh_after_subscribe(window, cx);
                        cx.notify();
                    }
                    return Ok(());
                }
                for row in batch.rows {
                    ensure!(
                        row.conversation_id == row.id
                            && (row.deleted || row.kind == "conversation"),
                        "Unexpected summary"
                    );
                    let revision = row.revision.parse()?;
                    if self
                        .chats
                        .get(&row.id)
                        .is_some_and(|c| c.revision > revision)
                    {
                        continue;
                    }
                    if row.deleted || row.payload["needs_attention"] == false {
                        self.reads.clear_question(&self.api, &row.id, None);
                    }
                    if row.deleted {
                        if self.controls.selected.contains(&row.id) {
                            self.controls.invalidate();
                        }
                        self.chats.remove(&row.id);
                        self.history_cache.remove(&row.id);
                        if let Some(draft) = self.drafts.get_mut(&row.id)
                            && let Some(blank) = &mut draft.blank
                        {
                            // Removing a project also deletes unlisted uploads.
                            // Invalidate this ID, but keep the local text recoverable.
                            blank.registration = Some(String::new());
                            draft.attachments = Default::default();
                        }
                    } else {
                        let mut chat: Chat = serde_json::from_value(row.payload)?;
                        chat.revision = revision;
                        if let Some(old) = self.chats.get(&row.id) {
                            chat.keep_newer_mode(old);
                        }
                        self.controls
                            .observe(&row.id, self.chats.get(&row.id), &chat);
                        self.sync_instructions(&row.id, &chat, &batch.generation, window, cx);
                        if let Some(draft) = self.drafts.get_mut(&row.id)
                            && let Some(blank) = &draft.blank
                        {
                            // Uploads alone have no saved chat and must not publish a handle.
                            if !chat.local() || chat.project_path != blank.project_path {
                                continue;
                            }
                            draft.blank = None;
                        }
                        self.chats.insert(row.id, chat);
                    }
                }
                if frame["type"] == "conversations.snapshot" {
                    self.reads.start(batch.generation, &self.chats, &self.api);
                    if let Some(items) = &self.inbox.items {
                        self.reads.bind_snoozes(&self.api, items);
                    }
                }
                self.check_controls();
                self.drafts
                    .retain(|id, d| d.blank.is_some() || self.chats.contains_key(id));
                let summary_gen = self.summary_generation.as_deref();
                self.history_cache.retain_identities(|id, ident| {
                    summary_gen == Some(ident.generation.as_str())
                        && self.chats.get(id).is_some_and(|c| {
                            c.project_path == ident.project_path
                                && c.created_at == ident.created_at
                                && c.handle == ident.handle
                        })
                });
                if self.active.is_some()
                    && self.selected().is_none()
                    && (self.chats.is_empty() || self.foreground_panel() != Panel::Chat)
                {
                    if self.overlay == Some(Overlay::Instructions) {
                        self.overlay = None;
                        self.instructions_epoch += 1;
                    }
                    self.active = None;
                    if self.page == BasePage::Chat {
                        self.page = BasePage::Overview;
                    }
                    self.sync_visible_feeds(cx);
                    self.switch_chat(window, cx);
                } else if self.active.is_some()
                    && self.selected().is_none()
                    && let Some(id) = self.first_chat_in(previous.as_deref())
                {
                    self.select(id, window, cx);
                }
                if (initial_sync || snapshot) && !self.awaiting_live_sync {
                    self.refresh_after_subscribe(window, cx);
                }
                cx.notify();
            }
            Some("conversation.reset") => {
                let same_gen = self.summary_generation.as_deref() == payload["generation"].as_str()
                    && payload["reason"] != "generation_changed";
                if same_gen
                    && self.history_syncing
                    && let Some(id) = self.active.as_deref()
                    && frame["resource"]["id"] == id
                {
                    self.history_cache.remove(id);
                    self.history = History::default();
                    self.history_syncing = false;
                    self.show(true, cx);
                    self.switch_chat(window, cx);
                    return Ok(());
                }
                anyhow::bail!("Conversation data was reset")
            }
            Some("conversations.reset") => {
                ensure!(
                    self.overview.summaries
                        && payload["reason"] == "catchup_limit"
                        && payload["generation"].as_str() == self.summary_generation.as_deref(),
                    "Conversation data was reset"
                );
                // Only the summary cursor expired. Keep the open chat and its loaded pages.
                self.overview.summaries = false;
                self.resume_live(cx);
                cx.notify();
            }
            Some("conversation.window" | "conversation.changes" | "conversation.stream_delta") => {
                let Some(id) = self.active.as_deref() else {
                    return Ok(());
                };
                if frame["resource"]["id"] != id {
                    return Ok(());
                }
                let reset = frame["type"] == "conversation.window";
                if frame["type"] == "conversation.stream_delta" {
                    if self.history_syncing {
                        return Ok(());
                    }
                    if payload["delta_kind"] == "thinking" {
                        if frame["resource"]["kind"] == "conversation"
                            && self
                                .selected()
                                .is_some_and(|(_, chat)| frame["project_path"] == chat.project_path)
                        {
                            self.history.report_thinking(id, &payload);
                            self.sync_progress(cx);
                        }
                        return Ok(());
                    }
                    let Some(segment) = self.history.delta(&payload) else {
                        return Ok(());
                    };
                    if self
                        .transcript
                        .update(cx, |t, cx| t.update_stream(segment, cx))
                    {
                        return Ok(());
                    }
                } else {
                    let batch = self.checked_batch(payload)?;
                    let watermark: Option<u64> = (!batch.watermark.is_empty())
                        .then(|| batch.watermark.parse())
                        .transpose()?;
                    if self
                        .summary_generation
                        .as_deref()
                        .is_some_and(|g| g != batch.generation)
                    {
                        anyhow::bail!("Conversation data was reset");
                    }
                    // An update to another chat can advance the cursor without changing this one.
                    if !reset && batch.rows.is_empty() {
                        if self
                            .history
                            .generation
                            .as_deref()
                            .is_some_and(|g| g != batch.generation)
                        {
                            anyhow::bail!("Conversation data was reset");
                        }
                        if let Some(w) = watermark {
                            self.history.cursor_revision =
                                Some(self.history.cursor_revision.map_or(w, |old| old.max(w)));
                        }
                        if std::mem::take(&mut self.history_syncing) {
                            self.load_tool_outputs(cx);
                            let segments = self.history.ordered_segments();
                            sync_active_questions(
                                self.active.as_deref(),
                                &mut self.drafts,
                                &mut self.inbox.question,
                                &mut self.error,
                                &segments,
                            );
                            cx.notify();
                        }
                        return Ok(());
                    }
                    // The scoped live stream starts with an empty window for a new ID.
                    if reset
                        && batch.rows.is_empty()
                        && self.drafts.get(id).is_some_and(|d| d.blank.is_some())
                    {
                        self.history.generation = Some(batch.generation);
                        self.history.cursor_revision = watermark;
                        self.history_syncing = false;
                        self.show(true, cx);
                        cx.notify();
                        return Ok(());
                    }
                    // Spark emits the window or tombstone before the summary frame.
                    // Let that frame select the next chat, even after the last one disappears.
                    if batch.rows.is_empty()
                        || batch
                            .rows
                            .iter()
                            .any(|r| r.kind == "conversation" && r.deleted)
                    {
                        let had_cached = self.history.loaded();
                        self.history_cache.remove(id);
                        self.history = History::default();
                        self.history_syncing = false;
                        self.sync_progress(cx);
                        if had_cached {
                            self.show(true, cx);
                            cx.notify();
                        }
                        return Ok(());
                    }
                    if !reset {
                        for row in &batch.rows {
                            let request = &row.payload["request_user_input"];
                            if request["status"] != "pending"
                                && let Some(request_id) = request["request_id"].as_str()
                            {
                                self.reads.clear_question(&self.api, id, Some(request_id));
                            }
                        }
                    }
                    let changed = batch.rows.iter().any(|row| {
                        row.kind == "conversation"
                            && self.chat_model.as_ref().is_some_and(|model| {
                                row.payload["settings"]["models"]["revision"] != model.revision
                            })
                    });
                    // Older HTTP pages and stream deltas cannot confirm a new summary.
                    if let Some(row) = batch.rows.iter().find(|r| r.kind == "conversation") {
                        let Some((_, chat)) = self.selected() else {
                            return Ok(());
                        };
                        ensure!(
                            row.id == id
                                && frame["project_path"] == chat.project_path
                                && row.payload["project_path"] == chat.project_path
                                && (chat.handle.is_empty() || row.payload["handle"] == chat.handle),
                            "Unexpected chat window"
                        );
                        self.history.live_revision =
                            self.history.live_revision.max(row.revision.parse()?);
                    }
                    if reset {
                        self.history.thinking = Default::default();
                        self.history.cursor_revision = watermark;
                    } else if let Some(w) = watermark {
                        self.history.cursor_revision =
                            Some(self.history.cursor_revision.map_or(w, |old| old.max(w)));
                    }
                    let first_load = !self.history.loaded();
                    self.history.merge(id, batch, reset)?;
                    if first_load && self.chat_visible() && self.picker_focus.is_focused(window) {
                        self.return_from_panel(window, cx);
                    }
                    self.history_syncing = false;
                    self.sync_progress(cx);
                    if changed {
                        self.load_chat_settings(cx);
                    }
                    cx.notify();
                }
                self.show(reset, cx);
            }
            _ => {}
        }
        Ok(())
    }

    fn sync_progress(&mut self, cx: &mut Context<Self>) {
        let thinking = &self.history.thinking;
        if thinking.elapsed.is_none() && self.thinking_clock.is_none() {
            return;
        }
        let live = thinking.elapsed.map(|d| (d.as_secs(), thinking.tokens));
        self.transcript
            .update(cx, |t, cx| t.set_live_thinking(live, cx));
        let Some(offset) = thinking.elapsed else {
            self.thinking_clock = None;
            return;
        };
        if self.thinking_clock.is_some() {
            return;
        }
        // Anchor to the reported elapsed time. A throttled background tab can skip ticks.
        let started = cx.background_executor().now();
        self.thinking_clock = Some(cx.spawn(async move |this, cx| {
            loop {
                let elapsed = offset + started.elapsed();
                cx.background_executor()
                    .timer(Duration::from_millis(
                        1000 - u64::from(elapsed.subsec_millis()),
                    ))
                    .await;
                if this
                    .update(cx, |v, cx| {
                        let elapsed = offset + started.elapsed();
                        let progress = &mut v.history.thinking;
                        progress.elapsed = Some(elapsed);
                        v.transcript.update(cx, |t, cx| {
                            t.set_live_thinking(Some((elapsed.as_secs(), progress.tokens)), cx)
                        });
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    fn show(&mut self, reset: bool, cx: &mut Context<Self>) {
        if reset
            || self
                .transcript
                .read(cx)
                .sent
                .as_ref()
                .is_some_and(|s| !self.history.has_file(&s.turn, &s.file))
        {
            self.clear_sent(cx);
        }
        let (turns, segments) = self.history.ordered();
        if !self.history_syncing {
            sync_active_questions(
                self.active.as_deref(),
                &mut self.drafts,
                &mut self.inbox.question,
                &mut self.error,
                &segments,
            );
        }
        self.transcript.update(cx, |view, cx| {
            view.set(&turns, &segments, &self.history.workflows, reset, cx)
        });
        self.load_tool_outputs(cx);
    }

    fn load_tool_outputs(&self, cx: &mut Context<Self>) {
        // As with attachments, wait for the server to confirm the cached chat.
        if !self.history_ready() || self.disconnected {
            return;
        }
        let Some((id, chat)) = self.selected() else {
            return;
        };
        self.transcript.update(cx, |t, cx| {
            t.load_tool_outputs(
                &self.history,
                |segment| {
                    let request = self.api.tool_output(id, &chat.project_path, segment);
                    async move { api::json(request).await.and_then(api::parse_tool_output) }
                },
                cx,
            );
        });
    }

    fn can_switch_project(&self) -> bool {
        self.can_create()
            && !self.dictating()
            && self.composer_draft().is_some_and(|(id, d)| {
                d.blank.is_some()
                    && !self.chat_write_pending(id)
                    && !self.chat_action_pending(id)
                    && !d.attachments.visible()
                    && d.error.is_none()
                    && d.retry.is_none()
            })
    }

    fn move_blank_draft(
        &mut self,
        path: &str,
        stamp: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Even a removed upload can have reserved the original ID in the old project.
        let id = draft_id(path);
        let old = self.active.replace(id.clone()).unwrap();
        let mut draft = self.drafts.remove(&old).unwrap();
        let blank = draft.blank.as_mut().unwrap();
        blank.project_path = path.to_owned();
        blank.registration = Some(stamp.to_owned());
        self.drafts.insert(id, draft);
        self.discovery = None;
        self.catalog_failed = false;
        self.switch_chat(window, cx);
    }

    fn draft_projects(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let colors = ui::colors(cx);
        let epoch = self.chat_epoch;
        gpui_component::v_flex()
            .absolute()
            .top(px(68.))
            .left_4()
            .right_4()
            .max_w(px(360.))
            .max_h(px(240.))
            .id("draft-projects")
            .track_focus(&self.picker_focus)
            .tab_group()
            .occlude()
            .overflow_y_scroll()
            .p_2()
            .gap_1()
            .rounded_lg()
            .shadow_lg()
            .border_1()
            .border_color(colors.border)
            .bg(colors.composer)
            .on_mouse_down_out(cx.listener(|v, _, w, cx| {
                v.choosing_project = false;
                v.return_from_panel(w, cx);
            }))
            .children(
                self.projects
                    .iter()
                    .filter(|p| p.folder_exists && !self.removing_project(&p.project_path))
                    .map(|project| {
                        let path = project.project_path.clone();
                        let stamp = project.created_at.clone();
                        let current = self.selected().is_some_and(|(_, c)| c.project_path == path);
                        colors.choice_button(
                            format!("draft-project-{path}"),
                            path.clone(),
                            format!("Draft project {path}"),
                            current,
                            false,
                            cx.listener(move |v, _, w, cx| {
                                if !v.choosing_project
                                    || epoch != v.chat_epoch
                                    || !v.can_switch_project()
                                    || v.removing_project(&path)
                                    || !v.projects.iter().any(|p| p.matches(&path, &stamp))
                                {
                                    return;
                                }
                                v.choosing_project = false;
                                if !current {
                                    v.move_blank_draft(&path, &stamp, w, cx);
                                }
                                v.return_from_panel(w, cx);
                            }),
                        )
                    }),
            )
            .into_any_element()
    }

    fn chat_metadata(&self, chat: &Chat, cx: &Context<Self>) -> gpui::AnyElement {
        let colors = ui::colors(cx);
        let project = self
            .projects
            .iter()
            .find(|p| p.project_path == chat.project_path)
            .map(sidebar::project_label)
            .unwrap_or(&chat.project_path);
        let row = gpui_component::h_flex()
            .flex_wrap()
            .gap_x_2()
            .text_xs()
            .text_color(colors.muted);
        let epoch = self.chat_epoch;
        if chat.registration.is_some() {
            let open = self.choosing_project;
            return row
                .child(
                    Button::new(if open {
                        "close-projects"
                    } else {
                        "choose-project"
                    })
                    .xsmall()
                    .ghost()
                    .aria_expanded(open)
                    .accessibility_label(format!("Choose draft project: {project}"))
                    .child(
                        div()
                            .max_w(px(168.))
                            .truncate()
                            .child(format!("{project} ⌄")),
                    )
                    .disabled(!self.can_switch_project())
                    .on_click(cx.listener(move |v, _, w, cx| {
                        if !open && epoch == v.chat_epoch && v.can_switch_project() {
                            v.slash.reset(false);
                            v.close_chat_picker(cx);
                            v.choosing_project = true;
                            v.picker_focus.focus(w, cx);
                            cx.notify();
                        } else {
                            v.choosing_project = false;
                            v.return_from_panel(w, cx);
                        }
                    })),
                )
                .into_any_element();
        }
        let handle = chat.handle.clone();
        row.child(div().max_w(px(160.)).truncate().child(project.to_owned()))
            .when(!handle.is_empty(), |row| {
                row.child(
                    Button::new(("copy-chat", epoch))
                        .xsmall()
                        .ghost()
                        .label(if self.copied_handle.is_some() {
                            "Copied".into()
                        } else {
                            format!("@{handle}")
                        })
                        .accessibility_label(if self.copied_handle.is_some() {
                            "Chat ID copied".into()
                        } else {
                            format!("Copy chat ID {handle}")
                        })
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if v.chat_epoch != epoch {
                                return;
                            }
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(handle.clone()));
                            v.copied_handle = Some(cx.spawn(async move |this, cx| {
                                cx.background_executor()
                                    .timer(Duration::from_millis(1500))
                                    .await;
                                let _ = this.update(cx, |v, cx| {
                                    v.copied_handle = None;
                                    cx.notify();
                                });
                            }));
                            cx.notify();
                        })),
                )
            })
            .children(
                triggers::utc(&chat.updated_at)
                    .or_else(|_| triggers::utc(&chat.created_at))
                    .ok(),
            )
            .when(chat.metadata.inbox_paused, |row| {
                row.child(ui::status("inbox-paused", "Inbox paused").text_color(colors.warning))
            })
            .into_any_element()
    }

    fn stop_button(&self, id: &str, chat: &Chat, cx: &Context<Self>) -> gpui::AnyElement {
        let target = (id.to_owned(), chat.revision);
        ui::chat_button(
            Button::new(("interrupt", self.chat_epoch))
                .small()
                .label("Stop")
                .on_click(cx.listener(move |view, e: &gpui::ClickEvent, _, cx| {
                    if e.click_count() == 1
                        && view
                            .selected()
                            .is_some_and(|(id, chat)| id == target.0 && chat.revision == target.1)
                    {
                        view.interrupt(cx)
                    }
                })),
            "Interrupt this turn",
            !self.can_interrupt(),
        )
    }

    fn earlier(&mut self, cx: &mut Context<Self>) {
        if self.history_syncing || self.disconnected || self.older.is_some() {
            return;
        }
        let (Some((id, chat)), Some(before)) = (self.selected(), &self.history.before) else {
            return;
        };
        let request = self.api.older(id, &chat.project_path, before);
        let id = id.to_owned();
        let epoch = self.chat_epoch;
        self.earlier_error = None;
        self.older = Some(cx.spawn(async move |this, cx| {
            let result = api::json(request).await;
            let _ = this.update(cx, |view, cx| {
                if view.active.as_deref() != Some(id.as_str()) || view.chat_epoch != epoch {
                    return;
                }
                view.older = None;
                match result
                    .and_then(|page| view.checked_batch(page))
                    .and_then(|page| view.history.merge(&id, page, true))
                {
                    Ok(()) => view.show(false, cx),
                    Err(error) => view.earlier_error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn dictating(&self) -> bool {
        #[cfg(all(not(target_family = "wasm"), feature = "dictation"))]
        return self.dictation.active();

        #[cfg(not(all(not(target_family = "wasm"), feature = "dictation")))]
        false
    }

    fn can_send(&self, cx: &App) -> bool {
        self.active
            .as_deref()
            .is_some_and(|id| !self.chat_write_pending(id) && !self.chat_action_pending(id))
            && self.ready_to_send(cx)
    }

    fn load_projects(&mut self, cx: &mut Context<Self>) {
        self.preferences.epoch += 1;
        let api = self.api.clone();
        self.project_list = Some(cx.spawn(async move |this, cx| {
            let result = api.list_projects().await;
            let finish = this.update(cx, |view, cx| {
                view.project_list = None;
                view.project_error = None;
                match result {
                    Ok(projects) => {
                        view.projects = projects;
                        if view.panel_is(Panel::Board) {
                            view.board.check_project(&view.projects);
                        }
                        if view.target.as_ref().is_some_and(|t| t.path(view).is_none()) {
                            view.clear_management();
                        }
                    }
                    Err(error) => {
                        view.project_error = Some(format!("Could not list projects. {error}"))
                    }
                }
                cx.notify();
                view.adding.as_mut()?.registered.take()
            });
            if let Ok(Some((window, project))) = finish {
                let _ = window.update(cx, |_, w, cx| {
                    this.update(cx, |v, cx| v.finish_registration(project, w, cx))
                });
            }
        }));
    }

    fn send_pending(&self, id: &str) -> bool {
        self.drafts.get(id).is_some_and(|d| d.send.is_some())
    }

    fn chat_write_pending(&self, id: &str) -> bool {
        self.drafts.get(id).is_some_and(|d| {
            d.send.is_some() || d.turn_action.is_some() || d.saving_model.is_some()
        })
    }

    fn can_create(&self) -> bool {
        self.registry_ready()
    }

    fn projects_busy(&self) -> bool {
        self.project_list.is_some() || self.awaiting_live_sync
    }

    fn registry_ready(&self) -> bool {
        !self.disconnected
            && self.overview.summaries
            && !self.projects_busy()
            && self.project_error.is_none()
    }

    fn new_chat(
        &mut self,
        path: String,
        registered: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_create()
            || self.removing_project(&path)
            || !self.projects.iter().any(|p| p.matches(&path, registered))
        {
            return;
        }
        let id = draft_id(&path);
        self.draft_number += 1;
        self.drafts.entry(id.clone()).or_default().blank = Some(Box::new(Chat {
            title: format!("Draft {}", self.draft_number),
            project_path: path,
            registration: Some(registered.into()),
            metadata: ChatMetadata {
                settings_revision: Some(0),
                chat_mode: Some(mode::Mode::Chat),
                ..Default::default()
            },
            ..Default::default()
        }));
        self.leave_overlays(cx);
        self.select(id, window, cx);
    }

    fn open_created(
        &mut self,
        path: &str,
        source: Option<&str>,
        data: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let Some(id) = data["conversation_id"].as_str() else {
            anyhow::bail!("Missing conversation ID")
        };
        ensure!(
            !id.is_empty() && Some(id) != source && data["project_path"] == path,
            "Unexpected conversation"
        );
        // A POST may beat its summary. Never recreate a chat already removed
        // in a newer live update while the response was in flight.
        if let Some(chat) = self.chats.get(id) {
            ensure!(
                chat.project_path == path
                    && data["conversation_handle"]
                        .as_str()
                        .is_none_or(|h| h == chat.handle),
                "Unexpected conversation"
            );
        } else {
            ensure!(
                data["revision"]
                    .as_u64()
                    .is_some_and(|r| r > self.summary_revision),
                "This chat is no longer available."
            );
            self.chats.insert(
                id.to_owned(),
                Chat {
                    title: "New chat".into(),
                    project_path: path.to_owned(),
                    handle: data["conversation_handle"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    ..Default::default()
                },
            );
        }
        self.select(id.to_owned(), window, cx);
        Ok(())
    }

    fn can_interrupt(&self) -> bool {
        let Some((id, chat)) = self.selected() else {
            return false;
        };
        chat.running
            && self.drafts.get(id).is_none_or(|d| d.turn_action.is_none())
            && !self.disconnected
            && self.overview.summaries
            && !self.awaiting_live_sync
            && self.history_ready()
            && self.history.generation.as_deref() == self.summary_generation.as_deref()
            && self.history.live_revision == chat.revision
    }

    fn interrupt(&mut self, cx: &mut Context<Self>) {
        if !self.can_interrupt() {
            return;
        }
        let (id, chat) = self.selected().unwrap();
        let request = self.api.interrupt(id, &chat.project_path);
        let id = id.to_owned();
        let draft = self.drafts.entry(id.clone()).or_default();
        draft.turn_error = None;
        draft.turn_action = Some(cx.spawn(async move |this, cx| {
            let result = api::json(request).await;
            let _ = this.update(cx, |v, cx| {
                if let Some(draft) = v.drafts.get_mut(&id) {
                    draft.turn_action = None;
                    draft.turn_error = match result {
                        Ok(ack) if ack["interrupted"] == true => None,
                        Ok(ack) if ack["interrupted"] == false => {
                            Some("No running turn was interrupted.".into())
                        }
                        _ => Some("Stop unconfirmed. Check this chat before trying again.".into()),
                    };
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }
}

fn sync_active_questions(
    active: Option<&str>,
    drafts: &mut HashMap<String, Draft>,
    inbox_question: &mut Option<attention::AttentionItem>,
    error: &mut Option<String>,
    segments: &[&Value],
) {
    if let Some(draft) = active.and_then(|id| drafts.get_mut(id))
        && !draft.sync_questions(segments, inbox_question.take().as_ref())
    {
        *error = Some(
            "Could not match that Inbox question. Review the current chat before answering.".into(),
        );
    }
}

fn narrow_window(window: &Window) -> bool {
    window.viewport_size().width < px(1024.)
}

impl Render for Spark {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(target_family = "wasm")]
        if self.api.remote.is_none() {
            browser::begin();
        }
        let colors = ui::colors(cx);
        #[cfg(target_family = "wasm")]
        if self.mounted_workspace().is_none() {
            let chat = self.chat_visible() && !self.sidebar.open;
            if !(chat && self.history.loaded() || self.reading_transcript()) {
                browser::announce(None);
            }
            // Orca reads the name when focus first goes through the picker.
            let opening = chat
                && self.active.is_some()
                && !self.history.loaded()
                && self.picker_focus.is_focused(window);
            browser::editor(
                opening.then(|| self.message_label()).as_deref(),
                window.has_focused_input(cx),
                window.has_active_dialog(cx),
            );
        }
        let frame = div()
            .size_full()
            .flex()
            .on_action(cx.listener(|v, _: &settings::OpenSettings, w, cx| {
                if !v.suspended && !w.has_active_dialog(cx) && !keys::composing(w, cx) {
                    v.open_settings(w, cx);
                }
            }))
            .capture_action(keys::escape_composition)
            // Handle Escape across the entire workspace, including the sidebar
            // and the link lookup. A nested workspace gets the first chance.
            .on_key_down(cx.listener(Self::handle_panel_escape))
            // Focus can move while Enter or Space is held. Only the
            // original press may arm a click or reach the composer.
            .capture_key_down(cx.listener(|view, e: &gpui::KeyDownEvent, w, cx| {
                let key = match e.keystroke.key.as_str() {
                    "enter" => "enter",
                    "space" => "space",
                    // Keep a held shortcut blocked even if the paired view
                    // is suspended before key-up. Ordinary typing still repeats.
                    #[cfg(all(not(target_family = "wasm"), feature = "dictation"))]
                    "m" if dictation::shortcut(e.keystroke.modifiers) => {
                        return view.keys.block("m", true, cx);
                    }
                    _ => return,
                };
                if (key == "enter" && view.dictating())
                    || w.context_stack().iter().any(|k| {
                        k.contains("Dictation")
                            || k.contains("Transcript")
                            || k.contains("ModelPicker")
                            || k.contains("QuestionPanel")
                    })
                {
                    view.keys.hold(key, cx);
                }
            }))
            .capture_key_up(cx.listener(|view, e: &gpui::KeyUpEvent, _, _| {
                view.keys.release(&e.keystroke.key);
            }))
            .text_color(colors.fg)
            .bg(colors.workspace);
        let shell = frame.flex_col();
        let frame = div().flex().flex_1().min_h_0().w_full();
        if let Some(reader) = self.machine_reader(cx) {
            return shell.child(frame.child(reader));
        }
        if self.switcher.open || self.sidebar.open {
            self.clear_popovers();
            self.close_chat_picker(cx);
            self.choosing_project = false;
            if self.slash.open {
                self.slash.reset(false);
            }
        }
        let visible = self.foreground_panel();
        if !visible.is_chat() {
            self.choosing_project = false;
            self.close_chat_picker(cx);
        }
        if !self.chat_rendered() {
            self.clear_previews(cx);
        } else if !visible.is_chat() {
            self.clear_sent(cx);
        }
        if self.choosing_project
            && (!self.can_switch_project()
                || self.chat_picker_open()
                || self.sidebar.open
                || self.slash.open)
        {
            self.choosing_project = false;
        }
        if self.slash.open && !self.slash_enabled(cx) {
            self.slash.reset(false);
        }
        let narrow = narrow_window(window);
        if !narrow {
            self.sidebar.open = false;
        }
        if !self.sidebar.open
            && window.is_visible()
            && (cfg!(target_family = "wasm") || window.is_window_active())
        {
            self.mark_visible();
        }
        let modal = matches!(visible, Panel::Browse | Panel::Manage);
        let shell = shell
            .when(!modal, |s| {
                s.capture_key_down(cx.listener(Self::sidebar_shortcut))
            })
            .child(self.workspace_bar(window, cx));
        if narrow {
            self.transcript.update(cx, |t, _| t.sidebar_width = px(0.));
            if self.sidebar.open {
                return shell.child(frame.track_focus(&self.picker_focus).child(self.sidebar(
                    window,
                    px(0.),
                    cx,
                )));
            }
        }
        let short = window.viewport_size().height < px(590.);
        let compact = short
            && self
                .active
                .as_ref()
                .and_then(|id| self.drafts.get(id))
                .is_some_and(|d| d.attachments.visible());
        if self.compact_caption != compact {
            self.compact_caption = compact;
            self.composer.update(cx, |s, cx| {
                s.set_auto_grow(2, if compact { 3 } else { 7 }, cx)
            });
        }

        let page = self.rendered_panel();
        let frame = frame.when(!narrow, |frame| self.desktop_sidebar(frame, window, cx));
        let mut panel = div().flex().flex_col().flex_1().min_w_0().min_h_0();
        #[cfg(all(not(target_family = "wasm"), feature = "desktop"))]
        if let Some(banner) = self.update_banner(cx) {
            panel = panel.child(banner);
        }
        if page.is_chat()
            && let Some((id, chat)) = self.selected()
        {
            panel = panel.child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .flex_wrap()
                    .gap_x_2()
                    .gap_y_1()
                    .min_h_16()
                    .py_2()
                    .px_6()
                    .border_b_1()
                    .bg(colors.workspace)
                    .text_color(colors.fg)
                    .border_color(colors.divider)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(170.))
                            .child(
                                div()
                                    .whitespace_normal()
                                    .line_clamp(2)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(if chat.registration.is_some() {
                                        "New chat".into()
                                    } else {
                                        chat.title.clone()
                                    }),
                            )
                            .child(self.chat_metadata(chat, cx)),
                    )
                    .when_some(
                        self.api.linked_label.as_ref().filter(|_| !narrow),
                        |row, name| {
                            row.child(
                                div()
                                    .text_xs()
                                    .truncate()
                                    .max_w(px(170.))
                                    .text_color(workspace_bar::teal(cx))
                                    .child(format!("{name} · linked")),
                            )
                        },
                    )
                    .when(chat.running, |row| {
                        row.child(div().text_sm().text_color(colors.accent).child("Working…"))
                    })
                    .when(chat.local(), |row| {
                        row.child(self.instructions_button(id, chat, cx))
                    })
                    .when(chat.registration.is_none(), |row| {
                        row.child(self.graph_button(true, cx))
                    })
                    // Keep Stop reachable when a question replaces the entire composer.
                    .when(
                        chat.running
                            && self
                                .composer_draft()
                                .is_none_or(|(_, d)| d.questions.is_pending()),
                        |row| row.child(self.stop_button(id, chat, cx)),
                    ),
            );
        }
        if self.visible_panel() == Panel::Instructions {
            panel = panel.child(self.instructions_panel(window, cx));
        }
        let chat_error = self
            .active
            .as_ref()
            .filter(|_| self.chat_visible())
            .and_then(|id| self.drafts.get(id))
            .and_then(|draft| match (&draft.turn_error, &draft.error) {
                (Some(turn), Some(send)) => Some(format!("{turn}\n{send}")),
                (turn, send) => turn.as_ref().or(send.as_ref()).cloned(),
            });
        if let Some(error) = chat_error.or_else(|| self.error.clone()).or_else(|| {
            self.project_error
                .as_ref()
                .filter(|_| visible != Panel::Overview)
                .cloned()
        }) {
            let error = gpui::SharedString::from(error);
            panel = panel.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .bg(colors.workspace)
                    .px_6()
                    .py_2()
                    .text_sm()
                    .child(
                        ui::status("error-message", error)
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_color(colors.error),
                    )
                    .child(Self::reload_button(window, cx)),
            );
        }
        match page {
            Panel::Browse | Panel::Manage | Panel::Inbox | Panel::Usage | Panel::Instructions => {
                unreachable!()
            }
            Panel::Board => panel = panel.child(self.board_panel(window, cx)),
            Panel::Machines => panel = panel.child(self.machines_panel(window, cx)),
            Panel::Auth => {
                panel = panel
                    .bg(colors.workspace)
                    .text_color(colors.fg)
                    .child(self.connect_panel(window, cx));
            }
            // Both picker layouts are attached below, after the chat (if visible).
            Panel::ModelPicker => {}
            Panel::Graph => {
                self.initial_focus();
                self.check_controls();
                panel = panel.child(self.graph_panel(cx));
            }
            Panel::Triggers => panel = panel.child(self.triggers_panel(cx)),
            Panel::Settings => panel = panel.child(self.settings_panel(cx)),
            Panel::Harnesses => panel = panel.child(self.harnesses_panel(cx)),
            Panel::ServerSettings(section) => {
                panel = panel.child(self.server_panel(section, window, cx))
            }
            Panel::Overview => panel = panel.child(self.overview_panel(window, cx)),
            Panel::Chat => {
                panel =
                    panel.capture_key_down(cx.listener(|view, e: &gpui::KeyDownEvent, w, cx| {
                        let mods = e.keystroke.modifiers;
                        let key = e.keystroke.key.as_str();
                        if key == "f"
                            && (mods.control || mods.platform)
                            && !mods.shift
                            && !mods.alt
                            && !e.is_held
                            && view.chat_visible()
                            && view.active.is_some()
                            && view.composer_draft().is_none_or(|(_, d)| d.blank.is_none())
                            && !view.switcher.open
                            && !view.slash.open
                            && !view.choosing_project
                            && view.picker.is_none()
                            && !w.has_active_dialog(cx)
                            && !keys::composing(w, cx)
                            && view.transcript.update(cx, |t, cx| t.shortcut(key, w, cx))
                        {
                            w.prevent_default();
                            cx.stop_propagation();
                            return;
                        }
                        if view.chat_visible()
                            && key == "/"
                            && (mods.control || mods.platform)
                            && !mods.shift
                            && !mods.alt
                            && !e.is_held
                            && !w.has_active_dialog(cx)
                            && !keys::composing(w, cx)
                            && !view.models_locked(PickerScope::Chat)
                        {
                            view.open_models(PickerScope::Chat, w, cx);
                            w.prevent_default();
                            cx.stop_propagation();
                        }
                    }));
                let transcript = gpui_base::cached_unless_a11y(
                    self.transcript.clone().into(),
                    gpui::StyleRefinement::default()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .min_w_0(),
                    window,
                );
                let questions = self.question_panel(window, cx);
                if questions.is_some() || self.composer_draft().is_none() {
                    self.close_chat_picker(cx);
                }
                // Only one element may track the fallback focus handle.
                if questions.is_none() && self.picker.is_none() && !self.choosing_project {
                    panel = panel.child(div().track_focus(&self.picker_focus));
                }
                if let Some(questions) = questions {
                    panel = panel.child(transcript).child(questions);
                } else if let Some((id, draft)) = self.composer_draft() {
                    let epoch = self.slash.epoch;
                    let completing = self.completion(cx).is_some();
                    let (action, hint) = if self.dictating() {
                        ("Send", "Finish dictation before sending")
                    } else if draft.send.is_some() {
                        ("Sending…", "Waiting for confirmation")
                    } else if completing {
                        ("Insert", "Enter to insert")
                    } else {
                        match slash::parse(&self.composer.read(cx).value()) {
                            Ok(slash::Intent::New) => ("New chat", "Enter to start a draft"),
                            Ok(slash::Intent::Fork) => ("Fork", "Enter to open a copy"),
                            Ok(slash::Intent::Rename(_)) => ("Rename", "Enter to set this title"),
                            Ok(slash::Intent::Local(_)) => ("Open", "Enter to open"),
                            Ok(slash::Intent::Setting(..)) => {
                                ("Save", "Enter to save for this chat")
                            }
                            _ => ("Send", "Enter to send · Shift+Enter for newline"),
                        }
                    };
                    let composer = div()
                        .debug_selector(|| "composer-card".into())
                        .flex()
                        .flex_col()
                        .flex_shrink_0()
                        .p_3()
                        .rounded_xl()
                        .bg(colors.composer)
                        .text_color(colors.fg)
                        .border_1()
                        .border_color(colors.border)
                        .child(self.file_rows(draft, short, cx))
                        .children(
                            self.mode_controls(cx)
                                .filter(|c| !c.quiet)
                                .and_then(|c| c.hint)
                                .map(|hint| ui::colored_note(colors.warning, hint)),
                        );
                    #[cfg(all(not(target_family = "wasm"), feature = "dictation"))]
                    let composer = composer
                        .on_key_down(cx.listener(Self::dictation_key))
                        .children(self.dictation_row(cx));
                    let toolbar = div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .mt_2()
                        .gap_1()
                        .child(self.attach_button(draft, cx))
                        .child(self.slash_button(cx));
                    #[cfg(all(not(target_family = "wasm"), feature = "dictation"))]
                    let toolbar = toolbar.children(self.mic_button(cx));
                    let composer = composer
                        .child(
                            div()
                                .key_context(if self.slash.open {
                                    "Composer Suggestions"
                                } else {
                                    "Composer"
                                })
                                .capture_key_down(cx.listener(Self::composer_key))
                                .child(
                                    Textarea::new(&self.composer)
                                        .aria_label(self.message_label())
                                        .appearance(false)
                                        .bordered(false)
                                        .readonly(draft.send.is_some() || self.deleting_chat(id)),
                                ),
                        )
                        .child(
                            toolbar
                                .child(self.mode_button(cx))
                                .child(self.model_button(PickerScope::Chat, cx))
                                .children(self.effort_button(cx))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted)
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_center()
                                        .child(if window.viewport_size().width < px(780.) {
                                            ""
                                        } else {
                                            hint
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .gap_1()
                                        .items_center()
                                        .flex_shrink_0()
                                        .ml_auto()
                                        .when_some(
                                            self.selected().filter(|(_, chat)| {
                                                chat.running && !draft.questions.is_pending()
                                            }),
                                            |row, (id, chat)| {
                                                row.child(self.stop_button(id, chat, cx))
                                            },
                                        )
                                        .child(ui::chat_button(
                                            Button::new("send").primary().label(action).on_click(
                                                cx.listener(
                                                    move |this, e: &gpui::ClickEvent, w, cx| {
                                                        if e.click_count() == 1
                                                            && epoch == this.slash.epoch
                                                        {
                                                            this.send(w, cx)
                                                        }
                                                    },
                                                ),
                                            ),
                                            action,
                                            !completing && !self.can_send(cx),
                                        )),
                                ),
                        );
                    if let Some(blank) = &draft.blank {
                        let name = format!("{} · {}", blank.title, blank.project_path);
                        panel = panel.child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .id("blank-chat")
                                .overflow_y_scroll()
                                .px_6()
                                .py_2()
                                .child(ui::colored_note(colors.accent, name))
                                .child(ui::colored_note(
                                    colors.muted,
                                    if blank.registration.as_deref() == Some("") {
                                        "Draft uploads removed. Copy your text into a new draft."
                                    } else {
                                        "Saved on your first message or chat settings change."
                                    },
                                )),
                        );
                    } else {
                        panel = panel.child(transcript);
                    }
                    let mut area = div()
                        .track_focus(&self.composer_focus)
                        .on_any_mouse_down(|_, w, _| w.prevent_default())
                        .relative()
                        .flex()
                        .flex_col()
                        .w_full()
                        .max_w(px(840.))
                        .mx_auto()
                        .px_4()
                        .pb_2()
                        .min_h_0()
                        .child(self.file_target(composer, draft, cx))
                        .when_some(self.context_meter(), |area, text| {
                            area.child(
                                ui::status("composer-context", text)
                                    .mt_1()
                                    .text_xs()
                                    .text_right()
                                    .text_color(colors.muted),
                            )
                        });
                    if self.slash.open {
                        area = area
                            .on_mouse_down_out(cx.listener(|v, e: &gpui::MouseDownEvent, _, cx| {
                                // The menu extends outside the composer hitbox.
                                if !v.slash.scroll.bounds().contains(&e.position) {
                                    v.slash.reset(false);
                                    cx.notify();
                                }
                            }))
                            .child(self.slash_panel(cx));
                    }
                    panel = panel.child(area);
                } else {
                    let status = if self.disconnected {
                        Some("Disconnected")
                    } else {
                        self.active.is_some().then_some("Loading conversation…")
                    };
                    let empty = div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap_4()
                        .text_color(colors.muted)
                        .when_some(status, |el, text| {
                            el.child(ui::status("connection-status", text))
                        });
                    panel = panel.child(empty);
                }
            }
        }
        if self.choosing_project {
            panel = panel.child(self.draft_projects(cx));
        }
        if let Some(picker) = &self.picker {
            panel = panel.child(self.model_panel(picker, window, cx));
        }
        let shell = shell.child(frame.child(panel));

        use gpui_base::FocusTrapElement as _;
        let (label, width, height, content) = match visible {
            Panel::Inbox => ("Inbox", 410., 560., self.inbox_panel(cx)),
            Panel::Usage => ("Usage", 380., 600., self.usage_panel(cx)),
            Panel::Browse => (
                "Add a project",
                580.,
                520.,
                self.browse_panel(self.adding.as_ref().unwrap(), cx),
            ),
            Panel::Manage => ("Manage", 480., 420., self.management_panel(cx)),
            _ => return shell,
        };
        // The background page owns picker_focus, including during live changes.
        if self.picker_focus.is_focused(window) {
            self.floating_focus.focus(window, cx);
        }
        let viewport = window.viewport_size();
        let top = if modal {
            px(0.)
        } else {
            workspace_bar::height(window)
        };
        let inset = px(8.);
        let width = px(width).min(viewport.width - inset * 2.).max(px(0.));
        let height = px(height)
            .min(viewport.height - top - inset * 2.)
            .max(px(0.));
        let right =
            px(if visible == Panel::Usage { 94. } else { 44. }).min(viewport.width - width - inset);
        let backdrop = div()
            .id("dismiss-panel")
            .absolute()
            .inset_0()
            .occlude()
            .when(modal, |el| el.bg(gpui::black().opacity(0.4)))
            .on_click(cx.listener(move |v, _, w, cx| {
                if v.foreground_panel() == visible {
                    if modal {
                        v.leave_overlays(cx);
                    } else {
                        v.clear_popovers();
                    }
                    v.return_from_panel(w, cx);
                }
            }));
        let card = div()
            .id("floating-panel")
            .debug_selector(|| "floating-panel".into())
            .flex()
            .flex_col()
            .w(width)
            .max_h(height)
            .when(visible == Panel::Browse, |c| c.h(height))
            .rounded_xl()
            .overflow_hidden()
            .shadow_lg()
            .border_1()
            .border_color(colors.border)
            .bg(colors.workspace)
            .occlude()
            .role(gpui::Role::Dialog)
            .aria_label(label)
            .when(modal, |el| {
                el.a11y_synthetic_children(|b| b.parent_node().set_modal())
            })
            .child(content)
            .focus_trap("floating-panel", &self.floating_focus);
        shell.child(
            div()
                .absolute()
                .top(top)
                .bottom_0()
                .left_0()
                .right_0()
                .flex()
                .when(modal, |el| el.items_center().justify_center())
                .when(!modal, |el| {
                    el.items_start().justify_end().pt(inset).pr(right)
                })
                .child(backdrop)
                .child(card),
        )
    }
}

#[cfg(test)]
mod nav_tests {
    use super::*;
    use crate::read_state::Status;
    use gpui::Focusable;

    #[gpui::test]
    fn mac_quit_closes_the_window(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_quit_mode(gpui::QuitMode::Explicit);
            mac_menus(cx);
            let menus = cx.get_menus().unwrap();
            assert_eq!(menus[0].name, TITLE);
            assert_eq!(menus[1].name, "Edit");
        });
        cx.add_empty_window().simulate_keystrokes("cmd-q");
        cx.run_until_parked();
        assert!(cx.windows().is_empty());
    }

    fn chat_frame(kind: &str, rev: u64) -> Value {
        json!({
            "type": kind,
            "resource": {"id": "a"},
            "project_path": "/east",
            "payload": {
                "generation": "db",
                "watermark": "300",
                "rows": [{
                    "kind": "conversation",
                    "id": "a",
                    "conversation_id": "a",
                    "revision": rev.to_string(),
                    "deleted": false,
                    "payload": {
                        "title": "Lake",
                        "scope": "workspace",
                        "project_path": "/east",
                        "created_at": "now",
                        "updated_at": "now",
                        "handle": "blue-sky",
                        "preview": "",
                        "running": false,
                        "needs_attention": false,
                        "metadata": {"revision": 1, "settings_revision": 2}
                    }
                }]
            }
        })
    }

    #[gpui::test]
    fn status_scopes_git_to_the_open_chat_and_machine(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let link = serde_json::from_value(json!({
                "environment_id":"west", "label":"Studio", "origin":"https://example.test",
                "created_at":"2026-01-31T09:05:12Z","link_revision":"first"
            }))
            .unwrap();
            let home = Api::offline();
            let remote = home.workspace(&link, "db".into()).unwrap();
            for (api, machine) in [(home, "This machine"), (remote, "Studio (linked)")] {
                let app = cx.new(|cx| Spark::new(api, w, cx));
                app.update(cx, |v, cx| {
                    v.receive(chat_frame("conversations.snapshot", 1), w, cx)
                        .unwrap();
                    v.select("a".into(), w, cx);
                    v.live = None;
                    v.receive(chat_frame("conversation.window", 1), w, cx)
                        .unwrap();
                    v.run_shortcut("/status", w, cx);
                    let line = "Git · trail · abcdef0";
                    let Some(usage::Usage::Status { git, .. }) = &mut v.usage else {
                        panic!()
                    };
                    *git = Some(line.into());
                    let details = &v.status_lines(cx)[1].1;
                    assert!(details[0].starts_with(&format!("{machine} · ")));
                    assert!(details.iter().any(|s| s == line));
                    v.chats.get_mut("a").unwrap().project_path = "/west".into();
                    assert!(!v.status_lines(cx)[1].1.iter().any(|s| s == line));
                    v.chats.get_mut("a").unwrap().project_path = "/east".into();
                    v.summary_generation = Some("replacement".into());
                    assert!(!v.status_lines(cx)[1].1.iter().any(|s| s == line));
                });
            }
        });
    }

    #[gpui::test]
    fn failed_window_keeps_the_previous_transcript_hidden_until_reload(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        let mut slot = None;
        let window = cx.add_window(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, _| {
                v.live = None;
                for id in ["a", "b"] {
                    v.chats.entry(id.into()).or_default().project_path = "/east".into();
                }
            });
            slot = Some(app.clone());
            Root::new(app, w, cx)
        });
        let app = slot.unwrap();
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.simulate_accessibility_activation();

        let status_count = |tree: &str, message: &str| {
            let tree: serde_json::Value = serde_json::from_str(tree).unwrap();
            tree["nodes"]
                .as_object()
                .unwrap()
                .values()
                .filter(|node| {
                    let aria = &node["aria"];
                    aria["role"] == "Status" && aria["label"] == message && aria["value"] == message
                })
                .count()
        };
        for (id, turns, fail) in [("a", 1, false), ("b", 2, true), ("b", 2, false)] {
            cx.update(|w, cx| {
                app.update(cx, |v, cx| {
                    if v.disconnected {
                        v.connect(cx);
                    } else {
                        v.select(id.into(), w, cx);
                    }
                    v.live = None;
                })
            });
            cx.run_until_parked();
            let loading = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
            assert_eq!(status_count(&loading, "Loading conversation…"), 1);
            assert!(!loading.contains("Disconnected"));
            assert!(!loading.contains("Missing turn position"));
            cx.update(|w, cx| {
                app.update(cx, |v, cx| {
                    let mut rows = vec![json!({
                        "kind":"conversation","id":id,"conversation_id":id,"revision":"1",
                        "deleted":false,"payload":{"project_path":"/east"}
                    })];
                    for turn in 1..=turns {
                        let position = (!fail || turn < turns).then(|| turn.to_string());
                        rows.push(json!({
                            "kind":"turn","id":turn.to_string(),"conversation_id":id,"revision":"1",
                            "deleted":false,"position":position,
                            "payload":{"id":turn.to_string(),"role":"user","content":id}
                        }));
                    }
                    let frame = json!({
                        "type":"conversation.window","resource":{"id":id},"project_path":"/east",
                        "payload":{"generation":"db","older_cursor":"older","rows":rows}
                    });
                    let result = v.receive(frame, w, cx);
                    if fail {
                        // Simulate open_live reporting the rejected frame.
                        let error = result.unwrap_err().to_string();
                        assert_eq!(error, "Missing turn position");
                        v.error = Some(error);
                        v.disconnected = true;
                        cx.notify();
                    } else {
                        result.unwrap();
                    }
                })
            });
            cx.run_until_parked();
            let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
            assert_eq!(tree.contains("\"Reload\""), fail);
            assert!(!tree.contains("Loading conversation…"));
            for message in ["Missing turn position", "Disconnected"] {
                assert_eq!(status_count(&tree, message), fail as usize, "{message}");
            }
            assert_eq!(
                tree.matches("\"Copy\"").count(),
                if fail { 0 } else { turns }
            );
            assert_eq!(tree.contains("\"Load earlier\""), !fail);
            if !fail {
                app.update(&mut cx, |v, cx| {
                    v.earlier_error = Some("Page unavailable".into());
                    cx.notify();
                });
                cx.run_until_parked();
                let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
                assert!(
                    tree.contains("Retry loading earlier messages")
                        && tree.contains("Page unavailable")
                );
            }
        }
    }

    #[gpui::test]
    fn peer_navigation_checks_current_chat_identity_and_preserves_drafts(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            let _root = cx.new(|cx| Root::new(app.clone(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.receive(chat_frame("conversations.snapshot", 10), w, cx)
                    .unwrap();
                v.page = BasePage::Chat;
                v.active = Some("b".into());
                v.drafts.entry("b".into()).or_default();
                v.composer
                    .update(cx, |s, cx| s.set_value("Keep this", w, cx));
                v.history.generation = Some("db".into());
                let mut peer = transcript::PeerChat {
                    machine: None,
                    id: "a".into(),
                    path: "/west".into(),
                    handle: Some("blue-sky".into()),
                };
                v.drafts.get_mut("b").unwrap().error = Some("Send failed".into());
                v.open_peer(&peer, w, cx);
                assert_eq!(v.active.as_deref(), Some("b"));
                assert_eq!(v.drafts["b"].error.as_deref(), Some("Send failed"));
                assert_eq!(w.notifications(cx).len(), 1);
                assert!(v.error.is_none());
                peer.path = "/east".into();
                peer.handle = Some("old-handle".into());
                v.open_peer(&peer, w, cx);
                assert_eq!(v.active.as_deref(), Some("b"));

                peer.handle = Some("blue-sky".into());
                let target = actions::Target::Chat(peer.id.clone());
                v.pending_actions
                    .insert(target.clone(), actions::Action::Delete);
                v.open_peer(&peer, w, cx);
                assert_eq!(v.active.as_deref(), Some("b"));
                assert_eq!(w.notifications(cx).len(), 1);
                v.pending_actions.remove(&target);
                v.drafts.entry("a".into()).or_default().text = "Other draft".into();
                v.open_peer(&peer, w, cx);
                assert_eq!(v.active.as_deref(), Some("a"));
                assert_eq!(v.drafts["b"].text, "Keep this");
                assert_eq!(v.composer.read(cx).value(), "Other draft");
                assert!(v.error.is_none());
            });
        });
    }

    #[gpui::test]
    fn remote_peer_never_uses_a_matching_home_chat(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let mut slot = None;
        let window = cx.add_window(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            slot = Some(app.clone());
            Root::new(app, w, cx)
        });
        let app = slot.unwrap();
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.update(|w, cx| {
            app.update(cx, |v, cx| {
                v.live = None;
                v.receive(chat_frame("conversations.snapshot", 10), w, cx)
                    .unwrap();
                v.page = BasePage::Chat;
                v.history.generation = Some("db".into());
                let peer = transcript::PeerChat {
                    machine: Some("west".into()),
                    id: "a".into(),
                    path: "/east".into(),
                    handle: Some("blue-sky".into()),
                };
                v.open_peer(&peer, w, cx);
                assert!(v.suspended && v.machine_reader(cx).is_some());
                assert!(v.active.is_none());
            });
            // Dispatch before the lookup task has a chance to run.
            w.draw(cx).clear(cx);
            assert!(app.read(cx).picker_focus.is_rendered(w));
            assert!(w.dispatch_keystroke(gpui::Keystroke::parse("escape").unwrap(), cx));
            app.update(cx, |v, cx| {
                assert!(!v.suspended && v.machine_reader(cx).is_none());
                assert!(v.active.is_none());
            });
            w.remove_window();
        });
    }

    #[gpui::test]
    fn blank_project_switch_keeps_text_and_uses_a_fresh_destination(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.overview.summaries = true;
                v.summary_generation = Some("db".into());
                for path in ["/east", "/west"] {
                    v.projects.push(Project {
                        project_path: path.into(),
                        created_at: "one".into(),
                        folder_exists: true,
                        ..Default::default()
                    });
                }
                v.new_chat("/east".into(), "one", w, cx);
                v.live = None;
                v.awaiting_live_sync = false;
                v.composer
                    .update(cx, |s, cx| s.set_value("Keep this draft", w, cx));
                let original = v.active.clone().unwrap();
                assert!(v.can_switch_project());
                v.drafts.get_mut(&original).unwrap().saving_model = Some(Task::ready(()));
                assert!(!v.can_switch_project());
                v.drafts.get_mut(&original).unwrap().saving_model = None;
                v.move_blank_draft("/west", "one", w, cx);
                v.live = None;
                let (id, chat) = v.selected().unwrap();
                assert_ne!(id, original);
                assert_eq!(chat.project_path, "/west");
                assert_eq!(v.drafts.len(), 1);
                assert_eq!(v.composer.read(cx).value(), "Keep this draft");
            });
        });
    }

    #[gpui::test]
    fn switching_drafts_resumes_each_edit(cx: &mut gpui::TestAppContext) {
        use gpui::EntityInputHandler;

        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.select("a".into(), w, cx);
                v.composer.update(cx, |s, cx| {
                    s.set_value("🌲 trail", w, cx);
                    s.set_selected_range(4..4, cx);
                });
                v.select("b".into(), w, cx);
                v.composer.update(cx, |s, cx| {
                    s.replace_text_in_range(None, "Map", w, cx);
                });
                v.select("a".into(), w, cx);
                v.composer.update(cx, |s, cx| {
                    s.replace_text_in_range(None, " lake", w, cx);
                    assert_eq!(s.value(), "🌲 lake trail");
                    s.set_selected_range_with_direction(5..9, true, cx);
                });
                v.select("b".into(), w, cx);
                v.composer.update(cx, |s, cx| {
                    s.replace_text_in_range(None, " notes", w, cx);
                    assert_eq!(s.value(), "Map notes");
                });
                v.select("a".into(), w, cx);
                v.composer.update(cx, |s, cx| {
                    assert!(s.is_selection_reversed());
                    s.replace_text_in_range(None, "ridge", w, cx);
                    assert_eq!(s.value(), "🌲 ridge trail");
                    s.replace_and_mark_text_in_range(None, "山", None, w, cx);
                    assert!(s.is_composing());
                });
                // A background completion consumed B's text while A was active.
                v.drafts.get_mut("b").unwrap().text.clear();
                v.select("b".into(), w, cx);
                v.composer.update(cx, |s, cx| {
                    assert!(!s.is_composing());
                    s.replace_text_in_range(None, "New", w, cx);
                    assert_eq!(s.value(), "New");
                });
                v.select("a".into(), w, cx);
                assert!(!v.composer.read(cx).is_composing());
                assert_eq!(v.composer.read(cx).value(), "🌲 ridge山 trail");
                v.live = None;
            });
        });
    }

    #[gpui::test]
    fn chat_load_keeps_keyboard_navigation_and_respects_user_focus(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let mut slot = None;
        let window = cx.add_window(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            slot = Some(app.clone());
            Root::new(app, w, cx)
        });
        let app = slot.unwrap();
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        let select = |cx: &mut gpui::VisualTestContext, id: &str| {
            cx.update(|w, cx| {
                app.update(cx, |v, cx| {
                    let chat = v.chats.entry(id.into()).or_default();
                    chat.project_path = "/east".into();
                    chat.scope = "workspace".into();
                    chat.metadata.revision = 1;
                    chat.metadata.settings_revision = Some(0);
                    chat.metadata.chat_mode = Some(mode::Mode::Chat);
                    v.select(id.into(), w, cx);
                    if id == "b" {
                        // Lay out the empty composer before restoring the long draft.
                        v.history.generation = Some("db".into());
                    }
                    v.live = None;
                });
            });
            cx.run_until_parked();
        };
        let load = |w: &mut Window, cx: &mut App| {
            app.update(cx, |v, cx| {
                v.receive(chat_frame("conversation.window", 1), w, cx)
                    .unwrap();
            });
        };
        let tab = |cx: &mut gpui::VisualTestContext, key| {
            // GPUI web must consume Tab or the browser moves focus off the canvas.
            cx.update(|w, cx| {
                assert!(w.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx));
            });
            cx.run_until_parked();
        };

        select(&mut cx, "a");
        cx.update(load);
        cx.run_until_parked();
        let draft = "line\n".repeat(15) + "draft";
        cx.simulate_input(&draft);

        select(&mut cx, "b");
        select(&mut cx, "a");
        app.update(&mut cx, |v, cx| {
            v.disconnected = true;
            v.error = Some("Load failed".into());
            cx.notify();
        });
        cx.run_until_parked();
        tab(&mut cx, "tab");
        tab(&mut cx, "shift-tab");
        cx.update(|w, cx| {
            let enter = gpui::Keystroke::parse("enter").unwrap();
            w.dispatch_keystroke(enter.clone(), cx);
            w.dispatch_event(
                gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke: enter }),
                cx,
            );
            app.update(cx, |v, _| {
                assert!(v.error.is_none() && !v.disconnected);
                assert!(v.live.take().is_some());
            });
            // The retry can succeed before the loading frame draws.
            load(w, cx);
        });
        cx.run_until_parked();
        cx.update(|w, cx| {
            let composer = app.read(cx).composer.read(cx);
            assert!(composer.focus_handle(cx).is_focused(w));
            assert_eq!(composer.cursor(), draft.len());
            assert!(composer.visible_row_range().unwrap().contains(&15));
        });

        // A reset can unmount a focused mode row while a cached chat catches up.
        cx.update(|w, cx| {
            app.update(cx, |v, cx| {
                v.summary_generation = Some("db".into());
                v.history_syncing = true;
                v.mode_focus.focus(w, cx);
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.update(|w, cx| {
            app.update(cx, |v, cx| {
                assert!(v.mode_focus.is_rendered(w));
                v.receive(chat_frame("conversation.reset", 1), w, cx)
                    .unwrap();
                v.live = None;
            });
        });
        cx.run_until_parked();
        tab(&mut cx, "shift-tab");
        let chosen = cx.update(|w, cx| w.focused(cx).unwrap());
        cx.update(load);
        cx.run_until_parked();
        cx.update(|w, cx| {
            assert!(chosen.is_focused(w));
            assert!(!app.read(cx).composer.focus_handle(cx).is_focused(w));
            assert_eq!(app.read(cx).composer.read(cx).value().as_ref(), draft);
        });
    }

    #[gpui::test]
    fn external_chat_deletion_preserves_the_covering_panel(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            for (panel, managed) in [
                (Panel::Settings, None),
                (Panel::Harnesses, None),
                (Panel::Machines, None),
                (Panel::Inbox, None),
                (Panel::Usage, None),
                (Panel::Instructions, None),
                (Panel::Browse, None),
                (Panel::Manage, Some("b")),
                (Panel::Manage, Some("a")),
            ] {
                let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
                app.update(cx, |v, cx| {
                    v.receive(chat_frame("conversations.snapshot", 1), w, cx)
                        .unwrap();
                    v.chats.entry("b".into()).or_default().project_path = "/east".into();
                    v.select("a".into(), w, cx);
                    v.live = None;
                    v.awaiting_live_sync = false;
                    v.project_list = None;
                    v.receive(chat_frame("conversation.window", 1), w, cx)
                        .unwrap();
                    match panel {
                        Panel::Settings => v.open_settings(w, cx),
                        Panel::Harnesses => {
                            v.open_settings(w, cx);
                            v.open_harnesses(w, cx);
                        }
                        Panel::Machines => v.open_machines(w, cx),
                        Panel::Inbox => v.open_inbox(w, cx),
                        Panel::Usage => v.run_shortcut("/status", w, cx),
                        Panel::Instructions => v.open_instructions(w, cx),
                        Panel::Browse => v.add_project(w, cx),
                        Panel::Manage => {
                            v.manage(actions::Target::Chat(managed.unwrap().into()), w, cx)
                        }
                        _ => unreachable!(),
                    }
                    assert_eq!(v.foreground_panel(), panel);
                    assert_eq!(v.page, BasePage::Chat);
                    for kind in ["conversation.changes", "conversations.changes"] {
                        let mut frame = chat_frame(kind, 2);
                        frame["payload"]["rows"][0]["deleted"] = json!(true);
                        v.receive(frame, w, cx).unwrap();
                    }
                    if managed == Some("a") {
                        assert!(v.chat_visible());
                        assert_eq!(v.active.as_deref(), Some("b"));
                        return;
                    }
                    assert!(v.active.is_none());
                    assert_eq!(v.page, BasePage::Overview);
                    assert!(!v.composer.focus_handle(cx).is_focused(w));

                    if panel == Panel::Instructions {
                        assert!(v.overview_visible());
                        return;
                    }
                    assert_eq!(v.foreground_panel(), panel);
                    let escape = gpui::KeyDownEvent {
                        keystroke: gpui::Keystroke::parse("escape").unwrap(),
                        is_held: false,
                        prefer_character_input: false,
                    };
                    v.handle_panel_escape(&escape, w, cx);
                    if panel == Panel::Harnesses {
                        assert_eq!(v.visible_panel(), Panel::Settings);
                        v.handle_panel_escape(&escape, w, cx);
                    }
                    assert!(v.overview_visible() && v.picker_focus.is_focused(w));
                });
            }
        });
    }

    #[gpui::test]
    fn settings_shortcut_preserves_draft_and_returns_to_the_invoking_page(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{EntityInputHandler, OperatingSystem, PlatformInfo, PlatformTarget};

        cx.update(gpui_component::init);
        for (os, shortcut) in [
            (OperatingSystem::Linux, "ctrl-,"),
            (OperatingSystem::Mac, "cmd-,"),
        ] {
            cx.set_platform_info(PlatformInfo {
                os,
                target: PlatformTarget::Native,
            });
            cx.update(settings::bind_keys);
            let mut slot = None;
            let window = cx.add_window(|w, cx| {
                let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
                app.update(cx, |v, cx| {
                    v.receive(chat_frame("conversations.snapshot", 1), w, cx)
                        .unwrap();
                    v.select("a".into(), w, cx);
                    v.live = None;
                    v.awaiting_live_sync = false;
                    v.receive(chat_frame("conversation.window", 1), w, cx)
                        .unwrap();
                    v.return_from_panel(w, cx);
                });
                slot = Some(app.clone());
                Root::new(app, w, cx)
            });
            let app = slot.unwrap();
            let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
            cx.simulate_accessibility_activation();
            cx.run_until_parked();
            cx.simulate_input("Unsent");
            let panel = |cx: &gpui::VisualTestContext| app.read_with(cx, |v, _| v.visible_panel());
            cx.update(|w, cx| {
                app.read(cx).composer.clone().update(cx, |s, cx| {
                    s.replace_and_mark_text_in_range(None, "山", None, w, cx)
                });
            });
            cx.simulate_keystrokes(shortcut);
            assert_eq!(panel(&cx), Panel::Chat);
            cx.update(|w, cx| {
                app.read(cx)
                    .composer
                    .clone()
                    .update(cx, |s, cx| s.unmark_text(w, cx));
                w.open_dialog(cx, |dialog, _, _| dialog);
            });
            cx.simulate_keystrokes(shortcut);
            assert_eq!(panel(&cx), Panel::Chat);
            cx.update(|w, cx| w.close_dialog(cx));
            cx.run_until_parked();
            cx.simulate_keystrokes(shortcut);
            assert_eq!(panel(&cx), Panel::Settings);
            let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
            for name in [
                "Models & accounts",
                "Provider sign-in",
                "Appearance, Dark",
                "Runtime paths",
                "Machines",
            ] {
                assert!(tree.contains(name), "{name}");
            }
            cx.simulate_keystrokes("escape");
            assert_eq!(panel(&cx), Panel::Chat);
            cx.update(|w, cx| {
                app.update(cx, |v, cx| {
                    assert_eq!(v.active.as_deref(), Some("a"));
                    assert_eq!(v.composer.read(cx).value(), "Unsent山");
                    assert!(v.composer.focus_handle(cx).is_focused(w));
                    v.open_machines(w, cx);
                    assert!(v.panel_is(Panel::Machines));
                    v.back_from_machines(w, cx);
                    assert!(v.chat_visible());
                    v.open_overview(w, cx);
                    v.open_settings(w, cx);
                    v.close_settings(w, cx);
                    assert!(v.overview_visible());
                    v.open_triggers(None, w, cx);
                    v.open_settings(w, cx);
                    v.open_machines(w, cx);
                    v.back_from_machines(w, cx);
                    assert!(v.panel_is(Panel::Settings));
                    v.close_settings(w, cx);
                    assert!(v.panel_is(Panel::Triggers));
                })
            });
            cx.update(|w, _| w.remove_window());
        }
    }

    pub(super) fn composer_window(
        cx: &mut gpui::TestAppContext,
    ) -> (Entity<Spark>, gpui::VisualTestContext) {
        cx.update(init_components);
        let mut slot = None;
        let window = cx.open_window(size(px(650.), px(420.)), |w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.receive(chat_frame("conversations.snapshot", 1), w, cx).unwrap();
                v.select("a".into(), w, cx);
                v.live = None;
                v.awaiting_live_sync = false;
                let mut frame = chat_frame("conversation.window", 1);
                frame["payload"]["rows"].as_array_mut().unwrap().push(json!({
                    "kind":"turn","id":"1","conversation_id":"a","revision":"1",
                    "position":"1","deleted":false,"payload":{"id":"1","role":"user","content":"Hello"}
                }));
                v.receive(frame, w, cx).unwrap();
                v.chat_settings_task = None;
                v.settings_task = None;
                v.chat_model = Some(serde_json::from_value(json!({
                    "revision":"2","source":"conversation"
                })).unwrap());
                v.workspace_model = v.chat_model.clone();
                v.return_from_panel(w, cx);
            });
            slot = Some(app.clone());
            Root::new(app, w, cx)
        });
        let app = slot.unwrap();
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        (app, cx)
    }

    #[cfg(feature = "desktop")]
    #[gpui::test]
    fn inbox_keeps_the_expanded_sent_image_and_its_single_fetch(cx: &mut gpui::TestAppContext) {
        use std::io::Cursor;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, Instant};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        // The native preview decoder wakes GPUI from Tokio's blocking pool.
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let _guard = runtime.enter();
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("runtime")).unwrap();
        std::fs::write(home.path().join("runtime/owner.token"), "test").unwrap();
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(240, 200)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();

        let (app, mut cx) = composer_window(cx);
        cx.simulate_resize(size(px(1080.), px(850.)));
        let inbox = |cx: &mut gpui::VisualTestContext| {
            app.update_in(cx, |v, w, cx| {
                v.open_inbox(w, cx);
                v.inbox.read = None;
            });
            cx.run_until_parked();
        };
        inbox(&mut cx);
        app.update_in(&mut cx, |v, w, cx| {
            v.api = Api::local(home.path(), addr).unwrap();
            let mut frame = chat_frame("conversation.changes", 2);
            frame["payload"]["watermark"] = json!("301");
            frame["payload"]["rows"] = json!([{
                "kind":"turn","id":"1","conversation_id":"a","revision":"2","position":"1",
                "deleted":false,"payload":{"id":"1","role":"user","content":"Hello",
                "attachments":[{"id":"map","filename":"map.png","media_type":"image/png","size_bytes":png.len()}]}
            }]);
            v.receive(frame, w, cx).unwrap();
        });
        // The first paint and the HTTP completion both happen underneath Inbox.
        let deadline = Instant::now() + Duration::from_secs(5);
        let reads = std::sync::Arc::new(AtomicUsize::new(0));
        let count = reads.clone();
        let server = runtime.spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = String::new();
                BufReader::new(&mut stream).read_line(&mut request).await.unwrap();
                assert!(request.contains("/attachments/map"));
                count.fetch_add(1, Ordering::Relaxed);
                let headers = format!("HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", png.len());
                stream.write_all(headers.as_bytes()).await.unwrap();
                stream.write_all(&png).await.unwrap();
            }
        });
        while cx.debug_bounds("resize-sent-image").is_none() {
            cx.run_until_parked();
            assert!(
                Instant::now() < deadline,
                "preview missing after {reads:?} requests"
            );
            std::thread::yield_now();
        }
        assert!(app.read_with(&cx, |v, _| v.inbox.open));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        let button = cx.debug_bounds("resize-sent-image").unwrap();
        cx.simulate_click(button.center(), gpui::Modifiers::none());
        let expanded = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            assert!(cx.update(|w, _| w.debug_a11y_tree_json().unwrap().contains("Shrink map.png")));
        };
        expanded(&mut cx);
        inbox(&mut cx);
        expanded(&mut cx);
        cx.simulate_keystrokes("escape");
        expanded(&mut cx);
        assert!(!server.is_finished());
        assert_eq!(reads.load(Ordering::Relaxed), 1);
    }

    #[gpui::test]
    fn floating_tools_keep_the_chat_mounted_and_contain_focus(cx: &mut gpui::TestAppContext) {
        let (app, mut cx) = composer_window(cx);
        cx.simulate_input("Unsent");
        cx.simulate_resize(size(px(360.), px(740.)));
        cx.run_until_parked();
        let click = |cx: &mut gpui::VisualTestContext, id| {
            let center = cx.debug_bounds(id).unwrap().center();
            cx.simulate_click(center, gpui::Modifiers::none());
            cx.run_until_parked();
        };
        let check = |cx: &mut gpui::VisualTestContext, panel| {
            cx.simulate_keystrokes("ctrl-f ctrl-/");
            let bounds = cx.debug_bounds("floating-panel").unwrap();
            assert!(
                bounds.left() >= px(0.)
                    && bounds.right() <= px(360.)
                    && bounds.bottom() <= px(740.)
                    && bounds.size.height > px(50.),
                "{bounds:?}"
            );
            if matches!(panel, Panel::Manage | Panel::Browse) {
                assert_eq!(bounds.center().x, px(180.));
                assert!((bounds.center().y - px(370.)).abs() <= px(0.5));
            } else {
                assert!(bounds.top() >= px(80.));
            }
            cx.update(|w, cx| {
                let v = app.read(cx);
                assert!(v.panel_is(panel) && !v.chat_picker_open());
                assert!(v.floating_focus.contains_focused(w, cx));
                let tree = w.debug_a11y_tree_json().unwrap();
                assert!(tree.contains("Message Spark") && tree.contains("Hello"));
                assert!(!tree.contains("Close find"));
            });
        };
        click(&mut cx, "choose-model");
        click(&mut cx, "inbox");
        check(&mut cx, Panel::Inbox);
        click(&mut cx, "usage");
        check(&mut cx, Panel::Usage);
        click(&mut cx, "usage");
        assert!(cx.debug_bounds("floating-panel").is_none());
        for command in ["/usage", "/context", "/status", "/skills"] {
            app.update_in(&mut cx, |v, w, cx| v.run_shortcut(command, w, cx));
            cx.run_until_parked();
            check(&mut cx, Panel::Usage);
            cx.simulate_keystrokes("escape");
        }
        app.update_in(&mut cx, |v, w, cx| {
            v.manage(actions::Target::Chat("a".into()), w, cx)
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("shift-tab tab tab");
        check(&mut cx, Panel::Manage);
        cx.simulate_click(gpui::point(px(20.), px(110.)), Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("floating-panel").is_none());
        app.update_in(&mut cx, |v, w, cx| {
            v.project_list = None;
            v.project_error = None;
            v.add_project(w, cx);
        });
        cx.run_until_parked();
        check(&mut cx, Panel::Browse);
        app.update(&mut cx, |v, cx| {
            v.adding.as_mut().unwrap().directory = Some(
                serde_json::from_value(json!({
                    "current_path":"/home/alex/maps","roots":[],"entries":[]
                }))
                .unwrap(),
            );
            cx.notify();
        });
        cx.run_until_parked();
        let home = cx.debug_bounds("browse-crumb:1").unwrap().center();
        cx.simulate_mouse_down(home, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        cx.update(|w, cx| assert!(app.read(cx).path.focus_handle(cx).is_focused(w)));
        cx.simulate_mouse_up(home, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        app.read_with(&cx, |v, cx| assert_eq!(v.path.read(cx).value(), "/home"));
        cx.simulate_keystrokes("escape");
        cx.update(|w, cx| assert!(app.read(cx).composer.focus_handle(cx).is_focused(w)));
        app.update_in(&mut cx, |v, w, cx| {
            v.open_graph(None, w, cx);
            v.open_inbox(w, cx);
            v.receive(json!({"type":"peers.changed","payload":{}}), w, cx)
                .unwrap();
            assert_eq!(v.visible_panel(), Panel::Graph);
            assert!(v.panel_is(Panel::Inbox) && !v.peers_dirty);
        });
        cx.simulate_keystrokes("escape escape");
        click(&mut cx, "settings");
        click(&mut cx, "inbox");
        click(&mut cx, "inbox");
        app.read_with(&cx, |v, _| assert!(v.panel_is(Panel::Settings)));
    }

    #[gpui::test]
    fn escape_closes_find_before_instructions_and_the_agent_tab(cx: &mut gpui::TestAppContext) {
        let (app, mut cx) = composer_window(cx);
        cx.simulate_resize(size(px(960.), px(740.)));
        let transcript = app.read_with(&cx, |v, _| v.transcript.clone());
        transcript.update(&mut cx, |t, cx| {
            t.set(
                &[&json!({"id":"a","role":"assistant"})],
                &[
                    &json!({"id":"survey","turn_id":"a","kind":"tool_call",
                        "tool_call":{"id":"c","kind":"subagent","title":"Survey"}}),
                    &json!({"id":"east","turn_id":"a","kind":"assistant_message",
                        "parent_call_id":"c","content":"East path"}),
                ],
                &Default::default(),
                true,
                cx,
            )
        });
        cx.run_until_parked();
        let tree =
            |cx: &mut gpui::VisualTestContext| cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        for id in ["agent-survey", "instructions"] {
            let center = cx.debug_bounds(id).unwrap().center();
            cx.simulate_click(center, Default::default());
            cx.run_until_parked();
        }
        cx.simulate_keystrokes("ctrl-f");
        assert!(tree(&mut cx).contains("Close find"));
        cx.simulate_keystrokes("escape");
        assert!(!tree(&mut cx).contains("Close find"));
        cx.update(|w, cx| {
            let v = app.read(cx);
            assert!(v.panel_is(Panel::Instructions));
            assert!(
                v.instructions_editor()
                    .unwrap()
                    .1
                    .input
                    .focus_handle(cx)
                    .is_focused(w)
            );
        });
        cx.simulate_keystrokes("escape");
        app.read_with(&cx, |v, _| assert!(v.panel_is(Panel::Chat)));
        assert!(tree(&mut cx).contains("East path"));
        cx.simulate_keystrokes("escape");
        assert!(!tree(&mut cx).contains("East path"));
    }

    #[gpui::test]
    fn instructions_drawer_preserves_edits_and_returns_to_the_draft(cx: &mut gpui::TestAppContext) {
        let (app, mut cx) = composer_window(cx);
        cx.simulate_resize(size(px(360.), px(740.)));
        cx.simulate_input("Chat draft");
        let toggle = |cx: &mut gpui::VisualTestContext| {
            let center = cx.debug_bounds("instructions").unwrap().center();
            cx.simulate_click(center, Default::default());
            cx.run_until_parked();
        };
        toggle(&mut cx);
        let drawer = cx.debug_bounds("instructions-drawer").unwrap();
        assert!(
            drawer.top() > px(80.)
                && drawer.bottom() < cx.debug_bounds("composer-card").unwrap().top()
        );
        assert!(cx.update(|w, _| w.debug_a11y_tree_json().unwrap().contains("Hello")));
        app.read_with(&cx, |v, _| assert!(v.chat_visible()));
        cx.simulate_input("Use metric");
        cx.simulate_keystrokes("escape");
        cx.update(|w, cx| {
            let v = app.read(cx);
            assert!(v.chat_visible() && v.composer.focus_handle(cx).is_focused(w));
            assert_eq!(v.composer.read(cx).value(), "Chat draft");
        });
        toggle(&mut cx);
        cx.simulate_keystrokes("ctrl-enter");
        app.read_with(&cx, |v, cx| {
            assert_eq!(
                v.instructions_editor().unwrap().1.input.read(cx).value(),
                "Use metric"
            );
            // Offline verification fails before PUT, so the draft must remain recoverable.
            assert!(
                v.instructions_status(cx)
                    .notice
                    .unwrap()
                    .contains("Nothing sent")
            );
        });
        toggle(&mut cx);
        assert!(cx.debug_bounds("instructions-drawer").is_none());
    }

    #[gpui::test]
    fn instructions_allow_chat_commands_and_questions(cx: &mut gpui::TestAppContext) {
        let (app, mut cx) = composer_window(cx);
        cx.simulate_resize(size(px(960.), px(800.)));
        cx.simulate_input("/instructions");
        app.update_in(&mut cx, |v, w, cx| {
            v.chats.get_mut("a").unwrap().metadata.chat_mode = Some(mode::Mode::Chat);
            v.send(w, cx);
            assert!(v.panel_is(Panel::Instructions));
            assert!(v.composer.read(cx).value().is_empty());
            v.run_shortcut("/usage", w, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("instructions-drawer").is_some());
        assert!(cx.debug_bounds("floating-panel").is_some());
        cx.simulate_keystrokes("escape");
        app.update(&mut cx, |v, cx| {
            v.drafts.get_mut("a").unwrap().questions.sync(&[&json!({
                "id":"one","request_user_input":{"status":"pending","request_id":"request",
                "questions":[{"id":"q","question":"Where?","is_secret":false,
                    "question_type":"MULTIPLE_CHOICE","options":[{"label":"Lake"}]}]}
            })]);
            cx.notify();
        });
        cx.run_until_parked();
        // Choose Lake and submit. The offline API cannot confirm the answer.
        for _ in 0..2 {
            cx.simulate_keystrokes("tab enter");
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse("enter").unwrap(),
            });
            cx.run_until_parked();
        }
        let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        assert!(tree.contains("Reply unconfirmed"));
        app.update_in(&mut cx, |v, w, cx| {
            assert!(v.panel_is(Panel::Instructions));
            v.chats.entry("b".into()).or_default();
            v.select("b".into(), w, cx);
            assert!(v.panel_is(Panel::Chat));
        });
    }

    #[gpui::test]
    fn inbox_separates_replies_snoozes_and_trigger_navigation(cx: &mut gpui::TestAppContext) {
        let (app, mut cx) = composer_window(cx);
        cx.simulate_resize(size(px(960.), px(800.)));
        app.update_in(&mut cx, |v, w, cx| {
            let request: attention::AttentionItem = serde_json::from_value(json!({
                "kind":"user_request","id":"q","question":"Which units?",
                "project_path":"/east","updated_at":"now"
            })).unwrap();
            let mut later = request.clone();
            later.id = "later".into();
            later.question = Some("Tomorrow?".into());
            v.reads.snooze(&v.api, &later, true);
            v.triggers.apply(Ok(json!([{"id":"daily","project_path":"/east","name":"Trail check","revision":"1",
                "enabled":true,"protected":false,"action":{"mode":"conversation","conversation_id":"a"},
                "source_type":"schedule","source":{"kind":"interval","interval_seconds":900},
                "state":{"last_result":"failed","last_error":"private","recent_history":[]}}])));
            v.open_inbox(w, cx);
            v.inbox.read = None;
            v.inbox.failure = None;
            v.inbox.items = Some(vec![request.clone(), later]);
            v.begin_reply(&request, w, cx);
        });
        cx.run_until_parked();
        let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        for label in [
            "Inbox · 2",
            "Show snoozed (1)",
            "Last firing failed",
            "Trail check",
        ] {
            assert!(tree.contains(label), "{label}");
        }
        assert!(!tree.contains("Tomorrow?") && !tree.contains("private"));
        cx.simulate_input("Miles");
        cx.simulate_keystrokes("enter");
        cx.simulate_input("Feet");
        app.read_with(&cx, |v, cx| {
            assert_eq!(v.inbox.drafts["q"].read(cx).value(), "Miles\nFeet")
        });
        cx.simulate_keystrokes("ctrl-enter");
        app.read_with(&cx, |v, _| {
            assert!(v.inbox.notice.as_ref().unwrap().contains("not confirmed"))
        });
        cx.simulate_keystrokes("escape");
        app.read_with(&cx, |v, _| {
            assert!(v.inbox.open && v.inbox.replying.is_none())
        });
        for id in ["inbox-snoozed", "inbox-trigger"] {
            let point = cx.debug_bounds(id).unwrap().center();
            cx.simulate_click(point, Default::default());
            cx.run_until_parked();
            if id == "inbox-snoozed" {
                assert!(cx.update(|w, _| w.debug_a11y_tree_json().unwrap().contains("Tomorrow?")));
            }
        }
        app.read_with(&cx, |v, _| {
            assert!(v.panel_is(Panel::Triggers));
            assert_eq!(v.triggers.selected, Some(("/east".into(), "daily".into())));
        });
    }

    #[gpui::test]
    fn composer_padding_keeps_typing_in_the_draft(cx: &mut gpui::TestAppContext) {
        let (app, mut cx) = composer_window(cx);
        cx.simulate_input("a");
        let card = cx.debug_bounds("composer-card").unwrap();
        cx.simulate_click(
            card.origin + gpui::point(px(5.), px(5.)),
            gpui::Modifiers::none(),
        );
        cx.simulate_input("b");
        app.read_with(&cx, |v, cx| assert_eq!(v.composer.read(cx).value(), "ab"));
    }

    #[gpui::test]
    fn composer_keeps_one_stop_for_a_disconnected_question(cx: &mut gpui::TestAppContext) {
        let (app, mut cx) = composer_window(cx);
        app.update(&mut cx, |v, cx| {
            v.chats.get_mut("a").unwrap().running = true;
            v.drafts.get_mut("a").unwrap().questions.sync(&[&json!({
                "id":"one","request_user_input":{"status":"pending","request_id":"request"}
            })]);
            v.disconnected = true;
            cx.notify();
        });
        cx.run_until_parked();
        let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        assert!(tree.contains("Message Spark"));
        assert_eq!(tree.matches("Interrupt this turn").count(), 1);
    }

    #[gpui::test]
    fn composer_shows_blocking_hints_and_command_previews(cx: &mut gpui::TestAppContext) {
        use mode::Mode::{Chat, Plan};
        let (app, mut cx) = composer_window(cx);
        let idle_height = cx.debug_bounds("composer-card").unwrap().size.height;
        let locked = "Modes locked during a turn.";
        let compact = "Wait for the turn to finish before /compact.";
        let fork = "Wait for an idle chat before forking.";
        let changed = "Mode changed. Select a mode for this draft.";
        let unavailable = "Plan unavailable. Switch to Chat.";
        for (text, running, current, composed, hint, visible) in [
            ("plain", true, Chat, Chat, locked, false),
            ("/plan x", true, Chat, Chat, locked, true),
            ("/compact", true, Chat, Chat, compact, true),
            (" /fork", true, Chat, Chat, fork, true),
            ("changed", true, Chat, Plan, locked, true),
            ("changed", false, Chat, Plan, changed, true),
            ("plan", false, Plan, Plan, unavailable, true),
        ] {
            cx.update(|w, cx| {
                app.update(cx, |v, cx| {
                    let c = v.chats.get_mut("a").unwrap();
                    c.running = running;
                    c.metadata.chat_mode = Some(current);
                    v.composer.update(cx, |s, cx| s.set_value(text, w, cx));
                    v.drafts.get_mut("a").unwrap().composed_in = Some(composed);
                    v.slash.reset(text == "/compact");
                    cx.notify();
                })
            });
            cx.run_until_parked();
            app.read_with(&cx, |v, cx| {
                assert_eq!(
                    v.mode_controls(cx).unwrap().hint.as_deref(),
                    Some(hint),
                    "{text}"
                );
                if text == "/compact" {
                    assert!(v.slash.open);
                }
            });
            let height = cx.debug_bounds("composer-card").unwrap().size.height;
            assert_eq!(height > idle_height, visible, "{text}");
        }
    }

    #[gpui::test]
    fn chat_model_popover_keeps_draft_and_returns_focus(cx: &mut gpui::TestAppContext) {
        let (app, mut cx) = composer_window(cx);
        cx.simulate_input("Unsent");
        let tree =
            |cx: &mut gpui::VisualTestContext| cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        let click = |cx: &mut gpui::VisualTestContext, id| {
            let center = cx.debug_bounds(id).unwrap().center();
            cx.simulate_click(center, gpui::Modifiers::none());
            cx.run_until_parked();
        };
        let chat = tree(&mut cx);
        assert!(chat.contains("Copy chat ID blue-sky"));
        assert!(!chat.contains("Reasoning effort:"));
        assert!(!chat.contains("Provider sign-in") && !chat.contains("Workspace default"));
        for action in ["escape", "toggle", "fast toggle", "outside", "ctrl-/"] {
            click(&mut cx, "choose-model");
            let open = tree(&mut cx);
            cx.update(|w, cx| {
                let picker = app.read(cx).picker.as_ref().unwrap();
                assert!(
                    picker
                        .search
                        .as_ref()
                        .unwrap()
                        .focus_handle(cx)
                        .is_focused(w)
                );
            });
            assert!(
                !open.contains("Cancel model changes")
                    && !open.contains("Save model")
                    && open.contains("Search models")
                    && open.contains("Message Spark")
                    && open.contains("\"Copy\""),
                "{action}"
            );
            let bounds = app.read_with(&cx, |v, _| v.picker.as_ref().unwrap().scroll.bounds());
            assert!(
                bounds.top() >= px(0.) && bounds.bottom() < px(420.) && bounds.right() <= px(650.)
            );
            match action {
                "escape" => {
                    let focus = app.read_with(&cx, |v, cx| {
                        v.picker
                            .as_ref()
                            .unwrap()
                            .search
                            .as_ref()
                            .unwrap()
                            .focus_handle(cx)
                    });
                    cx.simulate_keystrokes("tab");
                    cx.update(|w, _| assert!(!focus.is_focused(w)));
                    click(&mut cx, "model-search");
                    cx.update(|w, _| assert!(focus.is_focused(w)));
                    cx.simulate_keystrokes("escape");
                }
                "toggle" => click(&mut cx, "close-model"),
                "fast toggle" => {
                    // Both events reach the same rendered button before the next frame.
                    let position = cx.debug_bounds("close-model").unwrap().center();
                    cx.update(|w, cx| {
                        use gpui::{MouseDownEvent, MouseUpEvent, PlatformInput};
                        w.dispatch_event(
                            PlatformInput::MouseDown(MouseDownEvent {
                                position,
                                click_count: 1,
                                ..Default::default()
                            }),
                            cx,
                        );
                        w.dispatch_event(
                            PlatformInput::MouseUp(MouseUpEvent {
                                position,
                                click_count: 1,
                                ..Default::default()
                            }),
                            cx,
                        );
                    });
                }
                "outside" => {
                    cx.simulate_click(gpui::point(px(350.), px(30.)), gpui::Modifiers::none())
                }
                key => cx.simulate_keystrokes(key),
            }
            cx.run_until_parked();
            cx.update(|w, cx| {
                let v = app.read(cx);
                assert!(
                    v.picker.is_none() && v.composer.focus_handle(cx).is_focused(w),
                    "{action}"
                );
                assert_eq!(v.composer.read(cx).value(), "Unsent");
            });
        }
        app.update(&mut cx, |v, cx| {
            v.model_list = None;
            v.catalog_failed = false;
            v.discovery = Some(ModelDiscovery {
                models: ["lake", "ridge", "river"]
                    .map(|id| Model {
                        provider: "codex".into(),
                        id: id.into(),
                        display: id.into(),
                        supported_reasoning_efforts: vec!["high".into()],
                        ..Default::default()
                    })
                    .into(),
                providers: [("codex".into(), json!({"status":"available"}))].into(),
            });
            v.chat_model.as_mut().unwrap().effective = Some(ModelSettings {
                provider: Some("codex".into()),
                model: Some("lake".into()),
                ..Default::default()
            });
            cx.notify();
        });
        cx.run_until_parked();
        assert!(tree(&mut cx).contains("Reasoning effort: Default"));
        click(&mut cx, "instructions");
        app.update_in(&mut cx, |v, w, cx| {
            let mut picker = ModelPicker::new(PickerScope::Chat, v.chat_model.as_ref().unwrap());
            picker.effort_only = true;
            v.picker = Some(picker);
            v.picker_focus.focus(w, cx);
            cx.notify();
        });
        cx.run_until_parked();
        app.read_with(&cx, |v, _| assert!(v.chat_picker_open()));
        cx.simulate_keystrokes("escape");
        app.read_with(&cx, |v, _| {
            assert!(!v.chat_picker_open() && v.panel_is(Panel::Instructions));
        });
        cx.simulate_keystrokes("escape");
        app.read_with(&cx, |v, _| assert!(v.panel_is(Panel::Chat)));
        click(&mut cx, "choose-model");
        cx.simulate_input("ri");
        cx.simulate_keystrokes("down");
        assert!(tree(&mut cx).contains("river, codex (highlighted)"));
        cx.update(|w, cx| {
            w.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx);
            app.update(cx, |v, cx| {
                assert!(v.picker.is_none() && v.drafts["a"].saving_model.is_some());
                assert!(v.composer.focus_handle(cx).is_focused(w));
                assert_eq!(v.composer.read(cx).value(), "Unsent");
                v.drafts.get_mut("a").unwrap().saving_model = None;
            });
        });
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.simulate_keystrokes("ctrl-/");
        cx.update(|w, cx| {
            app.update(cx, |v, cx| {
                assert!(v.chat_picker_open());
                v.cancel_models(w, cx);
                v.composer.update(cx, |s, cx| s.set_value("/model", w, cx));
                v.run_shortcut("/model", w, cx);
                assert!(v.chat_picker_open() && v.composer.read(cx).value().is_empty());
                v.chats.entry("b".into()).or_default().project_path = "/east".into();
                v.select("b".into(), w, cx);
                v.live = None;
                assert!(v.picker.is_none());
                v.open_overview(w, cx);
            })
        });
        cx.run_until_parked();
        let overview = tree(&mut cx);
        assert!(!overview.contains("Provider sign-in") && !overview.contains("Workspace default"));
    }

    #[gpui::test]
    fn board_overview_board_schedule_interruption_and_picker_unread_lifecycle(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.disconnected = false;
                v.overview.summaries = true;
                v.projects.push(Project {
                    project_path: "/east".into(),
                    display_name: "East".into(),
                    created_at: "reg-1".into(),
                    is_default: true,
                    folder_exists: true,
                    ..Default::default()
                });
                v.receive(chat_frame("conversations.snapshot", 10), w, cx)
                    .unwrap();
                v.project_list = None;
                v.select("a".into(), w, cx);
                v.live = None;
                v.awaiting_live_sync = false;
                v.overview.summaries = true;
                v.settings_task = None;
                v.model_list = None;
                v.receive(chat_frame("conversation.window", 10), w, cx)
                    .unwrap();
                v.mark_visible();
                v.composer
                    .update(cx, |s, cx| s.set_value("Keep this draft", w, cx));

                // 1. Chat -> Board -> Overview -> Board preserves destination and focus.
                v.open_board(w, cx);
                assert_eq!(v.visible_panel(), Panel::Board);
                assert!(!v.chat_visible());
                v.board.page = board::Page::Topic(7);
                v.open_inbox(w, cx);
                v.open_board(w, cx);
                assert_eq!(v.foreground_panel(), Panel::Board);
                assert_eq!(v.board.page, board::Page::Topic(7));
                v.open_overview(w, cx);
                assert_eq!(v.visible_panel(), Panel::Overview);
                assert!(v.overview.resume_board);
                assert!(v.picker_focus.is_focused(w));
                v.open_board(w, cx);
                assert_eq!(v.visible_panel(), Panel::Board);
                assert_eq!(v.board.project_path, "/east");
                assert_eq!(v.board.page, board::Page::Topic(7));
                assert!(!v.overview.resume_board);
                v.close_board(w, cx);
                assert_eq!(v.visible_panel(), Panel::Overview);
                assert!(v.picker_focus.is_focused(w));

                // 2. Schedule confirmation interrupted by Add project, Board, or Inbox exits
                // immediately outside render, disarms Confirm, and preserves the edited draft.
                let trigger = json!([{
                    "id": "daily",
                    "project_path": "/east",
                    "name": "Trail check",
                    "revision": "1",
                    "enabled": false,
                    "protected": false,
                    "action": {"mode": "conversation", "conversation_id": "a", "message": "hi"},
                    "source_type": "schedule",
                    "source": {"kind": "once", "run_at": "2046-06-01T09:15:00Z"},
                    "state": {"recent_history": []}
                }]);
                v.triggers.apply(Ok(trigger));
                let key = ("/east".to_owned(), "daily".to_owned());
                v.open_triggers(Some(key.clone()), w, cx);
                v.schedule_action(v.schedule.epoch, schedule::Action::Edit, w, cx);
                v.schedule
                    .editor
                    .as_ref()
                    .unwrap()
                    .name
                    .update(cx, |s, cx| s.set_value("Edited check", w, cx));
                v.schedule_action(v.schedule.epoch, schedule::Action::Delete, w, cx);
                assert_eq!(v.schedule.page, schedule::Page::Confirm);

                // Interrupt via Add project, then Escape (cancel_browse) returns to the
                // same trigger inspector with Confirm disarmed and the edited draft kept.
                v.add_project(w, cx);
                assert_eq!(v.visible_panel(), Panel::Browse);
                assert_eq!(v.schedule.page, schedule::Page::Inspector);
                assert!(v.schedule.editor.is_none());
                let browse_epoch = v.adding.as_ref().unwrap().epoch;
                v.cancel_browse(browse_epoch, w, cx);
                assert_eq!(v.visible_panel(), Panel::Triggers);
                assert_eq!(v.triggers.selected.as_ref(), Some(&key));
                assert_eq!(v.schedule.page, schedule::Page::Inspector);
                assert!(v.picker_focus.is_focused(w));

                // Reopening Edit restores the preserved draft; interrupting via Board, Inbox,
                // or Manage also disarms Confirm and returns to the same trigger inspector.
                v.schedule_action(v.schedule.epoch, schedule::Action::Edit, w, cx);
                assert_eq!(
                    v.schedule
                        .editor
                        .as_ref()
                        .unwrap()
                        .name
                        .read(cx)
                        .value()
                        .as_ref(),
                    "Edited check"
                );
                v.schedule_action(v.schedule.epoch, schedule::Action::Delete, w, cx);
                assert_eq!(v.schedule.page, schedule::Page::Confirm);
                v.open_board(w, cx);
                assert_eq!(v.visible_panel(), Panel::Board);
                assert_eq!(v.schedule.page, schedule::Page::Inspector);
                v.close_board(w, cx);
                assert_eq!(v.visible_panel(), Panel::Triggers);
                assert_eq!(v.triggers.selected.as_ref(), Some(&key));

                v.schedule_action(v.schedule.epoch, schedule::Action::Edit, w, cx);
                v.schedule_action(v.schedule.epoch, schedule::Action::Delete, w, cx);
                assert_eq!(v.schedule.page, schedule::Page::Confirm);
                v.open_inbox(w, cx);
                assert_eq!(v.foreground_panel(), Panel::Inbox);
                assert_eq!(v.schedule.page, schedule::Page::Inspector);
                v.close_inbox(w, cx);
                assert_eq!(v.visible_panel(), Panel::Triggers);
                assert_eq!(v.triggers.selected.as_ref(), Some(&key));

                v.schedule_action(v.schedule.epoch, schedule::Action::Edit, w, cx);
                v.schedule_action(v.schedule.epoch, schedule::Action::Delete, w, cx);
                assert_eq!(v.schedule.page, schedule::Page::Confirm);
                v.manage(actions::Target::Chat("a".into()), w, cx);
                assert_eq!(v.visible_panel(), Panel::Manage);
                assert_eq!(v.schedule.page, schedule::Page::Inspector);
                v.close_management(w, cx);
                assert_eq!(v.visible_panel(), Panel::Triggers);
                assert_eq!(v.triggers.selected.as_ref(), Some(&key));
                assert!(v.picker_focus.is_focused(w));

                // 3. Replies remain visible while choosing a model for the chat.
                v.select("a".into(), w, cx);
                assert_eq!(v.visible_panel(), Panel::Chat);
                assert!(v.composer.focus_handle(cx).is_focused(w));
                let settings = ModelSettingsView {
                    revision: "1".into(),
                    stored: None,
                    effective: None,
                    source: "conversation".into(),
                    validation_errors: vec![],
                };
                v.chat_model = Some(settings);
                v.open_models(PickerScope::Chat, w, cx);
                assert_eq!(v.visible_panel(), Panel::Chat);
                assert!(v.chat_picker_open() && v.chat_visible());
                v.receive(chat_frame("conversations.changes", 11), w, cx)
                    .unwrap();
                v.receive(chat_frame("conversation.changes", 11), w, cx)
                    .unwrap();
                v.mark_visible();
                assert_eq!(v.chat_status("a", &v.chats["a"]), Status::Read);
                v.cancel_models(w, cx);
                assert_eq!(v.visible_panel(), Panel::Chat);
                assert!(v.composer.focus_handle(cx).is_focused(w));
                assert_eq!(v.composer.read(cx).value().as_ref(), "Keep this draft");
                v.mark_visible();
                assert_eq!(v.chat_status("a", &v.chats["a"]), Status::Read);

                // From Overview, ModelPicker hides the chat header and returns to Overview.
                v.open_overview(w, cx);
                v.settings_task = None;
                v.workspace_model = Some(ModelSettingsView {
                    revision: "1".into(),
                    stored: None,
                    effective: None,
                    source: "workspace".into(),
                    validation_errors: vec![],
                });
                v.open_models(PickerScope::Workspace, w, cx);
                assert_eq!(v.visible_panel(), Panel::ModelPicker);
                assert!(!v.chat_visible());
                v.cancel_models(w, cx);
                assert_eq!(v.visible_panel(), Panel::Overview);
                assert!(v.picker_focus.is_focused(w));
            });
        });
    }

    #[gpui::test]
    fn chat_switch_preserves_window_state_and_guards_stale_scoped_updates(
        cx: &mut gpui::TestAppContext,
    ) {
        // Cursored live URL carries independent conversation and summary cursors.
        let full = Api::offline()
            .live(Some(("a", "/east")), None, None)
            .build()
            .unwrap();
        let full_query = full.url().query().unwrap();
        assert!(!full_query.contains("conversations_revision"));
        assert!(!full_query.contains("conversation_revision"));
        let cursored = Api::offline()
            .live(Some(("b", "/east")), Some(("db", 9)), Some(("db", 12)))
            .build()
            .unwrap();
        let query = cursored.url().query().unwrap();
        assert!(query.contains("conversation_id=b"));
        assert!(query.contains("conversation_generation=db"));
        assert!(query.contains("conversation_revision=9"));
        assert!(query.contains("conversations_generation=db"));
        assert!(query.contains("conversations_revision=12"));
        let overview_only = Api::offline()
            .live(None, Some(("db", 9)), Some(("db", 12)))
            .build()
            .unwrap();
        assert!(
            !overview_only
                .url()
                .query()
                .unwrap()
                .contains("conversation_revision")
        );

        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.disconnected = false;
                v.projects.push(Project {
                    project_path: "/east".into(),
                    display_name: "East".into(),
                    created_at: "reg-1".into(),
                    is_default: true,
                    folder_exists: true,
                    ..Default::default()
                });
                v.projects.push(Project {
                    project_path: "/west".into(),
                    display_name: "West".into(),
                    created_at: "reg-2".into(),
                    folder_exists: true,
                    ..Default::default()
                });
                v.receive(
                    json!({
                        "type": "conversations.snapshot",
                        "payload": {
                            "generation": "db",
                            "watermark": "12",
                            "rows": [
                                {"kind": "conversation", "id": "a", "conversation_id": "a",
                                 "revision": "12", "deleted": false, "payload": {
                                    "title": "Map reader", "scope": "workspace", "project_path": "/east",
                                    "created_at": "now", "updated_at": "now", "handle": "map",
                                    "preview": "", "running": false, "needs_attention": false,
                                    "metadata": {"revision": 1, "settings_revision": 1}
                                 }},
                                {"kind": "conversation", "id": "b", "conversation_id": "b",
                                 "revision": "11", "deleted": false, "payload": {
                                    "title": "Path finder", "scope": "workspace", "project_path": "/east",
                                    "created_at": "now", "updated_at": "now", "handle": "path",
                                    "preview": "", "running": false, "needs_attention": false,
                                    "metadata": {"revision": 1, "settings_revision": 1}
                                 }},
                                {"kind": "conversation", "id": "c", "conversation_id": "c",
                                 "revision": "10", "deleted": false, "payload": {
                                    "title": "West chat", "scope": "workspace", "project_path": "/west",
                                    "created_at": "now", "updated_at": "now", "handle": "west",
                                    "preview": "", "running": false, "needs_attention": false,
                                    "metadata": {"revision": 1, "settings_revision": 1}
                                 }}
                            ]
                        }
                    }),
                    w,
                    cx,
                )
                .unwrap();
                v.project_list = None;
                v.settings_task = None;

                let ws_model = ModelSettingsView {
                    revision: "ws-1".into(),
                    stored: None,
                    effective: None,
                    source: "workspace".into(),
                    validation_errors: vec![],
                };
                v.workspace_model = Some(ws_model.clone());
                v.utility_model = Some(ws_model.clone());
                v.discovery = Some(ModelDiscovery {
                    models: vec![],
                    providers: HashMap::new(),
                });

                // Select chat a in /east: keeps last-known workspace state visible and waits
                // until the replacement stream subscribes before refreshing cursorless resources.
                v.select("a".into(), w, cx);
                v.live = None;
                assert!(v.overview.summaries);
                assert!(v.awaiting_live_sync);
                assert_eq!(v.summary_generation.as_deref(), Some("db"));
                assert_eq!(v.workspace_model.as_ref(), Some(&ws_model));
                assert_eq!(v.utility_model.as_ref(), Some(&ws_model));
                assert!(v.settings_task.is_none());
                assert!(v.project_list.is_none());
                assert!(v.model_list.is_none());
                assert!(v.models_locked(PickerScope::Workspace));

                // First conversations.changes (even empty) arrives after subscribe and triggers
                // gap-safe refreshes of projects, preferences, settings, and discovery.
                v.receive(
                    json!({
                        "type": "conversations.changes",
                        "payload": {"generation": "db", "watermark": "12", "rows": []}
                    }),
                    w,
                    cx,
                )
                .unwrap();
                assert!(!v.awaiting_live_sync);
                assert!(v.project_list.is_some());
                assert!(v.settings_task.is_some());
                assert!(v.model_list.is_some());
                v.project_list = None;
                v.settings_task = None;
                v.model_list = None;

                // Subsequent empty conversations.changes do not re-fetch.
                v.receive(
                    json!({
                        "type": "conversations.changes",
                        "payload": {"generation": "db", "watermark": "12", "rows": []}
                    }),
                    w,
                    cx,
                )
                .unwrap();
                assert!(v.project_list.is_none());
                assert!(v.settings_task.is_none());
                assert!(v.model_list.is_none());

                // Only the peer feed is off-screen. The bar needs trigger issues and Inbox on Chat.
                v.receive(
                    json!({"type": "peers.changed", "payload": {"attention_changed": true}}),
                    w,
                    cx,
                )
                .unwrap();
                v.receive(
                    json!({"type": "trigger.snapshot", "payload": {"triggers": []}}),
                    w,
                    cx,
                )
                .unwrap();
                assert!(v.peers_dirty);
                assert_ne!(v.peer_status(), Some("Refreshing connections…"));
                assert_eq!(v.triggers.status(), Some("Checking triggers…"));
                assert!(v.inbox.read.is_some());

                // Delayed chat window at rev 10 cannot mark summary rev 13 read.
                v.receive(
                    json!({
                        "type": "conversation.window",
                        "resource": {"id": "a"},
                        "project_path": "/east",
                        "payload": {
                            "generation": "db",
                            "rows": [{
                                "kind": "conversation", "id": "a", "conversation_id": "a",
                                "revision": "10", "deleted": false, "payload": {
                                    "project_path": "/east", "handle": "map"
                                }
                            }]
                        }
                    }),
                    w,
                    cx,
                )
                .unwrap();
                v.chats.get_mut("a").unwrap().revision = 13;
                v.mark_visible();
                assert_eq!(v.chat_status("a", &v.chats["a"]), Status::Unread);

                // Generation mismatch on conversation.window fails cleanly into resync.
                assert!(
                    v.receive(
                        json!({
                            "type": "conversation.window",
                            "resource": {"id": "a"},
                            "project_path": "/east",
                            "payload": {"generation": "db-reset", "rows": []}
                        }),
                        w,
                        cx,
                    )
                    .is_err()
                );

                // Rapid switch a -> b -> a rejects late scoped settings from the earlier epoch.
                let old_epoch = v.chat_epoch;
                v.select("b".into(), w, cx);
                v.live = None;
                v.select("a".into(), w, cx);
                v.live = None;
                let stale = ModelSettingsView {
                    revision: "old".into(),
                    stored: None,
                    effective: None,
                    source: "conversation".into(),
                    validation_errors: vec![],
                };
                v.apply_chat_settings("a", old_epoch, Ok(stale), cx);
                assert!(v.chat_model.is_none());

                // Deleting the newly selected chat while its stream was held replaces the
                // stream and keeps awaiting_live_sync armed until the fallback stream subscribes.
                v.select("b".into(), w, cx);
                v.live = None;
                v.project_list = None;
                v.settings_task = None;
                assert!(v.awaiting_live_sync);
                assert!(!v.registry_ready());
                v.receive(
                    json!({
                        "type": "conversations.changes",
                        "payload": {
                            "generation": "db",
                            "watermark": "14",
                            "rows": [{
                                "kind": "conversation", "id": "b", "conversation_id": "b",
                                "revision": "14", "deleted": true, "payload": {}
                            }]
                        }
                    }),
                    w,
                    cx,
                )
                .unwrap();
                v.live = None;
                assert_eq!(v.active.as_deref(), Some("a"));
                assert!(v.awaiting_live_sync);
                assert!(v.project_list.is_none());
                assert!(v.settings_task.is_none());
                v.receive(
                    json!({
                        "type": "conversations.changes",
                        "payload": {"generation": "db", "watermark": "14", "rows": []}
                    }),
                    w,
                    cx,
                )
                .unwrap();
                assert!(!v.awaiting_live_sync);
                assert!(v.project_list.is_some());
                assert!(v.settings_task.is_some());
                assert!(v.model_list.is_some());
                v.project_list = None;
                v.settings_task = None;
                v.model_list = None;

                // Switching chats invalidates an in-flight ACP sign-in probe whose
                // harness.checked completion could be missed across stream replacement.
                let make_panel = |rev: &str| {
                    let mut p = harnesses::Panel::default();
                    p.login = true;
                    p.agents = harnesses::Agents::parse(json!({
                        "agents": {
                            "revision": rev,
                            "acp_harnesses": {
                                "demo": {"registration": {"name": "Demo"}, "error": null}
                            },
                            "detected_acp_harnesses": []
                        }
                    }));
                    p.rows = vec![harnesses::Row {
                        id: "demo".into(),
                        name: "Demo".into(),
                        kind: harnesses::Kind::Registered,
                        status: "Signed out".into(),
                        methods: Some(vec![]),
                        capabilities: vec![],
                    }];
                    p
                };
                v.harnesses = Some(make_panel("rev-1"));
                let h_epoch = v.harnesses.as_ref().unwrap().epoch;
                v.open_acp_sign_in(h_epoch, "demo", w, cx);
                v.acp_sign_in.as_mut().unwrap().phase = acp_sign_in::Phase::Checking;
                v.select("c".into(), w, cx);
                v.live = None;
                assert!(v.acp_sign_in.as_ref().unwrap().is_stale());

                // Waiting sign-in stays valid across switch when agents are unchanged,
                // and becomes stale when post-subscribe settings report a changed revision.
                v.acp_sign_in = None;
                v.harnesses = Some(make_panel("rev-1"));
                let h_epoch = v.harnesses.as_ref().unwrap().epoch;
                v.open_acp_sign_in(h_epoch, "demo", w, cx);
                v.acp_sign_in.as_mut().unwrap().phase = acp_sign_in::Phase::Waiting;
                v.select("a".into(), w, cx);
                v.live = None;
                assert!(!v.acp_sign_in.as_ref().unwrap().is_stale());
                let same_agents = make_panel("rev-1").agents;

                v.apply_workspace_settings(Ok(ws_model.clone()), Some(ws_model.clone()), same_agents, cx);
                assert!(!v.acp_sign_in.as_ref().unwrap().is_stale());
                let changed_agents = make_panel("rev-2").agents;
                v.apply_workspace_settings(Ok(ws_model.clone()), Some(ws_model.clone()), changed_agents, cx);
                assert!(v.acp_sign_in.as_ref().unwrap().is_stale());
                v.acp_sign_in = None;

                // Returning to Overview flushes deferred peer refreshes.
                v.open_overview(w, cx);
                assert!(!v.peers_dirty);
                assert_eq!(v.peer_status(), Some("Refreshing connections…"));
                assert!(v.triggers.status().is_some());
            });
        });
    }

    #[gpui::test]
    fn cached_chat_return_displays_immediately_and_reconciles_safely(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.disconnected = false;
                v.receive(
                    json!({
                        "type": "conversations.snapshot",
                        "payload": {
                            "generation": "db",
                            "watermark": "20",
                            "rows": [
                                {"kind": "conversation", "id": "a", "conversation_id": "a",
                                 "revision": "18", "deleted": false, "payload": {
                                    "title": "Alpha", "scope": "workspace", "project_path": "/east",
                                    "created_at": "c-a", "updated_at": "now", "handle": "alpha",
                                    "preview": "", "running": false, "needs_attention": true,
                                    "metadata": {"revision": 18, "settings_revision": 1, "chat_mode": "chat"}
                                 }},
                                {"kind": "conversation", "id": "b", "conversation_id": "b",
                                 "revision": "20", "deleted": false, "payload": {
                                    "title": "Beta", "scope": "workspace", "project_path": "/east",
                                    "created_at": "c-b", "updated_at": "now", "handle": "beta",
                                    "preview": "", "running": false, "needs_attention": false,
                                    "metadata": {"revision": 20, "settings_revision": 1, "chat_mode": "chat"}
                                 }}
                            ]
                        }
                    }),
                    w,
                    cx,
                )
                .unwrap();
                v.project_list = None;
                v.settings_task = None;

                // 1. Cold visit A: load window + older page + active thinking + pending question + draft.
                v.select("a".into(), w, cx);
                v.live = None;
                assert!(!v.history.loaded());
                assert!(!v.history_syncing);
                v.receive(
                    json!({
                        "type": "conversation.window",
                        "resource": {"id": "a"},
                        "project_path": "/east",
                        "payload": {
                            "generation": "db",
                            "watermark": "20",
                            "older_cursor": "older-a-1",
                            "rows": [
                                {"kind": "conversation", "id": "a", "conversation_id": "a",
                                 "revision": "18", "deleted": false, "payload": {
                                    "project_path": "/east", "handle": "alpha"
                                 }},
                                {"kind": "turn", "id": "ta2", "conversation_id": "a",
                                 "revision": "18", "position": "2", "deleted": false,
                                 "payload": {"id": "ta2", "role": "assistant", "status": "streaming"}},
                                {"kind": "segment", "id": "sa-q", "conversation_id": "a",
                                 "revision": "18", "deleted": false,
                                 "payload": {
                                    "id": "sa-q", "turn_id": "ta2", "order": 1,
                                    "kind": "request_user_input",
                                    "request_user_input": {
                                        "request_id": "req-a",
                                        "status": "pending",
                                        "questions": [{"id": "q1", "question": "Proceed?"}]
                                    }
                                 }}
                            ]
                        }
                    }),
                    w,
                    cx,
                )
                .unwrap();
                // Simulate a loaded older page on A (updates before without touching cursor_revision).
                v.history
                    .merge(
                        "a",
                        serde_json::from_value(json!({
                            "generation": "db",
                            "older_cursor": "older-a-2",
                            "rows": [{
                                "kind": "turn", "id": "ta1", "conversation_id": "a",
                                "revision": "10", "position": "1", "deleted": false,
                                "payload": {"id": "ta1", "role": "user", "content": "Earlier"}
                            }]
                        }))
                        .unwrap(),
                        true,
                    )
                    .unwrap();
                v.show(false, cx);
                v.receive(
                    json!({
                        "type": "conversation.stream_delta",
                        "resource": {"kind": "conversation", "id": "a"},
                        "project_path": "/east",
                        "payload": {
                            "delta_kind": "thinking",
                            "conversation_id": "a",
                            "turn_id": "ta2",
                            "active": true,
                            "stream_sequence": 5,
                            "elapsed_ms": 9000
                        }
                    }),
                    w,
                    cx,
                )
                .unwrap();
                assert!(v.history.thinking.elapsed.is_some());
                assert!(v.drafts["a"].questions.is_pending());
                v.composer.update(cx, |s, cx| s.set_value("Draft A", w, cx));

                // 2. Switch A -> B (cold B): A is stashed, B loads cold.
                v.select("b".into(), w, cx);
                v.live = None;
                assert!(!v.history.loaded());
                assert_eq!(v.history_cache.len(), 1);
                v.receive(
                    json!({
                        "type": "conversation.window",
                        "resource": {"id": "b"},
                        "project_path": "/east",
                        "payload": {
                            "generation": "db",
                            "watermark": "21",
                            "rows": [
                                {"kind": "conversation", "id": "b", "conversation_id": "b",
                                 "revision": "20", "deleted": false, "payload": {
                                    "project_path": "/east", "handle": "beta"
                                 }},
                                {"kind": "turn", "id": "tb1", "conversation_id": "b",
                                 "revision": "20", "position": "1", "deleted": false,
                                 "payload": {"id": "tb1", "role": "user", "content": "Hello B"}}
                            ]
                        }
                    }),
                    w,
                    cx,
                )
                .unwrap();
                v.composer.update(cx, |s, cx| s.set_value("Draft B", w, cx));

                // 3. Return B -> A BEFORE any network response resolves:
                // A's cached transcript (including older page) + draft display immediately,
                // stale thinking is cleared, and actions/questions/Stop/read-marking wait for catch-up.
                v.chats.get_mut("a").unwrap().running = true;
                v.select("a".into(), w, cx);
                v.live = None;
                assert!(v.history.loaded());
                assert!(v.history_syncing);
                assert!(!v.history_ready());
                assert_eq!(v.history.before.as_deref(), Some("older-a-2"));
                assert_eq!(v.history.ordered_turns().len(), 2);
                assert!(v.transcript.read(cx).row_count() > 0);
                assert_eq!(v.composer.read(cx).value().as_ref(), "Draft A");
                assert!(v.history.thinking.elapsed.is_none());
                assert!(v.question_panel(w, cx).is_none());
                assert!(!v.can_send(cx));
                assert!(!v.can_interrupt());
                v.interrupt(cx);
                assert!(v.drafts["a"].turn_action.is_none());

                // Rapid switch A -> B -> A while streams are held preserves both cached chats.
                v.select("b".into(), w, cx);
                v.live = None;
                assert!(v.history.loaded() && v.history_syncing);
                assert_eq!(v.composer.read(cx).value().as_ref(), "Draft B");
                v.select("a".into(), w, cx);
                v.live = None;
                assert!(v.history.loaded() && v.history_syncing);
                assert_eq!(v.history.before.as_deref(), Some("older-a-2"));

                // Summary moves ahead on A before conversation catch-up arrives:
                // must NOT mark rev 22 read while cached history is still at rev 18.
                v.chats.get_mut("a").unwrap().needs_attention = false;
                v.chats.get_mut("a").unwrap().revision = 22;
                v.mark_visible();
                v.chats.get_mut("a").unwrap().running = false;
                assert_eq!(v.chat_status("a", &v.chats["a"]), Status::Unread);
                v.chats.get_mut("a").unwrap().running = true;

                // 4. Catch-up arrives on A: empty conversation.changes advances watermark and
                // reconciles without losing older pages; post-subscribe workspace sync still fires.
                v.project_list = None;
                v.settings_task = None;
                v.receive(
                    json!({
                        "type": "conversation.changes",
                        "resource": {"id": "a"},
                        "project_path": "/east",
                        "payload": {"generation": "db", "watermark": "22", "rows": []}
                    }),
                    w,
                    cx,
                )
                .unwrap();
                assert!(!v.history_syncing);
                assert!(v.history_ready());
                assert_eq!(v.history.cursor_revision, Some(22));
                assert_eq!(v.history.before.as_deref(), Some("older-a-2"));
                // Still unread and Stop stays disabled while awaiting summary sync or rev mismatch.
                assert!(!v.can_interrupt());
                v.mark_visible();
                v.receive(
                    json!({
                        "type": "conversations.changes",
                        "payload": {"generation": "db", "watermark": "22", "rows": []}
                    }),
                    w,
                    cx,
                )
                .unwrap();
                assert!(!v.awaiting_live_sync);
                assert!(v.project_list.is_some());
                assert!(v.settings_task.is_some());
                assert!(!v.can_interrupt());

                // 5. Real delta updates A (question answered + rev 22): Stop is now enabled even
                // while settings/model discovery are still running, disabled on disconnect, and
                // read marking resumes once idle.
                v.receive(
                    json!({
                        "type": "conversation.changes",
                        "resource": {"id": "a"},
                        "project_path": "/east",
                        "payload": {
                            "generation": "db",
                            "watermark": "23",
                            "rows": [
                                {"kind": "conversation", "id": "a", "conversation_id": "a",
                                 "revision": "22", "deleted": false, "payload": {
                                    "project_path": "/east", "handle": "alpha"
                                 }},
                                {"kind": "segment", "id": "sa-q", "conversation_id": "a",
                                 "revision": "22", "deleted": false,
                                 "payload": {
                                    "id": "sa-q", "turn_id": "ta2", "order": 1,
                                    "kind": "request_user_input",
                                    "request_user_input": {
                                        "request_id": "req-a",
                                        "status": "answered"
                                    }
                                 }}
                            ]
                        }
                    }),
                    w,
                    cx,
                )
                .unwrap();
                assert!(!v.drafts["a"].questions.is_pending());
                assert_eq!(v.history.live_revision, 22);
                assert!(v.settings_task.is_some() && v.model_list.is_some());
                assert!(v.can_interrupt());
                v.drafts.get_mut("a").unwrap().send = Some(Task::ready(()));
                assert!(v.can_interrupt());
                v.drafts.get_mut("a").unwrap().send = None;
                v.disconnected = true;
                assert!(!v.can_interrupt());
                v.disconnected = false;
                v.chats.get_mut("a").unwrap().running = false;
                assert!(!v.can_interrupt());
                assert_eq!(v.chat_status("a", &v.chats["a"]), Status::Unread);
                v.mark_visible();
                assert_eq!(v.chat_status("a", &v.chats["a"]), Status::Read);

                // 6. conversation.reset (catchup_limit) on cached B recovers via cursorless
                // switch_chat without disconnecting; generation_changed still bails.
                v.select("b".into(), w, cx);
                v.live = None;
                assert!(v.history.loaded() && v.history_syncing);
                v.receive(
                    json!({
                        "type": "conversation.reset",
                        "resource": {"id": "b"},
                        "payload": {
                            "code": "resync_required",
                            "reason": "catchup_limit",
                            "generation": "db",
                            "watermark": "900"
                        }
                    }),
                    w,
                    cx,
                )
                .unwrap();
                v.live = None;
                assert!(!v.disconnected);
                assert!(!v.history.loaded());
                assert!(!v.history_syncing);
                assert!(
                    v.receive(
                        json!({
                            "type": "conversation.reset",
                            "resource": {"id": "b"},
                            "payload": {
                                "code": "resync_required",
                                "reason": "generation_changed",
                                "generation": "db-2",
                                "watermark": "1"
                            }
                        }),
                        w,
                        cx,
                    )
                    .is_err()
                );

                // 7. Deletion while away evicts cached chat A; tombstone on active cached chat
                // clears the displayed transcript immediately; full connect clears cache.
                assert_eq!(v.history_cache.len(), 1);
                v.select("a".into(), w, cx);
                v.live = None;
                assert!(v.history.loaded() && v.transcript.read(cx).row_count() > 0);
                v.receive(
                    json!({
                        "type": "conversation.changes",
                        "resource": {"id": "a"},
                        "project_path": "/east",
                        "payload": {
                            "generation": "db",
                            "watermark": "24",
                            "rows": [{
                                "kind": "conversation", "id": "a", "conversation_id": "a",
                                "revision": "24", "deleted": true, "payload": {}
                            }]
                        }
                    }),
                    w,
                    cx,
                )
                .unwrap();
                assert!(!v.history.loaded());
                assert!(!v.history_syncing);
                assert_eq!(v.transcript.read(cx).row_count(), 0);
                v.receive(
                    json!({
                        "type": "conversations.changes",
                        "payload": {
                            "generation": "db",
                            "watermark": "24",
                            "rows": [{
                                "kind": "conversation", "id": "a", "conversation_id": "a",
                                "revision": "24", "deleted": true, "payload": {}
                            }]
                        }
                    }),
                    w,
                    cx,
                )
                .unwrap();
                assert_eq!(v.history_cache.len(), 0);

                let reset = |generation| json!({
                    "type":"conversations.reset",
                    "payload":{"reason":"catchup_limit", "generation":generation}
                });
                assert!(v.receive(reset("different"), w, cx).is_err());
                v.receive(reset("db"), w, cx).unwrap();
                assert!(!v.overview.summaries && v.awaiting_live_sync);
                assert!(v.receive(reset("db"), w, cx).is_err());

                v.connect(cx);
                v.live = None;
                assert_eq!(v.history_cache.len(), 0);
            });
        });
    }
}
