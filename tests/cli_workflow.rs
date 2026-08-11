use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_one-memory"))
}

fn run(home: &Path, cwd: &Path, args: &[&str]) -> Output {
    let output = Command::new(binary())
        .args(args)
        .current_dir(cwd)
        .env("ONE_MEMORY_HOME", home)
        .env("ONE_MEMORY_TEST_SECRET_DIR", home.join("test-secrets"))
        .output()
        .unwrap();
    if !output.status.success() {
        panic!(
            "command {:?} failed\nstdout: {}\nstderr: {}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    output
}

#[test]
fn project_task_capture_checkpoint_and_switch() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    fs::create_dir(&root).unwrap();
    let home = temp.path().join("one-memory-home");
    run(&home, &root, &["init"]);
    let task = run(
        &home,
        &root,
        &[
            "task",
            "start",
            "Implement refresh rotation",
            "--success",
            "rotation test passes",
            "--constraint",
            "Do not change schema",
        ],
    );
    let task_id = String::from_utf8(task.stdout).unwrap().trim().to_string();

    let transcript = temp.path().join("claude.jsonl");
    fs::write(
        &transcript,
        include_str!("fixtures/claude-2.1.220.jsonl")
            .replace("__PROJECT__", root.to_str().unwrap()),
    )
    .unwrap();
    run(
        &home,
        &root,
        &["capture", "claude", transcript.to_str().unwrap()],
    );
    let codex_transcript = temp.path().join("codex.jsonl");
    fs::write(
        &codex_transcript,
        include_str!("fixtures/codex-0.147.0-alpha.6.5.jsonl")
            .replace("__PROJECT__", root.to_str().unwrap()),
    )
    .unwrap();
    run(
        &home,
        &root,
        &["capture", "codex", codex_transcript.to_str().unwrap()],
    );
    run(
        &home,
        &root,
        &[
            "checkpoint",
            "--task",
            &task_id,
            "--note",
            "Do not redo persistence analysis.",
        ],
    );
    let handoff = fs::read_to_string(root.join(".one-memory/HANDOFF.md")).unwrap();
    assert!(handoff.contains("Implement refresh rotation"));
    assert!(handoff.contains("Do not change schema"));
    assert!(handoff.contains("atomic invalidation"));
    assert!(handoff.contains("cargo test"));
    assert!(handoff.contains("**passed**"));

    let hits = run(
        &home,
        &root,
        &["search", "rotation", "--task", &task_id, "--json"],
    );
    let hits = String::from_utf8(hits.stdout).unwrap();
    assert!(hits.contains("\"provider\": \"claude\""));
    assert!(hits.contains("rotation"));

    let mock = temp.path().join("mock-codex.sh");
    let args_file = temp.path().join("codex-args.txt");
    fs::write(
        &mock,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
            args_file.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(&mock).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&mock, permissions).unwrap();
    }
    let output = Command::new(binary())
        .args(["switch", "codex", "--task", &task_id, "--mode", "summary"])
        .current_dir(&root)
        .env("ONE_MEMORY_HOME", &home)
        .env("ONE_MEMORY_TEST_SECRET_DIR", home.join("test-secrets"))
        .env("ONE_MEMORY_CODEX_BIN", &mock)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let launched = fs::read_to_string(args_file).unwrap();
    assert!(launched.contains("Continue One Memory task"));
    assert!(launched.contains("HANDOFF.md"));
}

