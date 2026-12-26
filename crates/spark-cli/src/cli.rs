//! The clap command tree, and parsing arguments against it.

use std::fmt::Write as _;

use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{Arg, ArgAction, ArgGroup, ArgMatches, Command};

use crate::output::{usage_error, CommandOutput};

/// The providers `usage` and `connection` read, each at
/// `/workspace/api/<provider>/<command>`.
pub(crate) const USAGE_PROVIDERS: &[&str] = &["claude", "codex", "antigravity"];
pub(crate) const CONNECTION_PROVIDERS: &[&str] = &["claude", "codex"];

fn cli() -> Command {
    Command::new("spark")
        .version(env!("CARGO_PKG_VERSION"))
        .about("Drive Spark from a shell: conversations, the project board, the inbox, models, provider usage and connections, projects, triggers, settings and linked environments.")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .disable_help_subcommand(true)
        .arg(
            value("base-url", "URL", "Spark server to call; default SPARK_API_BASE_URL, then the saved target")
                .global(true),
        )
        .subcommands([
            conversation_command(),
            send_command(),
            request_command(),
            board_command(),
            inbox_command(),
            models_command(),
            provider_command("usage", "Print providers' usage windows.", USAGE_PROVIDERS),
            provider_command("connection", "Print providers' sign-in status.", CONNECTION_PROVIDERS),
            project_command(),
            trigger_command(),
            settings_command(),
            environment_command(),
        ])
}

/// Model and mode flags a conversation's turn or settings take.
fn conversation_model_args() -> [Arg; 4] {
    [
        value("provider", "PROVIDER", "LLM provider, e.g. codex"),
        value("model", "MODEL", "Model"),
        value("effort", "EFFORT", "Reasoning effort, e.g. high").visible_alias("reasoning-effort"),
        Arg::new("mode")
            .long("mode")
            .value_name("MODE")
            .value_parser(["chat", "plan"])
            .help("Chat mode"),
    ]
}

fn environment_arg() -> Arg {
    value(
        "environment",
        "ENV",
        "Environment ID, unique ID prefix or link label. Ignores SPARK_PROJECT_PATH",
    )
}

