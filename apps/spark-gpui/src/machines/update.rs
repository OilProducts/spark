//! Check from home, bind confirmation to the selected pairing and both versions.
//! A restart can drop the reply. Repeat only the authenticated version read.
use super::*;
use anyhow::{Context as _, bail};
use futures_util::future::{Either, select};

#[derive(Clone)]
pub(super) enum Desktop {
    Paired(Rc<Target>),
    #[cfg(all(not(target_family = "wasm"), feature = "desktop"))]
    Here,
}

#[derive(Clone)]
pub(crate) struct Offer {
    desktop: Desktop,
    current: String,
    version: String,
    active: usize,
    pub(super) notes: Option<String>,
}

pub(super) enum Outcome {
    Message(Change),
    Review(Offer),
}

#[cfg(all(not(target_family = "wasm"), feature = "desktop"))]
fn busy() -> Outcome {
    Outcome::Message(Change::Unconfirmed(
        "A desktop update is already in progress.".into(),
    ))
}

impl Desktop {
    fn name(&self) -> String {
        match self {
            Self::Paired(target) => {
                let Target::Link { link, .. } = target.as_ref() else {
                    unreachable!()
                };
                format!(
                    "{} · ID {}",
                    visible(&link.label),
                    link.environment_id.escape_default()
                )
            }
            #[cfg(all(not(target_family = "wasm"), feature = "desktop"))]
            Self::Here => "this machine".to_owned(),
        }
    }

    async fn check(&self, api: &Api) -> Result<Outcome> {
        let (current, status) = match self {
            Self::Paired(target) => {
                let (link, current) = paired(api, target).await?;
                (current, api::json(api.linked_update(link, None)?).await?)
            }
            #[cfg(all(not(target_family = "wasm"), feature = "desktop"))]
            Self::Here => {
                let Some(updater) = &api.updater else {
                    return Ok(self.unavailable());
                };
                let status = match updater(spark_http::DesktopUpdateAction::Check {}).await {
                    Ok(status) => status,
                    Err(spark_http::DesktopUpdateError::Busy) => return Ok(busy()),
                    Err(_) => bail!("Desktop update check failed"),
                };
                (spark_http::SPARK_VERSION.to_owned(), status)
            }
        };
        ensure!(status["current_version"] == current);
        let state = &status["state"];
        Ok(match state["kind"].as_str() {
            Some("up_to_date") => Outcome::Message(Change::Confirmed(format!(
                "Spark {} is up to date on {}.",
                visible(&current),
                self.name()
            ))),
            Some("available") => {
                let next = state["version"].as_str().context("Missing version")?;
                ensure!(
                    !next.is_empty()
                        && next != current
                        && next.trim() == next
                        && !next.contains(formatting)
                );
                let notes = state["notes"]
                    .as_str()
                    .and_then(|s| {
                        s.lines()
                            .map(|line| line.trim().trim_start_matches('#').trim())
                            .find(|line| !line.is_empty())
                    })
                    .map(|line| visible(&line.chars().take(180).collect::<String>()));
                Outcome::Review(Offer {
                    desktop: self.clone(),
                    current,
                    version: next.to_owned(),
                    active: 0,
                    notes,
                })
            }
            Some("unconfigured") => self.unavailable(),
            _ => bail!("Update check failed"),
        })
    }

    fn unavailable(&self) -> Outcome {
        Outcome::Message(Change::Unconfirmed(format!(
            "Desktop updates are not configured on {}.",
            self.name()
        )))
    }
}

async fn paired<'a>(api: &Api, target: &'a Target) -> Result<(&'a board::Link, String)> {
    let Target::Link { link, server } = target else {
        bail!("No link")
    };
    target.verify(api).await?;
    let home = api::json(api.environment().header("Cache-Control", "no-cache")).await?;
    reader::check_descriptor(&home, server)?;
    // Older hubs can ignore the pairing header on ordinary routes.
    ensure!(home["linked_workspace"] == true);
    let remote = api::json(
        api.linked_read(link, api::LinkedRead::Environment)?
            .header("Cache-Control", "no-cache"),
    )
    .await?;
    reader::check_descriptor(&remote, &link.environment_id)?;
    ensure!(remote["desktop_updates"] == true);
    Ok((link, remote["spark_version"].as_str().unwrap().to_owned()))
}

