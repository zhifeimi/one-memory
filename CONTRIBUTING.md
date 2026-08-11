# Contributing to One Memory

Thanks for helping improve One Memory. The project is intentionally conservative around provider-native formats, transcript privacy, and encrypted sync. Small, focused changes are easiest to review.

## Before you start

Please read the [security model](docs/security.md). Do not include real Claude Code or Codex transcripts, API keys, recovery material, pair grants, or private project content in issues, pull requests, fixtures, or screenshots. Use synthetic fixtures and replace paths with placeholders.

For a security vulnerability, follow [SECURITY.md](SECURITY.md) instead of opening a public issue.

## Local workflow

The repository pins its Rust toolchain in `rust-toolchain.toml`. Run the normal checks before opening a pull request:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
```

The native provider smoke test is deliberately ignored. It spends provider quota and writes sessions to the configured Claude Code and Codex homes. Only run it on an isolated release Mac with explicit opt-in:

```bash
ONE_MEMORY_RUN_LIVE_SMOKE=1 \
  cargo test --test native_smoke -- --ignored --nocapture
```

## Making changes

- Keep the local-first behavior and cloud-disabled default intact.
- Treat provider JSONL formats as versioned private adapters. Unsupported versions should fail closed.
- Preserve existing provider sessions and databases; add a regression test when changing transfer or hook behavior.
- Update `README.md` or `docs/` when behavior, compatibility, storage, or security boundaries change.
- Update the relevant JSON schema and changelog when a durable or interchange format changes.
- Keep tests deterministic and use `ONE_MEMORY_TEST_SECRET_DIR` for test-only key storage. Never use a production Keychain account as test state.

## Pull requests

Pull requests should explain the user-visible behavior, list validation performed, and call out migration or compatibility implications. The template includes a short checklist for tests, documentation, privacy, and security review.

## License

By contributing, you agree that your contribution is provided under the [MIT License](LICENSE).
