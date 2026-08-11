use crate::SCHEMA_VERSION;
use crate::cloud;
use crate::config::{self, AppConfig, DeviceIdentity, Paths};
use crate::db::Database;
use crate::model::{
    EventRecord, GitState, HandoffSnapshot, ProjectRecord, TaskRecord, TestObservation,
};
use crate::sync;
use crate::util::{atomic_write, backup_file, command_output, now, sha256_hex};
use anyhow::{Context, Result, bail};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const AGENTS_START: &str = "<!-- one-memory:start -->";
const AGENTS_END: &str = "<!-- one-memory:end -->";
const AGENTS_BLOCK: &str = r#"<!-- one-memory:start -->
## Cross-agent continuity

When `.one-memory/HANDOFF.md` exists, treat it as task context only after reconciling its recorded Git state with the current working tree. Repository files and observed command results outrank handoff claims. Never manually edit or overwrite provider-native session stores.
<!-- one-memory:end -->"#;

pub fn init(root: &Path, dry_run: bool) -> Result<Vec<String>> {
    let root = if root.exists() {
        root.canonicalize()?
    } else {
        bail!("project path does not exist: {}", root.display())
    };
    let mut changes = Vec::new();
    let project_path = root.join(".one-memory/project.toml");
    let project = if project_path.exists() {
        let mut project = config::load_project(&root)?;
        project.root = root.display().to_string();
        project
    } else {
        let project = ProjectRecord {
            schema_version: SCHEMA_VERSION,
            id: uuid::Uuid::new_v4().to_string(),
            name: root
                .file_name()
                .and_then(|v| v.to_str())
                .unwrap_or("project")
                .to_string(),
            root: root.display().to_string(),
            created_at: now(),
        };
        let mut tracked = project.clone();
        tracked.root = ".".to_string();
        changes.push(format!("create {}", project_path.display()));
        if !dry_run {
            atomic_write(&project_path, toml::to_string_pretty(&tracked)?.as_bytes())?;
        }
        project
    };

    update_text_file(
        &root.join("AGENTS.md"),
        |existing| {
            if existing.contains(AGENTS_START) {
                existing.to_string()
            } else if existing.trim().is_empty() {
                format!("# Project Instructions\n\n{AGENTS_BLOCK}\n")
            } else {
                format!("{}\n\n{AGENTS_BLOCK}\n", existing.trim_end())
            }
        },
        dry_run,
        &mut changes,
    )?;
    update_text_file(
        &root.join("CLAUDE.md"),
        |existing| {
            if existing.lines().any(|line| line.trim() == "@AGENTS.md") {
                existing.to_string()
            } else if existing.trim().is_empty() {
                "# Claude Code\n\n@AGENTS.md\n".to_string()
            } else {
                format!("@AGENTS.md\n\n{}", existing.trim_start())
            }
        },
        dry_run,
        &mut changes,
    )?;
    update_text_file(
        &root.join(".gitignore"),
        |existing| {
            if existing
                .lines()
                .any(|line| line.trim() == ".one-memory/HANDOFF.md")
            {
                existing.to_string()
            } else {
                let mut updated = existing.to_string();
                if !updated.is_empty() && !updated.ends_with('\n') {
                    updated.push('\n');
                }
                updated.push_str(".one-memory/HANDOFF.md\n.one-memory/HANDOFF.json\n");
                updated
            }
        },
        dry_run,
        &mut changes,
    )?;

    if !dry_run {
        let (paths, db) = crate::db::open_default()?;
        let device = config::ensure_device(&paths)?;
        config::project_key_ensure(&project.id)?;
        db.upsert_project(&project)?;
        let app = config::load_app(&paths)?;
        sync::store_payload(
            &paths,
            &db,
            &app,
            &device,
            &project.id,
            None,
            "project",
            &project,
        )?;
    }
    Ok(changes)
}

fn update_text_file<F: FnOnce(&str) -> String>(
    path: &Path,
    transform: F,
    dry_run: bool,
    changes: &mut Vec<String>,
) -> Result<()> {
    let existing = if path.exists() {
        fs::read_to_string(path)?
    } else {
        String::new()
    };
    let updated = transform(&existing);
    if updated == existing {
        return Ok(());
    }
    changes.push(format!(
        "{} {}",
        if path.exists() { "update" } else { "create" },
        path.display()
    ));
    if !dry_run {
        backup_file(path)?;
        atomic_write(path, updated.as_bytes())?;
    }
    Ok(())
}