fn may_be_restarting(reply: &Result<Value>) -> bool {
    match reply {
        Ok(data) => data["kind"] == "restarting",
        Err(error) => match api::http_error(error) {
            Some(http) => matches!(http.status.as_u16(), 502..=504),
            None => error
                .downcast_ref::<reqwest::Error>()
                .is_some_and(|e| !e.is_decode()),
        },
    }
}

impl Offer {
    pub(super) fn review(&self) -> (&'static str, &'static str, &'static str, String) {
        let question = format!(
            "Update Spark on {} from {} to {} and restart?",
            self.desktop.name(),
            visible(&self.current),
            self.version
        );
        let (button, question) = if self.active == 0 {
            ("Install and restart", question)
        } else {
            (
                "Interrupt and restart",
                format!(
                    "Active sessions: {}. Interrupt this work? {question}",
                    self.active
                ),
            )
        };
        (
            button,
            "Cancel desktop update",
            "Save drafts first. Restarting closes Spark and can interrupt work.",
            question,
        )
    }

    pub(super) fn pending(&self) -> String {
        format!(
            "Installing Spark {} on {} and checking for restart…",
            self.version,
            self.desktop.name()
        )
    }

    pub(super) async fn apply(&self, api: &Api, executor: &gpui::BackgroundExecutor) -> Outcome {
        self.install(api, executor).await.unwrap_or_else(|_| {
            Outcome::Message(Change::Unconfirmed(format!(
                "Update unconfirmed on {}. Check the installed version before trying again.",
                self.desktop.name()
            )))
        })
    }

    fn rejected(&self) -> Outcome {
        Outcome::Message(Change::Unconfirmed(format!(
            "Update rejected on {}. Check for updates again.",
            self.desktop.name()
        )))
    }

    async fn install(&self, api: &Api, executor: &gpui::BackgroundExecutor) -> Result<Outcome> {
        let force = self.active > 0;
        let blocked = match &self.desktop {
            Desktop::Paired(target) => {
                let (link, current) = paired(api, target).await?;
                ensure!(current == self.current);
                let request = api.linked_update(link, Some((&self.version, force)))?;
                match api::json_with_timeout(request, 600).await {
                    Ok(reply) if reply["kind"] == "blocked_by_active_work" => reply,
                    Err(e) if api::http_error(&e).is_some_and(|e| e.status.is_client_error()) => {
                        return Ok(self.rejected());
                    }
                    reply => {
                        ensure!(may_be_restarting(&reply));
                        let verify = async {
                            loop {
                                if paired(api, target)
                                    .await
                                    .is_ok_and(|(_, version)| version == self.version)
                                {
                                    break;
                                }
                                executor.timer(Duration::from_secs(2)).await;
                            }
                        };
                        ensure!(matches!(
                            select(Box::pin(verify), executor.timer(Duration::from_secs(90))).await,
                            Either::Left(_)
                        ));
                        return Ok(Outcome::Message(Change::Confirmed(format!(
                            "Verified Spark {} on {}.",
                            self.version,
                            self.desktop.name()
                        ))));
                    }
                }
            }
            #[cfg(all(not(target_family = "wasm"), feature = "desktop"))]
            Desktop::Here => {
                let updater = api.updater.as_ref().context("Updates unavailable")?;
                let result = match updater(spark_http::DesktopUpdateAction::Install {
                    expected_version: self.version.clone(),
                    force_with_active_work: force,
                })
                .await
                {
                    Ok(result) => result,
                    Err(spark_http::DesktopUpdateError::Busy) => return Ok(busy()),
                    Err(spark_http::DesktopUpdateError::StaleVersion) => return Ok(self.rejected()),
                    Err(spark_http::DesktopUpdateError::Failed) => bail!("Desktop update failed"),
                };
                if result["kind"] == "restarting" {
                    return Ok(Outcome::Message(Change::Pending(
                        "Restarting Spark…".into(),
                    )));
                }
                ensure!(result["kind"] == "blocked_by_active_work");
                result
            }
        };
        let active = usize::try_from(
            blocked["active_work"]["active_sessions"]
                .as_u64()
                .context("Missing count")?,
        )?;
        ensure!(active > 0 && !force);
        Ok(Outcome::Review(Self {
            active,
            ..self.clone()
        }))
    }
}

