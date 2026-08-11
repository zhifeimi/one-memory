//! Opt-in pinned-provider release smoke gate.
//!
//! This spends provider quota and creates native sessions in the configured
//! Claude Code and Codex homes. Run it only on the release Mac with:
//!
//! `ONE_MEMORY_RUN_LIVE_SMOKE=1 cargo test --test native_smoke -- --ignored --nocapture`

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const CODEX_VERSION: &str = "0.147.0-alpha.6.5";
const CLAUDE_VERSION: &str = "2.1.220";

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_one-memory"))
}

fn provider_home(variable: &str, fallback: &str) -> PathBuf {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").expect("HOME is required")).join(fallback)
        })
}

fn successful(mut command: Command, label: &str) -> Output {
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("run {label}: {error}"));
    assert!(
        output.status.success(),
        "{label} failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn version(binary: &str) -> String {
    let mut command = Command::new(binary);
    command.arg("--version");
    let output = successful(command, &format!("{binary} --version"));
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn find_session(root: &Path, session_id: &str) -> PathBuf {
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).unwrap().map(Result::unwrap) {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension() == Some(OsStr::new("jsonl"))
                && (path
                    .file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|name| name.contains(session_id))
                    || fs::read_to_string(&path)
                        .is_ok_and(|contents| contents.contains(session_id)))
            {
                return path;
            }
        }
    }
    panic!(
        "native session {session_id} was not found under {}",
        root.display()
    );
}

fn one_memory(
    home: &Path,
    root: &Path,
    codex_home: &Path,
    claude_home: &Path,
    args: &[&str],
    launch_override: Option<(&str, &Path)>,
) -> Output {
    let mut command = Command::new(binary());
    command
        .args(args)
        .current_dir(root)
        .env("ONE_MEMORY_HOME", home)
        .env("ONE_MEMORY_TEST_SECRET_DIR", home.join("test-secrets"))
        .env("ONE_MEMORY_CODEX_HOME", codex_home)
        .env("ONE_MEMORY_CLAUDE_HOME", claude_home)
        .env("ONE_MEMORY_CODEX_VERSION", CODEX_VERSION)
        .env("ONE_MEMORY_CLAUDE_VERSION", CLAUDE_VERSION);
    if let Some((variable, path)) = launch_override {
        command.env(variable, path);
    }
    successful(command, &format!("one-memory {}", args.join(" ")))
}

fn parse_manifest(output: &Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "parse transfer manifest: {error}\n{}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn write_resume_wrapper(path: &Path, provider: &str, log: &Path) {
    let script = if provider == "codex" {
        format!(
            "#!/bin/sh\nset -eu\ntest \"$1\" = resume\ncodex exec resume --skip-git-repo-check --json \"$2\" 'Reply exactly CODEX_CONTINUED.' > '{}' 2>&1\n",
            log.display()
        )
    } else {
        format!(
            "#!/bin/sh\nset -eu\ntest \"$1\" = --resume\nclaude -p --resume \"$2\" --output-format json --tools '' 'Reply exactly CLAUDE_CONTINUED.' > '{}' 2>&1\n",
            log.display()
        )
    };
    fs::write(path, script).unwrap();
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = fs::metadata(path).unwrap().permissions();
    permissions.set_mode(0o700);
    fs::set_permissions(path, permissions).unwrap();
}

