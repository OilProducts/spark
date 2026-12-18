//! From a command's matches to the request it sends.

use clap::ArgMatches;
use serde_json::{json, Map, Value};
use spark_common::paths::Environment;

use crate::cli::{CONNECTION_PROVIDERS, USAGE_PROVIDERS};
use crate::conversations::new_conversation_id;
use crate::input::{
    env_conversation_handle, env_mission_id, env_project_path, env_run_id, json_input, launch_body,
    message_input, model_fields, put, switch_of, text_from_flag_or_stdin, value_of, RuntimeStdin,
};
use crate::output::{usage_error, CommandOutput};
use crate::plan::{encode, encode_path_segments, query};
use crate::{ApiRequestPlan, ConversationAction, Hint, HttpMethod, View};

pub(crate) enum Route {
    Api(ApiRequestPlan),
    ValidateDir {
        dir: String,
        project: Option<String>,
        text: bool,
    },
}

fn request(method: HttpMethod, path: String) -> ApiRequestPlan {
    ApiRequestPlan {
        method,
        environment: None,
        base_url: String::new(),
        target_source: "",
        path,
        body: None,
        view: View::Json,
        hint: None,
    }
}

/// Everything that needs no server, JSON inputs included, before a target
/// is resolved.
pub(crate) fn route(
    names: &[&str],
    m: &ArgMatches,
    env: &impl Environment,
    stdin: &mut RuntimeStdin,
) -> Result<Route, CommandOutput> {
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
    let explicit_project = value_of(m, "project");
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
    let in_defaulted_project = query(&[("project_path", defaulted_project.clone())]);
    let in_listed_project = query(&[("project_path", listed_project.clone())]);
    let text = switch_of(m, "text");
    let flow_hint = |name: String, project: Option<String>, conversation: Option<String>| {
        Some(Hint::Flow {
            name,
            project,
            conversation,
        })
    };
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
        ["flow", "list"] => {
            let path = match value_of(m, "environment") {
                Some(environment) => format!(
                    "/workspace/api/environments/links/{}/flows{}",
                    encode(&environment),
                    query(&[("project_path", explicit_project.clone())])
                ),
                None => format!("/workspace/api/flows{in_defaulted_project}"),
            };
            ApiRequestPlan {
                view: if text { View::FlowListText } else { View::Json },
                ..request(Get, path)
            }
        }
        ["flow", "get"] => {
            let environment = value_of(m, "environment");
            let path = match environment.as_deref() {
                Some(environment) => format!(
                    "/workspace/api/environments/links/{}/flows/{enc_id}/files{}",
                    encode(environment),
                    query(&[("project_path", explicit_project.clone())])
                ),
                None => format!("/workspace/api/flows/{enc_id}/files{in_defaulted_project}"),
            };
            ApiRequestPlan {
                view: if switch_of(m, "inputs") {
                    View::FlowInputs
                } else if text {
                    View::FlowFilesText
                } else {
                    View::Json
                },
                hint: environment
                    .is_none()
                    .then(|| flow_hint(id.clone(), defaulted_project.clone(), None))
                    .flatten(),
                ..request(Get, path)
            }
        }
        ["flow", "validate"] => match value_of(m, "dir") {
            Some(dir) => {
                return Ok(Route::ValidateDir {
                    dir,
                    project: explicit_project,
                    text,
                })
            }
            None => ApiRequestPlan {
                view: View::Validation { text },
                hint: flow_hint(id.clone(), defaulted_project.clone(), None),
                ..request(
                    Get,
                    format!("/workspace/api/flows/{enc_id}/validate{in_defaulted_project}"),
                )
            },
        },
        ["run", "start"] => {
            let explicit_conversation = value_of(m, "conversation");
            let detached = switch_of(m, "detached");
            if environment.is_none()
                && explicit_conversation.is_some()
                && explicit_project.is_some()
            {
                return Err(usage_error(
                    "spark run start takes --conversation or --project, not both: a run started from a conversation runs in that conversation's project, under its mission or role budget. Drop --project.",
                ));
            }
            let conversation = explicit_conversation.or_else(|| {
                (!detached && (environment.is_some() || explicit_project.is_none()))
                    .then(|| env_conversation_handle(env))
                    .flatten()
            });
            if environment.is_some() {
                let q = query(&[
                    (
                        "project_path",
                        Some(require_project("run start --environment")?),
                    ),
                    ("conversation_handle", conversation),
                    ("detached", detached.then(|| "true".to_string())),
                ]);
                return Ok(Route::Api(ApiRequestPlan {
                    body: body(launch_body(m, stdin)?),
                    environment,
                    ..request(Post, format!("/workspace/api/runs/launch{q}"))
                }));
            }
            let launch_project = if conversation.is_some() {
                None
            } else {
                defaulted_project.clone()
            };
            if conversation.is_none() && launch_project.is_none() {
                return Err(usage_error(if detached {
                    "spark run start --detached requires --project <PATH> (or SPARK_PROJECT_PATH)."
                } else {
                    "spark run start requires --conversation <HANDLE> (or SPARK_CONVERSATION_HANDLE) or --project <PATH> (or SPARK_PROJECT_PATH)."
                }));
            }
            let mut launch = launch_body(m, stdin)?;
            let path = match &conversation {
                Some(handle) => format!(
                    "/workspace/api/conversations/by-handle/{}/flow-run-requests",
                    encode(handle)
                ),
                None => {
                    put(&mut launch, "project_path", launch_project.clone());
                    "/workspace/api/runs/launch".to_string()
                }
            };
            ApiRequestPlan {
                body: body(launch),
                hint: flow_hint(
                    value_of(m, "flow").unwrap_or_default(),
                    launch_project,
                    conversation,
                ),
                ..request(Post, path)
            }
        }
        ["run", "list"] => request(Get, format!("/attractor/runs{in_listed_project}")),
        ["run", "cancel"] => request(Post, format!("/attractor/pipelines/{enc_id}/cancel")),
        ["run", "retry"] => {
            let mut retry = Map::new();
            put(
                &mut retry,
                "conversation_handle",
                value_of(m, "conversation").or_else(|| env_conversation_handle(env)),
            );
            ApiRequestPlan {
                body: body(retry),
                hint: Some(Hint::Retry { run_id: id.clone() }),
                ..request(Post, format!("/workspace/api/runs/{enc_id}/retry"))
            }
        }
        ["run", "continue"] => {
            let flow = value_of(m, "flow");
            let mode = if flow.is_some() {
                "flow_name"
            } else {
                "snapshot"
            };
            let detached = switch_of(m, "detached");
            let conversation = value_of(m, "conversation").or_else(|| {
                (!detached && explicit_project.is_none())
                    .then(|| env_conversation_handle(env))
                    .flatten()
            });
            let mut resume = Map::new();
            put(&mut resume, "start_node", value_of(m, "from"));
            put(&mut resume, "flow_source_mode", Some(mode.to_string()));
            put(&mut resume, "flow_name", flow.clone());
            put(&mut resume, "project_path", explicit_project.clone());
            put(&mut resume, "conversation_handle", conversation.clone());
            model_fields(&mut resume, m);
            ApiRequestPlan {
                body: body(resume),
                hint: flow.and_then(|name| flow_hint(name, explicit_project.clone(), conversation)),
                ..request(Post, format!("/workspace/api/runs/{enc_id}/continue"))
            }
        }
        ["run", "events"] => {
            let after = m.try_get_one::<u64>("after").ok().flatten().copied();
            let cursor = after
                .map(|after| format!("&run_sequence={after}"))
                .unwrap_or_default();
            ApiRequestPlan {
                view: View::Events {
                    run_id: id.clone(),
                    after,
                    text,
                    until_done: switch_of(m, "until-done"),
                },
                ..request(
                    Get,
                    format!("/workspace/api/live/events?run_id={enc_id}{cursor}"),
                )
            }
        }
        ["run", "questions"] => request(Get, format!("/attractor/pipelines/{enc_id}/questions")),
        ["run", "answer"] => {
            let mut answer = Map::new();
            if let Some(form) = json_input(m, "form", stdin)? {
                answer.insert("form".to_string(), Value::Object(form));
            } else {
                put(
                    &mut answer,
                    "selected_value",
                    value_of(m, "option").or_else(|| value_of(m, "text")),
                );
            }
            put(&mut answer, "note", value_of(m, "note"));
            match value_of(m, "question") {
                Some(question) => ApiRequestPlan {
                    body: body(answer),
                    view: View::AnswerOnce {
                        check_command: format!("spark run questions {id}"),
                    },
                    ..request(
                        Post,
                        format!(
                            "/attractor/pipelines/{enc_id}/questions/{}/answer",
                            encode(&question)
                        ),
                    )
                },
                None => ApiRequestPlan {
                    body: body(answer),
                    view: View::AnswerOpenRunQuestion { run_id: id.clone() },
                    ..request(Post, format!("/attractor/pipelines/{enc_id}/questions"))
                },
            }
        }
        ["run", leaf @ ("get" | "journal" | "context" | "artifacts" | "steer" | "transcript" | "result"
        | "checkpoint")] => {
            let Some(run_id) = value_of(m, "id")
                .or_else(|| environment.is_none().then(|| env_run_id(env)).flatten())
            else {
                if environment.is_some() {
                    return Err(usage_error(format!(
                        "spark run {leaf} requires <RUN_ID> on the destination."
                    )));
                }
                return Err(usage_error(format!(
                    "spark run {leaf} requires <RUN_ID> (or {}).",
                    spark_common::project::RUN_ID_ENV
                )));
            };
            let path = format!("/attractor/pipelines/{}", encode(&run_id));
            match *leaf {
                "get" => request(Get, path),
                "journal" => {
                    let q = query(&[
                        (
                            "limit",
                            m.try_get_one::<u64>("limit")
                                .ok()
                                .flatten()
                                .map(|limit| limit.to_string()),
                        ),
                        (
                            "before_sequence",
                            m.try_get_one::<u64>("before")
                                .ok()
                                .flatten()
                                .map(|before| before.to_string()),
                        ),
                    ]);
                    request(Get, format!("{path}/journal{q}"))
                }
                "context" => request(Get, format!("{path}/context")),
                "artifacts" => match value_of(m, "path") {
                    Some(artifact_path) => ApiRequestPlan {
                        view: View::RawText,
                        ..request(
                            Get,
                            format!("{path}/artifacts/{}", encode_path_segments(&artifact_path)),
                        )
                    },
                    None => request(Get, format!("{path}/artifacts")),
                },
                "steer" => {
                    let mut steer = Map::new();
                    put(&mut steer, "message", value_of(m, "message"));
                    put(&mut steer, "target_node_id", value_of(m, "node"));
                    put(&mut steer, "target_run_id", value_of(m, "target-run"));
                    ApiRequestPlan {
                        body: body(steer),
                        view: View::RunSteer,
                        ..request(Post, format!("{path}/steer"))
                    }
                }
                "transcript" => {
                    let number = |id: &str| m.try_get_one::<u64>(id).ok().flatten().copied();
                    ApiRequestPlan {
                        view: if text {
                            View::RunTranscriptText
                        } else {
                            View::Json
                        },
                        ..request(
                            Get,
                            format!(
                                "{path}/executions/{}/{}-{}/transcript",
                                encode(&value_of(m, "node").unwrap_or_default()),
                                number("stage").unwrap_or_default(),
                                number("attempt").unwrap_or_default()
                            ),
                        )
                    }
                }
                "result" => ApiRequestPlan {
                    view: if text {
                        View::RunResultText
                    } else {
                        View::Json
                    },
                    ..request(Get, format!("{path}/result"))
                },
                _ => request(Get, format!("{path}/checkpoint")),
            }
        }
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
            let project = explicit_project
                .map(|path| {
                    spark_common::paths::normalize_path_with_env(path, env)
                        .map_err(|e| usage_error(e.to_string()))?
                        .into_os_string()
                        .into_string()
                        .map_err(|_| usage_error("Project path must be valid UTF-8."))
                })
                .transpose()?;
            let filters = query(&[
                ("from", from),
                ("to", to),
                ("project_path", project),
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
        ["mission", leaf] => {
            let mut path = "/workspace/api/missions".to_string();
            if !matches!(*leaf, "list" | "create") {
                let Some(mission_id) = value_of(m, "id")
                    .or_else(|| environment.is_none().then(|| env_mission_id(env)).flatten())
                else {
                    if environment.is_some() {
                        return Err(usage_error(format!(
                            "spark mission {leaf} requires <MISSION_ID> on the destination."
                        )));
                    }
                    return Err(usage_error(format!(
                        "spark mission {leaf} requires <MISSION_ID> (or {}).",
                        spark_common::project::MISSION_ID_ENV
                    )));
                };
                path = format!("{path}/{}", encode(&mission_id));
            }
            if matches!(*leaf, "start" | "wait" | "close" | "cancel") {
                path = format!("{path}/{leaf}");
            }
            let (conversation, mission_project) = match *leaf {
                "list" => (None, listed_project.clone()),
                "create" if environment.is_some() => (
                    value_of(m, "conversation").or_else(|| env_conversation_handle(env)),
                    Some(require_project("mission create --environment")?),
                ),
                "create" => {
                    let explicit_conversation = value_of(m, "conversation");
                    match (explicit_conversation, explicit_project.clone()) {
                        (Some(conversation), None) => (Some(conversation), None),
                        (None, Some(project)) => (None, Some(project)),
                        (None, None) => match env_conversation_handle(env) {
                            Some(conversation) => (Some(conversation), None),
                            None => match env_project_path(env) {
                                Some(project) => (None, Some(project)),
                                None => {
                                    return Err(usage_error(
                                        "spark mission create requires --conversation <HANDLE> (or SPARK_CONVERSATION_HANDLE) or --project <PATH> (or SPARK_PROJECT_PATH).",
                                    ));
                                }
                            },
                        },
                        (Some(_), Some(_)) => return Err(usage_error(
                            "For a local mission, '--project <PATH>' cannot be used with '--conversation <HANDLE>'.",
                        )),
                    }
                }
                _ => (
                    None,
                    Some(require_project(&format!("spark mission {leaf}"))?),
                ),
            };
            path.push_str(&query(&[
                ("conversation_handle", conversation),
                ("project_path", mission_project),
            ]));
            let mission = match *leaf {
                "create" => {
                    if let Some(mut payload) = json_input(m, "json", stdin)? {
                        payload.entry("actor").or_insert(json!("assistant"));
                        body(payload)
                    } else {
                        let mut fields = Map::new();
                        put(&mut fields, "title", value_of(m, "title"));
                        let description = match value_of(m, "description") {
                            Some(description) if description == "-" => {
                                Some(stdin.read("description")?.trim().to_string())
                            }
                            description => description,
                        };
                        put(
                            &mut fields,
                            "description",
                            description.filter(|d| !d.is_empty()),
                        );
                        put(&mut fields, "playbook", value_of(m, "playbook"));
                        Some(json!({
                            "fields": Value::Object(fields),
                            "actor": "assistant",
                        }))
                    }
                }
                "update" => {
                    let mut fields = json_input(m, "json", stdin)?.unwrap_or_default();
                    fields.entry("actor").or_insert(json!("assistant"));
                    body(fields)
                }
                "start" | "cancel" => Some(json!({})),
                "wait" => Some(json!({"reason": value_of(m, "reason"), "actor": "assistant"})),
                "close" => Some(json!({
                    "status": value_of(m, "status"),
                    "reason": value_of(m, "reason"),
                    "actor": "assistant",
                })),
                _ => None,
            };
            let method = match *leaf {
                "list" | "get" => Get,
                "update" => Patch,
                _ => Post,
            };
            let view = if *leaf == "create" && switch_of(m, "start") {
                View::MissionCreateAndStart
            } else {
                View::Json
            };
            ApiRequestPlan {
                body: mission,
                view,
                ..request(method, path)
            }
        }
        ["role", "list"] => {
            let role_project = require_project("spark role list")?;
            request(
                Get,
                format!(
                    "/workspace/api/roles{}",
                    query(&[("project_path", Some(role_project))])
                ),
            )
        }
        ["role", leaf @ ("get" | "memory")] => {
            let role_project = require_project(&format!("spark role {leaf}"))?;
            let (route, view) = match *leaf {
                "get" => ("file", View::RoleFileText),
                _ => ("memory", View::RoleMemoryText),
            };
            let q = query(&[
                ("project_path", Some(role_project)),
                ("file", value_of(m, "file")),
            ]);
            ApiRequestPlan {
                view: text_or_json(view),
                ..request(Get, format!("/workspace/api/roles/{enc_id}/{route}{q}"))
            }
        }
        ["role", verb] => {
            let role_project = require_project(&format!("spark role {verb}"))?;
            ApiRequestPlan {
                body: Some(json!({})),
                ..request(
                    Post,
                    format!(
                        "/workspace/api/roles/{enc_id}/{verb}{}",
                        query(&[("project_path", Some(role_project))])
                    ),
                )
            }
        }
        ["model-profile", "list"] => request(
            Get,
            format!("/workspace/api/model-profiles{in_defaulted_project}"),
        ),
        ["model-profile", "get"] => request(
            Get,
            format!("/workspace/api/model-profiles/{enc_id}{in_defaulted_project}"),
        ),
        ["playbook", "list"] => request(
            Get,
            format!("/workspace/api/playbooks{in_defaulted_project}"),
        ),
        ["playbook", "get"] => request(
            Get,
            format!("/workspace/api/playbooks/{enc_id}{in_defaulted_project}"),
        ),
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
    if matches!(
        names,
        ["conversation", "read" | "list" | "answer"] | ["mission" | "run", _] | ["role", "list"]
    ) {
        plan.environment = environment;
    }
    Ok(Route::Api(plan))
}
