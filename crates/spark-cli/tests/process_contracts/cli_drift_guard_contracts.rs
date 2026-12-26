//! The drift guard: every `spark` command the guides, skills and prompts
//! teach parses against the real command tree.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use spark_cli::{request_plan_with_args_env_and_stdin, EXIT_USAGE_ERROR};

/// The Rust sources whose prompt strings teach `spark` commands.
const PROMPT_SOURCES: [&str; 3] = [
    "crates/spark-workspace/src/conversations/frame.rs",
    "crates/spark-workspace/src/environments.rs",
    "crates/spark-storage/src/conversation/operations.rs",
];

#[test]
fn every_taught_spark_command_parses() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = PROMPT_SOURCES.map(|path| root.join(path)).to_vec();
    files.extend(markdown_files(
        &root.join("crates/spark-assets/assets/guides"),
    ));
    for entry in fs::read_dir(root.join("crates/spark-assets/assets/skills")).unwrap() {
        files.push(entry.unwrap().path().join("SKILL.md"));
    }
    let env = BTreeMap::from([
        (
            "SPARK_API_BASE_URL".to_string(),
            "http://127.0.0.1:9".to_string(),
        ),
        (
            spark_common::project::CONVERSATION_HANDLE_ENV.to_string(),
            "amber-owl".to_string(),
        ),
        (
            spark_common::project::PROJECT_PATH_ENV.to_string(),
            "/tmp/project".to_string(),
        ),
    ]);
    let mut checked = 0;
    let mut broken = Vec::new();
    for file in &files {
        let text = fs::read_to_string(file).expect("read teaching source");
        for command in taught_commands(&text) {
            checked += 1;
            let args = sample_arguments(&command);
            // A plan, help, or a local error such as a missing file all
            // parse; only a usage error means the teaching drifted.
            if let Err(output) = request_plan_with_args_env_and_stdin(&args, &env, "{}") {
                if output.exit_code == EXIT_USAGE_ERROR {
                    broken.push(format!(
                        "{}: `{}` -> {args:?}: {}",
                        file.display(),
                        command.text,
                        output.stderr.trim()
                    ));
                }
            }
        }
    }
    assert!(checked > 20, "found only {checked} taught commands");
    assert!(
        broken.is_empty(),
        "taught commands that do not parse:\n{}",
        broken.join("\n")
    );
}

#[test]
fn the_drift_guard_rejects_a_command_that_does_not_parse() {
    let env = BTreeMap::new();
    let text = "Launch with `spark convo run-request --conversation {handle} --flow <name>`, `spark convo start`, or `spark conversation bogus`.";
    let commands = taught_commands(text);
    assert_eq!(
        commands
            .iter()
            .map(|command| command.text.as_str())
            .collect::<Vec<_>>(),
        [
            "spark convo run-request --conversation {handle} --flow <name>",
            "spark convo start",
            "spark conversation bogus",
        ]
    );
    assert_eq!(
        sample_arguments(&commands[1]),
        ["spark", "convo", "start", "--help"]
    );
    assert_eq!(
        sample_arguments(&commands[2]),
        ["spark", "conversation", "bogus", "--help"]
    );
    for command in &commands {
        let output = request_plan_with_args_env_and_stdin(sample_arguments(command), &env, "")
            .expect_err("invalid command must fail");
        assert_eq!(output.exit_code, EXIT_USAGE_ERROR, "{}", command.text);
    }

    let session_env = BTreeMap::from([
        (
            "SPARK_API_BASE_URL".to_string(),
            "http://127.0.0.1:9".to_string(),
        ),
        (
            spark_common::project::CONVERSATION_HANDLE_ENV.to_string(),
            "amber-owl".to_string(),
        ),
    ]);
    let valid_at = taught_commands(
        "Schedule with `spark send --to self --at <RFC3339 timestamp> --message -`.",
    );
    assert!(request_plan_with_args_env_and_stdin(
        sample_arguments(&valid_at[0]),
        &session_env,
        "Ping",
    )
    .is_ok());
    let invalid_at =
        taught_commands("Schedule with `spark send --to self --at tomorrow --message -`.");
    let err = request_plan_with_args_env_and_stdin(
        sample_arguments(&invalid_at[0]),
        &session_env,
        "Ping",
    )
    .expect_err("literal bad timestamp must fail");
    assert_eq!(err.exit_code, EXIT_USAGE_ERROR);

    let mut board_env = session_env;
    board_env.insert(
        spark_common::project::PROJECT_PATH_ENV.into(),
        "/tmp/project".into(),
    );
    for taught in taught_commands(
        "Use `spark board list --limit <n>`, `spark board read <id> --last <n>`, \
         `spark board post --subject <text> --message - --client-post-id <id>`, \
         `spark board reply <id> --message - --client-post-id <id>`, \
         `spark board follow <id>`, `spark board join <project>@<environment>`, \
         `spark board join <project@environment>`, `spark board leave --text`, \
         and `spark board status --text`.",
    ) {
        assert!(
            request_plan_with_args_env_and_stdin(sample_arguments(&taught), &board_env, "Hello")
                .is_ok(),
            "expected taught board command to parse: {}",
            taught.text
        );
    }
    for taught in taught_commands("Use `spark board leave` or `spark board status`.") {
        let help = request_plan_with_args_env_and_stdin(sample_arguments(&taught), &board_env, "")
            .expect_err("bare prose command checks --help");
        assert_eq!(help.exit_code, 0, "{}", taught.text);
    }
    for bad_board in taught_commands("Use `spark board read nope` or `spark board join missing`.") {
        let err =
            request_plan_with_args_env_and_stdin(sample_arguments(&bad_board), &board_env, "")
                .expect_err("invalid board command must fail");
        assert_eq!(err.exit_code, EXIT_USAGE_ERROR, "{}", bad_board.text);
    }
}

