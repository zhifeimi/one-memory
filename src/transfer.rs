use crate::SCHEMA_VERSION;
use crate::config::{AppConfig, DeviceIdentity, Paths};
use crate::db::Database;
use crate::model::{
    AttachmentRecord, CanonicalSessionV1, CapabilityManifest, EventTransferMap, PortableEvent,
    PortableToolCall, ProjectRecord, SessionRecord, TransferManifestV1,
};
use crate::sync;
use crate::util::{atomic_write, extract_strings, now, sha256_hex};
use anyhow::{Context, Result, bail};
use base64::Engine;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const SUPPORTED_CODEX_VERSION: &str = "0.147.0-alpha.6.5";
pub const SUPPORTED_CLAUDE_VERSION: &str = "2.1.220";
const ATTACHMENT_MARKER: &str = "[[one-memory:attachment:v1:";
const TOOL_RESULT_MARKER: &str = "[[one-memory:tool-result:v1:";
const REASONING_MARKER: &str = "[[one-memory:visible-reasoning:v1:";
const ROLE_MARKER: &str = "[[one-memory:message-role:v1:";
const TOOL_ARGUMENTS_KEY: &str = "__one_memory_arguments_v1";

pub struct PrepareTransfer<'a> {
    pub root: &'a Path,
    pub paths: &'a Paths,
    pub db: &'a Database,
    pub app: &'a AppConfig,
    pub device: &'a DeviceIdentity,
    pub project: &'a ProjectRecord,
    pub task_id: &'a str,
    pub target_provider: &'a str,
    pub from_session: Option<&'a str>,
    pub dry_run: bool,
}

pub fn prepare(request: PrepareTransfer<'_>) -> Result<TransferManifestV1> {
    if !matches!(request.target_provider, "codex" | "claude") {
        bail!("target provider must be codex or claude");
    }
    if request.from_session.is_none() {
        let heads = request.db.transfer_heads(
            request.task_id,
            if request.target_provider == "codex" {
                "claude"
            } else {
                "codex"
            },
        )?;
        if heads.len() > 1 {
            let candidates = heads
                .iter()
                .map(|head| head.target_session_id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "task {} has divergent exact-transfer branches ({candidates}); retry with --from-session SESSION_ID",
                request.task_id
            );
        }
    }
    let (source, source_path) = select_source_session(
        request.db,
        request.task_id,
        request.target_provider,
        request.from_session,
    )?;
    if source.provider == request.target_provider {
        bail!("source and target providers must differ");
    }

    let installed_source_version = installed_version(&source.provider)?;
    let installed_target_version = installed_version(request.target_provider)?;
    require_supported_version(&source.provider, &installed_source_version)?;
    require_supported_version(request.target_provider, &installed_target_version)?;

    let first = fs::read(&source_path)?;
    let canonical = parse_session(
        &source.provider,
        &installed_source_version,
        &source_path,
        &first,
    )?;
    let second = fs::read(&source_path)?;
    if first != second {
        bail!(
            "source transcript changed while it was being read; wait for the current turn to finish and retry"
        );
    }
    validate_quiescent(&canonical)?;

    let target_id = uuid::Uuid::new_v4().to_string();
    let target_path = target_session_path(request.target_provider, request.root, &target_id)?;
    if target_path.exists() {
        bail!(
            "generated target session already exists: {}",
            target_path.display()
        );
    }
    let git = crate::project::inspect_git(request.root)?;
    let parent_transfer_id = request
        .db
        .parent_transfer_for_session(&source.provider, &source.native_session_id)?;
    let capability_warnings = capability_warnings(&canonical, request.target_provider);
    let resume_command = resume_command(request.target_provider, &target_id);
    let transfer_id = uuid::Uuid::new_v4().to_string();
    let mut manifest = TransferManifestV1 {
        schema_version: SCHEMA_VERSION,
        id: transfer_id,
        project_id: request.project.id.clone(),
        task_id: request.task_id.to_string(),
        created_at: now(),
        status: if request.dry_run {
            "dry-run"
        } else {
            "preparing"
        }
        .into(),
        dry_run: request.dry_run,
        source_provider: source.provider.clone(),
        source_version: installed_source_version,
        source_session_id: source.native_session_id.clone(),
        source_path: source_path.display().to_string(),
        source_sha256: sha256_hex(&first),
        target_provider: request.target_provider.to_string(),
        target_version: installed_target_version,
        target_session_id: target_id,
        target_path: target_path.display().to_string(),
        target_sha256: None,
        parent_transfer_id,
        portable_events: canonical.events.len(),
        context_events: canonical
            .events
            .iter()
            .filter(|e| e.context_bearing)
            .count(),
        fidelity_percent: if request.dry_run { 0.0 } else { 100.0 },
        compaction_boundary: canonical.compaction_boundary,
        unavailable_state: unavailable_state(&canonical),
        capability_warnings,
        resume_command,
        git_state_digest: git.state_digest,
        event_map: Vec::new(),
        capsule: canonical,
    };
    if request.dry_run {
        return Ok(manifest);
    }

    let target_bytes = write_native_bytes(
        request.target_provider,
        &manifest.target_version,
        &manifest.target_session_id,
        request.root,
        &manifest.capsule,
    )?;
    atomic_write(&target_path, &target_bytes)?;
    let verification = (|| -> Result<(CanonicalSessionV1, Vec<EventTransferMap>)> {
        let written = fs::read(&target_path)?;
        let parsed = parse_session(
            request.target_provider,
            &manifest.target_version,
            &target_path,
            &written,
        )?;
        let mapping = verify_fidelity(&manifest.capsule, &parsed)?;
        let current_git = crate::project::inspect_git(request.root)?;
        if current_git.state_digest != manifest.git_state_digest {
            bail!("repository state changed during transfer");
        }
        Ok((parsed, mapping))
    })();
    let (verified, mapping) = match verification {
        Ok(result) => result,
        Err(error) => {
            let _ = fs::remove_file(&target_path);
            manifest.status = "failed".into();
            manifest.fidelity_percent = 0.0;
            request.db.insert_transfer(&manifest)?;
            return Err(
                error.context("target read-back verification failed; unpublished target removed")
            );
        }
    };
    let target_bytes = fs::read(&target_path)?;
    manifest.target_sha256 = Some(sha256_hex(&target_bytes));
    manifest.status = "verified".into();
    manifest.fidelity_percent = 100.0;
    manifest.event_map = mapping;
    if let Err(error) = request.db.insert_transfer(&manifest) {
        let _ = fs::remove_file(&target_path);
        return Err(error.context("record verified transfer; unpublished target removed"));
    }
    if let Err(error) = sync::store_payload(
        request.paths,
        request.db,
        request.app,
        request.device,
        &request.project.id,
        Some(request.task_id),
        "transfer",
        &manifest,
    ) {
        let _ = fs::remove_file(&target_path);
        let _ = request.db.delete_unpublished_transfer(&manifest.id);
        return Err(error.context("store encrypted transfer capsule; unpublished target removed"));
    }

    // Keep the compiler and audit path honest: verification must be the same
    // provider and contain exactly the context-bearing source projection.
    debug_assert_eq!(verified.provider, request.target_provider);
    Ok(manifest)
}