fn conversation_command() -> Command {
    // ponytail: only settings defaults to SPARK_CONVERSATION_HANDLE; acting on
    // your own live conversation's turns, questions or record needs its handle.
    let handle = || {
        primary(
            "HANDLE",
            "Conversation handle, from spark conversation list",
        )
    };
    domain("conversation", "List, read, start and control conversations.").subcommands([
        leaf("list", "List conversations.").args([
            environment_arg(),
            project(
                "Only this project's conversations; defaults to SPARK_PROJECT_PATH unless --all-projects is set",
            ),
            all_projects("List conversations across all projects, ignoring SPARK_PROJECT_PATH"),
            switch("text", "Print a readable list instead of JSON"),
        ]),
        leaf("read", "Read a conversation's turns by handle.").args([
            environment_arg(),
            primary("HANDLE[@ENV]", "Conversation handle, optionally qualified by environment"),
            Arg::new("last")
                .long("last")
                .value_name("N")
                .value_parser(clap::value_parser!(u64))
                .help("Number of most recent turns to return (1..=100)"),
            value(
                "before",
                "CURSOR",
                "Page cursor from an earlier read's older_cursor",
            ),
            switch("text", "Print a readable transcript instead of JSON"),
        ]),
        leaf(
            "create",
            "Create a new conversation, optionally with its first message.",
        )
        .args([
            environment_arg(),
            text_value(
                "message",
                "TEXT",
                "First message; - reads it from stdin; omit to create an idle conversation",
            ),
            value(
                "from",
                "HANDLE",
                "Sender conversation handle for --message; defaults to SPARK_CONVERSATION_HANDLE when --message is given and --detached is unset",
            ),
            switch(
                "detached",
                "Send --message as a human turn instead of using SPARK_CONVERSATION_HANDLE",
            )
            .conflicts_with("from"),
            project("Registered project on the server; defaults to SPARK_PROJECT_PATH, else Home"),
        ])
        .args(conversation_model_args())
        .after_help(
            "Examples:\n  \
             spark conversation create --project /path/to/repo --model gpt-5.4 --mode plan\n  \
             spark conversation create --message \"Review the diff.\" --from amber-owl\n  \
             spark conversation create --detached --message \"Summarize the open issues.\"",
        ),
        leaf("interrupt", "Stop a conversation's running turn.").arg(handle()),
        leaf("retry", "Retry a conversation's failed turn.").args([
            handle(),
            value(
                "turn",
                "TURN_ID",
                "Failed assistant turn to retry; defaults to the latest failed turn",
            ),
        ]),
        leaf("delete", "Delete a conversation.").arg(handle()),
        leaf(
            "settings",
            "Print a conversation's settings, or change its model and mode.",
        )
        .args([
            Arg::new("id")
                .value_name("HANDLE")
                .help("Conversation handle; defaults to SPARK_CONVERSATION_HANDLE")
                .value_parser(non_blank),
            value(
                "json",
                "JSON",
                "Settings to change: inline JSON, a file path, or - for stdin",
            )
            .conflicts_with_all(["provider", "model", "effort", "mode"]),
        ])
        .args(conversation_model_args())
        .after_help(
            "Examples:\n  \
             spark conversation settings amber-owl --provider codex --model gpt-5.4 --effort high\n  \
             spark conversation settings amber-owl --json '{\"model_settings\":{\"provider\":\"codex\",\"model\":\"gpt-5.4\"}}'",
        ),
        leaf("answer", "Answer a conversation's request for user input.").arg(environment_arg())
            .args([
                handle(),
                value(
                    "request",
                    "REQUEST_ID",
                    "Request id, from spark conversation read; optional when only one request is pending",
                ),
                value(
                    "option",
                    "VALUE",
                    "Label of the option to choose, when the request asks one question",
                ),
                text_value(
                    "text",
                    "TEXT",
                    "Free-text answer, when the request asks one question",
                ),
                value(
                    "answers",
                    "JSON",
                    "An answer for every question, keyed by question id: inline JSON, a file path, or - for stdin",
                ),
                form_arg(),
            ])
            .group(
                ArgGroup::new("answer")
                    .args(["option", "text", "answers", "form"])
                    .required(true),
            )
            .after_help(
                "Examples:\n  \
                 spark conversation answer amber-owl --option Approve\n  \
                 spark conversation answer amber-owl --request <REQUEST_ID> --answers '{\"q1\":\"Approve\",\"q2\":\"Use default\"}'\n  \
                 spark conversation answer amber-owl --form '{\"action\":\"accept\",\"content\":{\"branch\":\"main\"}}'",
            ),
        leaf(
            "instructions",
            "Set or clear a conversation's custom instructions.",
        )
        .args([
            handle(),
            text_value(
                "message",
                "TEXT",
                "Instructions text; - reads it from stdin",
            ),
            switch("clear", "Clear the conversation's custom instructions"),
        ])
        .group(
            ArgGroup::new("instructions-value")
                .args(["message", "clear"])
                .required(true),
        )
        .after_help(
            "Examples:\n  \
             spark conversation instructions amber-owl --message \"Review PRs concisely.\"\n  \
             spark conversation instructions amber-owl --clear",
        ),
    ])
}

fn models_command() -> Command {
    leaf("models", "List available chat models and providers.").args([
        project("Probe project-scoped harnesses in this project; defaults to SPARK_PROJECT_PATH"),
        switch(
            "refresh",
            "Re-check harnesses instead of reusing cached results",
        ),
        switch("text", "Print a readable summary instead of JSON"),
    ])
}

