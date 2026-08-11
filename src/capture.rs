use crate::SCHEMA_VERSION;
use crate::config::{AppConfig, DeviceIdentity, Paths};
use crate::db::Database;
use crate::model::{EventRecord, ProjectRecord, SessionRecord};
use crate::sync;
use crate::util::{atomic_write, extract_strings, find_project_root, now, sha256_hex};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureJob {
    pub schema_version: u32,
    pub provider: String,
    pub transcript_path: Option<String>,
    pub native_session_id: Option<String>,
    pub cwd: Option<String>,
    pub project_id: Option<String>,
    pub task_id: Option<String>,
    pub received_at: String,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct CaptureStats {
    pub sessions: usize,
    pub events_added: usize,
    pub events_skipped: usize,
    pub jobs_failed: usize,
    pub parse_failures: usize,
}

pub fn enqueue_hook(paths: &Paths, provider: &str, payload: &Value) -> Result<PathBuf> {
    paths.ensure()?;
    let transcript_path = string_at(payload, &["transcript_path", "transcriptPath"]);
    let native_session_id = string_at(
        payload,
        &[
            "session_id",
            "sessionId",
            "thread_id",
            "threadId",
            "conversation-id",
        ],
    );
    let cwd = string_at(payload, &["cwd"]);
    let job = CaptureJob {
        schema_version: SCHEMA_VERSION,
        provider: provider.to_string(),
        transcript_path,
        native_session_id,
        cwd,
        project_id: std::env::var("ONE_MEMORY_PROJECT_ID").ok(),
        task_id: std::env::var("ONE_MEMORY_TASK_ID").ok(),
        received_at: now(),
    };
    let path = paths.spool().join(format!(
        "{}-{}.json",
        chrono::Utc::now().timestamp_micros(),
        uuid::Uuid::new_v4()
    ));
    atomic_write(&path, serde_json::to_vec(&job)?.as_slice())?;
    Ok(path)
}

fn string_at(payload: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        payload
            .get(*key)
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    })
}

pub fn process_spool(
    paths: &Paths,
    db: &Database,
    app: &AppConfig,
    device: &DeviceIdentity,
) -> Result<CaptureStats> {
    let mut stats = CaptureStats::default();
    let mut entries = fs::read_dir(paths.spool())?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|v| v.to_str()) == Some("json"))
        .collect::<Vec<_>>();
    entries.sort();
    for path in entries {
        let result = (|| -> Result<CaptureStats> {
            let job: CaptureJob = serde_json::from_slice(&fs::read(&path)?)?;
            process_job(paths, db, app, device, &job)
        })();
        match result {
            Ok(job_stats) => {
                stats.sessions += job_stats.sessions;
                stats.events_added += job_stats.events_added;
                stats.events_skipped += job_stats.events_skipped;
                stats.parse_failures += job_stats.parse_failures;
                fs::remove_file(path)?;
            }
            Err(_) => stats.jobs_failed += 1,
        }
    }
    db.meta_set("capture:last-run", &now())?;
    db.meta_set("capture:last-failures", &stats.jobs_failed.to_string())?;
    db.meta_increment("capture:parse-failures", stats.parse_failures as u64)?;
    Ok(stats)
}

