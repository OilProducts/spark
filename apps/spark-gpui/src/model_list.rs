//! One selection stop per listed model, including when it moves between sections.
use super::*;
use std::collections::HashSet;

fn qualified(label: &str, id: &str) -> String {
    if id.is_empty() || label == id {
        label.into()
    } else {
        format!("{label} ({id})")
    }
}

fn provider_name(disc: &ModelDiscovery, provider: &str) -> String {
    let label = provider_label(Some(disc), provider);
    if !is_native_provider(provider)
        || disc.providers.keys().any(|other| {
            other != provider && provider_label(Some(disc), other).eq_ignore_ascii_case(&label)
        })
    {
        qualified(&label, provider)
    } else {
        label
    }
}

fn listed(scope: PickerScope, disc: &ModelDiscovery) -> Vec<&Model> {
    let mut seen = HashSet::new();
    available_models(scope, disc)
        .filter(|m| seen.insert((&m.provider, &m.id)))
        .collect()
}

// Resolve local identities against this picker only. Taking each match once
// keeps Pinned ahead of Recent without pruning entries hidden in this scope.
fn take_quick<'a>(models: &mut Vec<&'a Model>, keys: &[(String, String)]) -> Vec<&'a Model> {
    keys.iter()
        .filter_map(|(p, id)| {
            let i = models
                .iter()
                .position(|m| m.provider == *p && m.id == *id)?;
            Some(models.remove(i))
        })
        .collect()
}