fn board_command() -> Command {
    let board_project = || project("The board's project; defaults to SPARK_PROJECT_PATH");
    let topic_id = || {
        Arg::new("id")
            .value_name("ID")
            .required(true)
            .value_parser(clap::value_parser!(i64).range(1..))
            .help("Topic id, from spark board list")
    };
    let page_size = |id: &'static str, help: &'static str| {
        Arg::new(id)
            .long(id)
            .value_name("N")
            .value_parser(clap::value_parser!(i64).range(1..=100))
            .help(help)
    };
    let cursor = |id: &'static str, help: &'static str| {
        Arg::new(id)
            .long(id)
            .value_name("N")
            .value_parser(clap::value_parser!(i64).range(1..))
            .help(help)
    };
    let board_key = || {
        value(
            "board-key",
            "KEY",
            "Require the board_key returned by list, read or status",
        )
    };
    let client_post_id = || {
        value(
            "client-post-id",
            "ID",
            "Optional idempotency key for safe retries (1..=128 ASCII letters, digits, '.', '-', '_')",
        )
    };
    domain(
        "board",
        "Read, search, post, reply to, follow and join project message boards.",
    )
    .subcommands([
        leaf("list", "List project board topics, newest activity first.")
            .args([
                board_project(),
                page_size("limit", "Maximum topics to return (1..=100; default 20)"),
                cursor("before", "Exclusive activity id (last_id) for older topics"),
                switch("text", "Print a readable list instead of JSON"),
            ])
            .after_help(
                "Examples:\n  \
                 spark board list --limit 20 --text\n  \
                 spark board list --before 42",
            ),
        leaf(
            "search",
            "Search project board topics by literal text in subjects and bodies.",
        )
        .args([
            primary(
                "QUERY",
                "Literal text to search in topic subjects and bodies (up to 160 characters)",
            ),
            board_project(),
            page_size("limit", "Maximum topics to return (1..=100; default 20)"),
            cursor("before", "Exclusive activity id (last_id) for older topics"),
            switch("text", "Print a readable list instead of JSON"),
        ])
        .after_help(
            "Examples:\n  \
             spark board search \"release checklist\" --limit 20 --text",
        ),
        leaf("read", "Read a board topic and its replies.")
            .args([
                topic_id(),
                board_project(),
                page_size("last", "Maximum replies to return (1..=100; default 20)"),
                cursor("before", "Exclusive reply id cursor for older replies")
                    .conflicts_with("after"),
                cursor("after", "Exclusive reply id cursor for newer replies")
                    .conflicts_with("before"),
                switch("text", "Print a readable topic and replies instead of JSON"),
            ])
            .after_help(
                "Examples:\n  \
                 spark board read 12 --last 20 --text\n  \
                 spark board read 12 --after 15",
            ),
        leaf("post", "Post a new topic to the project board.")
            .args([
                board_project(),
                text_value(
                    "subject",
                    "TEXT",
                    "One-line topic subject (up to 160 characters)",
                )
                .required(true),
                text_value(
                    "message",
                    "TEXT",
                    "Opening message (up to 16 KiB UTF-8); - reads it from stdin",
                )
                .required(true),
                board_key(),
                client_post_id(),
                switch("text", "Print a readable confirmation instead of JSON"),
            ])
            .after_help(
                "Examples:\n  \
                 spark board post --subject \"Release checklist\" --message \"Draft ready for review.\"",
            ),
        leaf("reply", "Reply to a board topic.")
            .args([
                topic_id(),
                board_project(),
                text_value(
                    "message",
                    "TEXT",
                    "Reply text (up to 16 KiB UTF-8); - reads it from stdin",
                )
                .required(true),
                board_key(),
                client_post_id(),
                switch("text", "Print a readable confirmation instead of JSON"),
            ])
            .after_help(
                "Examples:\n  \
                 spark board reply 12 --message \"Looks good to me.\"",
            ),
        leaf(
            "follow",
            "Follow replies to a board topic from the current conversation.",
        )
        .args([
            topic_id(),
            project("Optional project check; must match the current conversation's project"),
            switch(
                "text",
                "Print a readable confirmation with unfollow instructions instead of JSON",
            ),
        ])
        .after_help(
            "Creates or reuses an enabled board_reply trigger targeting the current local conversation \
             (SPARK_CONVERSATION_HANDLE). To unfollow, disable it or delete a plain follow:\n  \
             spark trigger delete <TRIGGER_ID> --expected-revision <REVISION>",
        ),
        leaf(
            "join",
            "Join this local project's board to a hosted board on a linked environment.",
        )
        .args([
            Arg::new("id")
                .value_name("PROJECT@ENVIRONMENT")
                .required(true)
                .value_parser(board_join_target)
                .help("Remote project (name, id, or path) and linked environment selector, split at the last '@'"),
            board_project(),
            switch("text", "Print a readable confirmation instead of JSON"),
        ])
        .after_help(
            "Examples:\n  \
             spark board join my-project@mac --text\n  \
             spark board join /path/on/host@build-box --project /local/project",
        ),
        leaf(
            "leave",
            "Leave the joined shared board and return to this project's local board.",
        )
        .args([
            board_project(),
            switch("text", "Print a readable confirmation instead of JSON"),
        ])
        .after_help(
            "Examples:\n  \
             spark board leave --text",
        ),
        leaf(
            "status",
            "Show whether this project uses its local board or a joined shared board.",
        )
        .args([
            board_project(),
            switch("text", "Print a readable summary instead of JSON"),
        ])
        .after_help(
            "Examples:\n  \
             spark board status --text",
        ),
    ])
}

