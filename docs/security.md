# Security model

This document describes the product's security assumptions and controls. The repository's vulnerability-reporting process is in the root [SECURITY.md](../SECURITY.md).

## Protected assets

- Raw Claude and Codex transcripts.
- Exact-transfer capsules and native target transcripts.
- Task objectives, decisions, and handoffs.
- Device private keys and project content keys.
- Cloud-provider API credentials.

The sync folder and its provider are treated as untrusted. Local macOS user access and the running Claude/Codex processes are trusted.

## Controls

- Durable objects use authenticated encryption and signatures over their envelope metadata and ciphertext. Signatures provide tamper evidence; v1 does not maintain a globally replicated device-signing-key directory.
- Keyed object identifiers hide plaintext hashes and support deduplication.
- Private keys and project keyrings are stored in macOS Keychain.
- Pair grants are recipient-specific and signature-verified.
- Revocation writes a marker under the previous key, rotates the active content key, and records the new key as a local revocation floor. Once a device has observed that marker, it rejects future sync objects encrypted with a pre-revocation key and must be re-paired.
- Sync pulls reject envelopes whose project ID does not match the project directory being imported.
- Remote project metadata cannot select a local daemon scan root; projects must be initialized locally before capture resumes, and uninitialized records are skipped by the daemon.
- SQLite and native provider stores never enter the sync folder.
- Exact-transfer capsules enter the sync folder only as authenticated encrypted objects; native provider files never do.
- Cloud credentials are referenced by environment-variable name only.
- Cloud input is restricted to fail-closed, filtered prose.
- Exact-transfer capsules, tool payloads, reasoning records, and attachments are never eligible for cloud processing.
- MCP tools cannot write memory or configuration.
- Hook installation makes backups and refuses to overwrite conflicting MCP server names.
- `ONE_MEMORY_HOME` changes application data locations only. It never selects plaintext key storage; the explicit `ONE_MEMORY_TEST_SECRET_DIR` override is reserved for tests.
- Exact transfer creates a new target session with atomic create-new semantics, verifies it through the target reader, and removes it if verification fails. It never writes provider SQLite databases or overwrites source sessions.

## Residual risks

- An already authorized device can retain old plaintext or project keys; cryptography cannot recall copied data.
- Remaining devices must be re-paired after revocation/key rotation. Objects that were not imported before a revocation marker and use a pre-revocation key may be skipped deliberately.
- v1 sync signatures do not independently bind a signing key to a device ID. A holder of a currently valid project key can produce authenticated objects; the revocation floor prevents a revoked device that only retains an old key from continuing to write after revocation is observed.
- The local SQLite index and native provider stores are plaintext at rest and rely on the local macOS account and filesystem permissions. One Memory encryption protects durable sync objects, not a compromised local account.
- An untrusted sync folder can replay, delay, corrupt, or flood files. Authentication prevents accepted data tampering, but it cannot guarantee availability.
- Natural-language prose may contain sensitive information that does not resemble a credential. `cloud preview` is a review aid, not a formal data-loss-prevention proof.
- A compromised local account can read native transcripts and invoke agents regardless of One Memory encryption.
- Provider JSONL formats are private and can change. Unknown records are retained but not interpreted or cloud-processed.
- Cross-provider transfer cannot recreate hidden reasoning, model KV/prompt caches, unrecorded system prompts, credentials, open approvals, or live process/subagent handles. The transfer manifest discloses these exclusions.
- Visible source reasoning and complete tool payloads are copied into the target provider's local transcript and will be sent to that provider when the generated session resumes.

## Incident recovery

1. Disable cloud processing with `one-memory cloud disable`.
2. Stop capture with `one-memory daemon stop` and remove hooks with `one-memory uninstall-hooks --dry-run`, then `one-memory uninstall-hooks`.
3. Revoke the affected device and reauthorize remaining devices.
4. Rotate affected external credentials separately; One Memory never manages provider credentials.
5. Rebuild the local index from known-good encrypted objects and review `doctor` failures.
