use crate::SCHEMA_VERSION;
use crate::config::{self, AppConfig, DeviceIdentity, Paths};
use crate::db::Database;
use crate::model::{
    DurableObject, EventRecord, HandoffSnapshot, PairGrant, PairRequest, ProjectRecord,
    SessionRecord, SyncEnvelope, TaskRecord, TransferManifestV1,
};
use crate::util::{atomic_write, now};
use anyhow::{Context, Result, bail};
use base64::Engine;
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use ed25519_dalek::{Signature, Signer, Verifier, VerifyingKey};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::fs;
use std::path::{Path, PathBuf};
use x25519_dalek::PublicKey;

type HmacSha256 = Hmac<Sha256>;
const REVOCATION_FLOOR_PREFIX: &str = "revocation-floor:";

#[allow(clippy::too_many_arguments)]
pub fn store_payload<T: serde::Serialize>(
    paths: &Paths,
    db: &Database,
    app: &AppConfig,
    device: &DeviceIdentity,
    project_id: &str,
    task_id: Option<&str>,
    object_type: &str,
    value: &T,
) -> Result<String> {
    let (key_id, key) = match config::project_key_active(project_id)? {
        Some(value) => value,
        None => {
            let key = config::project_key_ensure(project_id)?;
            (crate::util::sha256_hex(&key)[..16].to_string(), key)
        }
    };
    if let Some(floor) = db.meta_get(&revocation_floor_key(project_id))?
        && key_id != floor
    {
        bail!("project key is stale; import a current pair grant before writing");
    }
    store_payload_with_key(
        paths,
        db,
        app,
        device,
        project_id,
        task_id,
        object_type,
        value,
        &key_id,
        &key,
    )
}

#[allow(clippy::too_many_arguments)]
fn store_payload_with_key<T: serde::Serialize>(
    paths: &Paths,
    db: &Database,
    app: &AppConfig,
    device: &DeviceIdentity,
    project_id: &str,
    task_id: Option<&str>,
    object_type: &str,
    value: &T,
    key_id: &str,
    key: &[u8; 32],
) -> Result<String> {
    let payload = serde_json::to_value(value)?;
    let mut object = DurableObject {
        schema_version: SCHEMA_VERSION,
        object_type: object_type.to_string(),
        project_id: project_id.to_string(),
        task_id: task_id.map(ToOwned::to_owned),
        object_id: String::new(),
        created_at: now(),
        payload,
    };
    object.object_id = object_id(key, &object)?;
    if db.object_known(&object.object_id)? {
        return Ok(object.object_id);
    }
    let sequence_key = format!("sequence:{}", device.id);
    let sequence = db
        .meta_get(&sequence_key)?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
        + 1;
    let envelope = encrypt_object(&object, key_id, key, device, sequence)?;
    let local = local_object_path(paths, project_id, &object.object_id);
    atomic_write(&local, &serde_json::to_vec(&envelope)?)?;
    db.mark_object(&object.object_id, project_id, object_type, local.to_str())?;
    db.meta_set(&sequence_key, &sequence.to_string())?;
    if let Some(sync_root) = app.sync_root.as_deref() {
        let target = sync_object_path(
            Path::new(sync_root),
            project_id,
            &device.id,
            sequence,
            &object.object_id,
        );
        if let Some(parent) = target.parent()
            && (parent.exists() || fs::create_dir_all(parent).is_ok())
        {
            let _ = atomic_write(&target, &serde_json::to_vec(&envelope)?);
        }
    }
    Ok(object.object_id)
}

fn revocation_floor_key(project_id: &str) -> String {
    format!("{REVOCATION_FLOOR_PREFIX}{project_id}")
}

fn object_id(key: &[u8; 32], object: &DurableObject) -> Result<String> {
    let mut normalized = object.clone();
    normalized.object_id.clear();
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key)?;
    mac.update(&serde_json::to_vec(&normalized)?);
    Ok(hex::encode(mac.finalize().into_bytes()))
}