fn inbox_command() -> Command {
    leaf(
        "inbox",
        "List what waits on a human: chat questions and user requests.",
    )
    .args([
        project("Only items in this project, by its path exactly as spark project list shows it; every project's when omitted"),
        switch("text", "Print a readable list instead of JSON"),
    ])
}

/// `usage` or `connection`: one provider's, or each of `providers`'.
fn provider_command(
    name: &'static str,
    about: &'static str,
    providers: &'static [&'static str],
) -> Command {
    leaf(name, about).args([
        Arg::new("provider")
            .long("provider")
            .value_name("PROVIDER")
            .value_parser(providers.to_vec())
            .help("Only this provider; every provider when omitted"),
        switch("text", "Print a readable summary instead of JSON"),
    ])
}

fn project_command() -> Command {
    let path = || {
        primary(
            "PATH",
            "Absolute project directory on the server, as spark project list shows it",
        )
        .value_parser(project_path)
    };
    domain("project", "Register, inspect and remove projects.").subcommands([
        leaf("list", "List registered projects.")
            .arg(switch("text", "Print a readable list instead of JSON")),
        leaf("register", "Register a project directory.").arg(path()),
        leaf(
            "delete",
            "Remove a project and its conversations from Spark; its directory and files stay.",
        )
        .arg(path()),
        leaf(
            "metadata",
            "Print a project directory's name, branch and commit.",
        )
        .args([
            Arg::new("id")
                .value_name("PATH")
                .help("Absolute project directory on the server; defaults to SPARK_PROJECT_PATH")
                .value_parser(project_path),
            switch("text", "Print a readable summary instead of JSON"),
        ]),
        leaf(
            "state",
            "Change a registered project's favorite flag or execution profile.",
        )
        .args([
            path(),
            Arg::new("favorite")
                .long("favorite")
                .value_name("BOOL")
                .value_parser(clap::value_parser!(bool))
                .required(true)
                .help("Mark the project a favorite (true) or not (false)"),
        ])
        .after_help(
            "Examples:\n  \
                 spark project state /path/to/repo --favorite true",
        ),
    ])
}

fn message_args() -> [Arg; 2] {
    [
        value(
            "from",
            "HANDLE",
            "Your own conversation's handle; defaults to SPARK_CONVERSATION_HANDLE",
        ),
        text_value("message", "TEXT", "Message text; - reads it from stdin").required(true),
    ]
}

fn send_command() -> Command {
    leaf(
        "send",
        "Message another conversation by handle, or schedule a one-shot reminder to self.",
    )
    .arg_required_else_help(true)
    .arg(
        value(
            "to",
            "HANDLE[@ENV]",
            "Conversation to message, or self with --at",
        )
        .required(true),
    )
    .arg(value(
        "at",
        "TIMESTAMP",
        "Schedule a one-shot reminder to self at an RFC 3339 timestamp with offset or Z",
    ))
    .arg(value(
        "request",
        "ID",
        "Attach this message to a local request",
    ))
    .args(message_args())
}

fn request_command() -> Command {
    let request_id = || primary("ID", "Request id, from spark request list");
    domain("request", "Track requests between local conversations.").subcommands([
        leaf("create", "Send a tracked request to a local conversation or user.")
            .arg(value("to", "HANDLE", "Local conversation to ask, or user").required(true))
            .args(message_args()),
        leaf("resolve", "Resolve a request with a result.")
            .arg(request_id())
            .args(message_args()),
        leaf("withdraw", "Withdraw a request you made.")
            .arg(request_id())
            .args(message_args())
            .mut_arg("message", |arg| {
                arg.required(false).default_value("Request withdrawn.")
            }),
        leaf(
            "list",
            "List open requests. Without filters, show yours when in a conversation.",
        )
        .args([
            value("from", "HANDLE", "Filter by requester"),
            value("to", "HANDLE", "Filter by recipient (handle, self, or user)"),
            project("Filter by project"),
            value("conversation", "HANDLE", "Filter by either participant"),
            switch("all", "Include resolved and withdrawn requests"),
        ])
        .after_help("Filters combine. Use self for the current conversation's handle, or user for human requests."),
    ])
}

