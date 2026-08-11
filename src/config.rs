use crate::SCHEMA_VERSION;
use crate::model::{PairRequest, ProjectRecord};
use crate::util::{atomic_write, now};
use anyhow::{Context, Result, bail};
use base64::Engine;
use directories::ProjectDirs;
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use x25519_dalek::{PublicKey, StaticSecret};

const SERVICE: &str = "one-memory";

#[cfg(test)]
pub static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AppConfig {
    pub schema_version: u32,
    pub device_id: Option<String>,
    pub device_name: Option<String>,
    pub sync_root: Option<String>,
    pub cloud: Option<CloudConfig>,
    #[serde(default)]
    pub sensitive_terms: Vec<String>,
    #[serde(default)]
    pub codex_notify_chain: Vec<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudConfig {
    pub enabled: bool,
    pub provider: String,
    pub base_url: String,
    pub summary_model: String,
    pub embedding_model: Option<String>,
    pub api_key_env: String,
    pub policy: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceSecrets {
    pub signing_secret: String,
    pub encryption_secret: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct ProjectKeys {
    active_id: String,
    keys: BTreeMap<String, String>,
}

#[derive(Clone)]
pub struct DeviceIdentity {
    pub id: String,
    pub name: String,
    pub signing: SigningKey,
    pub encryption: StaticSecret,
}

#[derive(Debug, Clone)]
pub struct Paths {
    pub data: PathBuf,
    pub config: PathBuf,
    pub cache: PathBuf,
}

impl Paths {
    pub fn discover() -> Result<Self> {
        if let Ok(root) = std::env::var("ONE_MEMORY_HOME") {
            let root = PathBuf::from(root);
            return Ok(Self {
                data: root.join("data"),
                config: root.join("config"),
                cache: root.join("cache"),
            });
        }
        let dirs = ProjectDirs::from("dev", "one-memory", "one-memory")
            .context("could not determine application directories")?;
        Ok(Self {
            data: dirs.data_dir().to_path_buf(),
            config: dirs.config_dir().to_path_buf(),
            cache: dirs.cache_dir().to_path_buf(),
        })
    }

    pub fn ensure(&self) -> Result<()> {
        fs::create_dir_all(&self.data)?;
        fs::create_dir_all(&self.config)?;
        fs::create_dir_all(&self.cache)?;
        fs::create_dir_all(self.data.join("spool"))?;
        fs::create_dir_all(self.data.join("objects"))?;
        Ok(())
    }

    pub fn app_config(&self) -> PathBuf {
        self.config.join("config.toml")
    }

    pub fn database(&self) -> PathBuf {
        self.data.join("index.sqlite")
    }

    pub fn spool(&self) -> PathBuf {
        self.data.join("spool")
    }

    pub fn objects(&self) -> PathBuf {
        self.data.join("objects")
    }
}

pub fn load_app(paths: &Paths) -> Result<AppConfig> {
    paths.ensure()?;
    let path = paths.app_config();
    if !path.exists() {
        return Ok(AppConfig {
            schema_version: SCHEMA_VERSION,
            ..Default::default()
        });
    }
    toml::from_str(&fs::read_to_string(&path)?).with_context(|| format!("parse {}", path.display()))
}

pub fn save_app(paths: &Paths, config: &AppConfig) -> Result<()> {
    paths.ensure()?;
    atomic_write(
        &paths.app_config(),
        toml::to_string_pretty(config)?.as_bytes(),
    )
}

pub fn load_project(root: &Path) -> Result<ProjectRecord> {
    let path = root.join(".one-memory/project.toml");
    toml::from_str(&fs::read_to_string(&path)?).with_context(|| format!("parse {}", path.display()))
}

pub fn ensure_device(paths: &Paths) -> Result<DeviceIdentity> {
    let mut app = load_app(paths)?;
    if let (Some(id), Some(name)) = (app.device_id.clone(), app.device_name.clone())
        && let Some(raw) = secret_get(&format!("device:{id}"))?
    {
        let secrets: DeviceSecrets = serde_json::from_str(&raw)?;
        return decode_device(id, name, secrets);
    }

    let id = uuid::Uuid::new_v4().to_string();
    let name = hostname();
    let mut signing = [0u8; 32];
    let mut encryption = [0u8; 32];
    crate::util::random_fill(&mut signing)?;
    crate::util::random_fill(&mut encryption)?;
    let secrets = DeviceSecrets {
        signing_secret: base64::engine::general_purpose::STANDARD.encode(signing),
        encryption_secret: base64::engine::general_purpose::STANDARD.encode(encryption),
    };
    secret_put(&format!("device:{id}"), &serde_json::to_string(&secrets)?)?;
    app.schema_version = SCHEMA_VERSION;
    app.device_id = Some(id.clone());
    app.device_name = Some(name.clone());
    save_app(paths, &app)?;
    decode_device(id, name, secrets)
}

fn decode_device(id: String, name: String, secrets: DeviceSecrets) -> Result<DeviceIdentity> {
    let signing: [u8; 32] = base64::engine::general_purpose::STANDARD
        .decode(secrets.signing_secret)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid signing key length"))?;
    let encryption: [u8; 32] = base64::engine::general_purpose::STANDARD
        .decode(secrets.encryption_secret)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid encryption key length"))?;
    Ok(DeviceIdentity {
        id,
        name,
        signing: SigningKey::from_bytes(&signing),
        encryption: StaticSecret::from(encryption),
    })
}

impl DeviceIdentity {
    pub fn pair_request(&self) -> PairRequest {
        PairRequest {
            schema_version: SCHEMA_VERSION,
            device_id: self.id.clone(),
            device_name: self.name.clone(),
            encryption_public_key: base64::engine::general_purpose::STANDARD
                .encode(PublicKey::from(&self.encryption).as_bytes()),
            signing_public_key: base64::engine::general_purpose::STANDARD
                .encode(self.signing.verifying_key().as_bytes()),
        }
    }
}

pub fn project_key_get(project_id: &str) -> Result<Option<[u8; 32]>> {
    let Some(keys) = project_keys_get(project_id)? else {
        return Ok(None);
    };
    let value = keys
        .keys
        .get(&keys.active_id)
        .context("active project key is missing")?;
    decode_project_key(value).map(Some)
}

pub fn project_key_for_id(project_id: &str, key_id: &str) -> Result<Option<[u8; 32]>> {
    let Some(keys) = project_keys_get(project_id)? else {
        return Ok(None);
    };
    keys.keys
        .get(key_id)
        .map(|value| decode_project_key(value))
        .transpose()
}

pub fn project_key_active(project_id: &str) -> Result<Option<(String, [u8; 32])>> {
    let Some(keys) = project_keys_get(project_id)? else {
        return Ok(None);
    };
    let value = keys
        .keys
        .get(&keys.active_id)
        .context("active project key is missing")?;
    Ok(Some((keys.active_id, decode_project_key(value)?)))
}

fn decode_project_key(value: &str) -> Result<[u8; 32]> {
    let bytes: [u8; 32] = base64::engine::general_purpose::STANDARD
        .decode(value)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid project key length"))?;
    Ok(bytes)
}

pub fn project_key_ensure(project_id: &str) -> Result<[u8; 32]> {
    if let Some(key) = project_key_get(project_id)? {
        return Ok(key);
    }
    let mut key = [0u8; 32];
    crate::util::random_fill(&mut key)?;
    project_key_put(project_id, &key)?;
    Ok(key)
}

pub fn project_key_put(project_id: &str, key: &[u8; 32]) -> Result<()> {
    let key_id = crate::util::sha256_hex(key)[..16].to_string();
    let mut keys = project_keys_get(project_id)?.unwrap_or_default();
    keys.active_id = key_id.clone();
    keys.keys.insert(
        key_id,
        base64::engine::general_purpose::STANDARD.encode(key),
    );
    secret_put(
        &format!("project:{project_id}"),
        &serde_json::to_string(&keys)?,
    )
}

pub fn project_key_rotate(project_id: &str) -> Result<String> {
    let mut key = [0u8; 32];
    crate::util::random_fill(&mut key)?;
    project_key_put(project_id, &key)?;
    Ok(crate::util::sha256_hex(&key)[..16].to_string())
}

fn project_keys_get(project_id: &str) -> Result<Option<ProjectKeys>> {
    let Some(value) = secret_get(&format!("project:{project_id}"))? else {
        return Ok(None);
    };
    if let Ok(keys) = serde_json::from_str(&value) {
        return Ok(Some(keys));
    }
    // v0 compatibility: a bare base64 key.
    let key = decode_project_key(&value)?;
    let key_id = crate::util::sha256_hex(&key)[..16].to_string();
    let mut keys = ProjectKeys {
        active_id: key_id.clone(),
        keys: BTreeMap::new(),
    };
    keys.keys.insert(key_id, value);
    Ok(Some(keys))
}

pub fn project_keys_export(project_id: &str) -> Result<Vec<u8>> {
    let keys = project_keys_get(project_id)?.context("project keys are not initialized")?;
    Ok(serde_json::to_vec(&keys)?)
}

pub fn project_keys_import(project_id: &str, bytes: &[u8]) -> Result<()> {
    let mut keys: ProjectKeys = serde_json::from_slice(bytes)?;
    if keys.keys.is_empty() || !keys.keys.contains_key(&keys.active_id) {
        bail!("invalid imported project keyring");
    }
    for (id, value) in &keys.keys {
        let key = decode_project_key(value)?;
        if crate::util::sha256_hex(&key)[..16] != *id {
            bail!("project key id mismatch");
        }
    }
    if let Some(existing) = project_keys_get(project_id)? {
        for (id, value) in existing.keys {
            keys.keys.entry(id).or_insert(value);
        }
    }
    secret_put(
        &format!("project:{project_id}"),
        &serde_json::to_string(&keys)?,
    )
}

fn secret_get(account: &str) -> Result<Option<String>> {
    if let Some(dir) = test_secret_dir() {
        let path = dir.join(hex::encode(account));
        return if path.exists() {
            Ok(Some(fs::read_to_string(path)?))
        } else {
            Ok(None)
        };
    }
    let entry = keyring::Entry::new(SERVICE, account)?;
    match entry.get_password() {
        Ok(value) => Ok(Some(value)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn secret_put(account: &str, value: &str) -> Result<()> {
    if let Some(dir) = test_secret_dir() {
        fs::create_dir_all(&dir)?;
        return atomic_write(&dir.join(hex::encode(account)), value.as_bytes());
    }
    keyring::Entry::new(SERVICE, account)?
        .set_password(value)
        .map_err(Into::into)
}

fn test_secret_dir() -> Option<PathBuf> {
    std::env::var("ONE_MEMORY_TEST_SECRET_DIR")
        .ok()
        .map(PathBuf::from)
}

pub fn export_recovery_key(project_id: &str, output: &Path) -> Result<()> {
    let keys = project_keys_get(project_id)?.context("project key not found")?;
    let active_key = keys
        .keys
        .get(&keys.active_id)
        .context("active project key is missing")?;
    let recovery = serde_json::json!({
        "schema_version": SCHEMA_VERSION,
        "project_id": project_id,
        "active_key_id": keys.active_id.clone(),
        "project_key": active_key,
        "project_keys": keys,
        "created_at": now(),
        "warning": "Store this file securely. It contains the complete project key history and can decrypt all One Memory objects for this project."
    });
    atomic_write(output, serde_json::to_vec_pretty(&recovery)?.as_slice())
}

fn hostname() -> String {
    std::process::Command::new("scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .filter(|v| v.status.success())
        .map(|v| String::from_utf8_lossy(&v.stdout).trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "macOS device".to_string())
}

pub fn require_sync_root(config: &AppConfig) -> Result<PathBuf> {
    let value = config
        .sync_root
        .as_deref()
        .context("sync root is not configured")?;
    let path = PathBuf::from(value);
    if value.trim().is_empty() {
        bail!("sync root is empty");
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_secret_storage_requires_explicit_override() {
        let _guard = TEST_ENV_LOCK.lock().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let previous_home = std::env::var_os("ONE_MEMORY_HOME");
        let previous_test_dir = std::env::var_os("ONE_MEMORY_TEST_SECRET_DIR");
        unsafe {
            std::env::set_var("ONE_MEMORY_HOME", temp.path());
            std::env::remove_var("ONE_MEMORY_TEST_SECRET_DIR");
        }
        assert!(test_secret_dir().is_none());

        let test_dir = temp.path().join("test-secrets");
        unsafe {
            std::env::set_var("ONE_MEMORY_TEST_SECRET_DIR", &test_dir);
        }
        assert_eq!(test_secret_dir(), Some(test_dir));

        unsafe {
            match previous_home {
                Some(value) => std::env::set_var("ONE_MEMORY_HOME", value),
                None => std::env::remove_var("ONE_MEMORY_HOME"),
            }
            match previous_test_dir {
                Some(value) => std::env::set_var("ONE_MEMORY_TEST_SECRET_DIR", value),
                None => std::env::remove_var("ONE_MEMORY_TEST_SECRET_DIR"),
            }
        }
    }
}
