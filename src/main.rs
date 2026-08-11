use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use one_memory::config::{self, CloudConfig, Paths};
use one_memory::db::{Database, open_default};
use one_memory::{capture, cloud, daemon, hooks, mcp, project, sync, transfer};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    name = "one-memory",
    version,
    about = "Local-first continuity between Claude Code and Codex CLI"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Init {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        dry_run: bool,
    },
    InstallHooks {
        #[arg(long)]
        dry_run: bool,
    },
    UninstallHooks {
        #[arg(long)]
        dry_run: bool,
    },
    Daemon {
        #[command(subcommand)]
        command: DaemonCommand,
    },
    Task {
        #[command(subcommand)]
        command: TaskCommand,
    },
    Checkpoint {
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        note: Option<String>,
    },
    Switch {
        agent: Agent,
        #[arg(long)]
        task: Option<String>,
        #[arg(long, value_enum, default_value_t = SwitchMode::Exact)]
        mode: SwitchMode,
        #[arg(long)]
        from_session: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    Transfer {
        #[command(subcommand)]
        command: TransferCommand,
    },
    Search(SearchArgs),
    Sync {
        #[command(subcommand)]
        command: SyncCommand,
    },
    Pair {
        #[command(subcommand)]
        command: PairCommand,
    },
    Cloud {
        #[command(subcommand)]
        command: CloudCommand,
    },
    Mcp {
        #[command(subcommand)]
        command: McpCommand,
    },
    Doctor,
    RebuildIndex,
    RevokeDevice {
        device_id: String,
    },
    ExportRecoveryKey {
        output: PathBuf,
    },
    RotateKey,
    #[command(hide = true)]
    Internal {
        #[command(subcommand)]
        command: InternalCommand,
    },
    #[command(hide = true)]
    Capture {
        provider: Agent,
        transcript: PathBuf,
    },
}

#[derive(Clone, ValueEnum)]
enum Agent {
    Codex,
    Claude,
}

#[derive(Clone, Copy, ValueEnum, PartialEq, Eq)]
enum SwitchMode {
    Exact,
    Summary,
}
impl Agent {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
        }
    }
}

#[derive(Subcommand)]
enum DaemonCommand {
    Install {
        #[arg(long)]
        dry_run: bool,
    },
    Start {
        #[arg(long)]
        once: bool,
    },
    Stop,
    Status,
}

#[derive(Subcommand)]
enum TaskCommand {
    Start {
        objective: String,
        #[arg(long = "success")]
        success: Vec<String>,
        #[arg(long = "constraint")]
        constraint: Vec<String>,
    },
    List,
    Select {
        task_id: String,
    },
    Merge {
        task_id: String,
        #[arg(long)]
        note: Option<String>,
    },
}