fn trigger_command() -> Command {
    let trigger_id = || primary("TRIGGER_ID", "Trigger id, from spark trigger list");
    let project = || project("The trigger's project; defaults to SPARK_PROJECT_PATH");
    domain("trigger", "Manage workspace triggers.").subcommands([
        leaf("list", "List triggers.").args([
            self::project(
                "Only this project's triggers; defaults to SPARK_PROJECT_PATH unless --all-projects is set",
            ),
            all_projects("List triggers across all projects, ignoring SPARK_PROJECT_PATH"),
            switch("text", "Print a readable list instead of JSON"),
        ]),
        leaf("get", "Print a trigger, with its current revision.").args([
            trigger_id(),
            project(),
            switch("text", "Print a readable summary instead of JSON"),
        ]),
        leaf(
            "issues",
            "List trigger definitions that cannot be read or are invalid.",
        )
        .args([
            self::project(
                "Only this project's issues; defaults to SPARK_PROJECT_PATH unless --all-projects is set",
            ),
            all_projects("List issues across all projects, ignoring SPARK_PROJECT_PATH"),
            switch("text", "Print a readable list instead of JSON"),
        ]),
        leaf("create", "Create a trigger.")
            .args([
                project(),
                value("json", "JSON", "Trigger fields: inline JSON, a file path, or - for stdin")
                    .required(true),
            ])
            .after_help(
                "Examples:\n  \
                 spark trigger create --json '{\"name\":\"Hourly check\",\"source_type\":\"schedule\",\"source\":{\"kind\":\"interval\",\"interval_seconds\":3600},\"action\":{\"mode\":\"conversation\",\"conversation_id\":\"<CONVERSATION_ID>\",\"message\":\"Check status\"}}'\n  \
                 spark trigger create --json '{\"name\":\"Weekly check-in\",\"source_type\":\"schedule\",\"source\":{\"kind\":\"weekly\",\"weekdays\":[\"mon\"],\"hour\":9,\"minute\":0},\"action\":{\"mode\":\"conversation\",\"conversation_id\":\"<CONVERSATION_ID>\",\"message\":\"Review status\"}}'",
            ),
        leaf("update", "Change a trigger.")
            .args([
                trigger_id(),
                project(),
                value("json", "JSON", "Fields to change, with the revision from spark trigger get: inline JSON, a file path, or -")
                    .required(true),
            ])
            .after_help(
                "Examples:\n  \
                 spark trigger update <TRIGGER_ID> --json '{\"expected_revision\":\"<REVISION>\",\"enabled\":false}'\n  \
                 spark trigger update <TRIGGER_ID> --json '{\"expected_revision\":\"<REVISION>\",\"name\":\"Half-hourly check\",\"source\":{\"kind\":\"interval\",\"interval_seconds\":1800}}'",
            ),
        leaf("delete", "Delete a trigger.").args([
            trigger_id(),
            project(),
            value("expected-revision", "REVISION", "The trigger's current revision, from spark trigger get").required(true),
        ]),
    ])
}

fn settings_command() -> Command {
    let json = || {
        value(
            "json",
            "JSON",
            "Settings: inline JSON, a file path, or - for stdin",
        )
        .required(true)
    };
    domain("settings", "Read, validate and save workspace settings.").subcommands([
        leaf("get", "Print the effective settings.").args([
            project("Print this project's settings; defaults to SPARK_PROJECT_PATH unless --workspace is set"),
            switch(
                "workspace",
                "Print workspace settings even when SPARK_PROJECT_PATH is set",
            )
            .conflicts_with_all(["project", "conversation", "conversation-id", "client"]),
            value(
                "conversation",
                "HANDLE",
                "Include this conversation's settings, by conversation handle",
            )
            .conflicts_with_all(["conversation-id", "client"]),
            value(
                "conversation-id",
                "ID",
                "Include this conversation's settings, by conversation id; its project comes from --project or SPARK_PROJECT_PATH",
            ),
            value("client", "ID", "Include this client's settings"),
        ])
        .after_help(
            "Scopes: default (or --workspace) prints workspace settings (runtime, models, \
             agents, connections). --conversation or --client prints that conversation's or \
             client's settings and ignores SPARK_PROJECT_PATH. --conversation-id needs the \
             conversation's project from --project or SPARK_PROJECT_PATH.\n\n\
             To update a setting, pass as expected_revision the revision of its section read \
             at the same scope: runtime.revision from --workspace for runtime, or \
             models.revision from --conversation for conversation_models.\n\n\
             Examples:\n  \
             spark settings get\n  \
             spark settings get --conversation bright-lynx",
        ),
        leaf("validate", "Check settings without saving them.")
            .arg(json())
            .after_help(
                "Examples:\n  \
                 spark settings validate --json '{\"expected_revision\":\"<REVISION>\",\"section\":\"models\",\"value\":{\"provider\":\"codex\",\"model\":\"gpt-5.4\",\"reasoning_effort\":\"high\"}}'",
            ),
        leaf("set", "Save settings.")
            .arg(json())
            .after_help(
                "Examples:\n  \
                 spark settings set --json '{\"expected_revision\":\"<REVISION>\",\"section\":\"models\",\"value\":{\"provider\":\"codex\",\"model\":\"gpt-5.4\",\"reasoning_effort\":\"high\"}}'",
            ),
    ])
}

