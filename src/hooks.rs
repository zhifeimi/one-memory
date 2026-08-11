use crate::config::{self, AppConfig, Paths};
use crate::util::{atomic_write, backup_file};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const CLAUDE_MARKER: &str = "internal hook claude";

pub fn install(paths: &Paths, dry_run: bool) -> Result<Vec<String>> {
    let executable = std::env::current_exe()?.canonicalize()?;
    let mut changes = install_claude(&executable, dry_run)?;
    changes.extend(install_claude_mcp(&executable, dry_run)?);
    changes.extend(install_codex(paths, &executable, dry_run)?);
    Ok(changes)
}

fn install_claude(executable: &Path, dry_run: bool) -> Result<Vec<String>> {
    let home = directories::BaseDirs::new()
        .context("home unavailable")?
        .home_dir()
        .to_path_buf();
    let path = home.join(".claude/settings.json");
    let mut root: Value = if path.exists() {
        serde_json::from_slice(&fs::read(&path)?)?
    } else {
        json!({})
    };
    let command = format!(
        "{} internal hook claude",
        shell_quote(executable.to_string_lossy().as_ref())
    );
    let hooks = root
        .as_object_mut()
        .context("Claude settings root must be an object")?
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("Claude hooks must be an object")?;
    let mut changed = false;
    for event in ["Stop", "SessionEnd"] {
        let groups = hooks
            .entry(event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .context("Claude hook event must be an array")?;
        let exists = groups
            .iter()
            .any(|group| group.to_string().contains(CLAUDE_MARKER));
        if !exists {
            groups.push(json!({"hooks":[{"type":"command","command":command,"timeout":5}]}));
            changed = true;
        }
    }
    if !changed {
        return Ok(Vec::new());
    }
    if !dry_run {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        backup_file(&path)?;
        atomic_write(&path, serde_json::to_vec_pretty(&root)?.as_slice())?;
    }
    Ok(vec![format!(
        "{} {}",
        if path.exists() { "update" } else { "create" },
        path.display()
    )])
}

fn install_codex(paths: &Paths, executable: &Path, dry_run: bool) -> Result<Vec<String>> {
    let home = directories::BaseDirs::new()
        .context("home unavailable")?
        .home_dir()
        .to_path_buf();
    let path = home.join(".codex/config.toml");
    let text = if path.exists() {
        fs::read_to_string(&path)?
    } else {
        String::new()
    };
    let mut value: toml::Value = if text.trim().is_empty() {
        toml::Value::Table(Default::default())
    } else {
        toml::from_str(&text)?
    };
    let table = value
        .as_table_mut()
        .context("Codex config root must be a table")?;
    let ours = vec![
        executable.display().to_string(),
        "internal".into(),
        "hook".into(),
        "codex".into(),
    ];
    let current = table
        .get("notify")
        .and_then(|v| v.as_array())
        .map(|values| {
            values
                .iter()
                .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                .collect::<Vec<_>>()
        });
    let notify_changed = current.as_ref() != Some(&ours);
    let mut app = config::load_app(paths)?;
    if notify_changed {
        if let Some(current) = current.filter(|v| !v.is_empty()) {
            app.codex_notify_chain = vec![current];
        }
        table.insert(
            "notify".into(),
            toml::Value::Array(
                ours.iter()
                    .map(|v| toml::Value::String(v.clone()))
                    .collect(),
            ),
        );
    }
    let servers = table
        .entry("mcp_servers")
        .or_insert_with(|| toml::Value::Table(Default::default()))
        .as_table_mut()
        .context("Codex mcp_servers must be a table")?;
    let mut server = toml::map::Map::new();
    server.insert(
        "command".into(),
        toml::Value::String(executable.display().to_string()),
    );
    server.insert(
        "args".into(),
        toml::Value::Array(vec![
            toml::Value::String("mcp".into()),
            toml::Value::String("serve".into()),
        ]),
    );
    let mcp_changed = if let Some(existing) = servers.get("one-memory") {
        if existing != &toml::Value::Table(server.clone()) {
            anyhow::bail!(
                "Codex already has an MCP server named one-memory; refusing to overwrite it"
            );
        }
        false
    } else {
        servers.insert("one-memory".into(), toml::Value::Table(server));
        true
    };
    if !notify_changed && !mcp_changed {
        return Ok(Vec::new());
    }
    if !dry_run {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        backup_file(&path)?;
        atomic_write(&path, toml::to_string_pretty(&value)?.as_bytes())?;
        config::save_app(paths, &app)?;
    }
    Ok(vec![format!(
        "{} {} (preserve and fan out existing notify)",
        if path.exists() { "update" } else { "create" },
        path.display()
    )])
}

pub fn uninstall(paths: &Paths, dry_run: bool) -> Result<Vec<String>> {
    let executable = std::env::current_exe()?.canonicalize()?;
    let mut changes = uninstall_claude(dry_run)?;
    changes.extend(uninstall_claude_mcp(&executable, dry_run)?);
    changes.extend(uninstall_codex(paths, &executable, dry_run)?);
    Ok(changes)
}

fn uninstall_claude(dry_run: bool) -> Result<Vec<String>> {
    let home = directories::BaseDirs::new()
        .context("home unavailable")?
        .home_dir()
        .to_path_buf();
    let path = home.join(".claude/settings.json");
    if !path.exists() {
        return Ok(Vec::new());
    }
    let mut root: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let mut changed = false;
    if let Some(hooks) = root.get_mut("hooks").and_then(Value::as_object_mut) {
        for event in ["Stop", "SessionEnd"] {
            if let Some(groups) = hooks.get_mut(event).and_then(Value::as_array_mut) {
                let before = groups.len();
                groups.retain(|group| !group.to_string().contains(CLAUDE_MARKER));
                changed |= before != groups.len();
            }
        }
    }
    if changed && !dry_run {
        backup_file(&path)?;
        atomic_write(&path, serde_json::to_vec_pretty(&root)?.as_slice())?;
    }
    Ok(if changed {
        vec![format!("update {}", path.display())]
    } else {
        Vec::new()
    })
}

fn uninstall_codex(paths: &Paths, executable: &Path, dry_run: bool) -> Result<Vec<String>> {
    let home = directories::BaseDirs::new()
        .context("home unavailable")?
        .home_dir()
        .to_path_buf();
    let path = home.join(".codex/config.toml");
    if !path.exists() {
        return Ok(Vec::new());
    }
    let mut value: toml::Value = toml::from_str(&fs::read_to_string(&path)?)?;
    let table = value
        .as_table_mut()
        .context("Codex config root must be a table")?;
    let ours = vec![
        executable.display().to_string(),
        "internal".into(),
        "hook".into(),
        "codex".into(),
    ];
    let current = table
        .get("notify")
        .and_then(|v| v.as_array())
        .map(|values| {
            values
                .iter()
                .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                .collect::<Vec<_>>()
        });
    let notify_owned = current.as_ref() == Some(&ours);
    let mcp_owned = table
        .get("mcp_servers")
        .and_then(toml::Value::as_table)
        .and_then(|servers| servers.get("one-memory"))
        .and_then(toml::Value::as_table)
        .and_then(|server| server.get("command"))
        .and_then(toml::Value::as_str)
        .is_some_and(|command| command == executable.display().to_string());
    if !notify_owned && !mcp_owned {
        return Ok(Vec::new());
    }
    let app = config::load_app(paths)?;
    if notify_owned {
        if let Some(original) = app.codex_notify_chain.first() {
            table.insert(
                "notify".into(),
                toml::Value::Array(
                    original
                        .iter()
                        .map(|v| toml::Value::String(v.clone()))
                        .collect(),
                ),
            );
        } else {
            table.remove("notify");
        }
    }
    if let Some(servers) = table
        .get_mut("mcp_servers")
        .and_then(toml::Value::as_table_mut)
        && mcp_owned
    {
        servers.remove("one-memory");
    }
    if !dry_run {
        backup_file(&path)?;
        atomic_write(&path, toml::to_string_pretty(&value)?.as_bytes())?;
    }
    Ok(vec![format!("restore {}", path.display())])
}

fn install_claude_mcp(executable: &Path, dry_run: bool) -> Result<Vec<String>> {
    let home = directories::BaseDirs::new()
        .context("home unavailable")?
        .home_dir()
        .to_path_buf();
    let path = home.join(".claude.json");
    let mut root: Value = if path.exists() {
        serde_json::from_slice(&fs::read(&path)?)?
    } else {
        json!({})
    };
    let servers = root
        .as_object_mut()
        .context("Claude config root must be an object")?
        .entry("mcpServers")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("Claude mcpServers must be an object")?;
    let expected =
        json!({"type":"stdio","command":executable.display().to_string(),"args":["mcp","serve"]});
    if servers.get("one-memory") == Some(&expected) {
        return Ok(Vec::new());
    }
    if servers.contains_key("one-memory") {
        anyhow::bail!(
            "Claude already has an MCP server named one-memory; refusing to overwrite it"
        );
    }
    servers.insert("one-memory".into(), expected);
    if !dry_run {
        backup_file(&path)?;
        atomic_write(&path, serde_json::to_vec_pretty(&root)?.as_slice())?;
    }
    Ok(vec![format!(
        "{} {} (add read-only MCP server)",
        if path.exists() { "update" } else { "create" },
        path.display()
    )])
}

fn uninstall_claude_mcp(executable: &Path, dry_run: bool) -> Result<Vec<String>> {
    let home = directories::BaseDirs::new()
        .context("home unavailable")?
        .home_dir()
        .to_path_buf();
    let path = home.join(".claude.json");
    if !path.exists() {
        return Ok(Vec::new());
    }
    let mut root: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let Some(servers) = root.get_mut("mcpServers").and_then(Value::as_object_mut) else {
        return Ok(Vec::new());
    };
    let owned = servers
        .get("one-memory")
        .and_then(Value::as_object)
        .and_then(|server| server.get("command"))
        .and_then(Value::as_str)
        .is_some_and(|command| command == executable.display().to_string());
    if !owned {
        return Ok(Vec::new());
    }
    servers.remove("one-memory");
    if !dry_run {
        backup_file(&path)?;
        atomic_write(&path, serde_json::to_vec_pretty(&root)?.as_slice())?;
    }
    Ok(vec![format!(
        "update {} (remove read-only MCP server)",
        path.display()
    )])
}

pub fn dispatch_codex_chain(app: &AppConfig, payload: &str) {
    for command in &app.codex_notify_chain {
        if let Some((program, args)) = command.split_first() {
            let _ = Command::new(program).args(args).arg(payload).status();
        }
    }
}

pub fn launch_agent_path() -> Result<PathBuf> {
    Ok(directories::BaseDirs::new()
        .context("home unavailable")?
        .home_dir()
        .join("Library/LaunchAgents/dev.one-memory.daemon.plist"))
}

pub fn install_launch_agent(dry_run: bool) -> Result<PathBuf> {
    let executable = std::env::current_exe()?.canonicalize()?;
    let path = launch_agent_path()?;
    let stdout = Paths::discover()?.data.join("daemon.stdout.log");
    let stderr = Paths::discover()?.data.join("daemon.stderr.log");
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>dev.one-memory.daemon</string>
<key>ProgramArguments</key><array><string>{}</string><string>daemon</string><string>start</string></array>
<key>RunAtLoad</key><true/><key>KeepAlive</key><true/>
<key>ThrottleInterval</key><integer>10</integer>
<key>StandardOutPath</key><string>{}</string><key>StandardErrorPath</key><string>{}</string>
</dict></plist>"#,
        xml_escape(&executable.display().to_string()),
        xml_escape(&stdout.display().to_string()),
        xml_escape(&stderr.display().to_string())
    );
    if !dry_run {
        atomic_write(&path, plist.as_bytes())?;
    }
    Ok(path)
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