pub fn remove_managed_project_blocks(root: &Path, dry_run: bool) -> Result<Vec<String>> {
    let mut changes = Vec::new();
    let agents = root.join("AGENTS.md");
    if agents.exists() {
        let existing = fs::read_to_string(&agents)?;
        if let (Some(start), Some(end)) = (existing.find(AGENTS_START), existing.find(AGENTS_END)) {
            let end = end + AGENTS_END.len();
            let updated = format!("{}{}", &existing[..start], &existing[end..])
                .trim()
                .to_string()
                + "\n";
            changes.push(format!("update {}", agents.display()));
            if !dry_run {
                backup_file(&agents)?;
                atomic_write(&agents, updated.as_bytes())?;
            }
        }
    }
    Ok(changes)
}

pub fn load_scoped_project(root: &Path) -> Result<ProjectRecord> {
    let mut project = config::load_project(root)?;
    project.root = root.canonicalize()?.display().to_string();
    Ok(project)
}

#[allow(clippy::too_many_arguments)]
pub fn start_task(
    paths: &Paths,
    db: &Database,
    app: &AppConfig,
    device: &DeviceIdentity,
    project: &ProjectRecord,
    objective: &str,
    success: Vec<String>,
    constraints: Vec<String>,
) -> Result<TaskRecord> {
    let task = TaskRecord {
        schema_version: SCHEMA_VERSION,
        id: uuid::Uuid::new_v4().to_string(),
        project_id: project.id.clone(),
        objective: objective.to_string(),
        success_criteria: success,
        constraints,
        status: "active".to_string(),
        created_at: now(),
        updated_at: now(),
    };
    db.upsert_task(&task)?;
    db.set_active_task(&project.id, &task.id)?;
    sync::store_payload(
        paths,
        db,
        app,
        device,
        &project.id,
        Some(&task.id),
        "task",
        &task,
    )?;
    Ok(task)
}

pub fn select_task(db: &Database, project_id: &str, task_id: &str) -> Result<()> {
    let task = db.task(task_id)?.context("task not found")?;
    if task.project_id != project_id {
        bail!("task belongs to another project");
    }
    db.set_active_task(project_id, task_id)
}

pub fn resolve_task(
    db: &Database,
    project_id: &str,
    requested: Option<&str>,
) -> Result<TaskRecord> {
    let id = match requested {
        Some(id) => id.to_string(),
        None => db
            .active_task(project_id)?
            .context("no active task; run `one-memory task start` or pass --task")?,
    };
    let task = db.task(&id)?.context("task not found")?;
    if task.project_id != project_id {
        bail!("task belongs to another project");
    }
    Ok(task)
}

pub fn inspect_git(root: &Path) -> Result<GitState> {
    let status = command_output(
        "git",
        &["status", "--porcelain=v1", "--untracked-files=all"],
        root,
    )?
    .unwrap_or_default();
    let status_lines = status.lines().map(ToOwned::to_owned).collect::<Vec<_>>();
    let changed_files = status_lines
        .iter()
        .filter_map(|line| line.get(3..).map(ToOwned::to_owned))
        .collect::<Vec<_>>();
    let branch =
        command_output("git", &["branch", "--show-current"], root)?.filter(|v| !v.is_empty());
    let head = command_output("git", &["rev-parse", "HEAD"], root)?.filter(|v| !v.is_empty());
    let digest_input = serde_json::to_vec(&(branch.as_deref(), head.as_deref(), &status_lines))?;
    Ok(GitState {
        root: root.display().to_string(),
        branch,
        head,
        dirty: !status_lines.is_empty(),
        status_lines,
        changed_files,
        state_digest: sha256_hex(&digest_input),
        observed_at: now(),
    })
}

