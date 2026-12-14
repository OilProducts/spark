//! The clap command tree, and parsing arguments against it.

use std::fmt::Write as _;
use std::time::Duration;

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
        .about("Drive Spark from a shell: flows, runs, conversations, the inbox, models, provider usage and connections, projects, missions, roles, triggers, settings and delegation.")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .disable_help_subcommand(true)
        .arg(
            value("base-url", "URL", "Spark server to call; default SPARK_API_BASE_URL, then the saved target")
                .global(true),
        )
        .subcommands([
            flow_command(),
            run_command(),
            conversation_command(),
            send_command(),
            inbox_command(),
            models_command(),
            provider_command("usage", "Print providers' usage windows.", USAGE_PROVIDERS),
            provider_command("connection", "Print providers' sign-in status.", CONNECTION_PROVIDERS),
            project_command(),
            mission_command(),
            role_command(),
            playbook_command(),
            domain("model-profile", "Inspect reusable model settings.").subcommands([
                leaf("list", "List model profiles and their settings.").arg(project(
                    "Include this project's profiles; defaults to SPARK_PROJECT_PATH",
                )),
                leaf("get", "Print a model profile.").args([
                    primary("NAME", "Profile name, from spark model-profile list"),
                    project("Resolve this project's profile; defaults to SPARK_PROJECT_PATH"),
                ]),
            ]),
            trigger_command(),
            settings_command(),
            environment_command(),
            delegation_command(),
        ])
}

fn flow_command() -> Command {
    domain("flow", "Find, read and validate flows.").subcommands([
        leaf("list", "List the flows this Spark can run.").args([
            project(
                "Include this project's flows; defaults to SPARK_PROJECT_PATH unless --environment is set",
            ),
            value(
                "environment",
                "ID",
                "Linked environment to list flows on, from spark environment link list",
            ),
            switch("text", "Print a readable list instead of JSON"),
        ]),
        leaf(
            "get",
            "Print a flow's files, or only the inputs it declares.",
        )
        .args([
            primary(
                "NAME",
                "Flow name as spark flow list shows it, e.g. team/work",
            ),
            project(
                "Resolve the flow through this project's definitions; defaults to SPARK_PROJECT_PATH unless --environment is set",
            ),
            value(
                "environment",
                "ID",
                "Linked environment to read the flow from, from spark environment link list",
            ),
            switch("text", "Print the files as text instead of JSON"),
            switch(
                "inputs",
                "Print only the inputs flow.md declares; read them before launching",
            )
            .conflicts_with("text"),
        ]),
        leaf(
            "validate",
            "Validate a flow by name, or a flow directory on disk.",
        )
        .args([
            Arg::new("id")
                .value_name("NAME")
                .help("Flow name as spark flow list shows it")
                .value_parser(non_blank),
            value("dir", "DIR", "Flow directory to validate locally instead"),
            project(
                "Resolve flows and model profiles through this project's definitions; defaults to SPARK_PROJECT_PATH (with --dir, to the project whose .spark/definitions holds DIR first)",
            ),
            switch("text", "Print a readable report instead of JSON"),
        ])
        .group(
            ArgGroup::new("flow-source")
                .args(["id", "dir"])
                .required(true),
        ),
    ])
}

