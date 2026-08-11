use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectRecord {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub root: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRecord {
    pub schema_version: u32,
    pub id: String,
    pub project_id: String,
    pub objective: String,
    pub success_criteria: Vec<String>,
    pub constraints: Vec<String>,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRecord {
    pub schema_version: u32,
    pub id: String,
    pub project_id: String,
    pub task_id: Option<String>,
    pub provider: String,
    pub native_session_id: String,
    pub device_id: String,
    pub cwd: Option<String>,
    pub branch: Option<String>,
    pub started_at: Option<String>,
    pub captured_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventRecord {
    pub schema_version: u32,
    pub id: String,
    pub session_id: String,
    pub project_id: String,
    pub task_id: Option<String>,
    pub provider: String,
    pub role: String,
    pub kind: String,
    pub prose: Option<String>,
    pub raw: serde_json::Value,
    pub source_offset: u64,
    pub source_hash: String,
    pub timestamp: Option<String>,
    pub cloud_eligible: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitState {
    pub root: String,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub dirty: bool,
    pub status_lines: Vec<String>,
    pub changed_files: Vec<String>,
    pub state_digest: String,
    pub observed_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TestObservation {
    pub command: String,
    pub result: String,
    pub observed_at: String,
    pub source_event_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffSnapshot {
    pub schema_version: u32,
    pub id: String,
    #[serde(default)]
    pub parent_ids: Vec<String>,
    pub project_id: String,
    pub task_id: String,
    pub device_id: String,
    pub created_at: String,
    pub objective: String,
    pub success_criteria: Vec<String>,
    pub constraints: Vec<String>,
    pub reported_progress: Vec<String>,
    pub decisions: Vec<String>,
    pub investigations: Vec<String>,
    pub blockers: Vec<String>,
    pub next_actions: Vec<String>,
    pub do_not_redo: Vec<String>,
    pub tests: Vec<TestObservation>,
    pub source_session_ids: Vec<String>,
    pub git: GitState,
    pub note: Option<String>,
    pub narrative: Option<String>,
    pub redaction_status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DurableObject {
    pub schema_version: u32,
    pub object_type: String,
    pub project_id: String,
    pub task_id: Option<String>,
    pub object_id: String,
    pub created_at: String,
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncEnvelope {
    pub schema_version: u32,
    pub object_id: String,
    pub project_id: String,
    pub origin_device_id: String,
    pub sequence: u64,
    pub key_id: String,
    pub nonce: String,
    pub ciphertext: String,
    pub signing_public_key: String,
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairRequest {
    pub schema_version: u32,
    pub device_id: String,
    pub device_name: String,
    pub encryption_public_key: String,
    pub signing_public_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairGrant {
    pub schema_version: u32,
    pub project_id: String,
    pub recipient_device_id: String,
    pub authorizer_device_id: String,
    pub authorizer_encryption_public_key: String,
    pub authorizer_signing_public_key: String,
    pub key_id: String,
    pub nonce: String,
    pub wrapped_project_key: String,
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub event_id: String,
    pub session_id: String,
    pub provider: String,
    pub role: String,
    pub timestamp: Option<String>,
    pub text: String,
    pub score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PortableToolCall {
    pub call_id: String,
    pub name: String,
    pub arguments: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PortableEvent {
    pub id: String,
    pub ordinal: u64,
    pub category: String,
    pub role: String,
    pub kind: String,
    pub text: Option<String>,
    pub tool: Option<PortableToolCall>,
    pub timestamp: Option<String>,
    pub raw_hash: String,
    pub context_bearing: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachmentRecord {
    pub ordinal: u64,
    pub media_type: Option<String>,
    pub source: Option<String>,
    pub content_hash: String,
    pub bytes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityManifest {
    pub tool_names: Vec<String>,
    pub permission_mode: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub cwd: Option<String>,
    pub branch: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalSessionV1 {
    pub schema_version: u32,
    pub provider: String,
    pub provider_version: String,
    pub native_session_id: String,
    pub source_path: String,
    pub raw_sha256: String,
    pub events: Vec<PortableEvent>,
    pub effective_event_ids: Vec<String>,
    pub compaction_boundary: Option<u64>,
    pub attachments: Vec<AttachmentRecord>,
    pub capabilities: CapabilityManifest,
    pub raw_records: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventTransferMap {
    pub canonical_event_id: String,
    pub source_ordinal: u64,
    pub target_ordinal: u64,
    pub canonical_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferManifestV1 {
    pub schema_version: u32,
    pub id: String,
    pub project_id: String,
    pub task_id: String,
    pub created_at: String,
    pub status: String,
    pub dry_run: bool,
    pub source_provider: String,
    pub source_version: String,
    pub source_session_id: String,
    pub source_path: String,
    pub source_sha256: String,
    pub target_provider: String,
    pub target_version: String,
    pub target_session_id: String,
    pub target_path: String,
    pub target_sha256: Option<String>,
    pub parent_transfer_id: Option<String>,
    pub portable_events: usize,
    pub context_events: usize,
    pub fidelity_percent: f64,
    pub compaction_boundary: Option<u64>,
    pub unavailable_state: Vec<String>,
    pub capability_warnings: Vec<String>,
    pub resume_command: Vec<String>,
    pub git_state_digest: String,
    pub event_map: Vec<EventTransferMap>,
    pub capsule: CanonicalSessionV1,
}