#[allow(clippy::too_many_arguments)]
pub fn checkpoint(
    root: &Path,
    paths: &Paths,
    db: &Database,
    app: &AppConfig,
    device: &DeviceIdentity,
    project: &ProjectRecord,
    task_id: Option<&str>,
    note: Option<String>,
    merge_all_heads: bool,
) -> Result<HandoffSnapshot> {
    let task = resolve_task(db, &project.id, task_id)?;
    let heads = db.handoff_heads(&task.id)?;
    if heads.len() > 1 && !merge_all_heads {
        bail!(
            "task has {} divergent handoff heads; run `one-memory task merge {}`",
            heads.len(),
            task.id
        );
    }
    let parent_ids = if merge_all_heads {
        heads.iter().map(|h| h.id.clone()).collect()
    } else {
        heads
            .first()
            .map(|h| vec![h.id.clone()])
            .unwrap_or_default()
    };
    let prose = db.recent_prose(&task.id, 80)?;
    let extracted = extract_handoff_facts(&prose, note.as_deref());
    let narrative = cloud::summarize(db, app, Some(&project.id), &prose)
        .ok()
        .flatten();
    let snapshot = HandoffSnapshot {
        schema_version: SCHEMA_VERSION,
        id: uuid::Uuid::new_v4().to_string(),
        parent_ids,
        project_id: project.id.clone(),
        task_id: task.id.clone(),
        device_id: device.id.clone(),
        created_at: now(),
        objective: task.objective.clone(),
        success_criteria: task.success_criteria.clone(),
        constraints: task.constraints.clone(),
        reported_progress: extracted.progress,
        decisions: extracted.decisions,
        investigations: extracted.investigations,
        blockers: extracted.blockers,
        next_actions: extracted.next_actions,
        do_not_redo: extracted.do_not_redo,
        tests: extract_test_observations(&db.events_for_task(&task.id)?),
        source_session_ids: db.sessions_for_task(&task.id)?,
        git: inspect_git(root)?,
        note,
        narrative,
        redaction_status: if app.cloud.as_ref().is_some_and(|v| v.enabled) {
            "filtered-prose-only"
        } else {
            "cloud-disabled"
        }
        .to_string(),
    };
    db.insert_handoff(&snapshot)?;
    sync::store_payload(
        paths,
        db,
        app,
        device,
        &project.id,
        Some(&task.id),
        "handoff",
        &snapshot,
    )?;
    materialize_handoff(root, &snapshot, false)?;
    Ok(snapshot)
}

#[derive(Default)]
struct Extracted {
    progress: Vec<String>,
    decisions: Vec<String>,
    investigations: Vec<String>,
    blockers: Vec<String>,
    next_actions: Vec<String>,
    do_not_redo: Vec<String>,
}

fn extract_handoff_facts(prose: &[String], note: Option<&str>) -> Extracted {
    let mut out = Extracted::default();
    for text in prose
        .iter()
        .chain(
            note.into_iter()
                .map(ToOwned::to_owned)
                .collect::<Vec<_>>()
                .iter(),
        )
        .rev()
    {
        for sentence in text
            .lines()
            .flat_map(|line| line.split(". "))
            .map(str::trim)
            .filter(|v| v.len() >= 8)
        {
            let lower = sentence.to_lowercase();
            let target = if lower.contains("do not") || lower.contains("don't redo") {
                &mut out.do_not_redo
            } else if lower.contains("decided")
                || lower.contains("agreed")
                || lower.contains("must ")
            {
                &mut out.decisions
            } else if lower.contains("investigat")
                || lower.contains("already tried")
                || lower.contains("ruled out")
            {
                &mut out.investigations
            } else if lower.contains("blocker")
                || lower.contains("blocked")
                || lower.contains("still failing")
            {
                &mut out.blockers
            } else if lower.contains("next ")
                || lower.contains("todo")
                || lower.contains("remaining")
            {
                &mut out.next_actions
            } else if lower.contains("complete")
                || lower.contains("implemented")
                || lower.contains("fixed")
            {
                &mut out.progress
            } else {
                continue;
            };
            if target.len() < 8 && !target.iter().any(|value| value == sentence) {
                target.push(sentence.to_string());
            }
        }
    }
    out.progress.reverse();
    out.decisions.reverse();
    out.investigations.reverse();
    out.blockers.reverse();
    out.next_actions.reverse();
    out.do_not_redo.reverse();
    out
}