fn select_source_session(
    db: &Database,
    task_id: &str,
    target_provider: &str,
    requested: Option<&str>,
) -> Result<(SessionRecord, PathBuf)> {
    let sessions = db.transfer_source_sessions(task_id, target_provider)?;
    if let Some(requested) = requested {
        let session = sessions
            .into_iter()
            .find(|session| session.id == requested || session.native_session_id == requested)
            .with_context(|| {
                format!(
                    "source session {requested} was not found for task {task_id}; use `one-memory task list` or omit --from-session"
                )
            })?;
        let path =
            locate_session(&session.provider, &session.native_session_id)?.with_context(|| {
                format!(
                    "could not locate native {} session {}",
                    session.provider, session.native_session_id
                )
            })?;
        return Ok((session, path));
    }

    let mut candidates = Vec::new();
    for session in sessions {
        let Some(path) = locate_session(&session.provider, &session.native_session_id)? else {
            continue;
        };
        let modified = fs::metadata(&path)
            .and_then(|metadata| metadata.modified())
            .ok();
        candidates.push((modified, session, path));
    }
    candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.0));
    candidates
        .into_iter()
        .next()
        .map(|(_, session, path)| (session, path))
        .with_context(|| {
            format!(
                "no captured source session for task {task_id} can transfer to {target_provider}; use `one-memory switch {target_provider} --mode summary`"
            )
        })
}

pub fn launch(
    root: &Path,
    project: &ProjectRecord,
    task_id: &str,
    manifest: &TransferManifestV1,
) -> Result<i32> {
    let variable = if manifest.target_provider == "codex" {
        "ONE_MEMORY_CODEX_BIN"
    } else {
        "ONE_MEMORY_CLAUDE_BIN"
    };
    let binary = std::env::var(variable).unwrap_or_else(|_| manifest.target_provider.clone());
    let mut command = Command::new(binary);
    command
        .current_dir(root)
        .env("ONE_MEMORY_TASK_ID", task_id)
        .env("ONE_MEMORY_PROJECT_ID", &project.id);
    if manifest.target_provider == "codex" {
        command.args(["resume", &manifest.target_session_id]);
    } else {
        command.args(["--resume", &manifest.target_session_id]);
    }
    let status = command
        .status()
        .with_context(|| format!("launch {}", manifest.target_provider))?;
    Ok(status.code().unwrap_or(1))
}

pub fn diagnostics(db: &Database) -> Result<Vec<String>> {
    let mut lines = Vec::new();
    for provider in ["codex", "claude"] {
        match installed_version(provider) {
            Ok(version) => {
                let adapter = if require_supported_version(provider, &version).is_ok() {
                    "supported"
                } else {
                    "unsupported"
                };
                let home = provider_home(provider)?;
                let store = home.join(if provider == "codex" {
                    "sessions"
                } else {
                    "projects"
                });
                let readable = !store.exists() || fs::read_dir(&store).is_ok();
                let writable = store
                    .ancestors()
                    .find(|path| path.exists())
                    .and_then(|path| fs::metadata(path).ok())
                    .is_some_and(|metadata| !metadata.permissions().readonly());
                let pending = match db.latest_session_for_provider(provider)? {
                    Some(session) => match locate_session(provider, &session.native_session_id) {
                        Ok(Some(path)) if adapter == "supported" => fs::read(&path)
                            .and_then(|bytes| {
                                parse_session(provider, &version, &path, &bytes)
                                    .and_then(|parsed| validate_quiescent(&parsed))
                                    .map_err(std::io::Error::other)
                            })
                            .map(|_| "quiescent")
                            .unwrap_or("pending-or-invalid"),
                        Ok(Some(_)) => "not-checked",
                        _ => "source-not-found",
                    },
                    None => "no-captured-session",
                };
                lines.push(format!(
                    "transfer {provider}: version={version} adapter={adapter} store_readable={readable} store_writable={writable} latest={pending}"
                ));
            }
            Err(error) => lines.push(format!("transfer {provider}: unavailable ({error})")),
        }
    }
    if let Some(latest) = db.latest_transfer()? {
        lines.push(format!(
            "latest transfer: {} status={} fidelity={:.1}% {}:{} -> {}:{}",
            latest.id,
            latest.status,
            latest.fidelity_percent,
            latest.source_provider,
            latest.source_session_id,
            latest.target_provider,
            latest.target_session_id
        ));
    } else {
        lines.push("latest transfer: none".into());
    }
    Ok(lines)
}

