# Changelog

## Unreleased

- Keep the documented `ONE_MEMORY_HOME` override separate from test-only secret storage so production Keychain behavior is not silently replaced by plaintext files.
- Reject cross-project sync envelopes and enforce a post-revocation key floor for future imports.
- Consolidate public documentation and add contributor, security, conduct, issue-template, and dependency-update workflows.

## 0.2.0 — 2026-08-12

- Make verified, observable-exact Claude Code ↔ Codex CLI transfer the default `switch` mode.
- Add canonical transfer capsules, native provider writers, atomic read-back verification, capability reconciliation, compaction preservation, attachment transport, and immutable transfer lineage.
- Add `--from-session`, `--mode`, `--dry-run`, and `--json` switch options plus `transfer show` inspection.
- Add database schema v2 transfer tables and encrypted `transfer` sync objects while retaining v1 payload schemas.
- Pin exact adapters to Claude Code 2.1.220 and Codex CLI 0.147.0-alpha.6.5; unsupported versions fail closed and retain explicit summary mode.
- Extend `doctor` with adapter compatibility and latest-transfer fidelity.