#[test]
fn exact_switch_creates_verified_native_session_and_preserves_source() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    fs::create_dir(&root).unwrap();
    let home = temp.path().join("one-memory-home");
    let claude_home = temp.path().join("claude-home");
    let codex_home = temp.path().join("codex-home");
    let claude_project = claude_home.join("projects/fixture-project");
    fs::create_dir_all(&claude_project).unwrap();
    fs::create_dir_all(codex_home.join("sessions")).unwrap();
    let codex_state = codex_home.join("state_5.sqlite");
    fs::write(&codex_state, b"provider database sentinel").unwrap();

    run(&home, &root, &["init"]);
    let task = run(&home, &root, &["task", "start", "Exact transfer task"]);
    let task_id = String::from_utf8(task.stdout).unwrap().trim().to_string();
    let source = claude_project.join("claude-fixture-2.1.220.jsonl");
    fs::write(
        &source,
        include_str!("fixtures/claude-2.1.220.jsonl")
            .replace("__PROJECT__", root.to_str().unwrap()),
    )
    .unwrap();
    let source_before = fs::read(&source).unwrap();
    run(
        &home,
        &root,
        &["capture", "claude", source.to_str().unwrap()],
    );

    let dry_run = Command::new(binary())
        .args(["switch", "codex", "--task", &task_id, "--dry-run", "--json"])
        .current_dir(&root)
        .env("ONE_MEMORY_HOME", &home)
        .env("ONE_MEMORY_TEST_SECRET_DIR", home.join("test-secrets"))
        .env("ONE_MEMORY_CLAUDE_HOME", &claude_home)
        .env("ONE_MEMORY_CODEX_HOME", &codex_home)
        .env("ONE_MEMORY_CLAUDE_VERSION", "2.1.220")
        .env("ONE_MEMORY_CODEX_VERSION", "0.147.0-alpha.6.5")
        .output()
        .unwrap();
    assert!(dry_run.status.success());
    let dry_manifest: serde_json::Value = serde_json::from_slice(&dry_run.stdout).unwrap();
    assert_eq!(dry_manifest["status"], "dry-run");
    assert!(!PathBuf::from(dry_manifest["target_path"].as_str().unwrap()).exists());
    assert!(!root.join(".one-memory/HANDOFF.md").exists());

    let mock = temp.path().join("mock-codex.sh");
    let args_file = temp.path().join("exact-codex-args.txt");
    fs::write(
        &mock,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
            args_file.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(&mock).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&mock, permissions).unwrap();
    }

    let output = Command::new(binary())
        .args(["switch", "codex", "--task", &task_id, "--json"])
        .current_dir(&root)
        .env("ONE_MEMORY_HOME", &home)
        .env("ONE_MEMORY_TEST_SECRET_DIR", home.join("test-secrets"))
        .env("ONE_MEMORY_CLAUDE_HOME", &claude_home)
        .env("ONE_MEMORY_CODEX_HOME", &codex_home)
        .env("ONE_MEMORY_CLAUDE_VERSION", "2.1.220")
        .env("ONE_MEMORY_CODEX_VERSION", "0.147.0-alpha.6.5")
        .env("ONE_MEMORY_CODEX_BIN", &mock)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let manifest: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(manifest["status"], "verified");
    assert_eq!(manifest["fidelity_percent"], 100.0);
    assert!(manifest["portable_events"].as_u64().unwrap() >= 8);
    let target_path = PathBuf::from(manifest["target_path"].as_str().unwrap());
    assert!(target_path.exists());
    assert_eq!(fs::read(&source).unwrap(), source_before);
    assert_eq!(
        fs::read(&codex_state).unwrap(),
        b"provider database sentinel"
    );
    let launched = fs::read_to_string(args_file).unwrap();
    assert!(launched.starts_with("resume\n"));
    assert!(launched.contains(manifest["target_session_id"].as_str().unwrap()));

    let shown = run(
        &home,
        &root,
        &[
            "transfer",
            "show",
            manifest["id"].as_str().unwrap(),
            "--json",
        ],
    );
    let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(shown["target_sha256"], manifest["target_sha256"]);
}