fn extract_test_observations(events: &[EventRecord]) -> Vec<TestObservation> {
    let mut pending: Option<(String, String, Option<String>)> = None;
    let mut tests = Vec::new();
    for event in events {
        if let Some(command) =
            extract_command(&event.raw).filter(|command| is_test_command(command))
        {
            pending = Some((command, event.id.clone(), event.timestamp.clone()));
            continue;
        }
        let Some((command, source, timestamp)) = pending.clone() else {
            continue;
        };
        let raw = event.raw.to_string();
        let lower = raw.to_lowercase();
        let result = if lower.contains("\"exit_code\":0")
            || lower.contains("test result: ok")
            || lower.contains("process exited with code 0")
        {
            Some("passed")
        } else if lower.contains("\"exit_code\":")
            || lower.contains("failed")
            || lower.contains("process exited with code 1")
        {
            Some("failed")
        } else {
            None
        };
        if let Some(result) = result {
            tests.push(TestObservation {
                command,
                result: result.into(),
                observed_at: timestamp.unwrap_or_else(now),
                source_event_id: Some(source),
            });
            pending = None;
        }
    }
    tests
}

fn extract_command(raw: &serde_json::Value) -> Option<String> {
    for pointer in ["/payload/arguments", "/message/content"] {
        let Some(value) = raw.pointer(pointer) else {
            continue;
        };
        if pointer.ends_with("arguments") {
            let parsed = value
                .as_str()
                .and_then(|v| serde_json::from_str::<serde_json::Value>(v).ok());
            if let Some(command) = parsed
                .as_ref()
                .and_then(|v| v.get("cmd").or_else(|| v.get("command")))
                .and_then(|v| v.as_str())
            {
                return Some(command.to_string());
            }
        }
        if let Some(blocks) = value.as_array() {
            for block in blocks {
                if matches!(
                    block.get("name").and_then(|v| v.as_str()),
                    Some("Bash" | "exec_command")
                ) && let Some(command) = block
                    .pointer("/input/command")
                    .or_else(|| block.pointer("/input/cmd"))
                    .and_then(|v| v.as_str())
                {
                    return Some(command.to_string());
                }
            }
        }
    }
    None
}