fn process_job(
    paths: &Paths,
    db: &Database,
    app: &AppConfig,
    device: &DeviceIdentity,
    job: &CaptureJob,
) -> Result<CaptureStats> {
    let transcript = match &job.transcript_path {
        Some(path) if Path::new(path).exists() => PathBuf::from(path),
        _ => locate_session(job)?.context("could not resolve native transcript")?,
    };
    let root = match &job.cwd {
        Some(cwd) => find_project_root(Path::new(cwd))?,
        None => root_from_transcript(&transcript)?
            .context("transcript is not associated with an initialized project")?,
    };
    let project = crate::project::load_scoped_project(&root)?;
    if job.project_id.as_deref().is_some_and(|id| id != project.id) {
        bail!("hook project id does not match cwd project");
    }
    let task_id = job.task_id.clone().or(db.active_task(&project.id)?);
    capture_file(
        paths,
        db,
        app,
        device,
        &project,
        task_id.as_deref(),
        &job.provider,
        &transcript,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn capture_file(
    paths: &Paths,
    db: &Database,
    app: &AppConfig,
    device: &DeviceIdentity,
    project: &ProjectRecord,
    task_id: Option<&str>,
    provider: &str,
    transcript: &Path,
) -> Result<CaptureStats> {
    let (native_id, cwd, branch, started_at) = session_metadata(provider, transcript)?;
    let session_id = db
        .session_id(provider, &native_id)?
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let session = SessionRecord {
        schema_version: SCHEMA_VERSION,
        id: session_id.clone(),
        project_id: project.id.clone(),
        task_id: task_id.map(ToOwned::to_owned),
        provider: provider.to_string(),
        native_session_id: native_id.clone(),
        device_id: device.id.clone(),
        cwd,
        branch,
        started_at,
        captured_at: now(),
    };
    db.upsert_session(&session)?;
    sync::store_payload(
        paths,
        db,
        app,
        device,
        &project.id,
        task_id,
        "session",
        &session,
    )?;

    let metadata_key = format!(
        "capture-offset:{}",
        sha256_hex(transcript.as_os_str().as_encoded_bytes())
    );
    let length = fs::metadata(transcript)?.len();
    let mut offset = db
        .meta_get(&metadata_key)?
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    if offset > length {
        offset = 0;
    }
    let mut file = File::open(transcript)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut reader = BufReader::new(file);
    let mut stats = CaptureStats {
        sessions: 1,
        ..Default::default()
    };
    let mut line = String::new();
    loop {
        let line_start = offset;
        let bytes = reader.read_line(&mut line)?;
        if bytes == 0 {
            break;
        }
        offset += bytes as u64;
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            line.clear();
            continue;
        }
        if !trimmed.ends_with('}') {
            offset = line_start;
            break;
        } // Leave a partial append for the next pass.
        let raw: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(_) => {
                stats.parse_failures += 1;
                line.clear();
                continue;
            }
        };
        let source_hash =
            sha256_hex(format!("{provider}\0{native_id}\0{line_start}\0{trimmed}").as_bytes());
        let (role, kind, prose, cloud_eligible, timestamp) = normalize_event(provider, &raw);
        let event = EventRecord {
            schema_version: SCHEMA_VERSION,
            id: uuid::Uuid::new_v4().to_string(),
            session_id: session_id.clone(),
            project_id: project.id.clone(),
            task_id: task_id.map(ToOwned::to_owned),
            provider: provider.to_string(),
            role,
            kind,
            prose,
            raw,
            source_offset: line_start,
            source_hash,
            timestamp,
            cloud_eligible,
        };
        if db.insert_event(&event)? {
            sync::store_payload(
                paths,
                db,
                app,
                device,
                &project.id,
                task_id,
                "event",
                &event,
            )?;
            if event.cloud_eligible
                && let (Some(prose), Some(model)) = (
                    event.prose.as_deref(),
                    app.cloud
                        .as_ref()
                        .and_then(|v| v.embedding_model.as_deref()),
                )
                && let Ok(Some(vector)) = crate::cloud::embed(db, app, Some(&project.id), prose)
            {
                let _ = db.upsert_embedding(&event, model, &vector);
            }
            stats.events_added += 1;
        } else {
            stats.events_skipped += 1;
        }
        line.clear();
    }
    db.meta_set(&metadata_key, &offset.to_string())?;
    Ok(stats)
}

type SessionMetadata = (String, Option<String>, Option<String>, Option<String>);