fn installed_version(provider: &str) -> Result<String> {
    let override_name = if provider == "codex" {
        "ONE_MEMORY_CODEX_VERSION"
    } else {
        "ONE_MEMORY_CLAUDE_VERSION"
    };
    if let Ok(version) = std::env::var(override_name) {
        return Ok(version);
    }
    let binary_name = if provider == "codex" {
        "ONE_MEMORY_CODEX_BIN"
    } else {
        "ONE_MEMORY_CLAUDE_BIN"
    };
    let binary = std::env::var(binary_name).unwrap_or_else(|_| provider.to_string());
    let output = Command::new(binary)
        .arg("--version")
        .output()
        .with_context(|| format!("run {provider} --version"))?;
    if !output.status.success() {
        bail!("{provider} --version failed");
    }
    let raw = String::from_utf8_lossy(&output.stdout);
    raw.split_whitespace()
        .find(|part| part.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .map(|part| part.trim().to_string())
        .context("version output did not contain a version")
}

fn require_supported_version(provider: &str, version: &str) -> Result<()> {
    let supported = if provider == "codex" {
        SUPPORTED_CODEX_VERSION
    } else {
        SUPPORTED_CLAUDE_VERSION
    };
    if version != supported {
        bail!(
            "{provider} {version} is not supported by exact transfer (supported: {supported}); retry the switch with `--mode summary`"
        );
    }
    Ok(())
}

fn provider_home(provider: &str) -> Result<PathBuf> {
    let override_name = if provider == "codex" {
        "ONE_MEMORY_CODEX_HOME"
    } else {
        "ONE_MEMORY_CLAUDE_HOME"
    };
    if let Ok(value) = std::env::var(override_name) {
        return Ok(PathBuf::from(value));
    }
    let provider_override = if provider == "codex" {
        std::env::var("CODEX_HOME").ok()
    } else {
        std::env::var("CLAUDE_CONFIG_DIR").ok()
    };
    if let Some(value) = provider_override {
        return Ok(PathBuf::from(value));
    }
    let home = directories::BaseDirs::new()
        .context("home directory unavailable")?
        .home_dir()
        .to_path_buf();
    Ok(home.join(if provider == "codex" {
        ".codex"
    } else {
        ".claude"
    }))
}

fn locate_session(provider: &str, native_id: &str) -> Result<Option<PathBuf>> {
    let root = provider_home(provider)?.join(if provider == "codex" {
        "sessions"
    } else {
        "projects"
    });
    if !root.exists() {
        return Ok(None);
    }
    let mut pending = vec![root];
    let mut matches = Vec::new();
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().and_then(|v| v.to_str()) == Some("jsonl")
                && (path
                    .file_name()
                    .and_then(|v| v.to_str())
                    .is_some_and(|name| name.contains(native_id))
                    || session_file_has_id(provider, &path, native_id).unwrap_or(false))
            {
                matches.push(path);
            }
        }
    }
    matches.sort();
    if matches.len() > 1 {
        bail!(
            "native session id {native_id} is ambiguous across {} files",
            matches.len()
        );
    }
    Ok(matches.pop())
}

