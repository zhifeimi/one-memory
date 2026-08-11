use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

pub fn random_fill(bytes: &mut [u8]) -> Result<()> {
    getrandom::fill(bytes)
        .map_err(|error| anyhow::anyhow!("secure random generation failed: {error:?}"))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("path has no parent")?;
    fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|v| v.to_str())
            .unwrap_or("object"),
        uuid::Uuid::new_v4()
    ));
    {
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

pub fn backup_file(path: &Path) -> Result<Option<PathBuf>> {
    if !path.exists() {
        return Ok(None);
    }
    let backup = path.with_extension(format!(
        "{}.one-memory-backup-{}",
        path.extension().and_then(|v| v.to_str()).unwrap_or("file"),
        chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
    ));
    fs::copy(path, &backup)?;
    Ok(Some(backup))
}

pub fn command_output(program: &str, args: &[&str], cwd: &Path) -> Result<Option<String>> {
    let output = Command::new(program).args(args).current_dir(cwd).output();
    match output {
        Ok(output) if output.status.success() => Ok(Some(
            String::from_utf8_lossy(&output.stdout).trim().to_string(),
        )),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub fn canonicalize_existing(path: &Path) -> Result<PathBuf> {
    if !path.exists() {
        bail!("path does not exist: {}", path.display());
    }
    path.canonicalize()
        .with_context(|| format!("canonicalize {}", path.display()))
}

pub fn find_project_root(start: &Path) -> Result<PathBuf> {
    let start = canonicalize_existing(start)?;
    for candidate in start.ancestors() {
        if candidate.join(".one-memory/project.toml").exists() {
            return Ok(candidate.to_path_buf());
        }
    }
    bail!("no .one-memory/project.toml found from {}", start.display())
}

pub fn extract_strings(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(value) => value.clone(),
        serde_json::Value::Array(values) => values
            .iter()
            .map(extract_strings)
            .filter(|v| !v.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        serde_json::Value::Object(map) => {
            for key in ["text", "message", "content", "input_text", "output_text"] {
                if let Some(value) = map.get(key) {
                    let text = extract_strings(value);
                    if !text.is_empty() {
                        return text;
                    }
                }
            }
            String::new()
        }
        _ => String::new(),
    }
}