#[test]
fn exact_switch_codex_to_claude_is_bidirectional() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    fs::create_dir(&root).unwrap();
    let home = temp.path().join("one-memory-home");
    let claude_home = temp.path().join("claude-home");
    let codex_home = temp.path().join("codex-home");
    let codex_sessions = codex_home.join("sessions/2026/08/11");
    fs::create_dir_all(&codex_sessions).unwrap();
    fs::create_dir_all(claude_home.join("projects")).unwrap();

    run(&home, &root, &["init"]);
    let task = run(&home, &root, &["task", "start", "Reverse exact transfer"]);
    let task_id = String::from_utf8(task.stdout).unwrap().trim().to_string();
    let source = codex_sessions.join("rollout-2026-08-11T00-02-00-codex-fixture-0.147.jsonl");
    fs::write(
        &source,
        include_str!("fixtures/codex-0.147.0-alpha.6.5.jsonl")
            .replace("__PROJECT__", root.to_str().unwrap()),
    )
    .unwrap();
    run(
        &home,
        &root,
        &["capture", "codex", source.to_str().unwrap()],
    );

    let mock = temp.path().join("mock-claude.sh");
    let args_file = temp.path().join("exact-claude-args.txt");
    fs::write(
        &mock,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
            args_file.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(&mock).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&mock, permissions).unwrap();
    }
    let output = Command::new(binary())
        .args(["switch", "claude", "--task", &task_id, "--json"])
        .current_dir(&root)
        .env("ONE_MEMORY_HOME", &home)
        .env("ONE_MEMORY_TEST_SECRET_DIR", home.join("test-secrets"))
        .env("ONE_MEMORY_CLAUDE_HOME", &claude_home)
        .env("ONE_MEMORY_CODEX_HOME", &codex_home)
        .env("ONE_MEMORY_CLAUDE_VERSION", "2.1.220")
        .env("ONE_MEMORY_CODEX_VERSION", "0.147.0-alpha.6.5")
        .env("ONE_MEMORY_CLAUDE_BIN", &mock)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let manifest: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(manifest["status"], "verified");
    assert_eq!(manifest["source_provider"], "codex");
    assert_eq!(manifest["target_provider"], "claude");
    assert!(PathBuf::from(manifest["target_path"].as_str().unwrap()).exists());
    let launched = fs::read_to_string(args_file).unwrap();
    assert!(launched.starts_with("--resume\n"));
    assert!(launched.contains(manifest["target_session_id"].as_str().unwrap()));
}

