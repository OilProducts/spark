//! Domains list their commands, and Spark prints help on stdout with exit 0.

use std::process::Command;

/// Each command path and the subcommands its help lists.
const TREE: &[(&str, &[&str])] = &[
    (
        "",
        &[
            "flow",
            "run",
            "conversation",
            "send",
            "request",
            "inbox",
            "models",
            "usage",
            "connection",
            "project",
            "mission",
            "role",
            "playbook",
            "model-profile",
            "trigger",
            "settings",
            "environment",
        ],
    ),
    ("flow", &["list", "get", "validate"]),
    (
        "run",
        &[
            "start",
            "list",
            "get",
            "cancel",
            "retry",
            "continue",
            "events",
            "journal",
            "context",
            "artifacts",
            "questions",
            "answer",
            "steer",
            "transcript",
            "result",
            "checkpoint",
        ],
    ),
    (
        "conversation",
        &[
            "list",
            "read",
            "create",
            "interrupt",
            "retry",
            "delete",
            "settings",
            "answer",
        ],
    ),
    ("request", &["create", "resolve", "withdraw", "list"]),
    (
        "project",
        &["list", "register", "delete", "metadata", "state"],
    ),
    (
        "mission",
        &[
            "list", "get", "create", "update", "start", "cancel", "wait", "close",
        ],
    ),
    ("role", &["list", "start", "stop", "get", "memory"]),
    ("playbook", &["list", "get"]),
    ("model-profile", &["list", "get"]),
    (
        "trigger",
        &["list", "get", "issues", "create", "update", "delete"],
    ),
    ("settings", &["get", "validate", "set"]),
    (
        "environment",
        &["show", "sharing", "invite", "pair-code", "tokens", "link"],
    ),
    ("environment sharing", &["show", "enable", "disable"]),
    ("environment tokens", &["list", "revoke"]),
    ("environment link", &["add", "list", "projects", "remove"]),
];

fn help(args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_spark"))
        .args(args)
        .env_clear()
        .output()
        .expect("run spark");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "spark {args:?}: {stderr}");
    assert_eq!(stderr, "", "spark {args:?}");
    let stdout = String::from_utf8(output.stdout).expect("stdout utf8");
    let path = args.iter().filter(|arg| !arg.starts_with('-'));
    let usage = format!(
        "Usage: spark {}",
        path.copied().collect::<Vec<_>>().join(" ")
    );
    assert!(stdout.contains(&usage), "spark {args:?}:\n{stdout}");
    stdout
}

/// The first word of each line under `Commands:`.
fn listed(help: &str) -> Vec<&str> {
    help.lines()
        .skip_while(|line| *line != "Commands:")
        .skip(1)
        .take_while(|line| !line.trim().is_empty())
        .filter_map(|line| line.split_whitespace().next())
        .collect()
}