impl Spark {
    pub(super) fn check_desktop(
        &mut self,
        desktop: Desktop,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.machines.as_mut() else {
            return;
        };
        if self.disconnected
            || self.api.remote.is_some()
            || w.has_active_dialog(cx)
            || panel.review.is_some()
            || panel.sharing.is_some()
            || panel.reader.is_some()
            || matches!(self.machine_change, Some(Change::Pending(_)))
        {
            return;
        }
        match &desktop {
            Desktop::Paired(target) if panel.listed(target).is_none() => return,
            #[cfg(all(not(target_family = "wasm"), feature = "desktop"))]
            Desktop::Here if self.api.sharing.is_none() => return,
            #[cfg(all(not(target_family = "wasm"), feature = "desktop"))]
            Desktop::Here => self.update_notice = None,
            _ => {}
        }
        let name = desktop.name();
        let api = self.api.clone();
        *panel = Machines::default();
        self.machine_change = Some(Change::Pending(format!(
            "Checking for desktop updates on {name}…"
        )));
        self.picker_focus.focus(w, cx);
        cx.notify();
        cx.spawn_in(w, async move |this, cx| {
            let outcome = desktop.check(&api).await.unwrap_or_else(|_| {
                Outcome::Message(Change::Unconfirmed(format!(
                    "Could not check {name}. Check the connection and desktop update support."
                )))
            });
            let _ = this.update_in(cx, |v, w, cx| v.finish_update(outcome, w, cx));
        })
        .detach();
    }

    pub(super) fn finish_update(
        &mut self,
        outcome: Outcome,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.machine_change = Some(match outcome {
            Outcome::Review(offer)
                if self.panel_is(Panel::Machines)
                    && !self.disconnected
                    && !w.has_active_dialog(cx) =>
            {
                // Cancel should return to fresh lists even if Machines was reopened during the check.
                self.machine_change = None;
                self.refresh_machines(cx);
                self.show_review(Review::Update(offer), w, cx);
                return;
            }
            Outcome::Review(offer) => Change::Unconfirmed(format!(
                "Update on {} needs confirmation. Check again in Machines.",
                offer.desktop.name()
            )),
            Outcome::Message(message) => message,
        });
        self.refresh_machines(cx);
    }
}