#[test]
fn hook_installation_preserves_existing_configuration_and_uninstalls_cleanly() {
    let temp = tempfile::tempdir().unwrap();
    let fake_home = temp.path().join("user");
    let omem_home = temp.path().join("one-memory");
    fs::create_dir_all(fake_home.join(".codex")).unwrap();
    fs::create_dir_all(fake_home.join(".claude")).unwrap();
    fs::write(
        fake_home.join(".codex/config.toml"),
        "notify = [\"existing-notifier\", \"turn-ended\"]\n",
    )
    .unwrap();
    fs::write(
        fake_home.join(".claude/settings.json"),
        r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"existing-hook"}]}]}}"#,
    )
    .unwrap();
    fs::write(fake_home.join(".claude.json"), "{}").unwrap();

    let invoke = |args: &[&str]| {
        let output = Command::new(binary())
            .args(args)
            .current_dir(temp.path())
            .env("HOME", &fake_home)
            .env("ONE_MEMORY_HOME", &omem_home)
            .env("ONE_MEMORY_TEST_SECRET_DIR", omem_home.join("test-secrets"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    invoke(&["install-hooks"]);
    invoke(&["install-hooks"]);
    let codex = fs::read_to_string(fake_home.join(".codex/config.toml")).unwrap();
    assert!(codex.contains("internal"));
    assert!(codex.contains("one-memory"));
    let app = fs::read_to_string(omem_home.join("config/config.toml")).unwrap();
    assert!(app.contains("existing-notifier"));
    let claude = fs::read_to_string(fake_home.join(".claude/settings.json")).unwrap();
    assert!(claude.contains("existing-hook"));
    assert!(claude.contains("internal hook claude"));
    assert_eq!(claude.matches("internal hook claude").count(), 2);

    invoke(&["uninstall-hooks"]);
    let codex = fs::read_to_string(fake_home.join(".codex/config.toml")).unwrap();
    assert!(codex.contains("existing-notifier"));
    assert!(!codex.contains("one-memory"));
    let claude = fs::read_to_string(fake_home.join(".claude/settings.json")).unwrap();
    assert!(claude.contains("existing-hook"));
    assert!(!claude.contains("internal hook claude"));
}

#[test]
fn encrypted_sync_pairs_two_devices_and_converges() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    fs::create_dir(&root).unwrap();
    let home_a = temp.path().join("a");
    let home_b = temp.path().join("b");
    let sync = temp.path().join("sync");
    fs::create_dir(&sync).unwrap();
    run(&home_a, &root, &["init"]);
    run(&home_b, &root, &["init"]);
    run(
        &home_a,
        &root,
        &["sync", "configure", sync.to_str().unwrap()],
    );
    run(
        &home_b,
        &root,
        &["sync", "configure", sync.to_str().unwrap()],
    );

    let request = temp.path().join("pair-request.json");
    let grant = temp.path().join("pair-grant.json");
    run(
        &home_b,
        &root,
        &["pair", "export", request.to_str().unwrap()],
    );
    run(
        &home_a,
        &root,
        &[
            "pair",
            "authorize",
            request.to_str().unwrap(),
            grant.to_str().unwrap(),
        ],
    );
    run(&home_b, &root, &["pair", "import", grant.to_str().unwrap()]);

    let created = run(&home_a, &root, &["task", "start", "Cross-device task"]);
    let task_id = String::from_utf8(created.stdout)
        .unwrap()
        .trim()
        .to_string();
    run(&home_a, &root, &["sync", "push"]);
    run(&home_b, &root, &["sync", "pull"]);
    let tasks = run(&home_b, &root, &["task", "list"]);
    assert!(String::from_utf8(tasks.stdout).unwrap().contains(&task_id));

    run(&home_b, &root, &["rebuild-index"]);
    let tasks = run(&home_b, &root, &["task", "list"]);
    assert!(String::from_utf8(tasks.stdout).unwrap().contains(&task_id));

    let device_b_id = serde_json::from_slice::<serde_json::Value>(&fs::read(&request).unwrap())
        .unwrap()["device_id"]
        .as_str()
        .unwrap()
        .to_string();
    run(&home_a, &root, &["revoke-device", &device_b_id]);
    run(&home_a, &root, &["sync", "push"]);
    run(&home_b, &root, &["sync", "pull"]);

    let stale_write = Command::new(binary())
        .args(["task", "start", "stale device write"])
        .current_dir(&root)
        .env("ONE_MEMORY_HOME", &home_b)
        .env("ONE_MEMORY_TEST_SECRET_DIR", home_b.join("test-secrets"))
        .output()
        .unwrap();
    assert!(!stale_write.status.success());
    assert!(String::from_utf8_lossy(&stale_write.stderr).contains("project key is stale"));

    let refreshed_grant = temp.path().join("pair-grant-refreshed.json");
    run(
        &home_a,
        &root,
        &[
            "pair",
            "authorize",
            request.to_str().unwrap(),
            refreshed_grant.to_str().unwrap(),
        ],
    );
    run(
        &home_b,
        &root,
        &["pair", "import", refreshed_grant.to_str().unwrap()],
    );
    let resumed = run(&home_b, &root, &["task", "start", "re-paired write"]);
    assert!(!String::from_utf8(resumed.stdout).unwrap().trim().is_empty());

    let sync_contents = walk(&sync);
    assert!(
        sync_contents
            .iter()
            .any(|path| path.extension().and_then(|v| v.to_str()) == Some("omem"))
    );
    assert!(!sync_contents.iter().any(|path| {
        path.extension()
            .and_then(|v| v.to_str())
            .is_some_and(|v| v.starts_with("sqlite"))
    }));
}

fn walk(root: &Path) -> Vec<PathBuf> {
    let mut pending = vec![root.to_path_buf()];
    let mut files = Vec::new();
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files
}