#[test]
fn domains_list_their_commands_and_help_exits_zero() {
    for (path, subcommands) in TREE {
        let path = path.split_whitespace().collect::<Vec<_>>();
        let help = help(&path);
        assert_eq!(listed(&help), *subcommands, "spark {path:?}:\n{help}");
    }

    // ponytail: clap shares leaf help handling; cover required arguments and
    // nested commands once. Add cases if a command gets custom help handling.
    for args in [
        vec!["--help"],
        vec!["-h"],
        vec!["run", "start", "--help"],
        vec!["environment", "tokens", "revoke", "-h"],
    ] {
        let help = help(&args);
        assert!(help.contains("Options:"), "spark {args:?}:\n{help}");
    }

    for (args, expected) in [
        (
            &["run", "start", "--help"][..],
            &[
                "--detached",
                "SPARK_CONVERSATION_HANDLE",
                "SPARK_PROJECT_PATH",
            ][..],
        ),
        (
            &["run", "list", "--help"][..],
            &["--all-projects", "SPARK_PROJECT_PATH"][..],
        ),
        (
            &["run", "continue", "--help"][..],
            &["--detached", "SPARK_CONVERSATION_HANDLE"][..],
        ),
        (
            &["mission", "get", "--help"][..],
            &["SPARK_MISSION_ID", "SPARK_PROJECT_PATH"][..],
        ),
        (
            &["mission", "list", "--help"][..],
            &["--all-projects", "SPARK_PROJECT_PATH"][..],
        ),
        (
            &["trigger", "list", "--help"][..],
            &["--all-projects", "SPARK_PROJECT_PATH"][..],
        ),
        (&["inbox", "--help"][..], &["--project", "--text"][..]),
        (
            &["trigger", "issues", "--help"][..],
            &["--all-projects", "SPARK_PROJECT_PATH", "--text"][..],
        ),
        (
            &["usage", "--help"][..],
            &["--provider", "claude, codex, antigravity", "--text"][..],
        ),
        (
            &["connection", "--help"][..],
            &["--provider", "claude, codex", "--text"][..],
        ),
        (&["project", "register", "--help"][..], &["<PATH>"][..]),
        (
            &["project", "metadata", "--help"][..],
            &["SPARK_PROJECT_PATH", "--text"][..],
        ),
        (
            &["project", "state", "--help"][..],
            &["--favorite", "Examples:"][..],
        ),
        (
            &["role", "get", "--help"][..],
            &["SPARK_PROJECT_PATH", "--text"][..],
        ),
        (
            &["role", "memory", "--help"][..],
            &["SPARK_PROJECT_PATH", "--file", "--text"][..],
        ),
        (
            &["mission", "create", "--help"][..],
            &["--environment", "--project", "--start"][..],
        ),
        (
            &["run", "start", "--help"][..],
            &["--environment", "--project"][..],
        ),
        (
            &["conversation", "list", "--help"][..],
            &["--all-projects", "SPARK_PROJECT_PATH", "--text"][..],
        ),
        (
            &["conversation", "read", "--help"][..],
            &["--last", "--before", "--text"][..],
        ),
        (
            &["conversation", "create", "--help"][..],
            &[
                "--message",
                "--from",
                "--detached",
                "--provider",
                "--model",
                "--effort",
                "--mode",
                "SPARK_PROJECT_PATH",
                "SPARK_CONVERSATION_HANDLE",
                "stdin",
                "Examples:",
            ][..],
        ),
        (
            &["send", "--help"][..],
            &[
                "--to",
                "--at",
                "--from",
                "--request",
                "--message",
                "SPARK_CONVERSATION_HANDLE",
                "stdin",
            ][..],
        ),
        (
            &["request", "create", "--help"][..],
            &["--to", "user", "--from", "--message"][..],
        ),
        (
            &["request", "list", "--help"][..],
            &["--to", "user", "self"][..],
        ),
        (
            &["conversation", "retry", "--help"][..],
            &["--turn", "latest failed turn"][..],
        ),
        (
            &["conversation", "settings", "--help"][..],
            &[
                "SPARK_CONVERSATION_HANDLE",
                "--json",
                "--effort",
                "Examples:",
            ][..],
        ),
        (
            &["conversation", "answer", "--help"][..],
            &[
                "--request",
                "--option",
                "--text",
                "An answer for every question",
                "--form",
                "Examples:",
            ][..],
        ),
        (&["run", "get", "--help"][..], &["SPARK_RUN_ID"][..]),
        (
            &["run", "journal", "--help"][..],
            &["SPARK_RUN_ID", "--limit", "--before"][..],
        ),
        (&["run", "context", "--help"][..], &["SPARK_RUN_ID"][..]),
        (
            &["run", "artifacts", "--help"][..],
            &["SPARK_RUN_ID", "[PATH]"][..],
        ),
        (
            &["run", "steer", "--help"][..],
            &["SPARK_RUN_ID", "--message", "--node"][..],
        ),
        (
            &["run", "transcript", "--help"][..],
            &[
                "SPARK_RUN_ID",
                "--node",
                "--stage",
                "--attempt",
                "from the executions in spark run get",
                "--text",
            ][..],
        ),
        (
            &["run", "result", "--help"][..],
            &["SPARK_RUN_ID", "--text"][..],
        ),
        (&["run", "checkpoint", "--help"][..], &["SPARK_RUN_ID"][..]),
        (
            &["models", "--help"][..],
            &["--project", "--refresh", "--text"][..],
        ),
        (
            &["settings", "get", "--help"][..],
            &[
                "--workspace",
                "--conversation",
                "--conversation-id",
                "--client",
                "runtime.revision",
                "expected_revision",
            ][..],
        ),
        (
            &["mission", "create", "--help"][..],
            &[
                "--title",
                "--description",
                "--playbook",
                "--start",
                "Examples:",
                "\"fields\"",
                "\"concurrent_runs\"",
                "\"total_runs\"",
            ][..],
        ),
        (
            &["mission", "update", "--help"][..],
            &["Examples:", "\"revision\"", "\"fields\"", "\"note\""][..],
        ),
        (
            &["trigger", "create", "--help"][..],
            &[
                "Examples:",
                "\"source_type\"",
                "\"interval_seconds\"",
                "\"action\"",
                "\"flow_name\"",
                "\"static_context\"",
                "\"mission_id\"",
            ][..],
        ),
        (
            &["trigger", "update", "--help"][..],
            &[
                "Examples:",
                "\"expected_revision\"",
                "\"enabled\"",
                "\"interval_seconds\"",
            ][..],
        ),
        (
            &["settings", "validate", "--help"][..],
            &[
                "Examples:",
                "\"expected_revision\"",
                "\"section\"",
                "\"value\"",
                "\"reasoning_effort\"",
            ][..],
        ),
        (
            &["settings", "set", "--help"][..],
            &[
                "Examples:",
                "\"expected_revision\"",
                "\"section\"",
                "\"value\"",
                "\"reasoning_effort\"",
            ][..],
        ),
        (
            &["run", "start", "--help"][..],
            &[
                "Examples:",
                "--input",
                "--context",
                "--node-overrides",
                "\"llm_provider\"",
                "\"llm_model\"",
                "\"reasoning_effort\"",
            ][..],
        ),
        (
            &["run", "answer", "--help"][..],
            &[
                "Examples:",
                "--option",
                "--text",
                "--form",
                "--note",
                "\"action\":\"accept\"",
                "\"content\"",
            ][..],
        ),
    ] {
        let text = help(args);
        for needle in expected {
            assert!(
                text.contains(needle),
                "spark {args:?} help missing {needle}:\n{text}"
            );
        }
    }
}