fn session_file_has_id(provider: &str, path: &Path, native_id: &str) -> Result<bool> {
    let bytes = fs::read(path)?;
    for line in String::from_utf8_lossy(&bytes).lines().take(64) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let id = if provider == "codex" {
            value.pointer("/payload/id").and_then(Value::as_str)
        } else {
            value
                .get("sessionId")
                .or_else(|| value.get("session_id"))
                .and_then(Value::as_str)
        };
        if id == Some(native_id) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn target_session_path(provider: &str, root: &Path, id: &str) -> Result<PathBuf> {
    let home = provider_home(provider)?;
    if provider == "codex" {
        let date = chrono::Utc::now();
        Ok(home
            .join("sessions")
            .join(date.format("%Y/%m/%d").to_string())
            .join(format!(
                "rollout-{}-{id}.jsonl",
                date.format("%Y-%m-%dT%H-%M-%S")
            )))
    } else {
        let canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let encoded = canonical.display().to_string().replace(['/', ':'], "-");
        Ok(home
            .join("projects")
            .join(encoded)
            .join(format!("{id}.jsonl")))
    }
}

fn parse_session(
    provider: &str,
    version: &str,
    path: &Path,
    bytes: &[u8],
) -> Result<CanonicalSessionV1> {
    require_supported_version(provider, version)?;
    if bytes.is_empty() || !bytes.ends_with(b"\n") {
        bail!("native transcript is empty or ends with a partial JSONL record");
    }
    let mut records = Vec::new();
    for (line, raw) in String::from_utf8_lossy(bytes).lines().enumerate() {
        if raw.trim().is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(raw)
            .with_context(|| format!("parse {} line {}", path.display(), line + 1))?;
        records.push(value);
    }
    let mut parsed = if provider == "codex" {
        parse_codex(version, path, bytes, records)?
    } else {
        parse_claude(version, path, bytes, records)?
    };
    parsed.raw_sha256 = sha256_hex(bytes);
    Ok(parsed)
}

fn base_session(
    provider: &str,
    version: &str,
    path: &Path,
    records: Vec<Value>,
) -> CanonicalSessionV1 {
    CanonicalSessionV1 {
        schema_version: SCHEMA_VERSION,
        provider: provider.into(),
        provider_version: version.into(),
        native_session_id: String::new(),
        source_path: path.display().to_string(),
        raw_sha256: String::new(),
        events: Vec::new(),
        effective_event_ids: Vec::new(),
        compaction_boundary: None,
        attachments: Vec::new(),
        capabilities: CapabilityManifest {
            tool_names: Vec::new(),
            permission_mode: None,
            model: None,
            reasoning_effort: None,
            cwd: None,
            branch: None,
        },
        raw_records: records,
    }
}

fn parse_codex(
    version: &str,
    path: &Path,
    bytes: &[u8],
    records: Vec<Value>,
) -> Result<CanonicalSessionV1> {
    let mut session = base_session("codex", version, path, records.clone());
    let mut task_balance = 0i64;
    for (record_index, raw) in records.iter().enumerate() {
        let ordinal = record_index as u64 * 1000;
        let top = raw.get("type").and_then(Value::as_str).unwrap_or("unknown");
        let timestamp = raw
            .get("timestamp")
            .and_then(Value::as_str)
            .map(str::to_string);
        match top {
            "session_meta" => {
                let payload = raw.get("payload").unwrap_or(&Value::Null);
                session.native_session_id = payload
                    .get("id")
                    .or_else(|| payload.get("session_id"))
                    .and_then(Value::as_str)
                    .unwrap_or_else(|| {
                        path.file_stem()
                            .and_then(|v| v.to_str())
                            .unwrap_or("unknown")
                    })
                    .to_string();
                session.capabilities.cwd = payload
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if let Some(recorded) = payload.get("cli_version").and_then(Value::as_str)
                    && recorded != version
                {
                    bail!(
                        "Codex transcript version {recorded} does not match installed adapter version {version}"
                    );
                }
            }
            "turn_context" => {
                let payload = raw.get("payload").unwrap_or(&Value::Null);
                session.capabilities.permission_mode = payload
                    .get("approval_policy")
                    .or_else(|| payload.get("permission_mode"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                session.capabilities.model = payload
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                session.capabilities.reasoning_effort = payload
                    .get("effort")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                session.capabilities.cwd = payload
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or(session.capabilities.cwd);
            }
            "response_item" => {
                let payload = raw.get("payload").unwrap_or(&Value::Null);
                parse_codex_item(&mut session, payload, raw, ordinal, timestamp)?;
            }
            "compacted" => {
                let payload = raw.get("payload").unwrap_or(&Value::Null);
                let text = payload
                    .get("message")
                    .map(extract_strings)
                    .filter(|v| !v.is_empty());
                push_event(
                    &mut session,
                    ordinal,
                    "compaction",
                    "system",
                    "compaction",
                    text,
                    None,
                    timestamp,
                    raw,
                    true,
                );
                session.compaction_boundary = Some(ordinal);
            }
            "event_msg" => match raw.pointer("/payload/type").and_then(Value::as_str) {
                Some("task_started") => task_balance += 1,
                Some("task_complete" | "task_completed" | "task_cancelled" | "task_aborted") => {
                    task_balance -= 1
                }
                _ => {}
            },
            "world_state" => {}
            other => bail!("unknown context-bearing Codex record type {other}"),
        }
    }
    if task_balance > 0 {
        bail!("Codex session still has an active task");
    }
    finish_session(&mut session, bytes)?;
    Ok(session)
}

fn parse_codex_item(
    session: &mut CanonicalSessionV1,
    payload: &Value,
    raw: &Value,
    ordinal: u64,
    timestamp: Option<String>,
) -> Result<()> {
    let kind = payload
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    match kind {
        "message" => {
            let role = payload
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("assistant");
            let content = payload.get("content").unwrap_or(&Value::Null);
            if let Some(values) = content.as_array() {
                for (index, block) in values.iter().enumerate() {
                    let block_kind = block.get("type").and_then(Value::as_str).unwrap_or("text");
                    if !matches!(block_kind, "text" | "input_text" | "output_text") {
                        bail!("unknown context-bearing Codex message block {block_kind}");
                    }
                    let text = block_text(block);
                    if let Some(reasoning) = decode_reasoning_marker(&text) {
                        push_event(
                            session,
                            ordinal + index as u64,
                            "reasoning",
                            "assistant",
                            "reasoning",
                            Some(reasoning),
                            None,
                            timestamp.clone(),
                            raw,
                            true,
                        );
                    } else if let Some(attachment) = decode_attachment_marker(&text)? {
                        let attachment_index = session.attachments.len() as u64;
                        session.attachments.push(attachment);
                        push_event(
                            session,
                            ordinal + index as u64,
                            "attachment",
                            role,
                            "attachment",
                            Some(text),
                            None,
                            timestamp.clone(),
                            raw,
                            true,
                        );
                        debug_assert_eq!(attachment_index + 1, session.attachments.len() as u64);
                    } else {
                        push_event(
                            session,
                            ordinal + index as u64,
                            "message",
                            role,
                            "message",
                            Some(text),
                            None,
                            timestamp.clone(),
                            raw,
                            true,
                        );
                    }
                }
            } else {
                let text = extract_strings(content);
                push_event(
                    session,
                    ordinal,
                    "message",
                    role,
                    "message",
                    Some(text),
                    None,
                    timestamp,
                    raw,
                    true,
                );
            }
        }
        "reasoning" => {
            let text = payload
                .get("summary")
                .map(extract_strings)
                .filter(|v| !v.is_empty());
            push_event(
                session,
                ordinal,
                "reasoning",
                "assistant",
                "reasoning",
                text,
                None,
                timestamp,
                raw,
                true,
            );
        }
        "function_call" | "custom_tool_call" | "local_shell_call" => {
            let call_id = payload
                .get("call_id")
                .or_else(|| payload.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("missing-call-id")
                .to_string();
            let name = payload
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(kind)
                .to_string();
            let arguments = payload
                .get("arguments")
                .or_else(|| payload.get("input"))
                .map(value_string)
                .unwrap_or_default();
            session.capabilities.tool_names.push(name.clone());
            push_event(
                session,
                ordinal,
                "tool_call",
                "assistant",
                kind,
                None,
                Some(PortableToolCall {
                    call_id,
                    name,
                    arguments,
                    status: "pending".into(),
                }),
                timestamp,
                raw,
                true,
            );
        }
        "function_call_output" | "custom_tool_call_output" | "local_shell_call_output" => {
            let call_id = payload
                .get("call_id")
                .or_else(|| payload.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("missing-call-id")
                .to_string();
            let encoded = payload.get("output").map(value_string).unwrap_or_default();
            let (output, status) = decode_tool_result_marker(&encoded)?.unwrap_or_else(|| {
                let status = infer_tool_result_status(&encoded).to_string();
                (encoded, status)
            });
            push_event(
                session,
                ordinal,
                "tool_result",
                "tool",
                kind,
                Some(output.clone()),
                Some(PortableToolCall {
                    call_id,
                    name: String::new(),
                    arguments: output,
                    status,
                }),
                timestamp,
                raw,
                true,
            );
        }
        other if other.ends_with("_call") => {
            let call_id = payload
                .get("call_id")
                .or_else(|| payload.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("missing-call-id")
                .to_string();
            let name = payload
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(other)
                .to_string();
            let arguments = payload
                .get("arguments")
                .or_else(|| payload.get("input"))
                .map(value_string)
                .unwrap_or_default();
            session.capabilities.tool_names.push(name.clone());
            push_event(
                session,
                ordinal,
                "tool_call",
                "assistant",
                other,
                None,
                Some(PortableToolCall {
                    call_id,
                    name,
                    arguments,
                    status: "pending".into(),
                }),
                timestamp,
                raw,
                true,
            );
        }
        other if other.ends_with("_output") => {
            let call_id = payload
                .get("call_id")
                .or_else(|| payload.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("missing-call-id")
                .to_string();
            let encoded = payload.get("output").map(value_string).unwrap_or_default();
            let (output, status) = decode_tool_result_marker(&encoded)?.unwrap_or_else(|| {
                let status = infer_tool_result_status(&encoded).to_string();
                (encoded, status)
            });
            push_event(
                session,
                ordinal,
                "tool_result",
                "tool",
                other,
                Some(output.clone()),
                Some(PortableToolCall {
                    call_id,
                    name: String::new(),
                    arguments: output,
                    status,
                }),
                timestamp,
                raw,
                true,
            );
        }
        other => bail!("unknown context-bearing Codex response item {other}"),
    }
    Ok(())
}

fn parse_claude(
    version: &str,
    path: &Path,
    bytes: &[u8],
    records: Vec<Value>,
) -> Result<CanonicalSessionV1> {
    let mut session = base_session("claude", version, path, records.clone());
    let mut queued = Vec::<String>::new();
    for (record_index, raw) in records.iter().enumerate() {
        let ordinal = record_index as u64 * 1000;
        let top = raw.get("type").and_then(Value::as_str).unwrap_or("unknown");
        let timestamp = raw
            .get("timestamp")
            .and_then(Value::as_str)
            .map(str::to_string);
        if session.native_session_id.is_empty() {
            session.native_session_id = raw
                .get("sessionId")
                .or_else(|| raw.get("session_id"))
                .and_then(Value::as_str)
                .unwrap_or_else(|| {
                    path.file_stem()
                        .and_then(|v| v.to_str())
                        .unwrap_or("unknown")
                })
                .to_string();
        }
        session.capabilities.cwd = raw
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or(session.capabilities.cwd);
        session.capabilities.branch = raw
            .get("gitBranch")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or(session.capabilities.branch);
        session.capabilities.reasoning_effort = raw
            .get("effort")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or(session.capabilities.reasoning_effort);
        if let Some(recorded) = raw.get("version").and_then(Value::as_str)
            && recorded != version
        {
            bail!(
                "Claude transcript version {recorded} does not match installed adapter version {version}"
            );
        }
        match top {
            "user" | "assistant" => {
                let message = raw.get("message").unwrap_or(&Value::Null);
                let role = message.get("role").and_then(Value::as_str).unwrap_or(top);
                let content = message.get("content").unwrap_or(&Value::Null);
                if let Some(blocks) = content.as_array() {
                    for (index, block) in blocks.iter().enumerate() {
                        parse_claude_block(
                            &mut session,
                            role,
                            block,
                            raw,
                            ordinal + index as u64,
                            timestamp.clone(),
                        )?;
                    }
                } else {
                    let text = extract_strings(content);
                    push_event(
                        &mut session,
                        ordinal,
                        "message",
                        role,
                        "message",
                        Some(text),
                        None,
                        timestamp,
                        raw,
                        true,
                    );
                }
            }
            "system" if raw.get("subtype").and_then(Value::as_str) == Some("compact_boundary") => {
                let text = raw
                    .get("content")
                    .map(extract_strings)
                    .filter(|v| !v.is_empty());
                push_event(
                    &mut session,
                    ordinal,
                    "compaction",
                    "system",
                    "compaction",
                    text,
                    None,
                    timestamp,
                    raw,
                    true,
                );
                session.compaction_boundary = Some(ordinal);
            }
            "attachment" => {
                let value = raw.get("attachment").cloned().unwrap_or(Value::Null);
                let attachment = attachment_from_value(ordinal, &value);
                let marker = encode_attachment_marker(&attachment)?;
                session.attachments.push(attachment);
                push_event(
                    &mut session,
                    ordinal,
                    "attachment",
                    "user",
                    "attachment",
                    Some(marker),
                    None,
                    timestamp,
                    raw,
                    true,
                );
            }
            "queue-operation" => {
                let operation = raw
                    .get("operation")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let content = raw
                    .get("content")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                match operation {
                    "enqueue" => {
                        if let Some(content) = content {
                            queued.push(content);
                        }
                    }
                    "dequeue" => {
                        if !queued.is_empty() {
                            queued.remove(0);
                        }
                    }
                    "remove" => {
                        if let Some(content) = content
                            && let Some(index) = queued.iter().position(|value| value == &content)
                        {
                            queued.remove(index);
                        }
                    }
                    "popAll" => queued.clear(),
                    other => bail!("unknown Claude queue operation {other}"),
                }
            }
            "file-history-snapshot"
            | "file-history-delta"
            | "last-prompt"
            | "mode"
            | "permission-mode"
            | "agent-name"
            | "ai-title" => {
                if top == "permission-mode" {
                    session.capabilities.permission_mode = raw
                        .get("permissionMode")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                }
            }
            "system" => {}
            other => bail!("unknown context-bearing Claude record type {other}"),
        }
    }
    if !queued.is_empty() {
        bail!(
            "Claude session still has {} queued operation(s)",
            queued.len()
        );
    }
    finish_session(&mut session, bytes)?;
    Ok(session)
}

fn parse_claude_block(
    session: &mut CanonicalSessionV1,
    role: &str,
    block: &Value,
    raw: &Value,
    ordinal: u64,
    timestamp: Option<String>,
) -> Result<()> {
    let kind = block.get("type").and_then(Value::as_str).unwrap_or("text");
    match kind {
        "text" => {
            let text = block_text(block);
            if let Some(reasoning) = decode_reasoning_marker(&text) {
                push_event(
                    session,
                    ordinal,
                    "reasoning",
                    "assistant",
                    "reasoning",
                    Some(reasoning),
                    None,
                    timestamp,
                    raw,
                    true,
                );
            } else if let Some((original_role, original_text)) = decode_role_marker(&text) {
                push_event(
                    session,
                    ordinal,
                    "message",
                    &original_role,
                    "message",
                    Some(original_text),
                    None,
                    timestamp,
                    raw,
                    true,
                );
            } else if let Some(attachment) = decode_attachment_marker(&text)? {
                session.attachments.push(attachment);
                push_event(
                    session,
                    ordinal,
                    "attachment",
                    role,
                    "attachment",
                    Some(text),
                    None,
                    timestamp,
                    raw,
                    true,
                );
            } else {
                push_event(
                    session,
                    ordinal,
                    "message",
                    role,
                    "message",
                    Some(text),
                    None,
                    timestamp,
                    raw,
                    true,
                );
            }
        }
        "thinking" => {
            let text = block
                .get("thinking")
                .or_else(|| block.get("text"))
                .map(extract_strings)
                .filter(|v| !v.is_empty());
            push_event(
                session,
                ordinal,
                "reasoning",
                "assistant",
                "reasoning",
                text,
                None,
                timestamp,
                raw,
                true,
            );
        }
        "tool_use" => {
            let call_id = block
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("missing-call-id")
                .to_string();
            let name = block
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let arguments = block
                .get("input")
                .and_then(decode_tool_arguments)
                .or_else(|| block.get("input").map(value_string))
                .unwrap_or_default();
            session.capabilities.tool_names.push(name.clone());
            push_event(
                session,
                ordinal,
                "tool_call",
                "assistant",
                "tool_use",
                None,
                Some(PortableToolCall {
                    call_id,
                    name,
                    arguments,
                    status: "pending".into(),
                }),
                timestamp,
                raw,
                true,
            );
        }
        "tool_result" => {
            let call_id = block
                .get("tool_use_id")
                .and_then(Value::as_str)
                .unwrap_or("missing-call-id")
                .to_string();
            let output = block.get("content").map(value_string).unwrap_or_default();
            let status = if block.get("is_error").and_then(Value::as_bool) == Some(true) {
                "failed"
            } else {
                infer_tool_result_status(&output)
            };
            push_event(
                session,
                ordinal,
                "tool_result",
                "tool",
                "tool_result",
                Some(output.clone()),
                Some(PortableToolCall {
                    call_id,
                    name: String::new(),
                    arguments: output,
                    status: status.into(),
                }),
                timestamp,
                raw,
                true,
            );
        }
        "image" | "document" => {
            let attachment = attachment_from_value(ordinal, block);
            let marker = encode_attachment_marker(&attachment)?;
            session.attachments.push(attachment);
            push_event(
                session,
                ordinal,
                "attachment",
                role,
                "attachment",
                Some(marker),
                None,
                timestamp,
                raw,
                true,
            );
        }
        other => bail!("unknown context-bearing Claude message block {other}"),
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn push_event(
    session: &mut CanonicalSessionV1,
    ordinal: u64,
    category: &str,
    role: &str,
    kind: &str,
    text: Option<String>,
    tool: Option<PortableToolCall>,
    timestamp: Option<String>,
    raw: &Value,
    context_bearing: bool,
) {
    let raw_hash = sha256_hex(serde_json::to_vec(raw).unwrap_or_default().as_slice());
    let id = sha256_hex(
        format!(
            "{}\0{}\0{}\0{}",
            session.provider, session.native_session_id, ordinal, raw_hash
        )
        .as_bytes(),
    );
    session.events.push(PortableEvent {
        id,
        ordinal,
        category: category.into(),
        role: role.into(),
        kind: kind.into(),
        text,
        tool,
        timestamp,
        raw_hash,
        context_bearing,
    });
}

fn finish_session(session: &mut CanonicalSessionV1, _bytes: &[u8]) -> Result<()> {
    if session.native_session_id.is_empty() {
        bail!("native session id is missing");
    }
    session.capabilities.tool_names.sort();
    session.capabilities.tool_names.dedup();
    session.effective_event_ids = session
        .events
        .iter()
        .filter(|event| {
            event.context_bearing
                && session
                    .compaction_boundary
                    .is_none_or(|boundary| event.ordinal >= boundary)
        })
        .map(|event| event.id.clone())
        .collect();
    if !session.events.iter().any(|event| event.context_bearing) {
        bail!("session contains no portable context-bearing events");
    }
    Ok(())
}

fn validate_quiescent(session: &CanonicalSessionV1) -> Result<()> {
    let mut pending = HashMap::<String, String>::new();
    for event in &session.events {
        match event.category.as_str() {
            "tool_call" => {
                let tool = event.tool.as_ref().context("tool call missing metadata")?;
                pending.insert(tool.call_id.clone(), tool.name.clone());
            }
            "tool_result" => {
                let tool = event
                    .tool
                    .as_ref()
                    .context("tool result missing metadata")?;
                if !matches!(tool.status.as_str(), "completed" | "failed" | "cancelled") {
                    continue;
                }
                if pending.remove(&tool.call_id).is_none() {
                    bail!("tool result {} has no matching call", tool.call_id);
                }
            }
            _ => {}
        }
    }
    if !pending.is_empty() {
        let values = pending
            .into_iter()
            .map(|(id, name)| format!("{name} ({id})"))
            .collect::<Vec<_>>()
            .join(", ");
        bail!("session has pending tool calls: {values}");
    }
    let last = session
        .events
        .iter()
        .rev()
        .find(|event| event.context_bearing)
        .context("session has no context-bearing boundary")?;
    if !((last.category == "message" && last.role == "assistant") || last.category == "compaction")
    {
        bail!(
            "session does not end at a completed assistant turn (last event: {} {})",
            last.role,
            last.category
        );
    }
    Ok(())
}

fn write_native_bytes(
    provider: &str,
    version: &str,
    target_id: &str,
    root: &Path,
    source: &CanonicalSessionV1,
) -> Result<Vec<u8>> {
    let records = if provider == "codex" {
        write_codex_records(version, target_id, root, source)?
    } else {
        write_claude_records(version, target_id, root, source)?
    };
    let mut bytes = Vec::new();
    for record in records {
        serde_json::to_writer(&mut bytes, &record)?;
        bytes.push(b'\n');
    }
    Ok(bytes)
}

fn write_codex_records(
    version: &str,
    target_id: &str,
    root: &Path,
    source: &CanonicalSessionV1,
) -> Result<Vec<Value>> {
    let mut records = vec![json!({
        "type":"session_meta",
        "timestamp":now(),
        "payload":{"id":target_id,"session_id":target_id,"cwd":root.display().to_string(),"cli_version":version,"source":"cli","originator":"one-memory"}
    })];
    for event in &source.events {
        let timestamp = event.timestamp.clone().unwrap_or_else(now);
        let record = match event.category.as_str() {
            "message" | "attachment" => {
                let content_type = if event.role == "assistant" {
                    "output_text"
                } else {
                    "input_text"
                };
                json!({"type":"response_item","timestamp":timestamp,"payload":{"type":"message","role":event.role,"content":[{"type":content_type,"text":event.text.clone().unwrap_or_default()}]}})
            }
            "reasoning" => {
                json!({"type":"response_item","timestamp":timestamp,"payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":encode_reasoning_marker(&source.provider, event.text.as_deref().unwrap_or(""))}]}})
            }
            "tool_call" => {
                let tool = event.tool.as_ref().context("tool call missing metadata")?;
                json!({"type":"response_item","timestamp":timestamp,"payload":{"type":"function_call","call_id":tool.call_id,"name":tool.name,"arguments":tool.arguments}})
            }
            "tool_result" => {
                let tool = event
                    .tool
                    .as_ref()
                    .context("tool result missing metadata")?;
                let output = if tool.status == "completed" {
                    tool.arguments.clone()
                } else {
                    encode_tool_result_marker(&tool.arguments, &tool.status)?
                };
                json!({"type":"response_item","timestamp":timestamp,"payload":{"type":"function_call_output","call_id":tool.call_id,"output":output}})
            }
            "compaction" => {
                json!({"type":"compacted","timestamp":timestamp,"payload":{"message":event.text.clone().unwrap_or_default(),"replacement_history":[],"window_id":0}})
            }
            other => bail!("cannot write canonical event category {other} to Codex"),
        };
        records.push(record);
    }
    Ok(records)
}

fn write_claude_records(
    version: &str,
    target_id: &str,
    root: &Path,
    source: &CanonicalSessionV1,
) -> Result<Vec<Value>> {
    let mut records = Vec::new();
    let mut parent: Option<String> = None;
    for event in &source.events {
        let uuid = uuid::Uuid::new_v4().to_string();
        let timestamp = event.timestamp.clone().unwrap_or_else(now);
        let common = json!({
            "sessionId":target_id,
            "session_id":target_id,
            "cwd":root.display().to_string(),
            "gitBranch":source.capabilities.branch,
            "timestamp":timestamp,
            "version":version,
            "uuid":uuid,
            "parentUuid":parent,
            "isSidechain":false,
            "userType":"external",
            "entrypoint":"cli"
        });
        let mut record = match event.category.as_str() {
            "message" | "attachment" => {
                let native_role = if event.role == "assistant" {
                    "assistant"
                } else {
                    "user"
                };
                let text = if matches!(event.role.as_str(), "assistant" | "user") {
                    event.text.clone().unwrap_or_default()
                } else {
                    encode_role_marker(&event.role, event.text.as_deref().unwrap_or(""))
                };
                merge_json(
                    common,
                    json!({"type":native_role,"message":{"role":native_role,"content":[{"type":"text","text":text}]}}),
                )
            }
            "reasoning" => merge_json(
                common,
                json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":encode_reasoning_marker(&source.provider, event.text.as_deref().unwrap_or(""))}]}}),
            ),
            "tool_call" => {
                let tool = event.tool.as_ref().context("tool call missing metadata")?;
                let input = json!({TOOL_ARGUMENTS_KEY: base64::engine::general_purpose::STANDARD.encode(tool.arguments.as_bytes())});
                merge_json(
                    common,
                    json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":tool.call_id,"name":tool.name,"input":input}]}}),
                )
            }
            "tool_result" => {
                let tool = event
                    .tool
                    .as_ref()
                    .context("tool result missing metadata")?;
                merge_json(
                    common,
                    json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":tool.call_id,"content":tool.arguments,"is_error":tool.status=="failed"}]}}),
                )
            }
            "compaction" => merge_json(
                common,
                json!({"type":"system","subtype":"compact_boundary","level":"info","content":event.text.clone().unwrap_or_default(),"compactMetadata":{"trigger":"one-memory-transfer","preTokens":0,"postTokens":0,"preservedMessages":0}}),
            ),
            other => bail!("cannot write canonical event category {other} to Claude"),
        };
        // Preserve the generated UUID even when serde's object merge ordering changes.
        parent = record
            .get("uuid")
            .and_then(Value::as_str)
            .map(str::to_string);
        records.push(std::mem::take(&mut record));
    }
    Ok(records)
}

fn verify_fidelity(
    source: &CanonicalSessionV1,
    target: &CanonicalSessionV1,
) -> Result<Vec<EventTransferMap>> {
    if source.events.len() != target.events.len() {
        bail!(
            "portable event count differs: source={} target={}",
            source.events.len(),
            target.events.len()
        );
    }
    let source_compaction = source.compaction_boundary.map(|boundary| {
        source
            .events
            .iter()
            .position(|event| event.ordinal == boundary)
    });
    let target_compaction = target.compaction_boundary.map(|boundary| {
        target
            .events
            .iter()
            .position(|event| event.ordinal == boundary)
    });
    if source_compaction != target_compaction {
        bail!("effective compaction boundary differs");
    }
    let mut mapping = Vec::new();
    for (source_event, target_event) in source.events.iter().zip(&target.events) {
        let source_hash = canonical_event_hash(source_event)?;
        let target_hash = canonical_event_hash(target_event)?;
        if source_hash != target_hash {
            bail!(
                "event fidelity mismatch at source ordinal {} and target ordinal {}",
                source_event.ordinal,
                target_event.ordinal
            );
        }
        mapping.push(EventTransferMap {
            canonical_event_id: source_event.id.clone(),
            source_ordinal: source_event.ordinal,
            target_ordinal: target_event.ordinal,
            canonical_hash: source_hash,
        });
    }
    Ok(mapping)
}

fn canonical_event_hash(event: &PortableEvent) -> Result<String> {
    Ok(sha256_hex(&serde_json::to_vec(&(
        &event.category,
        &event.role,
        normalized_kind(&event.category),
        &event.text,
        &event.tool,
        &event.timestamp,
        event.context_bearing,
    ))?))
}

fn normalized_kind(category: &str) -> &str {
    match category {
        "tool_call" => "tool_call",
        "tool_result" => "tool_result",
        other => other,
    }
}

fn capability_warnings(source: &CanonicalSessionV1, target: &str) -> Vec<String> {
    let supported: BTreeSet<&str> = ["shell", "filesystem", "web", "mcp", "image"]
        .into_iter()
        .collect();
    let mut warnings = source
        .capabilities
        .tool_names
        .iter()
        .filter_map(|name| {
            let capability = tool_capability(name);
            (!supported.contains(capability))
                .then(|| format!("source tool {name} has no declared {target} runtime equivalent"))
        })
        .collect::<Vec<_>>();
    if let Some(model) = &source.capabilities.model {
        warnings.push(format!(
            "source model {model} is recorded but not cloned; {target} uses its configured model"
        ));
    }
    if let Some(mode) = &source.capabilities.permission_mode {
        warnings.push(format!(
            "source permission mode {mode} is recorded but not copied to {target}"
        ));
    }
    if !source.attachments.is_empty() {
        warnings.push(format!(
            "{} attachment record(s) are carried in the portable capsule; live source sidecars are not reconnected",
            source.attachments.len()
        ));
    }
    warnings
}

fn tool_capability(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    if lower.contains("bash") || lower.contains("shell") || lower.contains("exec") {
        "shell"
    } else if lower.contains("read")
        || lower.contains("write")
        || lower.contains("edit")
        || lower.contains("patch")
    {
        "filesystem"
    } else if lower.contains("web") || lower.contains("search") || lower.contains("fetch") {
        "web"
    } else if lower.contains("image") || lower.contains("screenshot") {
        "image"
    } else if lower.contains("mcp") {
        "mcp"
    } else {
        "unknown"
    }
}

fn unavailable_state(session: &CanonicalSessionV1) -> Vec<String> {
    let mut values = vec![
        "hidden model reasoning and chain-of-thought".into(),
        "model KV cache and provider prompt cache".into(),
        "provider system prompts not present in the durable transcript".into(),
        "live processes, approvals, and runtime handles".into(),
    ];
    if session.raw_records.iter().any(|record| {
        record
            .pointer("/payload/encrypted_content")
            .is_some_and(|value| !value.is_null())
    }) {
        values.push(
            "source-provider encrypted reasoning payload (archived but not reusable by target)"
                .into(),
        );
    }
    values
}

fn resume_command(provider: &str, target_id: &str) -> Vec<String> {
    if provider == "codex" {
        vec!["codex".into(), "resume".into(), target_id.into()]
    } else {
        vec!["claude".into(), "--resume".into(), target_id.into()]
    }
}

fn block_text(block: &Value) -> String {
    block
        .get("text")
        .or_else(|| block.get("thinking"))
        .map(extract_strings)
        .unwrap_or_default()
}

fn value_string(value: &Value) -> String {
    value
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| serde_json::to_string(value).unwrap_or_default())
}

fn attachment_from_value(ordinal: u64, value: &Value) -> AttachmentRecord {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    AttachmentRecord {
        ordinal,
        media_type: value
            .get("media_type")
            .or_else(|| value.pointer("/source/media_type"))
            .and_then(Value::as_str)
            .map(str::to_string),
        source: value
            .get("path")
            .or_else(|| value.get("file_path"))
            .and_then(Value::as_str)
            .map(str::to_string),
        content_hash: sha256_hex(&bytes),
        bytes: Some(base64::engine::general_purpose::STANDARD.encode(bytes)),
    }
}

fn encode_attachment_marker(attachment: &AttachmentRecord) -> Result<String> {
    let encoded =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(attachment)?);
    Ok(format!("{ATTACHMENT_MARKER}{encoded}]]"))
}

fn decode_attachment_marker(text: &str) -> Result<Option<AttachmentRecord>> {
    let Some(encoded) = text
        .strip_prefix(ATTACHMENT_MARKER)
        .and_then(|value| value.strip_suffix("]]"))
    else {
        return Ok(None);
    };
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded)?;
    Ok(Some(serde_json::from_slice(&bytes)?))
}

fn encode_reasoning_marker(provider: &str, text: &str) -> String {
    format!("{REASONING_MARKER}{provider}]]\n{text}")
}

fn decode_reasoning_marker(text: &str) -> Option<String> {
    let rest = text.strip_prefix(REASONING_MARKER)?;
    let (_, reasoning) = rest.split_once("]]\n")?;
    Some(reasoning.to_string())
}

fn encode_role_marker(role: &str, text: &str) -> String {
    format!("{ROLE_MARKER}{role}]]\n{text}")
}

fn decode_role_marker(text: &str) -> Option<(String, String)> {
    let rest = text.strip_prefix(ROLE_MARKER)?;
    let (role, content) = rest.split_once("]]\n")?;
    Some((role.to_string(), content.to_string()))
}

fn encode_tool_result_marker(output: &str, status: &str) -> Result<String> {
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(&(output, status))?);
    Ok(format!("{TOOL_RESULT_MARKER}{encoded}]]"))
}

fn decode_tool_result_marker(text: &str) -> Result<Option<(String, String)>> {
    let Some(encoded) = text
        .strip_prefix(TOOL_RESULT_MARKER)
        .and_then(|value| value.strip_suffix("]]"))
    else {
        return Ok(None);
    };
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded)?;
    Ok(Some(serde_json::from_slice(&bytes)?))
}

fn infer_tool_result_status(output: &str) -> &'static str {
    let lower = output.to_ascii_lowercase();
    if lower.contains("process running with session id")
        || lower.contains("\"status\":\"running\"")
        || lower.contains("\"is_async\":true")
    {
        "running"
    } else if lower.contains("\"is_error\":true")
        || lower.contains("\"exit_code\":1")
        || lower.contains("\"exit_code\":2")
        || lower.contains("process exited with code 1")
    {
        "failed"
    } else {
        "completed"
    }
}

