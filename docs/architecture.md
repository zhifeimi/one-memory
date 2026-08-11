# Architecture

## Source-of-truth order

1. Current repository files, Git state, and observed command results.
2. Structured handoff facts with event references.
3. Captured transcript events.
4. Generated summaries.

Lower layers never override conflicting higher-layer evidence.

## Data flow

```text
Claude Stop/SessionEnd ─┐
                       ├─> fast spool ─> daemon ─> normalized events ─> SQLite/FTS
Codex notify dispatcher ┘                         │
                                                  └─> signed encrypted objects
                                                            │
                                                      sync folder
                                                            │
                                                   other trusted devices

checkpoint ─> Git observation + task/events ─> HANDOFF.json/HANDOFF.md
switch     ─> capture drain + checkpoint ─> canonical capsule ─> new native target session
                                                │                         │
                                                └─ encrypted object       └─ read-back verification + resume
```

SQLite is a disposable projection. Durable objects are schema-versioned JSON payloads encrypted with XChaCha20-Poly1305 and signed with Ed25519. Object IDs are HMAC-SHA-256 values keyed by the project key, so the sync-folder filenames do not expose plaintext hashes. The sync importer also requires the envelope's project ID to match the project path being pulled. Imported project metadata never activates a remote filesystem root: a device must initialize the project locally before the daemon will scan that root.

Each device has an X25519 encryption key and Ed25519 signing key. A project has a versioned content-key ring. Pairing derives a wrapping key through X25519 and HKDF, then encrypts the complete project key history to the recipient.

## Concurrency

Every handoff stores all parent snapshot IDs. A head is a snapshot not referenced as a parent. One head can be switched normally; multiple heads represent real concurrent work and stop automatic switching. `task merge` creates a snapshot referencing every current head.

Sync objects are immutable and uniquely named by device sequence plus object ID. Duplicate, out-of-order, and delayed files are safe. Temporary files are ignored until atomically renamed. A device revocation writes a marker under the previous key, rotates the project key, and records the new key as a revocation floor. Once that marker is observed, objects written with an older key are not imported; remaining devices must be re-paired before they can write again.

## Provider adapters

Claude and Codex JSONL are normalized into the same `SessionRecord` and `EventRecord` types. Only textual user/assistant blocks populate searchable prose. Tool calls, tool results, metadata, reasoning payloads, and unknown future records remain in the encrypted raw event but are ineligible for cloud processing.

Exact transfer uses a separate `CanonicalSessionV1` projection. It preserves the full raw source transcript, ordered portable events, visible reasoning, completed tool pairs, attachments, capabilities, and the latest compaction boundary. Records are classified as context-bearing, audit-only, opaque-provider, or unavailable-runtime. Unknown context-bearing records stop conversion.

The adapter reads and hashes a stable, quiescent source; writes a new provider-native JSONL file atomically; parses that file again; and compares canonical hashes and the effective post-compaction projection. A target is published only at 100% portable-context fidelity. Failed writes are removed. Existing provider files and provider SQLite indexes are not modified.

Transfer records form an immutable lineage. A later transfer recognizes the generated target session as the child of its source transfer, while multiple unconsumed children are divergent heads that require explicit `--from-session` selection.

Capture uses provider/session/path/byte-offset hashes for idempotency. A partially appended JSONL line is retried from its original offset. Startup scans recover sessions missed through crashes or disabled hooks.

## Retrieval

FTS5 is the availability baseline. An optional OpenAI-compatible embedding adapter stores vectors in the disposable local index. Hybrid results use reciprocal-rank fusion so the system continues to work if semantic processing fails or is disabled.

The MCP interface is read-only by design. Memory writes occur only through capture, explicit task commands, checkpoints, and authenticated sync imports. MCP and local search can still expose raw event records to the local agent process; they are not an access-control boundary against the trusted local account.