#[cfg(all(not(target_family = "wasm"), feature = "desktop"))]
impl Spark {
    pub(crate) fn watch_updates(&self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.api.updater.is_none() {
            return;
        }
        // Local and paired updates both drain the server before exec or NSIS.
        #[cfg(any(target_os = "linux", windows))]
        cx.spawn_in(_window, async move |this, cx| {
            desktop::RESTART.wait().await;
            let _ = this.update_in(cx, |_, w, _| w.remove_window());
        })
        .detach();

        // GPUI waits for the Mac process to exit before opening the new bundle.
        #[cfg(target_os = "macos")]
        cx.spawn(async move |this, cx| {
            let app = desktop::RESTART.wait().await;
            let _ = this.update(cx, |_, cx| {
                cx.set_restart_path(app.clone());
                cx.restart();
            });
        })
        .detach();

        let api = self.api.clone();
        cx.spawn(async move |this, cx| {
            let Ok(Outcome::Review(offer)) = Desktop::Here.check(&api).await else {
                return;
            };
            let _ = this.update(cx, |v, cx| {
                v.update_notice = Some(offer);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn update_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let offer = self.update_notice.as_ref()?;
        if !self.overview_visible() && !self.chat_visible() {
            return None;
        }
        let colors = ui::colors(cx);
        let label = format!("Spark {} is available", offer.version);
        let busy = self.disconnected || matches!(self.machine_change, Some(Change::Pending(_)));
        Some(
            h_flex()
                .flex_wrap()
                .gap_2()
                .p_2()
                .child(ui::status("desktop-notice", label).text_sm())
                .child(colors.action_button(
                    "review-desktop".into(),
                    "Review update",
                    "Review update",
                    true,
                    busy,
                    cx.listener(|v, _, w, cx| {
                        if w.has_active_dialog(cx)
                            || v.disconnected
                            || matches!(v.machine_change, Some(Change::Pending(_)))
                        {
                            return;
                        }
                        let Some(offer) = v.update_notice.take() else {
                            return;
                        };
                        v.open_overview(w, cx);
                        v.open_machines(w, cx);
                        v.show_review(Review::Update(offer), w, cx);
                    }),
                ))
                .when_some(desktop::notes_url(&offer.version), |bar, url| {
                    bar.child(colors.action_button(
                        "release-notes".into(),
                        "Release notes",
                        "Open release notes",
                        false,
                        false,
                        move |_, _, cx| cx.open_url(&url),
                    ))
                })
                .child(colors.action_button(
                    "dismiss-desktop".into(),
                    "Later",
                    "Dismiss update notice",
                    false,
                    false,
                    cx.listener(|v, _, _, cx| {
                        v.update_notice = None;
                        cx.notify();
                    }),
                ))
                .into_any_element(),
        )
    }
}

#[test]
fn only_a_possible_restart_warrants_polling() {
    assert!(may_be_restarting(&Ok(json!({"kind":"restarting"}))));
    assert!(!may_be_restarting(&Ok(json!({"kind":"unknown"}))));
    for (status, poll) in [
        (409, false),
        (500, false),
        (502, true),
        (503, true),
        (504, true),
    ] {
        let error = api::HttpError {
            status: reqwest::StatusCode::from_u16(status).unwrap(),
            detail: "private".into(),
        };
        assert_eq!(may_be_restarting(&Err(error.into())), poll);
    }
}

#[cfg(test)]
#[gpui::test]
fn updates_keep_exclusive_control_until_confirmation_or_completion(cx: &mut gpui::TestAppContext) {
    cx.update(gpui_component::init);
    cx.add_empty_window().update(|w, cx| {
        let view = cx.new(|cx| Spark::new(Api::offline(), w, cx));
        let _root = cx.new(|cx| gpui_component::Root::new(view.clone(), w, cx));
        view.update(cx, |v, cx| {
            v.live = None;
            v.open_machines(w, cx);
            let panel = v.machines.as_mut().unwrap();
            panel.links.read = None;
            let snapshot = || {
                link_snapshot(json!({"environment_id":"here","links":[{
                    "environment_id":"west","label":"Studio","origin":"https://example.test",
                    "created_at":"2026-01-31T09:05:12Z","link_revision":"first"
                }]}))
                .unwrap()
            };
            let target = snapshot().rows[0].target.clone().unwrap();
            panel.links.result = Some(Ok(snapshot()));
            let desktop = Desktop::Paired(Rc::new(target.clone()));
            let offer = Offer {
                desktop: desktop.clone(),
                current: "1.0.0".into(),
                version: "1.1.0".into(),
                active: 0,
                notes: None,
            };
            #[cfg(feature = "desktop")]
            assert_eq!(
                Offer {
                    desktop: Desktop::Here,
                    ..offer.clone()
                }
                .review()
                .3,
                "Update Spark on this machine from 1.0.0 to 1.1.0 and restart?"
            );
            v.check_desktop(desktop, w, cx);
            for active in [0, 2] {
                // Neither the header nor a stale row action may replace a pending change.
                v.open_sharing("here", w, cx);
                v.review_change(&target, w, cx);
                assert!(matches!(v.machine_change, Some(Change::Pending(_))));
                let panel = v.machines.as_ref().unwrap();
                assert!(panel.sharing.is_none() && panel.review.is_none());
                if active == 0 {
                    v.back_from_machines(w, cx);
                    v.open_machines(w, cx);
                }
                v.finish_update(
                    Outcome::Review(Offer {
                        active,
                        ..offer.clone()
                    }),
                    w,
                    cx,
                );
                if active == 0 {
                    let panel = v.machines.as_mut().unwrap();
                    assert!(panel.links.read.take().is_some());
                    panel.links.result = Some(Ok(snapshot()));
                    let review = panel.review.clone().unwrap();
                    v.confirm_change(&review, w, cx);
                }
            }
            v.back_from_machines(w, cx);
            assert!(v.machines.as_ref().unwrap().links.read.is_some());
            v.machines = None;
            v.live = None;
        });
    });
}
