# Development guide

## Repository layout

```text
src/       Rust library modules and the `one-memory` CLI
tests/     deterministic CLI workflows and opt-in provider smoke test
schemas/   versioned JSON interchange contracts
docs/      architecture, security, and development notes
.github/   CI, dependency updates, and issue/PR templates
```

The SQLite database is a disposable projection. Do not add generated databases, provider sessions, Keychain exports, recovery material, or real transcripts to the repository.

## Toolchain and checks

The expected toolchain is declared in `rust-toolchain.toml`. The same commands run in GitHub Actions:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
cargo doc --no-deps --all-features
```

The `native_smoke` test is ignored by default because it requires installed Claude Code and Codex CLI versions, can spend provider quota, and writes native sessions. It is a release verification step, not a normal CI test.

## Test isolation

Integration tests set `ONE_MEMORY_HOME` to a temporary directory and `ONE_MEMORY_TEST_SECRET_DIR` to a separate temporary test-only key store. `ONE_MEMORY_HOME` is a supported production data-location override and must never imply plaintext secret storage.

Use synthetic JSONL fixtures. If a parser needs a new provider record, add the smallest representative record and document the pinned provider version in the test name or fixture comments.

## Compatibility changes

Provider adapters are version-gated because Claude Code and Codex CLI use private formats. A compatibility change should include:

1. a parser or writer fixture,
2. a round-trip or fidelity assertion,
3. a clear failure mode for unsupported records or versions, and
4. updates to the compatibility table, architecture notes, and changelog.

Changes to durable payloads, sync envelopes, pair messages, or transfer manifests require a schema review. Keep old readers and migration behavior in mind before incrementing a schema version.

## Security-sensitive work

Read the [security model](security.md) and root [security policy](../SECURITY.md) first. Keep credentials out of configuration and tests. Do not weaken fail-closed parsing, cloud filtering, atomic writes, source-session preservation, or encrypted-object authentication without a written design and regression coverage.