fn encrypt_object(
    object: &DurableObject,
    key_id: &str,
    key: &[u8; 32],
    device: &DeviceIdentity,
    sequence: u64,
) -> Result<SyncEnvelope> {
    let mut nonce = [0u8; 24];
    crate::util::random_fill(&mut nonce)?;
    let ciphertext = XChaCha20Poly1305::new(Key::from_slice(key))
        .encrypt(
            XNonce::from_slice(&nonce),
            serde_json::to_vec(object)?.as_ref(),
        )
        .map_err(|_| anyhow::anyhow!("object encryption failed"))?;
    let nonce = base64::engine::general_purpose::STANDARD.encode(nonce);
    let ciphertext = base64::engine::general_purpose::STANDARD.encode(ciphertext);
    let signing_public_key =
        base64::engine::general_purpose::STANDARD.encode(device.signing.verifying_key().as_bytes());
    let signature = device.signing.sign(&signature_bytes(
        &object.object_id,
        &object.project_id,
        &device.id,
        sequence,
        key_id,
        &nonce,
        &ciphertext,
    ));
    Ok(SyncEnvelope {
        schema_version: SCHEMA_VERSION,
        object_id: object.object_id.clone(),
        project_id: object.project_id.clone(),
        origin_device_id: device.id.clone(),
        sequence,
        key_id: key_id.to_string(),
        nonce,
        ciphertext,
        signing_public_key,
        signature: base64::engine::general_purpose::STANDARD.encode(signature.to_bytes()),
    })
}

fn decrypt_envelope(envelope: &SyncEnvelope) -> Result<DurableObject> {
    if envelope.schema_version != SCHEMA_VERSION {
        bail!("unsupported envelope schema {}", envelope.schema_version);
    }
    let verifying_bytes: [u8; 32] =
        decode_fixed(&envelope.signing_public_key, "signing public key")?;
    let verifying = VerifyingKey::from_bytes(&verifying_bytes)?;
    let signature = Signature::from_slice(
        &base64::engine::general_purpose::STANDARD.decode(&envelope.signature)?,
    )?;
    verifying.verify(
        &signature_bytes(
            &envelope.object_id,
            &envelope.project_id,
            &envelope.origin_device_id,
            envelope.sequence,
            &envelope.key_id,
            &envelope.nonce,
            &envelope.ciphertext,
        ),
        &signature,
    )?;
    let key =
        config::project_key_for_id(&envelope.project_id, &envelope.key_id)?.with_context(|| {
            format!(
                "missing project key {} for {}",
                envelope.key_id, envelope.project_id
            )
        })?;
    let nonce: [u8; 24] = decode_fixed(&envelope.nonce, "nonce")?;
    let plaintext = XChaCha20Poly1305::new(Key::from_slice(&key))
        .decrypt(
            XNonce::from_slice(&nonce),
            base64::engine::general_purpose::STANDARD
                .decode(&envelope.ciphertext)?
                .as_ref(),
        )
        .map_err(|_| anyhow::anyhow!("object authentication failed"))?;
    let object: DurableObject = serde_json::from_slice(&plaintext)?;
    if object.project_id != envelope.project_id || object.object_id != envelope.object_id {
        bail!("envelope/object identity mismatch");
    }
    if object_id(&key, &object)? != object.object_id {
        bail!("object keyed hash mismatch");
    }
    Ok(object)
}

fn signature_bytes(
    object_id: &str,
    project_id: &str,
    device_id: &str,
    sequence: u64,
    key_id: &str,
    nonce: &str,
    ciphertext: &str,
) -> Vec<u8> {
    serde_json::to_vec(&(
        object_id, project_id, device_id, sequence, key_id, nonce, ciphertext,
    ))
    .expect("signature serialization")
}

fn decode_fixed<const N: usize>(value: &str, label: &str) -> Result<[u8; N]> {
    base64::engine::general_purpose::STANDARD
        .decode(value)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid {label} length"))
}

pub fn push(paths: &Paths, app: &AppConfig, project_id: &str) -> Result<(usize, usize)> {
    let sync_root = config::require_sync_root(app)?;
    let mut copied = 0;
    let mut existing = 0;
    for path in files_recursive(&paths.objects().join(project_id))? {
        if path.extension().and_then(|v| v.to_str()) != Some("omem") {
            continue;
        }
        let envelope: SyncEnvelope = serde_json::from_slice(&fs::read(&path)?)?;
        let target = sync_object_path(
            &sync_root,
            project_id,
            &envelope.origin_device_id,
            envelope.sequence,
            &envelope.object_id,
        );
        if target.exists() {
            existing += 1;
            continue;
        }
        atomic_write(&target, &fs::read(&path)?)?;
        copied += 1;
    }
    Ok((copied, existing))
}

