//! From a command's matches to the request it sends.

use clap::ArgMatches;
use serde_json::{json, Map, Value};
use spark_common::paths::Environment;

use crate::board::{
    split_board_join_target, valid_client_post_id, BOARD_MAX_CLIENT_POST_ID_LEN,
    BOARD_MAX_MESSAGE_BYTES, BOARD_MAX_TEXT_CHARS,
};
use crate::cli::{CONNECTION_PROVIDERS, USAGE_PROVIDERS};
use crate::conversations::new_conversation_id;
use crate::input::{
    env_conversation_handle, env_project_path, json_input, message_input, put, switch_of,
    text_from_flag_or_stdin, value_of, RuntimeStdin,
};
use crate::output::{usage_error, CommandOutput};
use crate::plan::{encode, query};
use crate::{ApiRequestPlan, ConversationAction, HttpMethod, View};

fn request(method: HttpMethod, path: String) -> ApiRequestPlan {
    ApiRequestPlan {
        method,
        environment: None,
        base_url: String::new(),
        target_source: "",
        path,
        body: None,
        view: View::Json,
    }
}

/// Everything that needs no server, JSON inputs included, before a target
/// is resolved.
pub(crate) fn route(
    names: &[&str],
    m: &ArgMatches,
    env: &impl Environment,
    stdin: &mut RuntimeStdin,
) -> Result<ApiRequestPlan, CommandOutput> {
    use HttpMethod::{Delete, Get, Patch, Post, Put};
    let mut id = value_of(m, "id").unwrap_or_default();
    let mut environment = value_of(m, "environment");
    if matches!(names, ["conversation", "read" | "answer"]) && id.contains('@') {
        if environment.is_some() {
            return Err(usage_error("Use either HANDLE@ENV or --environment."));
        }
        let (handle, selector) =
            spark_storage::split_conversation_address(&id).map_err(usage_error)?;
        environment = selector.map(str::to_owned);
        id = handle;
    }
    let enc_id = encode(&id);
    // Local filters and board writes must resolve relative paths at the caller.
    let explicit_project = match (names, value_of(m, "project")) {
        (["board", _] | ["request", "list"], Some(path)) => Some(
            spark_common::paths::normalize_path_with_env(path, env)
                .map_err(|e| usage_error(e.to_string()))?
                .into_os_string()
                .into_string()
                .map_err(|_| usage_error("Project path must be valid UTF-8."))?,
        ),
        (_, path) => path,
    };
    let defaulted_project = explicit_project.clone().or_else(|| {
        environment
            .is_none()
            .then(|| env_project_path(env))
            .flatten()
    });
    let listed_project = if switch_of(m, "all-projects") {
        None
    } else {
        defaulted_project.clone()
    };
    let in_listed_project = query(&[("project_path", listed_project.clone())]);
    let text = switch_of(m, "text");
    let require_project = |command: &str| {
        defaulted_project.clone().ok_or_else(|| {
            if environment.is_some() {
                return usage_error(format!(
                    "{command} requires --project <PATH> on the destination."
                ));
            }
            usage_error(format!(
                "{command} requires --project <PATH> (or {}).",
                spark_common::project::PROJECT_PATH_ENV
            ))
        })
    };
    let body = |body: Map<String, Value>| Some(Value::Object(body));
    let conversation_fields = |body: &mut Map<String, Value>| {
        put(
            body,
            "provider",
            value_of(m, "provider").map(|provider| provider.to_lowercase()),
        );
        put(body, "model", value_of(m, "model"));
        put(body, "reasoning_effort", value_of(m, "effort"));
        put(body, "chat_mode", value_of(m, "mode"));
    };
    let by_handle =
        |handle: &str| format!("/workspace/api/conversations/by-handle/{}", encode(handle));
    let text_or_json = |view: View| if text { view } else { View::Json };
    let i64_opt = |key: &str| {
        m.try_get_one::<i64>(key)
            .ok()
            .flatten()
            .map(|value| value.to_string())
    };
    let providers = |endpoint: &'static str, all: &[&str]| ApiRequestPlan {
        view: View::Providers {
            providers: value_of(m, "provider")
                .map(|provider| vec![provider])
                .unwrap_or_else(|| all.iter().map(|provider| provider.to_string()).collect()),
            endpoint,
            text,
        },
        ..request(Get, "/workspace/api".to_string())
    };
    let mut plan = match names {
        ["conversation", "list"] => ApiRequestPlan {
            view: if text {
                View::ConversationListText
            } else {
                View::Json
            },
            ..request(
                Get,
                format!("/workspace/api/projects/conversations{in_listed_project}"),
            )
        },
        ["conversation", "read"] => {
            let q = query(&[
                (
                    "limit",
                    m.try_get_one::<u64>("last")
                        .ok()
                        .flatten()
                        .map(|last| last.to_string()),
                ),
                ("before", value_of(m, "before")),
            ]);
            ApiRequestPlan {
                view: if text {
                    View::ConversationReadText
                } else {
                    View::Json
                },
                ..request(Get, format!("{}{q}", by_handle(&id)))
            }
        }
        ["conversation", "create"] => {
            let explicit_from = value_of(m, "from");
            let detached = switch_of(m, "detached");
            if explicit_from.is_some() && value_of(m, "message").is_none() {
                return Err(usage_error(
                    "spark conversation create --from requires --message.",
                ));
            }
            let message = message_input(m, stdin)?;
            let sender = message.as_ref().and_then(|_| {
                explicit_from
                    .or_else(|| (!detached).then(|| env_conversation_handle(env)).flatten())
            });
            match (message, sender) {
                (Some(message), None) if environment.is_none() => {
                    let mut turn = Map::new();
                    put(&mut turn, "message", Some(message));
                    put(&mut turn, "project_path", defaulted_project.clone());
                    conversation_fields(&mut turn);
                    let conversation_id = new_conversation_id(defaulted_project.as_deref());
                    ApiRequestPlan {
                        body: body(turn),
                        ..request(
                            Post,
                            format!(
                                "/workspace/api/conversations/{}/turns",
                                encode(&conversation_id)
                            ),
                        )
                    }
                }
                (message, sender) => {
                    let mut create = Map::new();
                    put(&mut create, "environment", environment.clone());
                    if environment.is_some()
                        && (detached || (message.is_some() && sender.is_none()))
                    {
                        create.insert("detached".into(), json!(true));
                    }
                    put(&mut create, "project_path", defaulted_project.clone());
                    conversation_fields(&mut create);
                    put(&mut create, "message", message);
                    put(&mut create, "from_conversation_handle", sender);
                    ApiRequestPlan {
                        body: body(create),
                        ..request(Post, "/workspace/api/conversations".to_string())
                    }
                }
            }
        }
        ["conversation", "settings"] => {
            let Some(handle) = value_of(m, "id").or_else(|| env_conversation_handle(env)) else {
                return Err(usage_error(format!(
                    "spark conversation settings requires <HANDLE> (or {}).",
                    spark_common::project::CONVERSATION_HANDLE_ENV
                )));
            };
            let has_json = m.contains_id("json");
            let mut update = json_input(m, "json", stdin)?.unwrap_or_default();
            conversation_fields(&mut update);
            if has_json && update.is_empty() {
                return Err(usage_error(
                    "spark conversation settings --json requires at least one setting field to change.",
                ));
            }
            // Without changes it reads the settings from the handle's page.
            let (method, update) = match update.is_empty() {
                true => (Get, None),
                false => (Put, body(update)),
            };
            ApiRequestPlan {
                body: update,
                view: View::Conversation(ConversationAction::Settings),
                ..request(method, by_handle(&handle))
            }
        }
        ["conversation", "interrupt"] => ApiRequestPlan {
            view: View::Conversation(ConversationAction::Interrupt),
            ..request(Post, by_handle(&id))
        },
        ["conversation", "retry"] => ApiRequestPlan {
            view: View::Conversation(ConversationAction::Retry {
                turn_id: value_of(m, "turn"),
            }),
            ..request(Post, by_handle(&id))
        },
        ["conversation", "delete"] => ApiRequestPlan {
            view: View::Conversation(ConversationAction::Delete),
            ..request(Delete, by_handle(&id))
        },
        ["conversation", "answer"] => {
            let mut answer = Map::new();
            if let Some(answers) = json_input(m, "answers", stdin)? {
                answer.insert("answers".to_string(), Value::Object(answers));
            } else if let Some(form) = json_input(m, "form", stdin)? {
                answer.insert("form".to_string(), Value::Object(form));
            }
            ApiRequestPlan {
                body: body(answer),
                view: View::Conversation(ConversationAction::Answer {
                    request_id: value_of(m, "request"),
                    value: value_of(m, "option").or_else(|| value_of(m, "text")),
                }),
                ..request(Post, by_handle(&id))
            }
        }
        ["conversation", "instructions"] => {
            if id.contains('@') {
                return Err(usage_error(
                    "spark conversation instructions supports only local conversations.",
                ));
            }
            let instructions = if switch_of(m, "clear") {
                String::new()
            } else {
                message_input(m, stdin)?.unwrap_or_default()
            };
            ApiRequestPlan {
                body: Some(json!({ "instructions": instructions })),
                view: View::Conversation(ConversationAction::Instructions),
                ..request(Put, by_handle(&id))
            }
        }
        ["models"] => {
            let q = query(&[
                ("project_path", defaulted_project.clone()),
                (
                    "refresh",
                    switch_of(m, "refresh").then(|| "true".to_string()),
                ),
            ]);
            ApiRequestPlan {
                view: if text { View::ModelsText } else { View::Json },
                ..request(Get, format!("/workspace/api/projects/chat-models{q}"))
            }
        }
        ["board", command @ ("list" | "search")] => {
            let project = require_project(&format!("spark board {command}"))?;
            if id.chars().count() > BOARD_MAX_TEXT_CHARS || id.contains('\0') {
                return Err(usage_error(format!(
                    "Board search query must be at most {BOARD_MAX_TEXT_CHARS} characters without null characters."
                )));
            }
            let q = query(&[
                ("project_path", Some(project)),
                ("q", (*command == "search").then_some(id)),
                ("limit", i64_opt("limit")),
                ("before", i64_opt("before")),
            ]);
            ApiRequestPlan {
                view: text_or_json(View::BoardListText),
                ..request(Get, format!("/workspace/api/board{q}"))
            }
        }
        ["board", "read"] => {
            let board_project = require_project("spark board read")?;
            let topic_id = *m.get_one::<i64>("id").expect("clap validated topic id");
            let q = query(&[
                ("project_path", Some(board_project)),
                ("last", i64_opt("last")),
                ("before", i64_opt("before")),
                ("after", i64_opt("after")),
            ]);
            ApiRequestPlan {
                view: text_or_json(View::BoardReadText),
                ..request(Get, format!("/workspace/api/board/{topic_id}{q}"))
            }
        }
        ["board", command @ ("post" | "reply")] => {
            let project = require_project(&format!("spark board {command}"))?;
            let message = message_input(m, stdin)?.expect("clap requires --message");
            if message.len() > BOARD_MAX_MESSAGE_BYTES || message.contains('\0') {
                return Err(usage_error(format!(
                    "Board message must be at most {BOARD_MAX_MESSAGE_BYTES} bytes of UTF-8 without null characters."
                )));
            }
            let mut fields = json!({"project_path": project, "message": message});
            if let Some(key) = value_of(m, "board-key") {
                fields["board_key"] = json!(key);
            }
            if let Some(client_post_id) = value_of(m, "client-post-id") {
                if !valid_client_post_id(&client_post_id) {
                    return Err(usage_error(format!(
                        "--client-post-id must be 1 to {BOARD_MAX_CLIENT_POST_ID_LEN} ASCII letters, digits, '.', '-', or '_'."
                    )));
                }
                fields["client_post_id"] = json!(client_post_id);
            }
            let (path, view) = if *command == "post" {
                let subject = value_of(m, "subject").expect("clap requires --subject");
                if subject.chars().count() > BOARD_MAX_TEXT_CHARS
                    || subject.chars().any(char::is_control)
                {
                    return Err(usage_error(format!(
                        "Board topic subject must be a single line of 1 to {BOARD_MAX_TEXT_CHARS} characters."
                    )));
                }
                fields["subject"] = json!(subject);
                ("/workspace/api/board".to_string(), View::BoardPostText)
            } else {
                let topic_id = *m.get_one::<i64>("id").expect("clap validated topic id");
                (
                    format!("/workspace/api/board/{topic_id}/replies"),
                    View::BoardReplyText { topic_id },
                )
            };
            ApiRequestPlan {
                body: Some(fields),
                view: text_or_json(view),
                ..request(Post, path)
            }
        }
        ["board", "follow"] => {
            let topic_id = *m.get_one::<i64>("id").expect("clap validated topic id");
            let Some(handle) = env_conversation_handle(env) else {
                return Err(usage_error(format!(
                    "spark board follow requires {}.",
                    spark_common::project::CONVERSATION_HANDLE_ENV
                )));
            };
            if handle.contains('@') {
                return Err(usage_error(
                    "spark board follow supports only a local conversation.",
                ));
            }
            ApiRequestPlan {
                view: View::Conversation(ConversationAction::FollowBoardTopic {
                    topic_id,
                    expected_project: explicit_project.clone(),
                    text,
                }),
                ..request(Post, by_handle(&handle))
            }
        }
        ["board", "join"] => {
            let project = require_project("spark board join")?;
            let (remote_project, target_env) = split_board_join_target(&id).map_err(usage_error)?;
            ApiRequestPlan {
                body: Some(json!({
                    "project_path": project,
                    "environment": target_env,
                    "project": remote_project,
                })),
                view: text_or_json(View::BoardJoinText),
                ..request(Put, "/workspace/api/board/binding".to_string())
            }
        }
        ["board", "leave"] => {
            let project = require_project("spark board leave")?;
            let q = query(&[("project_path", Some(project))]);
            ApiRequestPlan {
                view: text_or_json(View::BoardLeaveText),
                ..request(Delete, format!("/workspace/api/board/binding{q}"))
            }
        }
        ["board", "status"] => {
            let project = require_project("spark board status")?;
            let q = query(&[("project_path", Some(project))]);
            ApiRequestPlan {
                view: text_or_json(View::BoardStatusText),
                ..request(Get, format!("/workspace/api/board/binding{q}"))
            }
        }
        ["inbox"] => ApiRequestPlan {
            view: View::Inbox {
                project: explicit_project.clone(),
                text,
            },
            ..request(Get, "/workspace/api/attention".to_string())
        },
        ["usage"] => providers("usage", USAGE_PROVIDERS),
        ["connection"] => providers("connection", CONNECTION_PROVIDERS),
        ["project", "register"] => {
            let mut project = Map::new();
            put(&mut project, "project_path", Some(id.clone()));
            ApiRequestPlan {
                body: body(project),
                ..request(Post, "/workspace/api/projects/register".to_string())
            }
        }
        ["project", "delete"] => request(
            Delete,
            format!(
                "/workspace/api/projects{}",
                query(&[("project_path", Some(id.clone()))])
            ),
        ),
        ["project", "metadata"] => {
            let Some(directory) = value_of(m, "id").or_else(|| env_project_path(env)) else {
                return Err(usage_error(format!(
                    "spark project metadata requires <PATH> (or {}).",
                    spark_common::project::PROJECT_PATH_ENV
                )));
            };
            ApiRequestPlan {
                view: text_or_json(View::ProjectMetadataText),
                ..request(
                    Get,
                    format!(
                        "/workspace/api/projects/metadata{}",
                        query(&[("directory", Some(directory))])
                    ),
                )
            }
        }
        ["project", "state"] => {
            let mut state = Map::new();
            put(&mut state, "project_path", Some(id.clone()));
            if let Some(favorite) = m.try_get_one::<bool>("favorite").ok().flatten() {
                state.insert("is_favorite".to_string(), Value::Bool(*favorite));
            }
            ApiRequestPlan {
                body: body(state),
                ..request(Patch, "/workspace/api/projects/state".to_string())
            }
        }
        ["project", "list"] => ApiRequestPlan {
            view: if text {
                View::ProjectListText
            } else {
                View::Json
            },
            ..request(Get, "/workspace/api/projects".to_string())
        },
        ["request", "list"] => {
            let session = env_conversation_handle(env);
            let filter = |key| match value_of(m, key) {
                Some(handle) if handle == "self" => session.clone().map(Some).ok_or_else(|| {
                    usage_error("The handle self requires SPARK_CONVERSATION_HANDLE.")
                }),
                handle => Ok(handle),
            };
            let from = filter("from")?;
            let to = filter("to")?;
            let mut conversation = filter("conversation")?;
            if from.is_none()
                && to.is_none()
                && explicit_project.is_none()
                && conversation.is_none()
            {
                conversation = session;
            }
            if [&from, &to, &conversation]
                .into_iter()
                .flatten()
                .any(|h| h.contains('@'))
            {
                return Err(usage_error("Requests support only local conversations."));
            }
            let filters = query(&[
                ("from", from),
                ("to", to),
                ("project_path", explicit_project),
                ("conversation_handle", conversation),
                ("all", switch_of(m, "all").then(|| "true".to_string())),
            ]);
            request(
                Get,
                format!("/workspace/api/conversation-requests{filters}"),
            )
        }
        ["send"] if value_of(m, "at").is_some() => {
            let run_at = value_of(m, "at").unwrap_or_default();
            if value_of(m, "request").is_some() {
                return Err(usage_error(
                    "spark send --at cannot be used with --request.",
                ));
            }
            if value_of(m, "from").is_some() {
                return Err(usage_error(
                    "spark send --at cannot be used with --from; it schedules only for the current conversation.",
                ));
            }
            let to = value_of(m, "to").unwrap_or_default();
            if to.contains('@') {
                return Err(usage_error(
                    "spark send --at supports only the current local conversation (--to self).",
                ));
            }
            if to != "self" {
                return Err(usage_error("spark send --at requires --to self."));
            }
            let source = json!({"kind": "once", "run_at": run_at});
            let source = spark_storage::normalize_trigger_source_payload(
                "schedule",
                source.as_object().unwrap(),
            )
            .map_err(|error| usage_error(format!("Invalid --at timestamp: {error}")))?;
            let Some(handle) = env_conversation_handle(env) else {
                return Err(usage_error(format!(
                    "spark send --at requires {}.",
                    spark_common::project::CONVERSATION_HANDLE_ENV
                )));
            };
            if handle.contains('@') {
                return Err(usage_error(
                    "spark send --at supports only a local conversation.",
                ));
            }
            let Some(message) = message_input(m, stdin)? else {
                return Err(usage_error("spark send --at requires --message."));
            };
            ApiRequestPlan {
                body: Some(json!({
                    "name": "Scheduled self-message",
                    "enabled": true,
                    "source_type": "schedule",
                    "source": source,
                    "action": {
                        "mode": "conversation",
                        "message": message,
                    },
                })),
                view: View::Conversation(ConversationAction::ScheduleSelfMessage),
                ..request(Post, by_handle(&handle))
            }
        }
        ["send"] | ["request", "create" | "resolve" | "withdraw"] => {
            let Some(from) = value_of(m, "from").or_else(|| env_conversation_handle(env)) else {
                return Err(usage_error(format!(
                    "spark {} requires --from <HANDLE> (or SPARK_CONVERSATION_HANDLE).",
                    names.join(" ")
                )));
            };
            let to = value_of(m, "to");
            let request_id = value_of(m, "request");
            if (names[0] == "request" || request_id.is_some())
                && (from.contains('@')
                    || id.contains('@')
                    || to.as_ref().is_some_and(|h| h.contains('@'))
                    || request_id.as_ref().is_some_and(|id| id.contains('@')))
            {
                return Err(usage_error("Requests support only local conversations."));
            }
            let mut fields = Map::new();
            put(&mut fields, "conversation_handle", Some(from));
            put(&mut fields, "message", message_input(m, stdin)?);
            let path = match names {
                ["send"] => {
                    put(&mut fields, "request_id", request_id);
                    format!("{}/messages", by_handle(&to.unwrap_or_default()))
                }
                ["request", "create"] => {
                    put(&mut fields, "to", to);
                    "/workspace/api/conversation-requests".to_string()
                }
                _ => {
                    let status = if names[1] == "resolve" {
                        "resolved"
                    } else {
                        "withdrawn"
                    };
                    fields.insert("status".into(), json!(status));
                    format!("/workspace/api/conversation-requests/{enc_id}")
                }
            };
            ApiRequestPlan {
                body: body(fields),
                ..request(Post, path)
            }
        }
        ["trigger", "list"] => ApiRequestPlan {
            view: if text {
                View::TriggerListText
            } else {
                View::Json
            },
            ..request(Get, format!("/workspace/api/triggers{in_listed_project}"))
        },
        ["trigger", "issues"] => ApiRequestPlan {
            view: text_or_json(View::TriggerIssuesText),
            ..request(
                Get,
                format!("/workspace/api/trigger-issues{in_listed_project}"),
            )
        },
        ["trigger", "get"] => {
            let trigger_project = require_project("spark trigger get")?;
            ApiRequestPlan {
                view: if text { View::TriggerText } else { View::Json },
                ..request(
                    Get,
                    format!(
                        "/workspace/api/triggers/{enc_id}{}",
                        query(&[("project_path", Some(trigger_project))])
                    ),
                )
            }
        }
        ["trigger", "create"] => {
            let trigger_project = require_project("spark trigger create")?;
            let mut fields = json_input(m, "json", stdin)?.unwrap_or_default();
            put(&mut fields, "project_path", Some(trigger_project));
            ApiRequestPlan {
                body: body(fields),
                ..request(Post, "/workspace/api/triggers".to_string())
            }
        }
        ["trigger", "update"] => {
            let trigger_project = require_project("spark trigger update")?;
            let fields = json_input(m, "json", stdin)?.unwrap_or_default();
            ApiRequestPlan {
                body: body(fields),
                ..request(
                    Patch,
                    format!(
                        "/workspace/api/triggers/{enc_id}{}",
                        query(&[("project_path", Some(trigger_project))])
                    ),
                )
            }
        }
        ["trigger", "delete"] => {
            let trigger_project = require_project("spark trigger delete")?;
            let query = query(&[
                ("project_path", Some(trigger_project)),
                ("expected_revision", value_of(m, "expected-revision")),
            ]);
            request(Delete, format!("/workspace/api/triggers/{enc_id}{query}"))
        }
        ["settings", "get"] => {
            let conversation_handle = value_of(m, "conversation");
            let conversation_id = value_of(m, "conversation-id");
            let client_id = value_of(m, "client");
            let settings_project = if conversation_id.is_some() {
                defaulted_project.clone()
            } else {
                explicit_project.clone()
            };
            let query = query(&[
                ("project_path", settings_project),
                ("conversation_handle", conversation_handle),
                ("conversation_id", conversation_id),
                ("client_id", client_id),
            ]);
            request(Get, format!("/workspace/api/settings{query}"))
        }
        ["settings", leaf] => {
            let settings = body(json_input(m, "json", stdin)?.unwrap_or_default());
            ApiRequestPlan {
                body: settings,
                ..match *leaf {
                    "set" => request(Patch, "/workspace/api/settings".to_string()),
                    _ => request(Post, "/workspace/api/settings/validate".to_string()),
                }
            }
        }
        ["environment", "show"] => request(Get, "/environment".to_string()),
        ["environment", "sharing", "show"] => request(Get, "/environment/sharing".to_string()),
        ["environment", "sharing", "enable"] => ApiRequestPlan {
            body: Some(json!({"enabled": true, "confirmed": true})),
            ..request(Put, "/environment/sharing".to_string())
        },
        ["environment", "sharing", "disable"] => ApiRequestPlan {
            body: Some(json!({"enabled": false})),
            ..request(Put, "/environment/sharing".to_string())
        },
        ["environment", "invite"] => {
            let mut invite = Map::new();
            put(&mut invite, "label", value_of(m, "label"));
            ApiRequestPlan {
                body: body(invite),
                ..request(Post, "/environment/invites".to_string())
            }
        }
        ["environment", "pair-code"] => {
            let mut code = Map::new();
            put(&mut code, "label", value_of(m, "label"));
            ApiRequestPlan {
                body: body(code),
                ..request(Post, "/workspace/api/environment/pairing-codes".to_string())
            }
        }
        ["environment", "tokens", "list"] => {
            request(Get, "/workspace/api/environment/tokens".to_string())
        }
        ["environment", "tokens", "revoke"] => request(
            Post,
            format!("/workspace/api/environment/tokens/{enc_id}/revoke"),
        ),
        ["environment", "link", "add"] => {
            let mut link = Map::new();
            put(
                &mut link,
                "invite",
                text_from_flag_or_stdin(m, "invite", stdin)?,
            );
            for (flag, key) in [
                ("origin", "origin"),
                ("expected-id", "expected_id"),
                ("code", "code"),
                ("label", "label"),
                ("cert-sha256", "cert_sha256"),
            ] {
                put(&mut link, key, value_of(m, flag));
            }
            ApiRequestPlan {
                body: body(link),
                ..request(Post, "/workspace/api/environments/links".to_string())
            }
        }
        ["environment", "link", "list"] => {
            request(Get, "/workspace/api/environments/links".to_string())
        }
        ["environment", "link", "projects"] => request(
            Get,
            format!("/workspace/api/environments/links/{enc_id}/projects"),
        ),
        ["environment", "link", "remove"] => request(
            Delete,
            format!("/workspace/api/environments/links/{enc_id}"),
        ),
        _ => {
            return Err(usage_error(format!(
                "Unknown command: spark {}",
                names.join(" ")
            )))
        }
    };
    if matches!(names, ["conversation", "read" | "list" | "answer"]) {
        plan.environment = environment;
    }
    Ok(plan)
}