#[test]
#[ignore = "spends provider quota and writes opt-in native smoke sessions"]
fn pinned_native_round_trip_resumes_and_continues() {
    assert_eq!(std::env::consts::OS, "macos");
    assert_eq!(
        std::env::var("ONE_MEMORY_RUN_LIVE_SMOKE").as_deref(),
        Ok("1")
    );
    assert!(version("codex").contains(CODEX_VERSION));
    assert!(version("claude").contains(CLAUDE_VERSION));

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    let home = temp.path().join("one-memory-home");
    fs::create_dir(&root).unwrap();
    let codex_home = provider_home("CODEX_HOME", ".codex");
    let claude_home = provider_home("CLAUDE_CONFIG_DIR", ".claude");

    one_memory(&home, &root, &codex_home, &claude_home, &["init"], None);
    let task = one_memory(
        &home,
        &root,
        &codex_home,
        &claude_home,
        &["task", "start", "Pinned native exact-transfer smoke"],
        None,
    );
    let task_id = String::from_utf8(task.stdout).unwrap().trim().to_string();

    let source_id = uuid::Uuid::new_v4().to_string();
    let mut create = Command::new("claude");
    create.current_dir(&root).args([
        "-p",
        "--session-id",
        &source_id,
        "--output-format",
        "json",
        "--tools",
        "",
        "Reply exactly CLAUDE_ORIGIN.",
    ]);
    successful(create, "create Claude source session");
    let source_path = find_session(&claude_home.join("projects"), &source_id);
    let source_before = fs::read(&source_path).unwrap();
    one_memory(
        &home,
        &root,
        &codex_home,
        &claude_home,
        &["capture", "claude", source_path.to_str().unwrap()],
        None,
    );

    let codex_wrapper = temp.path().join("resume-codex.sh");
    write_resume_wrapper(
        &codex_wrapper,
        "codex",
        &temp.path().join("codex-resume.log"),
    );
    let first = parse_manifest(&one_memory(
        &home,
        &root,
        &codex_home,
        &claude_home,
        &["switch", "codex", "--task", &task_id, "--json"],
        Some(("ONE_MEMORY_CODEX_BIN", &codex_wrapper)),
    ));
    assert_eq!(first["status"], "verified");
    assert_eq!(first["fidelity_percent"], 100.0);
    let codex_id = first["target_session_id"].as_str().unwrap();
    let codex_path = PathBuf::from(first["target_path"].as_str().unwrap());
    one_memory(
        &home,
        &root,
        &codex_home,
        &claude_home,
        &["capture", "codex", codex_path.to_str().unwrap()],
        None,
    );

    let claude_wrapper = temp.path().join("resume-claude.sh");
    write_resume_wrapper(
        &claude_wrapper,
        "claude",
        &temp.path().join("claude-resume.log"),
    );
    let second = parse_manifest(&one_memory(
        &home,
        &root,
        &codex_home,
        &claude_home,
        &[
            "switch",
            "claude",
            "--task",
            &task_id,
            "--from-session",
            codex_id,
            "--json",
        ],
        Some(("ONE_MEMORY_CLAUDE_BIN", &claude_wrapper)),
    ));
    assert_eq!(second["status"], "verified");
    assert_eq!(second["fidelity_percent"], 100.0);
    assert!(second["portable_events"].as_u64() > first["portable_events"].as_u64());
    let returned_claude_id = second["target_session_id"].as_str().unwrap();
    let returned_claude_path = PathBuf::from(second["target_path"].as_str().unwrap());
    one_memory(
        &home,
        &root,
        &codex_home,
        &claude_home,
        &["capture", "claude", returned_claude_path.to_str().unwrap()],
        None,
    );

    let third = parse_manifest(&one_memory(
        &home,
        &root,
        &codex_home,
        &claude_home,
        &[
            "switch",
            "codex",
            "--task",
            &task_id,
            "--from-session",
            returned_claude_id,
            "--json",
        ],
        Some(("ONE_MEMORY_CODEX_BIN", &codex_wrapper)),
    ));
    assert_eq!(third["status"], "verified");
    assert_eq!(third["fidelity_percent"], 100.0);
    assert!(third["portable_events"].as_u64() > second["portable_events"].as_u64());
    assert_eq!(fs::read(source_path).unwrap(), source_before);

    eprintln!(
        "live round trip verified: {} -> {} -> {} -> {}",
        source_id,
        codex_id,
        returned_claude_id,
        third["target_session_id"].as_str().unwrap()
    );
}
