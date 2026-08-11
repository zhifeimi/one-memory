# One Memory

`one-memory` is a local-first continuity tool for Claude Code and Codex CLI. It captures durable transcript events, creates task handoffs, transfers observable session context between providers, and synchronizes encrypted immutable objects between devices, it currently only support  macOS.

> Status: experimental. One Memory writes to private provider formats and currently supports the pinned versions documented below. Treat it as a continuity aid, not as a backup system or a guarantee of hidden model state.

## What it does

- Captures Claude Code and Codex CLI transcripts into a local SQLite/FTS5 index.
- Maintains explicit tasks, checkpoints, handoffs, Git observations, and test observations.
- Performs verified cross-provider transfers without overwriting the source session or provider databases.
- Synchronizes signed, encrypted durable objects through a normal folder such as OneDrive, iCloud Drive, or Syncthing.
- Keeps cloud processing opt-in and filters cloud-eligible prose before sending it to a configured provider.
- Exposes a small read-only MCP server for search, event lookup, tasks, and current handoffs.

The project itself remains the source of truth. Captured history and generated handoffs provide context, while repository files and observed command results take precedence over summaries.

## Compatibility and boundaries

The `0.2.x` exact-transfer adapter is pinned to:

| Provider | Supported version |
| --- | --- |
| Claude Code | `2.1.220` |
| Codex CLI | `0.147.0-alpha.6.5` |

Exact mode creates a new native target session, reads it back, and only launches it after every portable context-bearing event verifies at 100% fidelity. It does not copy hidden reasoning, model/KV caches, provider system prompts that are not in the transcript, credentials, live processes, approvals, or runtime handles. Native formats are private and may change; unsupported versions fail closed.

The current release is intended for macOS. Hooks, Keychain storage, LaunchAgents, and the pinned provider smoke test are not supported or tested on other operating systems.

## Install

The repository includes a pinned Rust toolchain. With Rust installed:

```bash
cargo install --path .
one-memory --version
```

To build without installing:

```bash
cargo build --release
./target/release/one-memory --help
```

## Initialize a project

Run this from the project you want to share between agents:

```bash
cd /path/to/project
one-memory init --dry-run
one-memory init
```

Initialization creates a stable project identity in `.one-memory/project.toml`, adds shared guidance to `AGENTS.md`, imports it from `CLAUDE.md`, and adds generated handoff files to `.gitignore`. Existing files are preserved; files changed by initialization receive timestamped backups.

Install capture hooks only after the binary is in its permanent location:

```bash
one-memory install-hooks --dry-run
one-memory install-hooks
one-memory daemon install
one-memory doctor
```

The installer preserves an existing Codex `notify` command behind a dispatcher, adds independent Claude `Stop` and `SessionEnd` handlers, and installs the read-only MCP server. Hooks enqueue small jobs; transcript parsing happens in the daemon.

## Daily workflow

```bash
one-memory task start "Implement refresh-token rotation" \
  --success "rotation tests pass" \
  --constraint "do not change the database schema"

one-memory checkpoint --note "Persistence is complete; atomic invalidation remains"
one-memory switch codex
```

Switching back is symmetrical:

```bash
one-memory checkpoint
one-memory switch claude
```

Useful inspection options:

```bash
one-memory switch codex --from-session SESSION_ID
one-memory switch claude --dry-run --json
one-memory transfer show TRANSFER_ID --json
one-memory switch codex --mode summary
```

Summary mode creates a fresh target session that reads `.one-memory/HANDOFF.md`. Use it when exact transfer is not available or when a compact, task-oriented handoff is preferable.

Search is local and available without cloud configuration:

```bash
one-memory search "refresh token race" --provider claude --from 2026-08-01
```

## Encrypted multi-device sync

Never point two devices at the same SQLite database. Configure a normal synchronized folder; One Memory places signed, encrypted, immutable objects below it:

```bash
one-memory sync configure "/path/to/synced-folder"
one-memory sync push
one-memory sync pull
```

Pair a second device through a trusted channel:

```bash
# Device B
one-memory pair export /secure/transfer/device-b.request.json

# Device A, inside the initialized project
one-memory pair authorize /secure/transfer/device-b.request.json \
  /secure/transfer/device-b.grant.json

# Device B
one-memory pair import /secure/transfer/device-b.grant.json
one-memory sync pull
```

Pair and recovery files contain sensitive key material. Transfer them securely and delete them after use. Revoking a device rotates the active project key; remaining devices must be re-paired before they can read objects written with the new key:

```bash
one-memory revoke-device DEVICE_ID
one-memory export-recovery-key /secure/offline/project-recovery.json
```

## Optional cloud processing

Cloud processing is disabled by default. FTS search, capture, checkpoints, handoffs, encryption, and synchronization do not require a provider API.

OpenAI-compatible summary and embedding configuration:

```bash
one-memory cloud configure openai-compatible \
  --base-url https://api.openai.com \
  --summary-model YOUR_SUMMARY_MODEL \
  --embedding-model YOUR_EMBEDDING_MODEL \
  --api-key-env OPENAI_API_KEY
```

Anthropic summarization configuration:

```bash
one-memory cloud configure anthropic \
  --base-url https://api.anthropic.com \
  --summary-model YOUR_CLAUDE_MODEL \
  --api-key-env ANTHROPIC_API_KEY
```

API keys are read from the named environment variable and are never written to One Memory configuration. Before enabling processing, inspect the exact chunks that pass the local policy:

```bash
one-memory cloud preview
```

The filter excludes code-like content, paths, tool input/output, environment values, known credential formats, high-entropy tokens, and configured sensitive terms. It reduces accidental disclosure but cannot prove that natural-language prose contains no confidential information.

## Local data and recovery

Application state is stored in macOS application-support directories, or under the `ONE_MEMORY_HOME` override for isolated automation. The override changes the data/config/cache location only; production credentials remain in macOS Keychain.

- `index.sqlite` is a disposable local projection and is not synchronized.
- `objects/` contains authenticated encrypted durable objects.
- `spool/` contains short-lived capture jobs.
- `config.toml` contains non-secret configuration such as sync and cloud settings.
- macOS Keychain stores device private keys and project keyrings.

Rebuild the local index from authenticated objects after a damaged or deleted database:

```bash
one-memory rebuild-index
one-memory doctor
```

## Development

The standard local gate is offline and does not call either model provider:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
```

The native smoke test is ignored by default because it spends provider quota and writes real provider sessions. Run it only on a release Mac with the pinned provider versions and explicit opt-in:

```bash
ONE_MEMORY_RUN_LIVE_SMOKE=1 \
  cargo test --test native_smoke -- --ignored --nocapture
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for the contributor workflow, [docs/development.md](docs/development.md) for repository conventions, [docs/architecture.md](docs/architecture.md) for the data flow, [docs/security.md](docs/security.md) for the security model, and [schemas/](schemas/) for versioned interchange formats.

## License

One Memory is released under the [MIT License](LICENSE).
