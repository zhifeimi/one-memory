# Security policy

One Memory handles local agent transcripts, task history, encrypted project objects, and provider configuration. Please do not disclose a suspected vulnerability in a public issue or pull request.

## Supported versions

The latest `0.2.x` release is the supported line. Older versions may contain known issues and should be upgraded before investigation.

## Reporting a vulnerability

Use GitHub's private vulnerability reporting or Security Advisory flow for this repository. Include a concise description, affected version or commit, reproduction steps that do not contain real secrets, impact, and any suggested mitigation. If private reporting is not enabled yet, contact the repository maintainers through a private channel listed on the GitHub profile and ask for a secure reporting route; do not paste exploit details into a public issue.

Please allow maintainers reasonable time to investigate and prepare a fix before public disclosure. We will acknowledge reports, keep the reporter informed when practical, and credit reporters who want attribution.

## Data handling

When sharing diagnostics, redact transcript content, paths, device identifiers, project identifiers, API-key environment names if sensitive, pair files, recovery files, and any Keychain or provider database data. `one-memory doctor` output is intended to be operationally useful but should still be reviewed before sharing.