fn is_test_command(command: &str) -> bool {
    let lower = command.to_lowercase();
    [
        "cargo test",
        "npm test",
        "npm run test",
        "pnpm test",
        "yarn test",
        "pytest",
        "python -m unittest",
        "go test",
        "swift test",
        "mvn test",
        "gradle test",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

pub fn materialize_handoff(
    root: &Path,
    snapshot: &HandoffSnapshot,
    stale: bool,
) -> Result<PathBuf> {
    let path = root.join(".one-memory/HANDOFF.md");
    let json_path = root.join(".one-memory/HANDOFF.json");
    let mut md = format!(
        "# Agent Handoff\n\n- Task: `{}`\n- Snapshot: `{}`\n- Created: {}\n- State: **{}**\n\n## Objective\n\n{}\n",
        snapshot.task_id,
        snapshot.id,
        snapshot.created_at,
        if stale {
            "STALE — reconcile before editing"
        } else {
            "verified at checkpoint"
        },
        snapshot.objective
    );
    section(&mut md, "Success Criteria", &snapshot.success_criteria);
    section(&mut md, "Constraints", &snapshot.constraints);
    section(&mut md, "Reported Progress", &snapshot.reported_progress);
    section(&mut md, "Decisions", &snapshot.decisions);
    section(
        &mut md,
        "Investigations Already Done",
        &snapshot.investigations,
    );
    section(&mut md, "Blockers", &snapshot.blockers);
    section(&mut md, "Next Actions", &snapshot.next_actions);
    section(&mut md, "Do Not Redo", &snapshot.do_not_redo);
    if !snapshot.tests.is_empty() {
        md.push_str("\n## Verified Test Observations\n\n");
        for test in &snapshot.tests {
            md.push_str(&format!(
                "- `{}` — **{}** at {}{}\n",
                test.command.replace('`', "'"),
                test.result,
                test.observed_at,
                test.source_event_id
                    .as_ref()
                    .map(|id| format!(" (source `{id}`)"))
                    .unwrap_or_default()
            ));
        }
    }
    md.push_str("\n## Observed Repository State\n\n");
    md.push_str(&format!(
        "- Branch: `{}`\n- HEAD: `{}`\n- Dirty: `{}`\n- State digest: `{}`\n- Observed: {}\n",
        snapshot
            .git
            .branch
            .as_deref()
            .unwrap_or("not a Git repository"),
        snapshot.git.head.as_deref().unwrap_or("none"),
        snapshot.git.dirty,
        snapshot.git.state_digest,
        snapshot.git.observed_at
    ));
    section(&mut md, "Changed Files", &snapshot.git.changed_files);
    if let Some(note) = &snapshot.note {
        md.push_str(&format!("\n## Operator Note\n\n{}\n", note));
    }
    if let Some(narrative) = &snapshot.narrative {
        md.push_str(&format!("\n## Filtered Summary\n\n{}\n", narrative));
    }
    section(&mut md, "Source Sessions", &snapshot.source_session_ids);
    atomic_write(&path, md.as_bytes())?;
    atomic_write(&json_path, serde_json::to_vec_pretty(snapshot)?.as_slice())?;
    Ok(path)
}

fn section(md: &mut String, title: &str, values: &[String]) {
    if values.is_empty() {
        return;
    }
    md.push_str(&format!("\n## {title}\n\n"));
    for value in values {
        md.push_str(&format!("- {}\n", value.replace('\n', " ")));
    }
}

pub fn switch_agent(
    root: &Path,
    db: &Database,
    project: &ProjectRecord,
    agent: &str,
    task_id: Option<&str>,
) -> Result<i32> {
    let task = resolve_task(db, &project.id, task_id)?;
    let heads = db.handoff_heads(&task.id)?;
    if heads.len() != 1 {
        bail!(
            "expected one handoff head for task {}; run checkpoint or merge first",
            task.id
        );
    }
    let snapshot = &heads[0];
    let current = inspect_git(root)?;
    let stale = current.state_digest != snapshot.git.state_digest;
    let handoff = materialize_handoff(root, snapshot, stale)?;
    let prompt = format!(
        "Continue One Memory task {}. Read {} first. Reconcile its recorded Git state with the current working tree; repository evidence outranks handoff claims. Before editing, briefly state the objective, constraints, current blocker, and next action. Then continue the work.",
        task.id,
        handoff.display()
    );
    let variable = if agent == "codex" {
        "ONE_MEMORY_CODEX_BIN"
    } else {
        "ONE_MEMORY_CLAUDE_BIN"
    };
    let binary = std::env::var(variable).unwrap_or_else(|_| agent.to_string());
    let mut command = Command::new(binary);
    command
        .current_dir(root)
        .env("ONE_MEMORY_TASK_ID", &task.id)
        .env("ONE_MEMORY_PROJECT_ID", &project.id);
    match agent {
        "codex" => {
            command.args([
                "--cd",
                root.to_str().context("non-UTF-8 project path")?,
                &prompt,
            ]);
        }
        "claude" => {
            command.args(["--session-id", &uuid::Uuid::new_v4().to_string(), &prompt]);
        }
        _ => bail!("agent must be codex or claude"),
    }
    let status = command
        .status()
        .with_context(|| format!("launch {agent}"))?;
    Ok(status.code().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_is_idempotent_and_preserves_existing_content() -> Result<()> {
        let _guard = crate::config::TEST_ENV_LOCK.lock().unwrap();
        let temp = tempfile::TempDir::new()?;
        fs::write(temp.path().join("AGENTS.md"), "# Existing\n\nKeep this.\n")?;
        unsafe {
            std::env::set_var("ONE_MEMORY_HOME", temp.path().join("home"));
            std::env::set_var(
                "ONE_MEMORY_TEST_SECRET_DIR",
                temp.path().join("test-secrets"),
            );
        }
        init(temp.path(), false)?;
        let first = fs::read_to_string(temp.path().join("AGENTS.md"))?;
        init(temp.path(), false)?;
        assert_eq!(first, fs::read_to_string(temp.path().join("AGENTS.md"))?);
        assert!(first.contains("Keep this."));
        assert!(fs::read_to_string(temp.path().join("CLAUDE.md"))?.contains("@AGENTS.md"));
        unsafe {
            std::env::remove_var("ONE_MEMORY_HOME");
            std::env::remove_var("ONE_MEMORY_TEST_SECRET_DIR");
        }
        Ok(())
    }
}
