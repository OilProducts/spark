//! Check from home, bind confirmation to the selected pairing and both versions.
//! A restart can drop the reply. Repeat only the authenticated version read.
use super::*;
use anyhow::{Context as _, bail};
use futures_util::future::{Either, select};

#[derive(Clone)]
pub(super) enum Desktop {
    Paired(Target),
    #[cfg(all(target_os = "linux", feature = "desktop"))]
    Here,
}

#[derive(Clone)]
pub(super) struct Offer {
    desktop: Desktop,
    current: String,
    version: String,
    active: usize,
}

pub(super) enum Outcome {
    Message(Change),
    Review(Offer),
    #[cfg(all(target_os = "linux", feature = "desktop"))]
    Restart,
}

impl Desktop {
    fn name(&self) -> String {
        match self {
            Self::Paired(Target::Link { link, .. }) => format!(
                "{} · ID {}",
                visible(&link.label),
                link.environment_id.escape_default()
            ),
            Self::Paired(Target::Grant(_)) => unreachable!(),
            #[cfg(all(target_os = "linux", feature = "desktop"))]
            Self::Here => "this GPUI window".to_owned(),
        }
    }

    async fn check(&self, api: &Api) -> Result<Outcome> {
        let (current, version) = match self {
            Self::Paired(target) => {
                let (link, current) = paired(api, target).await?;
                let status = api::json(api.linked_update(link, None)?).await?;
                ensure!(status["current_version"] == current);
                match status["state"]["kind"].as_str() {
                    Some("up_to_date") => (current, None),
                    Some("available") => {
                        let next = status["state"]["version"]
                            .as_str()
                            .context("Missing version")?;
                        ensure!(
                            !next.is_empty()
                                && next != current
                                && next.trim() == next
                                && !next.contains(formatting)
                        );
                        (current, Some(next.to_owned()))
                    }
                    Some("unconfigured") => return Ok(self.unavailable()),
                    _ => bail!("Update check failed"),
                }
            }
            #[cfg(all(target_os = "linux", feature = "desktop"))]
            Self::Here => {
                if !desktop::configured() {
                    return Ok(self.unavailable());
                }
                (
                    spark_http::SPARK_VERSION.to_owned(),
                    desktop::check().await?,
                )
            }
        };
        Ok(match version {
            Some(version) => Outcome::Review(Offer {
                desktop: self.clone(),
                current,
                version,
                active: 0,
            }),
            None => Outcome::Message(Change::Confirmed(format!(
                "Spark {} is up to date on {}.",
                visible(&current),
                self.name()
            ))),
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

    async fn install(&self, api: &Api, executor: &gpui::BackgroundExecutor) -> Result<Outcome> {
        let force = self.active > 0;
        let active = match &self.desktop {
            Desktop::Paired(target) => {
                let (link, current) = paired(api, target).await?;
                ensure!(current == self.current);
                let request = api.linked_update(link, Some((&self.version, force)))?;
                match api::json_with_timeout(request, 600).await {
                    Ok(reply) if reply["kind"] == "blocked_by_active_work" => {
                        let n = reply["active_work"]["active_sessions"]
                            .as_u64()
                            .context("Missing count")?;
                        ensure!(n > 0 && !force);
                        usize::try_from(n)?
                    }
                    Err(e) if api::http_error(&e).is_some_and(|e| e.status.is_client_error()) => {
                        return Ok(Outcome::Message(Change::Unconfirmed(format!(
                            "Update rejected on {}. Check for updates again.",
                            self.desktop.name()
                        ))));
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
            #[cfg(all(target_os = "linux", feature = "desktop"))]
            Desktop::Here => {
                let home = api.home.clone().context("Missing home")?;
                let count = desktop::update(home, &self.version, force).await?;
                if count == 0 {
                    return Ok(Outcome::Restart);
                }
                count
            }
        };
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
            #[cfg(all(target_os = "linux", feature = "desktop"))]
            Desktop::Here if self.api.sharing.is_none() => return,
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
            #[cfg(all(target_os = "linux", feature = "desktop"))]
            Outcome::Restart => return w.remove_window(),
        });
        self.refresh_machines(cx);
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
            let desktop = Desktop::Paired(target.clone());
            let offer = Offer {
                desktop: desktop.clone(),
                current: "1.0.0".into(),
                version: "1.1.0".into(),
                active: 0,
            };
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