fn environment_command() -> Command {
    domain(
        "environment",
        "This environment's identity, LAN sharing, invites, pairing codes, tokens and links to others.",
    )
    .subcommands([
        leaf(
            "show",
            "Print this environment's id, name and protocol version.",
        ),
        domain("sharing", "Inspect or toggle LAN sharing for this environment.").subcommands([
            leaf("show", "Print this environment's LAN sharing status."),
            leaf("enable", "Enable LAN sharing on this machine."),
            leaf(
                "disable",
                "Disable LAN sharing and close active remote LAN connections.",
            ),
        ]),
        leaf(
            "invite",
            "Create a single-use invite string another environment can link with.",
        )
        .arg(text_value(
            "label",
            "TEXT",
            "Label for the token the invite creates",
        )),
        leaf(
            "pair-code",
            "Create a code another environment links to this one with.",
        )
        .arg(text_value(
            "label",
            "TEXT",
            "Label for the token the code creates",
        )),
        domain("tokens", "Tokens other environments reach this one with.").subcommands([
            leaf("list", "List tokens."),
            leaf("revoke", "Revoke a token.").arg(primary(
                "TOKEN_ID",
                "Token id, from spark environment tokens list",
            )),
        ]),
        domain("link", "Links from this environment to others.").subcommands([
            leaf(
                "add",
                "Link to another environment with an invite or manual pairing code.",
            )
            .args([
                value(
                    "invite",
                    "INVITE",
                    "Single-use invite string from spark environment invite there; - reads it from stdin",
                )
                .conflicts_with_all(["origin", "expected-id", "code", "cert-sha256"]),
                value("origin", "URL", "The other environment's address")
                    .required_unless_present("invite"),
                value("expected-id", "ID", "The other environment's id")
                    .required_unless_present("invite"),
                value(
                    "code",
                    "CODE",
                    "Pairing code from spark environment pair-code there",
                )
                .required_unless_present("invite"),
                text_value("label", "TEXT", "Label for the link"),
                value(
                    "cert-sha256",
                    "SHA256",
                    "Pinned TLS certificate SHA-256 hex fingerprint",
                ),
            ]),
            leaf("list", "List linked environments."),
            leaf(
                "projects",
                "List projects registered on a linked environment.",
            )
            .arg(primary(
                "ENVIRONMENT_ID",
                "Linked environment id, from spark environment link list",
            )),
            leaf("remove", "Remove a link.").arg(primary(
                "ENVIRONMENT_ID",
                "Linked environment id, from spark environment link list",
            )),
        ]),
    ])
}

fn domain(name: &'static str, about: &'static str) -> Command {
    Command::new(name)
        .about(about)
        .subcommand_required(true)
        .arg_required_else_help(true)
}

fn leaf(name: &'static str, about: &'static str) -> Command {
    Command::new(name).about(about)
}

/// The object a domain is named after: its leaf's first positional.
fn primary(name: &'static str, help: &'static str) -> Arg {
    Arg::new("id")
        .value_name(name)
        .required(true)
        .help(help)
        .value_parser(non_blank)
}

fn value(id: &'static str, name: &'static str, help: &'static str) -> Arg {
    Arg::new(id)
        .long(id)
        .value_name(name)
        .help(help)
        .value_parser(non_blank)
}

/// A free-text value, which may start with `-`.
fn text_value(id: &'static str, name: &'static str, help: &'static str) -> Arg {
    value(id, name, help).allow_hyphen_values(true)
}