#[derive(Args)]
struct SearchArgs {
    query: String,
    #[arg(long)]
    project: Option<String>,
    #[arg(long)]
    task: Option<String>,
    #[arg(long)]
    provider: Option<String>,
    #[arg(long)]
    from: Option<String>,
    #[arg(long)]
    to: Option<String>,
    #[arg(long, default_value_t = 10)]
    limit: usize,
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
enum SyncCommand {
    Configure { folder: PathBuf },
    Push,
    Pull,
    Status,
}

#[derive(Subcommand)]
enum PairCommand {
    Export { output: PathBuf },
    Authorize { request: PathBuf, output: PathBuf },
    Import { grant: PathBuf },
}

#[derive(Subcommand)]
enum CloudCommand {
    Configure {
        #[arg(value_parser=["openai","openai-compatible","anthropic"])]
        provider: String,
        #[arg(long)]
        base_url: String,
        #[arg(long)]
        summary_model: String,
        #[arg(long)]
        embedding_model: Option<String>,
        #[arg(long)]
        api_key_env: String,
    },
    Preview {
        #[arg(long)]
        task: Option<String>,
    },
    Status,
    Disable,
}

#[derive(Subcommand)]
enum McpCommand {
    Serve,
}

#[derive(Subcommand)]
enum TransferCommand {
    Show {
        transfer_id: String,
        #[arg(long)]
        json: bool,
    },
}
#[derive(Subcommand)]
enum InternalCommand {
    Hook {
        provider: Agent,
        payload: Option<String>,
    },
}

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    match Cli::parse().command {
        Command::Init { path, dry_run } => {
            let changes = project::init(&path, dry_run)?;
            print_changes(&changes, dry_run);
        }
        Command::InstallHooks { dry_run } => {
            let paths = Paths::discover()?;
            let changes = hooks::install(&paths, dry_run)?;
            print_changes(&changes, dry_run);
        }
        Command::UninstallHooks { dry_run } => {
            let paths = Paths::discover()?;
            let changes = hooks::uninstall(&paths, dry_run)?;
            print_changes(&changes, dry_run);
        }
        Command::Daemon { command } => match command {
            DaemonCommand::Install { dry_run } => {
                println!("{}", daemon::install(dry_run)?.display())
            }
            DaemonCommand::Start { once } => daemon::start_foreground(once)?,
            DaemonCommand::Stop => daemon::stop()?,
            DaemonCommand::Status => println!("{}", daemon::status()?),
        },
        Command::Task { command } => with_project(|root, project, paths, db, app, device| {
            match command {
                TaskCommand::Start {
                    objective,
                    success,
                    constraint,
                } => {
                    let task = project::start_task(
                        paths, db, app, device, project, &objective, success, constraint,
                    )?;
                    println!("{}", task.id);
                }
                TaskCommand::List => {
                    for task in db.tasks(&project.id)? {
                        let active = db.active_task(&project.id)?.as_deref() == Some(&task.id);
                        println!(
                            "{} {} [{}] {}",
                            if active { "*" } else { " " },
                            task.id,
                            task.status,
                            task.objective
                        );
                    }
                }
                TaskCommand::Select { task_id } => {
                    project::select_task(db, &project.id, &task_id)?;
                    println!("selected {task_id}");
                }
                TaskCommand::Merge { task_id, note } => {
                    let handoff = project::checkpoint(
                        root,
                        paths,
                        db,
                        app,
                        device,
                        project,
                        Some(&task_id),
                        note,
                        true,
                    )?;
                    println!("merged as {}", handoff.id);
                }
            }
            Ok(())
        })?,
        Command::Checkpoint { task, note } => {
            with_project(|root, project, paths, db, app, device| {
                let handoff = project::checkpoint(
                    root,
                    paths,
                    db,
                    app,
                    device,
                    project,
                    task.as_deref(),
                    note,
                    false,
                )?;
                println!("{}", handoff.id);
                Ok(())
            })?
        }
        Command::Switch {
            agent,
            task,
            mode,
            from_session,
            dry_run,
            json,
        } => with_project(|root, project_record, paths, db, app, device| {
            if app.sync_root.is_some() {
                let _ = sync::pull(paths, db, app, &project_record.id);
            }
            let selected = project::resolve_task(db, &project_record.id, task.as_deref())?;
            if mode == SwitchMode::Summary {
                if dry_run {
                    let output = serde_json::json!({
                        "mode":"summary",
                        "dry_run":true,
                        "task_id":selected.id,
                        "target_provider":agent.as_str(),
                        "action":"materialize verified HANDOFF files and launch a fresh target session"
                    });
                    if json {
                        println!("{}", serde_json::to_string_pretty(&output)?);
                    } else {
                        println!(
                            "summary switch dry run: task={} target={}",
                            selected.id,
                            agent.as_str()
                        );
                    }
                    return Ok(());
                }
                if db.handoff_heads(&selected.id)?.is_empty() {
                    project::checkpoint(
                        root,
                        paths,
                        db,
                        app,
                        device,
                        project_record,
                        Some(&selected.id),
                        None,
                        false,
                    )?;
                }
                let code = project::switch_agent(
                    root,
                    db,
                    project_record,
                    agent.as_str(),
                    Some(&selected.id),
                )?;
                if code != 0 {
                    bail!("{} exited with status {code}", agent.as_str());
                }
                return Ok(());
            }

            if !dry_run {
                let _ = capture::process_spool(paths, db, app, device)?;
                let _ = capture::scan_project(paths, db, app, device, root)?;
                project::checkpoint(
                    root,
                    paths,
                    db,
                    app,
                    device,
                    project_record,
                    Some(&selected.id),
                    None,
                    false,
                )?;
            }
            let manifest = transfer::prepare(transfer::PrepareTransfer {
                root,
                paths,
                db,
                app,
                device,
                project: project_record,
                task_id: &selected.id,
                target_provider: agent.as_str(),
                from_session: from_session.as_deref(),
                dry_run,
            })?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&transfer_report(&manifest))?
                );
            } else {
                println!(
                    "transfer {}: {}:{} -> {}:{} status={} fidelity={:.1}%",
                    manifest.id,
                    manifest.source_provider,
                    manifest.source_session_id,
                    manifest.target_provider,
                    manifest.target_session_id,
                    manifest.status,
                    manifest.fidelity_percent
                );
                for warning in &manifest.capability_warnings {
                    println!("warning: {warning}");
                }
                println!("resume: {}", manifest.resume_command.join(" "));
            }
            if dry_run {
                return Ok(());
            }
            let code = transfer::launch(root, project_record, &selected.id, &manifest)?;
            if code != 0 {
                bail!("{} exited with status {code}", agent.as_str());
            }
            Ok(())
        })?,
        Command::Transfer { command } => {
            let (_, db) = open_default()?;
            match command {
                TransferCommand::Show { transfer_id, json } => {
                    let transfer = db
                        .transfer(&transfer_id)?
                        .with_context(|| format!("transfer {transfer_id} not found"))?;
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&transfer_report(&transfer))?
                        );
                    } else {
                        println!(
                            "{} status={} fidelity={:.1}%\n{}:{} -> {}:{}\nsource sha256={}\ntarget sha256={}\nresume={}",
                            transfer.id,
                            transfer.status,
                            transfer.fidelity_percent,
                            transfer.source_provider,
                            transfer.source_session_id,
                            transfer.target_provider,
                            transfer.target_session_id,
                            transfer.source_sha256,
                            transfer.target_sha256.as_deref().unwrap_or("not written"),
                            transfer.resume_command.join(" ")
                        );
                        for value in transfer.unavailable_state {
                            println!("unavailable: {value}");
                        }
                        for warning in transfer.capability_warnings {
                            println!("warning: {warning}");
                        }
                    }
                }
            }
        }
        Command::Search(args) => {
            let (paths, db) = open_default()?;
            let app = config::load_app(&paths)?;
            let hits = cloud::hybrid_search(
                &db,
                &app,
                &args.query,
                args.project.as_deref(),
                args.task.as_deref(),
                args.provider.as_deref(),
                args.from.as_deref(),
                args.to.as_deref(),
                args.limit.min(100),
            )?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&hits)?);
            } else {
                for hit in hits {
                    println!(
                        "{} {} {} {}\n{}\n",
                        hit.event_id,
                        hit.provider,
                        hit.role,
                        hit.timestamp.unwrap_or_default(),
                        hit.text
                    );
                }
            }
        }
        Command::Sync { command } => with_project(|_, project, paths, db, app, _| {
            match command {
                SyncCommand::Configure { folder } => {
                    fs::create_dir_all(&folder)?;
                    let mut updated = app.clone();
                    updated.sync_root = Some(folder.canonicalize()?.display().to_string());
                    config::save_app(paths, &updated)?;
                    println!("sync folder configured");
                }
                SyncCommand::Push => {
                    let (copied, existing) = sync::push(paths, app, &project.id)?;
                    println!("copied={copied} existing={existing}");
                }
                SyncCommand::Pull => {
                    let (imported, skipped, failed) = sync::pull(paths, db, app, &project.id)?;
                    println!("imported={imported} skipped={skipped} failed={failed}");
                    if failed > 0 {
                        bail!("some sync objects failed validation");
                    }
                }
                SyncCommand::Status => {
                    let root = app.sync_root.as_deref().unwrap_or("not configured");
                    println!(
                        "root: {root}\nproject: {}\nlocal objects: {}",
                        project.id,
                        count_extension(&paths.objects().join(&project.id), "omem")?
                    );
                }
            }
            Ok(())
        })?,
        Command::Pair { command } => {
            let (paths, db) = open_default()?;
            let device = config::ensure_device(&paths)?;
            match command {
                PairCommand::Export { output } => {
                    sync::export_pair_request(&device, &output)?;
                    println!("{}", output.display());
                }
                PairCommand::Import { grant } => println!(
                    "paired project {}",
                    sync::import_pair_grant(&device, &grant)?
                ),
                PairCommand::Authorize { request, output } => {
                    let (_, project) = current_project()?;
                    sync::authorize_pair(&device, &project.id, &request, &output)?;
                    println!("{}", output.display());
                    drop(db);
                }
            }
        }
        Command::Cloud { command } => {
            let (paths, db) = open_default()?;
            let mut app = config::load_app(&paths)?;
            match command {
                CloudCommand::Configure {
                    provider,
                    base_url,
                    summary_model,
                    embedding_model,
                    api_key_env,
                } => {
                    app.cloud = Some(CloudConfig {
                        enabled: true,
                        provider,
                        base_url,
                        summary_model,
                        embedding_model,
                        api_key_env,
                        policy: "prose-only-fail-closed".into(),
                    });
                    config::save_app(&paths, &app)?;
                    println!("cloud processing configured; no credentials were stored");
                }
                CloudCommand::Disable => {
                    if let Some(config) = &mut app.cloud {
                        config.enabled = false;
                    }
                    config::save_app(&paths, &app)?;
                    println!("cloud processing disabled");
                }
                CloudCommand::Status => println!("{}", toml::to_string_pretty(&app.cloud)?),
                CloudCommand::Preview { task } => {
                    let (_, project) = current_project()?;
                    let task = project::resolve_task(&db, &project.id, task.as_deref())?;
                    for result in cloud::preview(
                        &db,
                        &app,
                        Some(&project.id),
                        &db.recent_prose(&task.id, 80)?,
                    )? {
                        if let Some(text) = result.sanitized {
                            println!("--- ALLOWED ---\n{text}");
                        } else {
                            println!("--- BLOCKED: {} ---", result.reasons.join(", "));
                        }
                    }
                }
            }
        }
        Command::Mcp {
            command: McpCommand::Serve,
        } => {
            let (paths, db) = open_default()?;
            let app = config::load_app(&paths)?;
            mcp::serve(&db, &app)?;
        }
        Command::Doctor => doctor()?,
        Command::RebuildIndex => rebuild_index()?,
        Command::RevokeDevice { device_id } => {
            with_project(|_, project, paths, db, app, device| {
                println!(
                    "revocation object {}",
                    sync::revoke_device(paths, db, app, device, &project.id, &device_id)?
                );
                Ok(())
            })?
        }
        Command::ExportRecoveryKey { output } => {
            let (_, project) = current_project()?;
            config::export_recovery_key(&project.id, &output)?;
            println!("{}", output.display());
        }
        Command::RotateKey => {
            let (_, project) = current_project()?;
            println!("new key id {}", sync::rotate_key(&project.id)?);
        }
        Command::Internal {
            command: InternalCommand::Hook { provider, payload },
        } => {
            // Hooks must never block either agent.
            let result = (|| -> Result<()> {
                let paths = Paths::discover()?;
                paths.ensure()?;
                let raw = match payload {
                    Some(value) => value,
                    None => {
                        let mut value = String::new();
                        std::io::stdin().read_to_string(&mut value)?;
                        value
                    }
                };
                let json: serde_json::Value =
                    serde_json::from_str(&raw).unwrap_or_else(|_| serde_json::json!({}));
                capture::enqueue_hook(&paths, provider.as_str(), &json)?;
                if matches!(provider, Agent::Codex) {
                    hooks::dispatch_codex_chain(&config::load_app(&paths)?, &raw);
                }
                Ok(())
            })();
            if let Err(error) = result {
                eprintln!("one-memory hook warning: {error}");
            }
        }
        Command::Capture {
            provider,
            transcript,
        } => with_project(|_, project, paths, db, app, device| {
            let task = db.active_task(&project.id)?;
            let stats = capture::capture_file(
                paths,
                db,
                app,
                device,
                project,
                task.as_deref(),
                provider.as_str(),
                &transcript,
            )?;
            println!("{}", serde_json::to_string_pretty(&stats)?);
            Ok(())
        })?,
    }
    Ok(())
}