#[test]
fn frame_cli_domain_map_lists_literal_subcommands() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let frame = fs::read_to_string(root.join("crates/spark-workspace/src/conversations/frame.rs"))
        .expect("read frame.rs");
    let (_, after_prefix) = frame
        .split_once("CLI domains: ")
        .expect("frame.rs must list CLI domains");
    let (domain_list, _) = after_prefix
        .split_once(". Run ")
        .expect("CLI domains sentence must end before `. Run `");

    let env = BTreeMap::new();
    let mut checked = 0;
    let mut rest = domain_list;
    while let Some((_, after_open)) = rest.split_once('`') {
        let (domain, after_close) = after_open.split_once('`').expect("closing backtick");
        checked += 1;
        if let Err(output) =
            request_plan_with_args_env_and_stdin(["spark", domain, "--help"], &env, "")
        {
            assert_ne!(
                output.exit_code, EXIT_USAGE_ERROR,
                "invalid CLI domain `{domain}`: {}",
                output.stderr
            );
        }
        rest = after_close;
        if let Some(after_paren) = rest.strip_prefix(" (") {
            let (subs, after_subs) = after_paren.split_once(')').expect("closing paren");
            for sub in subs.split('/') {
                checked += 1;
                if let Err(output) =
                    request_plan_with_args_env_and_stdin(["spark", domain, sub, "--help"], &env, "")
                {
                    assert_ne!(
                        output.exit_code, EXIT_USAGE_ERROR,
                        "invalid CLI subcommand `spark {domain} {sub}`: {}",
                        output.stderr
                    );
                }
            }
            rest = after_subs;
        }
    }
    assert!(checked >= 30, "expected full CLI domain map, got {checked}");
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TaughtCommand {
    text: String,
    in_prose: bool,
}

fn markdown_files(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .expect("read assets dir")
        .map(|entry| entry.expect("dir entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect()
}

/// Backticked spans and fenced lines that start with `spark `.
fn taught_commands(text: &str) -> Vec<TaughtCommand> {
    let mut commands = Vec::new();
    let mut fenced = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        } else if fenced {
            commands.push(TaughtCommand {
                text: line.trim().to_string(),
                in_prose: false,
            });
        } else {
            commands.extend(
                line.split('`')
                    .skip(1)
                    .step_by(2)
                    .map(|span| TaughtCommand {
                        text: span.to_string(),
                        in_prose: true,
                    }),
            );
        }
    }
    commands.retain(|command| command.text.starts_with("spark "));
    commands
}

/// Whether an inline prose span only names a command path (e.g. `spark run start`),
/// with no flags, placeholders, quotes, or shell operators.
fn is_bare_command_name(command: &str) -> bool {
    if command.contains(['<', '>', '{', '}', '\'', '"', '|', '&', ';']) {
        return false;
    }
    let words: Vec<&str> = command.split_whitespace().collect();
    words.len() >= 2
        && words[0] == "spark"
        && words[1..].iter().all(|word| {
            word.starts_with(|ch: char| ch.is_ascii_lowercase())
                && word
                    .chars()
                    .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
        })
}

/// The command's words with sample values for its placeholders: `<...>`
/// and `{...}` become `x`, `a|b` becomes `a`, and `spark <domain>` names a
/// real domain. Bare command-name mentions in prose are checked via `--help`.
/// Stops at a shell operator.
fn sample_arguments(command: &TaughtCommand) -> Vec<String> {
    if command.in_prose && is_bare_command_name(&command.text) {
        let mut args: Vec<String> = command
            .text
            .split_whitespace()
            .map(str::to_string)
            .collect();
        args.push("--help".to_string());
        return args;
    }
    let command = command
        .text
        .replace("spark <domain>", "spark conversation")
        .replace("$SPARK_PROJECT_PATH", "/tmp/project");
    let mut sample = String::new();
    let mut closing = None;
    let mut placeholder = String::new();
    for ch in command.chars() {
        match (closing, ch) {
            (None, '<') => {
                closing = Some('>');
                placeholder.clear();
            }
            (None, '{') => {
                closing = Some('}');
                placeholder.clear();
            }
            (None, ch) => sample.push(ch),
            (Some(close), ch) if ch == close => {
                closing = None;
                let lower = placeholder.to_ascii_lowercase();
                if lower.contains("timestamp") || lower.contains("rfc3339") {
                    sample.push_str("2030-01-01T10:00:00Z");
                } else if lower.contains('@') {
                    sample.push_str("x@x");
                } else if command.starts_with("spark board ")
                    && matches!(lower.as_str(), "id" | "n")
                {
                    sample.push('1');
                } else {
                    sample.push('x');
                }
            }
            (Some(_), ch) => placeholder.push(ch),
        }
    }
    shell_words(&sample)
        .into_iter()
        .take_while(|word| !matches!(word.as_str(), "|" | "&&" | ";"))
        .map(|word| word.split('|').next().unwrap_or_default().to_string())
        .collect()
}

/// Splits on whitespace, keeping single- and double-quoted text together.
fn shell_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for ch in text.chars() {
        match (quote, ch) {
            (Some(open), ch) if ch == open => quote = None,
            (Some(_), ch) => word.get_or_insert_with(String::new).push(ch),
            (None, '"' | '\'') => {
                quote = Some(ch);
                word.get_or_insert_with(String::new);
            }
            (None, ch) if ch.is_whitespace() => words.extend(word.take()),
            (None, ch) => word.get_or_insert_with(String::new).push(ch),
        }
    }
    words.extend(word);
    words
}