impl Spark {
    pub(super) fn listed_models(
        &self,
        picker: &ModelPicker,
        trimmed_query: &str,
        loading: bool,
        busy: bool,
        cx: &Context<Self>,
    ) -> (AnyElement, Vec<(String, String)>) {
        let mut choices = Vec::new();
        let c = ui::colors(cx);
        let discovery = self.discovery.as_ref();
        let scope = picker.scope;
        let utility = scope == PickerScope::Utility;
        let query = trimmed_query.to_lowercase();
        let filtering = !query.is_empty();
        let custom_options = custom_candidates(scope, discovery, trimmed_query);
        let mut list = v_flex().id("model-list").gap_2();
        let mut providers: Vec<_> = discovery
            .into_iter()
            .flat_map(|d| &d.providers)
            .filter(|(id, _)| !utility || is_native_provider(id))
            .collect();
        providers.sort_unstable_by_key(|(id, _)| *id);
        if let Some(disc) = discovery.filter(|_| !providers.is_empty()) {
            let mut models = listed(scope, disc);
            let reveal = picker.reveal.take();
            let mut displays = HashSet::new();
            let duplicates: HashSet<_> = models
                .iter()
                .map(|m| (&m.provider, &m.display))
                .filter(|k| !displays.insert(*k))
                .collect();
            let mut group = |heading: String, rows: Vec<&Model>, quick: bool| {
                let mut group = h_flex().flex_wrap().gap_1p5();
                for model in rows {
                    let provider = provider_name(disc, &model.provider);
                    let selected = matches_settings(picker.effective(), &model.provider, &model.id);
                    let inherited = selected && picker.is_inheriting();
                    let key = (model.provider.clone(), model.id.clone());
                    let highlighted =
                        scope == PickerScope::Chat && picker.highlight == choices.len();
                    if scope == PickerScope::Chat {
                        choices.push(key.clone());
                    }
                    let pinned = self.favorites.pinned.contains(&key);
                    let full = qualified(&model.display, &model.id);
                    let mut caption = if duplicates.contains(&(&model.provider, &model.display)) {
                        full.clone()
                    } else {
                        model.display.clone()
                    };
                    if quick {
                        caption = format!("{caption} · {provider}");
                    }
                    if inherited {
                        caption.push_str(" (default)");
                    }
                    let target = format!("{full}, {provider}");
                    let state = if inherited {
                        " (default)"
                    } else if selected {
                        " (selected)"
                    } else {
                        ""
                    };
                    let pin = if pinned { "Unpin" } else { "Pin" };
                    let select = key.clone();
                    group = group.child(
                        h_flex()
                            .max_w_full()
                            .when(highlighted, |el| el.rounded_md().bg(c.selected))
                            // GPUI follows Tab but the same focused button can
                            // move between sections without a focus change.
                            .when(reveal.as_ref() == Some(&key), |row| {
                                let scroll = picker.scroll.clone();
                                row.on_children_prepainted(move |bounds, window, _| {
                                    let Some(button) = bounds.first() else {
                                        return;
                                    };
                                    let viewport = scroll.bounds();
                                    let mut offset = scroll.offset();
                                    if button.top() < viewport.top() {
                                        offset.y += viewport.top() - button.top() + px(28.);
                                    } else if button.bottom() > viewport.bottom() {
                                        offset.y += viewport.bottom() - button.bottom() - px(8.);
                                    } else {
                                        return;
                                    }
                                    scroll.set_offset(offset);
                                    window.request_animation_frame();
                                })
                            })
                            .gap_1()
                            .items_center()
                            .child(div().min_w_0().child(c.choice_button(
                                format!("model-opt:{key:?}"),
                                caption,
                                format!(
                                    "{target}{state}{}",
                                    if highlighted { " (highlighted)" } else { "" }
                                ),
                                selected && !inherited,
                                busy,
                                cx.listener(move |v, _, w, cx| {
                                    v.choose_listed(scope, &select.0, &select.1, None, w, cx)
                                }),
                            )))
                            .child(div().flex_shrink_0().child(c.choice_button(
                                format!("model-pin:{key:?}"),
                                pin,
                                format!("{pin} {target}"),
                                pinned,
                                busy,
                                cx.listener(move |v, _, w, cx| {
                                    v.choose_listed(scope, &key.0, &key.1, Some(!pinned), w, cx)
                                }),
                            ))),
                    );
                }
                v_flex()
                    .gap_1()
                    .child(note_line(c.muted, heading))
                    .child(group)
            };
            if filtering {
                models.retain(|m| {
                    model_matches_query(&provider_label(discovery, &m.provider), m, &query)
                });
                let status = search_status(models.len(), custom_options.len());
                list = list.child(model_status("model-search-status", c.muted, status));
            } else {
                for (title, keys) in [
                    ("Pinned", &self.favorites.pinned),
                    ("Recent", &self.favorites.recent),
                ] {
                    let rows = take_quick(&mut models, keys);
                    if !rows.is_empty() {
                        list = list.child(group(title.into(), rows, true));
                    }
                }
            }
            for (provider, status) in providers {
                let label = provider_name(disc, provider);
                if status["status"] != "available" {
                    if provider_matches_query(provider, &label, &query) {
                        list = list.child(if status["status"] == "checking" {
                            note_line(c.warning, format!("{label} · Checking…"))
                        } else {
                            note_line(c.error, format!("{label} · Unavailable"))
                        });
                    }
                    continue;
                }
                let rows: Vec<_> = models
                    .iter()
                    .copied()
                    .filter(|m| m.provider == *provider)
                    .collect();
                if !rows.is_empty() {
                    list = list.child(group(label, rows, false));
                } else if utility
                    && !filtering
                    && !disc
                        .models
                        .iter()
                        .any(|m| m.provider == *provider && is_eligible_model(scope, m))
                {
                    list = list.child(note_line(c.muted, format!("{label} · No listed models.")));
                }
            }
        } else {
            list = list.child(note_line(
                c.muted,
                if loading {
                    "Checking available models…"
                } else if utility {
                    "No Codex or Claude Code models reported. Use Refresh to check again."
                } else {
                    "No models reported. Use Refresh to check again."
                },
            ));
        }
        if !custom_options.is_empty() {
            let mut row = h_flex().flex_wrap().gap_1p5();
            for (provider, mid) in custom_options {
                let label = provider_label(discovery, provider);
                let selected =
                    picker.custom && matches_settings(picker.effective(), provider, &mid);
                let caption = format!("Use for {label}");
                let a11y = format!("Use unlisted custom model {mid} with {label}");
                row = row.child(c.choice_button(
                    format!("model-custom-{provider}-{mid}"),
                    caption,
                    a11y,
                    selected,
                    busy,
                    cx.listener(move |view, _, w, cx| {
                        if let Some(p) = &mut view.picker {
                            p.select_custom_model(provider, &mid, view.discovery.as_ref());
                            view.apply_chat_choice(w, cx);
                        }
                        cx.notify();
                    }),
                ));
            }
            list = list.child(
                v_flex()
                    .gap_1()
                    .child(note_line(c.warning, "Custom model (unlisted)"))
                    .child(row),
            );
        }

        (list.into_any_element(), choices)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_choices_use_the_first_matching_scoped_row_once() {
        let mut disc = super::super::tests::sample_discovery();
        disc.models.push(Model {
            display: "Second label".into(),
            ..disc.models[0].clone()
        });
        disc.models.push(Model {
            provider: "claude-code".into(),
            ..Default::default()
        });
        disc.providers.insert(
            "acp:codex".into(),
            json!({"label":"Codex","status":"checking"}),
        );
        let pinned = vec![
            ("acp:plain".into(), String::new()),
            ("codex".into(), "unlisted-custom".into()),
            ("acp:offline".into(), "stale".into()),
            ("codex".into(), "gpt-5".into()),
        ];
        let recent = vec![
            ("codex".into(), "gpt-5".into()),
            ("claude-code".into(), "claude-sonnet".into()),
            ("acp:choosy".into(), "alpha".into()),
        ];
        let mut chat = listed(PickerScope::Chat, &disc);
        let pin = take_quick(&mut chat, &pinned);
        assert_eq!(pin.len(), 2);
        assert_eq!(pin[0].id, "");
        assert_eq!(pin[1].display, "GPT-5");
        assert_eq!(take_quick(&mut chat, &recent).len(), 2);
        assert_eq!(chat.len(), 1);
        let mut utility = listed(PickerScope::Utility, &disc);
        assert_eq!(utility.len(), 3);
        assert_eq!(take_quick(&mut utility, &pinned).len(), 1);
        assert_eq!(take_quick(&mut utility, &recent).len(), 1);
        assert_eq!(provider_name(&disc, "codex"), "Codex (codex)");
        assert_eq!(provider_name(&disc, "acp:codex"), "Codex (acp:codex)");
        assert_ne!(qualified("Small", "small"), qualified("Small", "SMALL"));
    }
}