fn switch(id: &'static str, help: &'static str) -> Arg {
    Arg::new(id).long(id).action(ArgAction::SetTrue).help(help)
}

fn project(help: &'static str) -> Arg {
    value("project", "ABSOLUTE_PATH", help).value_parser(project_path)
}

// The server may use another OS. Preserve its spelling and leave canonicalization to it.
fn project_path(value: &str) -> Result<String, String> {
    let path = non_blank(value)?;
    if path.starts_with('/')
        || path.starts_with(r"\\")
        || matches!(path.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic())
    {
        Ok(path)
    } else {
        Err("project path must be absolute on the server".to_string())
    }
}

fn all_projects(help: &'static str) -> Arg {
    switch("all-projects", help).conflicts_with("project")
}

fn form_arg() -> Arg {
    value(
        "form",
        "JSON",
        "A form question's reply, such as {\"action\":\"accept\",\"content\":{...}} or {\"action\":\"decline\"}: inline JSON, a file path, or - for stdin",
    )
}

fn non_blank(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("must not be empty".to_string());
    }
    Ok(value.to_string())
}

fn board_join_target(value: &str) -> Result<String, String> {
    crate::board::split_board_join_target(value)?;
    Ok(value.to_string())
}

/// The matched command path (`["conversation", "list"]`) and the leaf's matches.
pub(crate) fn parse(args: &[String]) -> Result<(Vec<String>, ArgMatches), CommandOutput> {
    let mut command = cli();
    let argv = std::iter::once("spark".to_string()).chain(args.iter().cloned());
    let mut matches = command
        .try_get_matches_from_mut(argv)
        .map_err(|error| clap_failure(error, &command, args))?;
    let mut names = Vec::new();
    while let Some((name, sub)) = matches.remove_subcommand() {
        names.push(name);
        matches = sub;
    }
    Ok((names, matches))
}

/// Help on stdout with exit 0; anything else is one JSON usage error that
/// names the next step.
fn clap_failure(error: clap::Error, root: &Command, args: &[String]) -> CommandOutput {
    if matches!(
        error.kind(),
        ErrorKind::DisplayHelp
            | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
            | ErrorKind::DisplayVersion
    ) {
        return CommandOutput::stdout(0, error.render().to_string());
    }
    // The deepest command the arguments name, skipping option values such
    // as the global `--base-url URL`.
    let mut command = root;
    let mut words = args.iter();
    while let Some(word) = words.next() {
        if let Some(long) = word.strip_prefix("--") {
            let takes_value = !long.contains('=')
                && [root, command]
                    .iter()
                    .flat_map(|command| command.get_arguments())
                    .any(|arg| arg.get_long() == Some(long) && arg.get_action().takes_values());
            if takes_value {
                words.next();
            }
        } else if !word.starts_with('-') {
            match command.find_subcommand(word) {
                Some(sub) => command = sub,
                None => break,
            }
        }
    }
    let rendered = error.render().to_string();
    // Drop clap's pointers that name no useful next step for a stray flag.
    let rendered = rendered
        .replace("For more information, try '--help'.", "")
        .lines()
        .filter(|line| !line.contains("as a value, use '-- "))
        .collect::<Vec<_>>()
        .join("\n");
    let (message, usage) = rendered.split_once("\nUsage:").unwrap_or((&rendered, ""));
    let mut message = message
        .trim()
        .trim_start_matches("error: ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if error.kind() == ErrorKind::InvalidSubcommand {
        let valid = command
            .get_subcommands()
            .map(Command::get_name)
            .collect::<Vec<_>>();
        let _ = write!(message, "; valid subcommands: {}", valid.join(", "));
    }
    if let Some(ContextValue::Strings(missing)) = error.get(ContextKind::InvalidArg) {
        for arg in command.get_positionals() {
            let shown = format!("<{}>", arg.get_value_names().unwrap_or_default()[0]);
            if let (true, Some(help)) = (missing.contains(&shown), arg.get_help()) {
                let _ = write!(message, "; {shown}: {help}");
            }
        }
    }
    let usage = match usage.split("\n\n").next().unwrap_or_default().trim() {
        "" => command.clone().render_usage().to_string(),
        usage => format!("Usage: {usage}"),
    };
    usage_error(format!("{message}. {}", usage.trim()))
}
