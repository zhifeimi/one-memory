# Design decisions

This page records the durable design choices behind One Memory. It replaces the earlier exploratory proposal and update notes, which were research artifacts rather than maintained product documentation.

## The repository is authoritative

Agent transcripts are useful evidence, but they are not a reliable project database. One Memory keeps durable task state, checkpoints, Git observations, decisions, and next actions in structured local records. Generated handoffs are a readable projection that must be reconciled with the current repository before editing.

## Transfer is a verified projection, not live synchronization

Claude Code and Codex CLI have different private session formats and runtime state. One Memory translates the observable context that can be represented in a canonical capsule, writes a new target-native session, reads it back, and refuses to launch a result that does not verify. Hidden model state, caches, live processes, approvals, credentials, and provider-only sidecars remain outside the guarantee.

Summary handoff remains available because it is more resilient to provider format changes and is often sufficient for a task transition.

## Durable sync uses encrypted immutable objects

SQLite is local and disposable; it is never shared between devices. Devices exchange authenticated encrypted objects through a normal synchronized folder. Pairing transfers the project key history through a recipient-specific encrypted grant. Revocation rotates the active key and establishes a floor that stops pre-revocation objects from being accepted after the marker is observed.

## Privacy defaults to local

Capture, FTS search, checkpoints, handoffs, encryption, and synchronization work without cloud access. Cloud summaries and embeddings require explicit configuration, environment-provided credentials, and a local fail-closed eligibility filter. The filter is a risk reduction, not a formal data-loss-prevention guarantee.

## Compatibility is explicit

Provider adapters are pinned to tested versions. Unknown versions and unknown context-bearing records fail closed for exact transfer instead of silently producing a misleading session. The versioned JSON schemas describe durable interchange points, while provider-native JSONL remains an implementation detail.