pub fn pull(
    paths: &Paths,
    db: &Database,
    app: &AppConfig,
    project_id: &str,
) -> Result<(usize, usize, usize)> {
    let sync_root = config::require_sync_root(app)?;
    let source = sync_root.join("one-memory/v1/objects").join(project_id);
    let mut imported = 0;
    let mut skipped = 0;
    let mut failed = 0;
    for path in files_recursive(&source)? {
        if path.extension().and_then(|v| v.to_str()) != Some("omem") {
            continue;
        }
        let result = (|| -> Result<()> {
            let envelope: SyncEnvelope = serde_json::from_slice(&fs::read(&path)?)?;
            if envelope.project_id != project_id {
                bail!("sync object belongs to another project");
            }
            if db.object_known(&envelope.object_id)? {
                skipped += 1;
                return Ok(());
            }
            if let Some(floor) = db.meta_get(&revocation_floor_key(project_id))?
                && envelope.key_id != floor
            {
                bail!("sync object uses a key from before device revocation");
            }
            if db.device_revoked(&envelope.project_id, &envelope.origin_device_id)? {
                bail!("object originated from revoked device");
            }
            let object = decrypt_envelope(&envelope)?;
            if object.object_type == "device-revoked"
                && object
                    .payload
                    .get("previous_key_id")
                    .and_then(|value| value.as_str())
                    != Some(envelope.key_id.as_str())
            {
                bail!("revocation object key history is inconsistent");
            }
            apply_object(db, &object)?;
            let local = local_object_path(paths, project_id, &object.object_id);
            if !local.exists() {
                atomic_write(&local, &fs::read(&path)?)?;
            }
            db.mark_object(
                &object.object_id,
                &object.project_id,
                &object.object_type,
                local.to_str(),
            )?;
            imported += 1;
            Ok(())
        })();
        if result.is_err() {
            failed += 1;
        }
    }
    Ok((imported, skipped, failed))
}

pub fn apply_object(db: &Database, object: &DurableObject) -> Result<()> {
    match object.object_type.as_str() {
        "project" => {
            let mut project = serde_json::from_value::<ProjectRecord>(object.payload.clone())?;
            if project.id != object.project_id {
                bail!("project object identity mismatch");
            }
            if let Some(local) = db.project(&project.id)? {
                project.root = local.root;
            } else {
                // Never trust a remote project object to select a local path for
                // daemon scanning. A project must be initialized locally before
                // its root becomes active on this device.
                project.root.clear();
            }
            db.upsert_project(&project)?;
        }
        "task" => {
            let task = serde_json::from_value::<TaskRecord>(object.payload.clone())?;
            if task.project_id != object.project_id {
                bail!("task object project mismatch");
            }
            db.upsert_task(&task)?;
        }
        "session" => {
            let session = serde_json::from_value::<SessionRecord>(object.payload.clone())?;
            if session.project_id != object.project_id {
                bail!("session object project mismatch");
            }
            db.upsert_session(&session)?;
        }
        "event" => {
            let event = serde_json::from_value::<EventRecord>(object.payload.clone())?;
            if event.project_id != object.project_id {
                bail!("event object project mismatch");
            }
            db.insert_event(&event)?;
        }
        "handoff" => {
            let handoff = serde_json::from_value::<HandoffSnapshot>(object.payload.clone())?;
            if handoff.project_id != object.project_id {
                bail!("handoff object project mismatch");
            }
            db.insert_handoff(&handoff)?;
        }
        "transfer" => {
            let transfer = serde_json::from_value::<TransferManifestV1>(object.payload.clone())?;
            if transfer.project_id != object.project_id {
                bail!("transfer object project mismatch");
            }
            db.insert_transfer(&transfer)?;
        }
        "device-revoked" => {
            let device = object
                .payload
                .get("device_id")
                .and_then(|v| v.as_str())
                .context("revocation missing device_id")?;
            db.revoke_device(&object.project_id, device, &object.created_at)?;
            let active_key_id = object
                .payload
                .get("active_key_id")
                .and_then(|v| v.as_str())
                .context("revocation missing active_key_id")?;
            db.meta_set(&revocation_floor_key(&object.project_id), active_key_id)?;
        }
        "tombstone" | "device-authorized" => {}
        other => bail!("unknown durable object type {other}"),
    }
    Ok(())
}

pub fn export_pair_request(device: &DeviceIdentity, output: &Path) -> Result<()> {
    atomic_write(
        output,
        serde_json::to_vec_pretty(&device.pair_request())?.as_slice(),
    )
}