fn with_project<F>(action: F) -> Result<()>
where
    F: FnOnce(
        &Path,
        &one_memory::model::ProjectRecord,
        &Paths,
        &Database,
        &config::AppConfig,
        &config::DeviceIdentity,
    ) -> Result<()>,
{
    let (root, project) = current_project()?;
    let (paths, db) = open_default()?;
    let app = config::load_app(&paths)?;
    let device = config::ensure_device(&paths)?;
    db.upsert_project(&project)?;
    action(&root, &project, &paths, &db, &app, &device)
}

fn current_project() -> Result<(PathBuf, one_memory::model::ProjectRecord)> {
    let root = one_memory::util::find_project_root(&std::env::current_dir()?)?;
    let project = project::load_scoped_project(&root)?;
    Ok((root, project))
}

fn print_changes(changes: &[String], dry_run: bool) {
    if changes.is_empty() {
        println!("no changes");
        return;
    }
    if dry_run {
        println!("dry run:");
    }
    for change in changes {
        println!("- {change}");
    }
}

fn doctor() -> Result<()> {
    let paths = Paths::discover()?;
    paths.ensure()?;
    let db = Database::open(&paths.database())?;
    let app = config::load_app(&paths)?;
    let (projects, tasks, sessions, events) = db.counts()?;
    println!(
        "database: {}\nprojects={projects} tasks={tasks} sessions={sessions} events={events}",
        paths.database().display()
    );
    println!("{}", daemon::status()?);
    println!("codex: {}", binary_version("codex"));
    println!("claude: {}", binary_version("claude"));
    println!(
        "sync: {}",
        app.sync_root.as_deref().unwrap_or("not configured")
    );
    println!(
        "cloud: {}",
        app.cloud
            .as_ref()
            .map(|v| if v.enabled {
                v.provider.as_str()
            } else {
                "disabled"
            })
            .unwrap_or("not configured")
    );
    println!(
        "capture failures: {}",
        db.meta_get("capture:last-failures")?
            .unwrap_or_else(|| "0".into())
    );
    println!(
        "capture parse failures: {}",
        db.meta_get("capture:parse-failures")?
            .unwrap_or_else(|| "0".into())
    );
    let (redaction_allowed, redaction_blocked) = db.redaction_counts()?;
    println!(
        "cloud bytes sent: {}",
        db.meta_get("cloud:bytes-sent")?
            .unwrap_or_else(|| "0".into())
    );
    println!("redaction audit: allowed={redaction_allowed} blocked={redaction_blocked}");
    for task in db
        .projects()?
        .into_iter()
        .flat_map(|p| db.tasks(&p.id).unwrap_or_default())
    {
        let heads = db.handoff_heads(&task.id)?.len();
        if heads > 1 {
            println!(
                "warning: task {} has {heads} divergent handoff heads",
                task.id
            );
        }
    }
    for line in transfer::diagnostics(&db)? {
        println!("{line}");
    }
    Ok(())
}