fn decode_tool_arguments(value: &Value) -> Option<String> {
    let encoded = value.get(TOOL_ARGUMENTS_KEY)?.as_str()?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    String::from_utf8(bytes).ok()
}

fn merge_json(mut left: Value, right: Value) -> Value {
    if let (Some(left), Some(right)) = (left.as_object_mut(), right.as_object()) {
        left.extend(right.clone());
    }
    left
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(name),
        )
        .unwrap()
    }

    #[test]
    fn canonical_round_trip_both_directions() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let claude = parse_session(
            "claude",
            SUPPORTED_CLAUDE_VERSION,
            &temp.path().join("claude.jsonl"),
            &fixture("claude-2.1.220.jsonl"),
        )?;
        let codex_bytes = write_native_bytes(
            "codex",
            SUPPORTED_CODEX_VERSION,
            "00000000-0000-4000-8000-000000000001",
            temp.path(),
            &claude,
        )?;
        let codex = parse_session(
            "codex",
            SUPPORTED_CODEX_VERSION,
            &temp.path().join("codex.jsonl"),
            &codex_bytes,
        )?;
        verify_fidelity(&claude, &codex)?;

        let claude_bytes = write_native_bytes(
            "claude",
            SUPPORTED_CLAUDE_VERSION,
            "00000000-0000-4000-8000-000000000002",
            temp.path(),
            &codex,
        )?;
        let restored = parse_session(
            "claude",
            SUPPORTED_CLAUDE_VERSION,
            &temp.path().join("restored.jsonl"),
            &claude_bytes,
        )?;
        verify_fidelity(&codex, &restored)?;
        assert_eq!(claude.events.len(), restored.events.len());
        Ok(())
    }

    #[test]
    fn refuses_unmatched_tool_calls() -> Result<()> {
        let bytes = format!(
            "{}\n{}\n",
            json!({"type":"session_meta","payload":{"id":"s","cwd":"/tmp","cli_version":SUPPORTED_CODEX_VERSION}}),
            json!({"type":"response_item","payload":{"type":"function_call","call_id":"c","name":"exec_command","arguments":"{}"}})
        );
        let session = parse_session(
            "codex",
            SUPPORTED_CODEX_VERSION,
            Path::new("pending.jsonl"),
            bytes.as_bytes(),
        )?;
        assert!(validate_quiescent(&session).is_err());
        Ok(())
    }

    #[test]
    fn refuses_partial_transcripts_and_unknown_versions() {
        assert!(
            parse_session(
                "codex",
                SUPPORTED_CODEX_VERSION,
                Path::new("partial.jsonl"),
                b"{\"type\":\"session_meta\"}"
            )
            .is_err()
        );
        assert!(require_supported_version("codex", "0.148.0").is_err());
        assert!(require_supported_version("claude", "2.1.221").is_err());
    }
}