pub fn authorize_pair(
    device: &DeviceIdentity,
    project_id: &str,
    request_path: &Path,
    output: &Path,
) -> Result<()> {
    let request: PairRequest = serde_json::from_slice(&fs::read(request_path)?)?;
    let recipient: [u8; 32] = decode_fixed(&request.encryption_public_key, "recipient public key")?;
    let (key_id, _) =
        config::project_key_active(project_id)?.context("project key is not initialized")?;
    let project_keys = config::project_keys_export(project_id)?;
    let wrapping_key =
        pair_wrapping_key(&device.encryption, &PublicKey::from(recipient), project_id)?;
    let mut nonce = [0u8; 24];
    crate::util::random_fill(&mut nonce)?;
    let wrapped = XChaCha20Poly1305::new(Key::from_slice(&wrapping_key))
        .encrypt(XNonce::from_slice(&nonce), project_keys.as_ref())
        .map_err(|_| anyhow::anyhow!("project key wrapping failed"))?;
    let nonce = base64::engine::general_purpose::STANDARD.encode(nonce);
    let wrapped_project_key = base64::engine::general_purpose::STANDARD.encode(wrapped);
    let authorizer_encryption_public_key = base64::engine::general_purpose::STANDARD
        .encode(PublicKey::from(&device.encryption).as_bytes());
    let authorizer_signing_public_key =
        base64::engine::general_purpose::STANDARD.encode(device.signing.verifying_key().as_bytes());
    let bytes = serde_json::to_vec(&(
        project_id,
        &request.device_id,
        &device.id,
        &authorizer_encryption_public_key,
        &authorizer_signing_public_key,
        &key_id,
        &nonce,
        &wrapped_project_key,
    ))?;
    let grant = PairGrant {
        schema_version: SCHEMA_VERSION,
        project_id: project_id.to_string(),
        recipient_device_id: request.device_id,
        authorizer_device_id: device.id.clone(),
        authorizer_encryption_public_key,
        authorizer_signing_public_key,
        key_id,
        nonce,
        wrapped_project_key,
        signature: base64::engine::general_purpose::STANDARD
            .encode(device.signing.sign(&bytes).to_bytes()),
    };
    atomic_write(output, serde_json::to_vec_pretty(&grant)?.as_slice())
}

pub fn import_pair_grant(device: &DeviceIdentity, grant_path: &Path) -> Result<String> {
    let grant: PairGrant = serde_json::from_slice(&fs::read(grant_path)?)?;
    if grant.recipient_device_id != device.id {
        bail!("pair grant is for a different device");
    }
    let verify_bytes: [u8; 32] = decode_fixed(
        &grant.authorizer_signing_public_key,
        "authorizer signing key",
    )?;
    let bytes = serde_json::to_vec(&(
        &grant.project_id,
        &grant.recipient_device_id,
        &grant.authorizer_device_id,
        &grant.authorizer_encryption_public_key,
        &grant.authorizer_signing_public_key,
        &grant.key_id,
        &grant.nonce,
        &grant.wrapped_project_key,
    ))?;
    VerifyingKey::from_bytes(&verify_bytes)?.verify(
        &bytes,
        &Signature::from_slice(
            &base64::engine::general_purpose::STANDARD.decode(&grant.signature)?,
        )?,
    )?;
    let authorizer: [u8; 32] = decode_fixed(
        &grant.authorizer_encryption_public_key,
        "authorizer encryption key",
    )?;
    let wrapping_key = pair_wrapping_key(
        &device.encryption,
        &PublicKey::from(authorizer),
        &grant.project_id,
    )?;
    let nonce: [u8; 24] = decode_fixed(&grant.nonce, "pair nonce")?;
    let project_keys = XChaCha20Poly1305::new(Key::from_slice(&wrapping_key))
        .decrypt(
            XNonce::from_slice(&nonce),
            base64::engine::general_purpose::STANDARD
                .decode(&grant.wrapped_project_key)?
                .as_ref(),
        )
        .map_err(|_| anyhow::anyhow!("pair grant authentication failed"))?;
    config::project_keys_import(&grant.project_id, &project_keys)?;
    if config::project_key_active(&grant.project_id)?
        .map(|v| v.0)
        .as_deref()
        != Some(&grant.key_id)
    {
        bail!("unwrapped project key id mismatch");
    }
    Ok(grant.project_id)
}

fn pair_wrapping_key(
    secret: &x25519_dalek::StaticSecret,
    public: &PublicKey,
    project_id: &str,
) -> Result<[u8; 32]> {
    let shared = secret.diffie_hellman(public);
    let hkdf = Hkdf::<Sha256>::new(Some(project_id.as_bytes()), shared.as_bytes());
    let mut output = [0u8; 32];
    hkdf.expand(b"one-memory-pair-v1", &mut output)
        .map_err(|_| anyhow::anyhow!("HKDF expansion failed"))?;
    Ok(output)
}