fn session_metadata(provider: &str, transcript: &Path) -> Result<SessionMetadata> {
    let file = File::open(transcript)?;
    let mut native_id = transcript
        .file_stem()
        .and_then(|v| v.to_str())
        .unwrap_or("unknown")
        .to_string();
    let mut cwd = None;
    let mut branch = None;
    let mut started = None;
    for line in BufReader::new(file).lines().take(64) {
        let value: Value = match serde_json::from_str(&line?) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if provider == "codex" && value.get("type").and_then(Value::as_str) == Some("session_meta")
        {
            let payload = value.get("payload").unwrap_or(&Value::Null);
            native_id = string_at(payload, &["id", "session_id"]).unwrap_or(native_id);
            cwd = string_at(payload, &["cwd"]);
            started = string_at(&value, &["timestamp"]);
            break;
        }
        if provider == "claude" {
            native_id = string_at(&value, &["sessionId", "session_id"]).unwrap_or(native_id);
            cwd = cwd.or_else(|| string_at(&value, &["cwd"]));
            branch = branch.or_else(|| string_at(&value, &["gitBranch"]));
            started = started.or_else(|| string_at(&value, &["timestamp"]));
            if cwd.is_some() && started.is_some() {
                break;
            }
        }
    }
    Ok((native_id, cwd, branch, started))
}

fn normalize_event(
    provider: &str,
    raw: &Value,
) -> (String, String, Option<String>, bool, Option<String>) {
    let timestamp = string_at(raw, &["timestamp"]);
    if provider == "claude" {
        let top_type = raw.get("type").and_then(Value::as_str).unwrap_or("unknown");
        if matches!(top_type, "user" | "assistant") {
            let message = raw.get("message").unwrap_or(&Value::Null);
            let role = message
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or(top_type)
                .to_string();
            let prose = extract_text_blocks(message.get("content").unwrap_or(&Value::Null));
            return (role, "message".into(), nonempty(prose), true, timestamp);
        }
        return ("system".into(), top_type.into(), None, false, timestamp);
    }
    let top_type = raw.get("type").and_then(Value::as_str).unwrap_or("unknown");
    let payload = raw.get("payload").unwrap_or(&Value::Null);
    if top_type == "response_item" {
        let item_type = payload
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let role =
            payload
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or(if item_type.contains("call") {
                    "tool"
                } else {
                    "assistant"
                });
        let is_message = item_type == "message" || payload.get("role").is_some();
        let prose = is_message
            .then(|| extract_text_blocks(payload.get("content").unwrap_or(&Value::Null)))
            .and_then(nonempty);
        return (
            role.into(),
            item_type.into(),
            prose,
            is_message && matches!(role, "user" | "assistant"),
            timestamp,
        );
    }
    if top_type == "event_msg"
        && payload.get("type").and_then(Value::as_str) == Some("user_message")
    {
        return (
            "user".into(),
            "message".into(),
            string_at(payload, &["message"]),
            true,
            timestamp,
        );
    }
    (
        "system".into(),
        format!(
            "{top_type}:{}",
            payload
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
        ),
        None,
        false,
        timestamp,
    )
}