#[test]
fn help_examples_build_valid_request_plans() {
    let env = std::collections::BTreeMap::from([
        (
            "SPARK_API_BASE_URL".to_string(),
            "http://127.0.0.1:8010".to_string(),
        ),
        (
            spark_common::project::PROJECT_PATH_ENV.to_string(),
            "/tmp/project".to_string(),
        ),
    ]);
    let commands: &[&[&str]] = &[
        &["mission", "create", "--help"],
        &["mission", "update", "--help"],
        &["trigger", "create", "--help"],
        &["trigger", "update", "--help"],
        &["settings", "get", "--help"],
        &["settings", "validate", "--help"],
        &["settings", "set", "--help"],
        &["run", "start", "--help"],
        &["run", "answer", "--help"],
        &["conversation", "create", "--help"],
        &["conversation", "settings", "--help"],
        &["conversation", "answer", "--help"],
        &["project", "state", "--help"],
    ];
    let mut checked = 0usize;
    for args in commands {
        let text = help(args);
        for line in text
            .lines()
            .skip_while(|line| *line != "Examples:")
            .skip(1)
            .take_while(|line| !line.trim().is_empty())
        {
            let tokens = split_shell_words(line.trim());
            assert_eq!(tokens.first().map(String::as_str), Some("spark"), "{line}");
            spark_cli::request_plan_with_args_env_and_stdin(&tokens, &env, "")
                .unwrap_or_else(|err| panic!("help example failed to plan `{line}`: {err:?}"));
            checked += 1;
        }
    }
    assert!(
        checked >= 20,
        "expected at least 20 examples, got {checked}"
    );
}

#[test]
fn version_flags_exit_zero_with_workspace_version() {
    let expected = format!("spark {}\n", env!("CARGO_PKG_VERSION"));
    for flag in ["--version", "-V"] {
        let output = Command::new(env!("CARGO_BIN_EXE_spark"))
            .arg(flag)
            .env_clear()
            .output()
            .expect("run spark");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(0), "spark {flag}: {stderr}");
        assert_eq!(stderr, "", "spark {flag}");
        let stdout = String::from_utf8(output.stdout).expect("stdout utf8");
        assert_eq!(stdout, expected, "spark {flag}");
    }
}

fn split_shell_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current: Option<String> = None;
    let mut quote = None;
    for ch in text.chars() {
        match (quote, ch) {
            (Some(open), ch) if ch == open => quote = None,
            (Some(_), ch) => current.get_or_insert_with(String::new).push(ch),
            (None, '\'' | '"') => {
                quote = Some(ch);
                current.get_or_insert_with(String::new);
            }
            (None, ch) if ch.is_whitespace() => words.extend(current.take()),
            (None, ch) => current.get_or_insert_with(String::new).push(ch),
        }
    }
    words.extend(current);
    words
}