fn run_command() -> Command {
    let run_id = || primary("RUN_ID", "Run id, from spark run list");
    domain("run", "Start, follow and control flow runs.").subcommands([
        leaf(
            "start",
            "Start a flow run from a conversation, or in a project.",
        )
        .args([
            value(
                "conversation",
                "HANDLE",
                "Start from this conversation, in its project and under its mission or role budget; defaults to SPARK_CONVERSATION_HANDLE when neither --detached nor --project is given",
            ),
            project(
                "Start a detached run in this project, with no conversation; defaults to SPARK_PROJECT_PATH when --detached is set or SPARK_CONVERSATION_HANDLE is unset",
            ),
            switch(
                "detached",
                "Start an unowned run instead of using SPARK_CONVERSATION_HANDLE; uses --project or SPARK_PROJECT_PATH",
            )
            .conflicts_with("conversation"),
            value("flow", "NAME", "Flow to run, from spark flow list").required(true),
            text_value("summary", "TEXT", "One line on what this run is for").required(true),
            goal_arg(),
            input_arg(),
            context_arg(),
            value(
                "node-overrides",
                "JSON",
                "Per-node overrides keyed by node id: inline JSON, a file path, or - for stdin",
            ),
        ])
        .args(model_args())
        .after_help(
            "Examples:\n  \
             spark run start --flow software-development/focused-change --summary \"Fix login\" --input context.request.objective=\"Fix login timeout\"\n  \
             spark run start --flow software-development/focused-change --summary \"Fix login\" --context '{\"context.request.objective\":\"Fix login timeout\"}' --node-overrides '{\"implement\":{\"llm_provider\":\"codex\",\"llm_model\":\"gpt-5.4\",\"reasoning_effort\":\"high\"}}'",
        ),
        leaf("list", "List runs.").args([
            project("Only this project's runs; defaults to SPARK_PROJECT_PATH unless --all-projects is set"),
            all_projects("List runs across all projects, ignoring SPARK_PROJECT_PATH"),
        ]),
        leaf("get", "Print a run's status and details.").arg(env_run_id()),
        leaf("cancel", "Cancel a run.").arg(run_id()),
        leaf("retry", "Retry a failed run from where it failed.").args([
            run_id(),
            value(
                "conversation",
                "HANDLE",
                "Conversation that asks for the retry; defaults to SPARK_CONVERSATION_HANDLE",
            ),
        ]),
        leaf("continue", "Start a new run from a node of an earlier run.")
            .args([
                run_id(),
                value("from", "NODE", "Node to start from").required(true),
                value(
                    "flow",
                    "NAME",
                    "Run this flow's current definition instead of the run's snapshot",
                ),
                value(
                    "conversation",
                    "HANDLE",
                    "Conversation that asks for the run; defaults to SPARK_CONVERSATION_HANDLE when neither --detached nor --project is given",
                ),
                project("Override the project to run in"),
                switch(
                    "detached",
                    "Continue without a conversation instead of using SPARK_CONVERSATION_HANDLE",
                )
                .conflicts_with("conversation"),
            ])
            .args(model_args()),
        leaf(
            "events",
            "Print a run's events as JSON lines, for 30 seconds or until the run ends.",
        )
        .args([
            run_id(),
            Arg::new("after")
                .long("after")
                .value_name("N")
                .value_parser(clap::value_parser!(u64))
                .help("Only events after this sequence number"),
            switch("text", "Print one readable line per event"),
            switch("until-done", "Keep printing until the run has ended"),
        ]),
        leaf("journal", "Read a run's journal entries.").args([
            env_run_id(),
            Arg::new("limit")
                .long("limit")
                .value_name("N")
                .value_parser(clap::value_parser!(u64))
                .help("Maximum number of journal entries to return"),
            Arg::new("before")
                .long("before")
                .value_name("SEQ")
                .value_parser(clap::value_parser!(u64))
                .help("Only entries with sequence numbers before this one"),
        ]),
        leaf("context", "Print a run's current context.").arg(env_run_id()),
        leaf(
            "artifacts",
            "List a run's artifacts, or read one artifact file.",
        )
        .args([
            env_run_id(),
            Arg::new("path")
                .value_name("PATH")
                .help("Artifact path to read, from spark run artifacts <RUN_ID>")
                .value_parser(non_blank),
        ]),
        leaf("questions", "List a run's open questions.").arg(run_id()),
        leaf("answer", "Answer a run's open question.")
            .args([
                run_id(),
                value(
                    "question",
                    "QUESTION_ID",
                    "Question id, from spark run questions; optional when only one question is open",
                ),
                value("option", "VALUE", "Value of the option to choose"),
                text_value("text", "TEXT", "Free-text answer"),
                form_arg(),
                text_value("note", "TEXT", "Note recorded with the answer"),
            ])
            .group(
                ArgGroup::new("answer")
                    .args(["option", "text", "form"])
                    .required(true),
            )
            .after_help(
                "Examples:\n  \
                 spark run answer <RUN_ID> --option approve\n  \
                 spark run answer <RUN_ID> --question <QUESTION_ID> --text \"Use the existing retry policy.\"\n  \
                 spark run answer <RUN_ID> --form '{\"action\":\"accept\",\"content\":{\"branch\":\"main\"}}'",
            ),
        leaf("steer", "Send a message to a run's live agent session.").args([
            env_run_id(),
            text_value("message", "TEXT", "Message for the agent").required(true),
            value(
                "node",
                "NODE",
                "Steer the agent of this node when several are live",
            ),
            value(
                "target-run",
                "RUN_ID",
                "Steer this child run when the parent has several active runs",
            ),
        ]),
        leaf("transcript", "Read one node execution's agent transcript.").args([
            env_run_id(),
            value("node", "NODE", "Node id").required(true),
            Arg::new("stage")
                .long("stage")
                .value_name("N")
                .value_parser(clap::value_parser!(u64))
                .required(true)
                .help("stage_index, from the executions in spark run get"),
            Arg::new("attempt")
                .long("attempt")
                .value_name("N")
                .value_parser(clap::value_parser!(u64))
                .required(true)
                .help("attempt, from the executions in spark run get"),
            switch("text", "Print a readable transcript instead of JSON"),
        ]),
        leaf("result", "Print a run's result.").args([
            env_run_id(),
            switch("text", "Print the result as text instead of JSON"),
        ]),
        leaf("checkpoint", "Print a run's checkpoint.").arg(env_run_id()),
    ])
}