fn extract_text_blocks(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Array(values) => values
            .iter()
            .filter_map(|value| {
                let kind = value.get("type").and_then(Value::as_str).unwrap_or("text");
                matches!(kind, "text" | "input_text" | "output_text")
                    .then(|| extract_strings(value))
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => extract_strings(value),
    }
}

fn nonempty(value: String) -> Option<String> {
    (!value.trim().is_empty()).then_some(value)
}

fn locate_session(job: &CaptureJob) -> Result<Option<PathBuf>> {
    let root = provider_transcript_root(&job.provider)?;
    let mut candidates = files_recursive(&root)?;
    candidates.sort_by_key(|path| fs::metadata(path).and_then(|m| m.modified()).ok());
    candidates.reverse();
    for path in candidates.into_iter().take(500) {
        if let Some(id) = &job.native_session_id {
            if path
                .file_name()
                .and_then(|v| v.to_str())
                .is_some_and(|name| name.contains(id))
            {
                return Ok(Some(path));
            }
            if session_metadata(&job.provider, &path)
                .ok()
                .is_some_and(|v| v.0 == *id)
            {
                return Ok(Some(path));
            }
        } else if let Some(cwd) = &job.cwd
            && session_metadata(&job.provider, &path)
                .ok()
                .and_then(|v| v.1)
                .as_deref()
                == Some(cwd)
        {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

fn root_from_transcript(path: &Path) -> Result<Option<PathBuf>> {
    for provider in ["claude", "codex"] {
        if let Ok((_, Some(cwd), _, _)) = session_metadata(provider, path)
            && let Ok(root) = find_project_root(Path::new(&cwd))
        {
            return Ok(Some(root));
        }
    }
    Ok(None)
}

fn files_recursive(root: &Path) -> Result<Vec<PathBuf>> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut pending = vec![root.to_path_buf()];
    let mut files = Vec::new();
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().and_then(|v| v.to_str()) == Some("jsonl") {
                files.push(path);
            }
        }
    }
    Ok(files)
}

pub fn scan_project(
    paths: &Paths,
    db: &Database,
    app: &AppConfig,
    device: &DeviceIdentity,
    root: &Path,
) -> Result<CaptureStats> {
    let project = crate::project::load_scoped_project(root)?;
    let task_id = db.active_task(&project.id)?;
    let sources = [
        ("claude", provider_transcript_root("claude")?),
        ("codex", provider_transcript_root("codex")?),
    ];
    let mut total = CaptureStats::default();
    for (provider, source) in sources {
        for transcript in files_recursive(&source)? {
            let metadata = match session_metadata(provider, &transcript) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if metadata
                .1
                .as_deref()
                .and_then(|cwd| find_project_root(Path::new(cwd)).ok())
                .as_deref()
                != Some(root)
            {
                continue;
            }
            let stats = capture_file(
                paths,
                db,
                app,
                device,
                &project,
                task_id.as_deref(),
                provider,
                &transcript,
            )?;
            total.sessions += stats.sessions;
            total.events_added += stats.events_added;
            total.events_skipped += stats.events_skipped;
            total.parse_failures += stats.parse_failures;
        }
    }
    Ok(total)
}

fn provider_transcript_root(provider: &str) -> Result<PathBuf> {
    let override_name = if provider == "claude" {
        "ONE_MEMORY_CLAUDE_HOME"
    } else {
        "ONE_MEMORY_CODEX_HOME"
    };
    if let Ok(root) = std::env::var(override_name) {
        return Ok(PathBuf::from(root).join(if provider == "claude" {
            "projects"
        } else {
            "sessions"
        }));
    }
    let provider_override = if provider == "codex" {
        std::env::var("CODEX_HOME").ok()
    } else {
        std::env::var("CLAUDE_CONFIG_DIR").ok()
    };
    if let Some(root) = provider_override {
        return Ok(PathBuf::from(root).join(if provider == "claude" {
            "projects"
        } else {
            "sessions"
        }));
    }
    let home = directories::BaseDirs::new()
        .context("home directory unavailable")?
        .home_dir()
        .to_path_buf();
    Ok(home
        .join(if provider == "claude" {
            ".claude"
        } else {
            ".codex"
        })
        .join(if provider == "claude" {
            "projects"
        } else {
            "sessions"
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_provider_messages_without_tool_payloads() {
        let claude = serde_json::json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Decision made"},{"type":"tool_use","input":{"secret":"x"}}]}});
        let value = normalize_event("claude", &claude);
        assert_eq!(value.2.as_deref(), Some("Decision made"));
        assert!(value.3);
        let codex = serde_json::json!({"type":"response_item","payload":{"type":"function_call","name":"exec","arguments":"secret"}});
        let value = normalize_event("codex", &codex);
        assert!(value.2.is_none());
        assert!(!value.3);
    }
}