fn binary_version(binary: &str) -> String {
    std::process::Command::new(binary)
        .arg("--version")
        .output()
        .ok()
        .filter(|v| v.status.success())
        .map(|v| String::from_utf8_lossy(&v.stdout).trim().to_string())
        .unwrap_or_else(|| "not found".into())
}

fn transfer_report(transfer: &one_memory::model::TransferManifestV1) -> serde_json::Value {
    serde_json::json!({
        "schema_version": transfer.schema_version,
        "id": transfer.id,
        "project_id": transfer.project_id,
        "task_id": transfer.task_id,
        "created_at": transfer.created_at,
        "status": transfer.status,
        "dry_run": transfer.dry_run,
        "source_provider": transfer.source_provider,
        "source_version": transfer.source_version,
        "source_session_id": transfer.source_session_id,
        "source_path": transfer.source_path,
        "source_sha256": transfer.source_sha256,
        "target_provider": transfer.target_provider,
        "target_version": transfer.target_version,
        "target_session_id": transfer.target_session_id,
        "target_path": transfer.target_path,
        "target_sha256": transfer.target_sha256,
        "parent_transfer_id": transfer.parent_transfer_id,
        "portable_events": transfer.portable_events,
        "context_events": transfer.context_events,
        "fidelity_percent": transfer.fidelity_percent,
        "compaction_boundary": transfer.compaction_boundary,
        "unavailable_state": transfer.unavailable_state,
        "capability_warnings": transfer.capability_warnings,
        "resume_command": transfer.resume_command,
        "git_state_digest": transfer.git_state_digest,
        "event_map": transfer.event_map,
    })
}

fn rebuild_index() -> Result<()> {
    let paths = Paths::discover()?;
    paths.ensure()?;
    let database = paths.database();
    if database.exists() {
        let backup = database.with_extension(format!(
            "sqlite.backup-{}",
            chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
        ));
        fs::rename(&database, &backup)?;
        println!("backup: {}", backup.display());
        for suffix in ["sqlite-wal", "sqlite-shm"] {
            let _ = fs::remove_file(database.with_extension(suffix));
        }
    }
    let db = Database::open(&database)?;
    let (imported, failed) = sync::rebuild_from_local(&paths, &db)?;
    println!("imported={imported} failed={failed}");
    if failed > 0 {
        bail!("some local objects failed validation");
    }
    Ok(())
}

fn count_extension(root: &Path, extension: &str) -> Result<usize> {
    if !root.exists() {
        return Ok(0);
    }
    Ok(fs::read_dir(root)?
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().and_then(|v| v.to_str()) == Some(extension))
        .count())
}