/// A run id that defaults to SPARK_RUN_ID.
fn env_run_id() -> Arg {
    Arg::new("id")
        .value_name("RUN_ID")
        .help("Run id, from spark run list; defaults to SPARK_RUN_ID")
        .value_parser(non_blank)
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
            project("The conversation's project; defaults to SPARK_PROJECT_PATH, else Home"),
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
        leaf("answer", "Answer a conversation's request for user input.")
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

fn inbox_command() -> Command {
    leaf(
        "inbox",
        "List what waits on a human: run gates, missions, chat questions and flow-run requests.",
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
    };
    domain("project", "Register, inspect and remove projects.").subcommands([
        leaf("list", "List registered projects.")
            .arg(switch("text", "Print a readable list instead of JSON")),
        leaf("register", "Register a project directory.").arg(path()),
        leaf(
            "delete",
            "Remove a project and its conversations from Spark; its directory, memory and runs stay.",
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
                .value_parser(non_blank),
            switch("text", "Print a readable summary instead of JSON"),
        ]),
        leaf("state", "Change a registered project's favorite flag or execution profile.")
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

fn send_command() -> Command {
    leaf("send", "Message another conversation by handle.")
        .arg_required_else_help(true)
        .args([
            value("to", "HANDLE[@ENV]", "Conversation to message").required(true),
            value(
                "from",
                "HANDLE",
                "Your own conversation's handle; defaults to SPARK_CONVERSATION_HANDLE",
            ),
            text_value("message", "TEXT", "Message text; - reads it from stdin").required(true),
        ])
}

fn mission_command() -> Command {
    let mission_id = || {
        Arg::new("id")
            .value_name("MISSION_ID")
            .help("Mission id, from spark mission list; defaults to SPARK_MISSION_ID")
            .value_parser(non_blank)
    };
    let project = || project("The mission's project; defaults to SPARK_PROJECT_PATH");
    domain("mission", "Manage a project's missions.").subcommands([
        leaf("list", "List missions.").args([
            environment_arg(),
            self::project(
                "Only this project's missions; defaults to SPARK_PROJECT_PATH unless --all-projects is set",
            ),
            all_projects("List missions across all projects, ignoring SPARK_PROJECT_PATH"),
        ]),
        leaf("get", "Print a mission.").args([mission_id(), project()]),
        leaf("create", "Create a mission.")
            .args([
                self::project(
                    "The mission's project; defaults to SPARK_PROJECT_PATH when SPARK_CONVERSATION_HANDLE is unset",
                ),
                value(
                    "conversation",
                    "HANDLE",
                    "Create it from this conversation, in its project; defaults to SPARK_CONVERSATION_HANDLE when --project is omitted",
                ),
                value(
                    "json",
                    "JSON",
                    "Mission fields: inline JSON, a file path, or - for stdin",
                )
                .conflicts_with_all(["title", "description", "playbook"]),
                text_value("title", "TEXT", "Mission title").conflicts_with("json"),
                text_value(
                    "description",
                    "TEXT",
                    "Mission description; - reads it from stdin",
                )
                .conflicts_with("json"),
                value("playbook", "NAME", "Playbook name, from spark playbook list")
                    .conflicts_with("json"),
                switch("start", "Start the mission immediately after creating it"),
            ])
            .group(ArgGroup::new("origin").args(["project", "conversation"]))
            .group(
                ArgGroup::new("mission-body")
                    .args(["json", "title"])
                    .required(true),
            )
            .after_help(
                "Examples:\n  \
                 spark mission create --title \"Ship v2\" --description \"Prepare release\" --playbook release --start\n  \
                 spark mission create --json '{\"fields\":{\"title\":\"Ship v2\",\"description\":\"Prepare release\",\"budget\":{\"concurrent_runs\":4,\"total_runs\":25}}}' --start",
            ),
        leaf("update", "Change a mission's fields.")
            .args([
                mission_id(),
                project(),
                value(
                    "json",
                    "JSON",
                    "Fields to change: inline JSON, a file path, or - for stdin",
                )
                .required(true),
            ])
            .after_help(
                "Examples:\n  \
                 spark mission update <MISSION_ID> --json '{\"revision\":1,\"fields\":{\"title\":\"Ship v2.1\",\"description\":\"Updated scope\"},\"note\":\"Clarified scope\"}'",
            ),
        leaf("start", "Start a mission.").args([mission_id(), project()]),
        leaf("wait", "Mark a mission as waiting.").args([
            mission_id(),
            project(),
            text_value("reason", "TEXT", "What the mission waits for").required(true),
        ]),
        leaf("close", "Close a mission.").args([
            mission_id(),
            project(),
            Arg::new("status")
                .long("status")
                .value_name("STATUS")
                .value_parser(["done", "failed", "canceled"])
                .required(true)
                .help("How the mission ended"),
            text_value("reason", "TEXT", "Why").required(true),
        ]),
    ])
}

fn role_command() -> Command {
    let name = || primary("NAME", "Role name, from spark role list");
    let project = || project("The role's project; defaults to SPARK_PROJECT_PATH");
    let text = |help| switch("text", help);
    domain("role", "Start, stop and inspect a project's roles.").subcommands([
        leaf("list", "List a project's roles.")
            .args([project(), environment_arg().requires("project")]),
        leaf("start", "Start a role.").args([name(), project()]),
        leaf("stop", "Stop a role.").args([name(), project()]),
        leaf("get", "Print a role's file as the project resolves it.").args([
            name(),
            project(),
            text("Print the files as text instead of JSON"),
        ]),
        leaf("memory", "List a role's memory files, or read one.").args([
            name(),
            project(),
            value("file", "PATH", "Memory file to read, from the list"),
            text("Print the list or file as text instead of JSON"),
        ]),
    ])
}

fn playbook_command() -> Command {
    domain("playbook", "Find mission playbooks.").subcommands([
        leaf("list", "List playbooks.").arg(project(
            "Include this project's playbooks; defaults to SPARK_PROJECT_PATH",
        )),
        leaf("get", "Print a playbook.").args([
            primary("NAME", "Playbook name, from spark playbook list"),
            project(
                "Resolve the playbook through this project's definitions; defaults to SPARK_PROJECT_PATH",
            ),
        ]),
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
                 spark trigger create --json '{\"name\":\"Hourly check\",\"source_type\":\"schedule\",\"source\":{\"kind\":\"interval\",\"interval_seconds\":3600},\"action\":{\"mode\":\"static\",\"flow_name\":\"ops/check\",\"static_context\":{\"context.request.env\":\"prod\"}}}'\n  \
                 spark trigger create --json '{\"name\":\"Nightly mission\",\"source_type\":\"schedule\",\"source\":{\"kind\":\"weekly\",\"weekdays\":[\"mon\"],\"hour\":9,\"minute\":0},\"action\":{\"mode\":\"mission\",\"mission_id\":\"<MISSION_ID>\"}}'",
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

fn delegation_command() -> Command {
    let delegation_id = || {
        primary(
            "DELEGATION_ID",
            "Delegation id, printed by spark delegation start",
        )
    };
    domain("delegation", "Hand a whole task to a linked environment.").subcommands([
        leaf(
            "start",
            "Start a flow run or a conversation in a linked environment's project.",
        )
        .args([
            value(
                "environment",
                "ID",
                "Linked environment, from spark environment link list",
            )
            .required(true),
            value("target-project", "PATH", "Project path in that environment").required(true),
            Arg::new("kind")
                .long("kind")
                .value_name("KIND")
                .value_parser(["flow", "conversation"])
                .required(true)
                .help("Run a flow, or start a conversation with a message"),
            value(
                "request-key",
                "KEY",
                "Your key for this task; resending it never starts a second task",
            )
            .required(true),
            value(
                "run",
                "RUN_ID",
                "Your run the task belongs to; defaults to SPARK_RUN_ID when neither --conversation nor SPARK_CONVERSATION_HANDLE is set",
            )
            .conflicts_with("conversation"),
            value(
                "conversation",
                "HANDLE",
                "Your conversation the task belongs to; defaults to SPARK_CONVERSATION_HANDLE when --run is omitted",
            ),
            value("flow", "NAME", "Flow to run, for --kind flow")
                .required_if_eq("kind", "flow")
                .conflicts_with("message"),
            text_value(
                "summary",
                "TEXT",
                "One line on what the run is for, for --kind flow",
            )
            .required_if_eq("kind", "flow")
            .conflicts_with("message"),
            goal_arg().conflicts_with("message"),
            input_arg().conflicts_with("message"),
            context_arg().conflicts_with("message"),
            text_value("message", "TEXT", "First message, for --kind conversation")
                .required_if_eq("kind", "conversation"),
        ]),
        leaf("list", "List outgoing delegations.").args([
            value(
                "environment",
                "ID",
                "Only delegations to this linked environment",
            ),
            Arg::new("phase")
                .long("phase")
                .value_name("PHASE")
                .value_parser(["created", "accepted", "sealed"])
                .help("Only delegations in this phase"),
            switch("open", "Only unsealed delegations"),
            switch("paused", "Only paused delegations"),
        ]),
        leaf(
            "get",
            "Print a delegation's status, open questions and result.",
        )
        .arg(delegation_id()),
        leaf("wait", "Wait until a delegation seals, then print it.").args([
            delegation_id(),
            Arg::new("timeout")
                .long("timeout")
                .value_name("SECONDS")
                .value_parser(seconds)
                .help("Stop waiting after this many seconds"),
        ]),
        leaf("cancel", "Cancel a delegation.").arg(delegation_id()),
        leaf("answer", "Answer a delegation's open question.")
            .args([
                delegation_id(),
                value(
                    "question",
                    "QUESTION_ID",
                    "Question id, from spark delegation get; optional with --answers or --form",
                )
                .required_unless_present_any(["answers", "form"]),
                value("option", "VALUE", "Value of the option to choose").requires("question"),
                text_value("text", "TEXT", "Free-text answer").requires("question"),
                value(
                    "answers",
                    "JSON",
                    "Answers keyed by question id: inline JSON, a file path, or - for stdin",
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
                 spark delegation answer <DELEGATION_ID> --question <QUESTION_ID> --option approve\n  \
                 spark delegation answer <DELEGATION_ID> --answers '{\"q1\":\"Approve\",\"q2\":\"Use default\"}'\n  \
                 spark delegation answer <DELEGATION_ID> --form '{\"action\":\"accept\",\"content\":{\"branch\":\"main\"}}'",
            ),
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
    value("project", "PATH", help)
}

fn all_projects(help: &'static str) -> Arg {
    switch("all-projects", help).conflicts_with("project")
}

fn goal_arg() -> Arg {
    text_value("goal", "TEXT", "The run's goal; - reads it from stdin")
}

fn input_arg() -> Arg {
    Arg::new("input")
        .long("input")
        .value_name("KEY=VALUE")
        .action(ArgAction::Append)
        .help("Launch input as KEY=VALUE (repeatable); use KEY=- to read value from stdin")
}

fn context_arg() -> Arg {
    value(
        "context",
        "JSON",
        "Launch context: inline JSON, a file path, or - for stdin",
    )
}

fn form_arg() -> Arg {
    value(
        "form",
        "JSON",
        "A form question's reply, such as {\"action\":\"accept\",\"content\":{...}} or {\"action\":\"decline\"}: inline JSON, a file path, or - for stdin",
    )
}

fn model_args() -> [Arg; 3] {
    [
        value("model", "MODEL", "Model for agent nodes"),
        value("provider", "PROVIDER", "LLM provider, e.g. codex"),
        value("reasoning-effort", "EFFORT", "Reasoning effort, e.g. high"),
    ]
}

fn non_blank(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("must not be empty".to_string());
    }
    Ok(value.to_string())
}

fn seconds(value: &str) -> Result<Duration, String> {
    value
        .trim()
        .parse::<f64>()
        .ok()
        .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
        .ok_or_else(|| "expected a number of seconds".to_string())
}

/// The matched command path (`["run", "start"]`) and the leaf's matches.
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