pub fn revoke_device(
    paths: &Paths,
    db: &Database,
    app: &AppConfig,
    device: &DeviceIdentity,
    project_id: &str,
    revoked: &str,
) -> Result<String> {
    let (previous_key_id, previous_key) =
        config::project_key_active(project_id)?.context("project key is not initialized")?;
    let active_key_id = config::project_key_rotate(project_id)?;
    let payload = serde_json::json!({
        "device_id": revoked,
        "revoked_at": now(),
        "previous_key_id": previous_key_id,
        "active_key_id": active_key_id,
    });
    let id = store_payload_with_key(
        paths,
        db,
        app,
        device,
        project_id,
        None,
        "device-revoked",
        &payload,
        &previous_key_id,
        &previous_key,
    )?;
    db.revoke_device(project_id, revoked, &now())?;
    db.meta_set(&revocation_floor_key(project_id), &active_key_id)?;
    Ok(id)
}

pub fn rotate_key(project_id: &str) -> Result<String> {
    config::project_key_rotate(project_id)
}

fn local_object_path(paths: &Paths, project_id: &str, object_id: &str) -> PathBuf {
    paths
        .objects()
        .join(project_id)
        .join(format!("{object_id}.omem"))
}

fn sync_object_path(
    root: &Path,
    project_id: &str,
    device_id: &str,
    sequence: u64,
    object_id: &str,
) -> PathBuf {
    root.join("one-memory/v1/objects")
        .join(project_id)
        .join(device_id)
        .join(format!("{sequence:020}-{object_id}.omem"))
}

fn files_recursive(root: &Path) -> Result<Vec<PathBuf>> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut pending = vec![root.to_path_buf()];
    let mut files = Vec::new();
    while let Some(path) = pending.pop() {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if !path
                .file_name()
                .and_then(|v| v.to_str())
                .is_some_and(|v| v.starts_with('.'))
            {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

pub fn rebuild_from_local(paths: &Paths, db: &Database) -> Result<(usize, usize)> {
    let mut imported = 0;
    let mut failed = 0;
    for path in files_recursive(&paths.objects())? {
        if path.extension().and_then(|v| v.to_str()) != Some("omem") {
            continue;
        }
        let result = (|| -> Result<()> {
            let envelope: SyncEnvelope = serde_json::from_slice(&fs::read(&path)?)?;
            let object = decrypt_envelope(&envelope)?;
            apply_object(db, &object)?;
            db.mark_object(
                &object.object_id,
                &object.project_id,
                &object.object_type,
                path.to_str(),
            )?;
            imported += 1;
            Ok(())
        })();
        if result.is_err() {
            failed += 1;
        }
    }
    Ok((imported, failed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Paths;
    use crate::db::Database;
    use tempfile::TempDir;

    #[test]
    fn encrypted_object_round_trip_and_tamper_detection() -> Result<()> {
        let _guard = crate::config::TEST_ENV_LOCK.lock().unwrap();
        let temp = TempDir::new()?;
        unsafe {
            std::env::set_var("ONE_MEMORY_HOME", temp.path().join("home"));
            std::env::set_var(
                "ONE_MEMORY_TEST_SECRET_DIR",
                temp.path().join("test-secrets"),
            );
        }
        let paths = Paths::discover()?;
        paths.ensure()?;
        let db = Database::open(&paths.database())?;
        let device = config::ensure_device(&paths)?;
        let app = AppConfig {
            schema_version: SCHEMA_VERSION,
            ..Default::default()
        };
        let task = TaskRecord {
            schema_version: 1,
            id: "t1".into(),
            project_id: "p1".into(),
            objective: "test".into(),
            success_criteria: vec![],
            constraints: vec![],
            status: "active".into(),
            created_at: now(),
            updated_at: now(),
        };
        let id = store_payload(&paths, &db, &app, &device, "p1", Some("t1"), "task", &task)?;
        let envelope: SyncEnvelope =
            serde_json::from_slice(&fs::read(local_object_path(&paths, "p1", &id))?)?;
        assert_eq!(decrypt_envelope(&envelope)?.object_id, id);
        let mut tampered = envelope;
        tampered.ciphertext.push('A');
        assert!(decrypt_envelope(&tampered).is_err());
        unsafe {
            std::env::remove_var("ONE_MEMORY_HOME");
            std::env::remove_var("ONE_MEMORY_TEST_SECRET_DIR");
        }
        Ok(())
    }
}
