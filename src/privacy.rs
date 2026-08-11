use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedactionResult {
    pub allowed: bool,
    pub sanitized: Option<String>,
    pub reasons: Vec<String>,
}

pub fn redact_prose(input: &str, sensitive_terms: &[String]) -> RedactionResult {
    let mut reasons = Vec::new();
    let trimmed = input.trim();
    if trimmed.is_empty() {
        reasons.push("empty".to_string());
    }
    if trimmed.contains("```") {
        reasons.push("code_fence".to_string());
    }
    let patterns = [
        (
            r"(?i)-----BEGIN [A-Z ]*(PRIVATE KEY|CERTIFICATE)-----",
            "pem_material",
        ),
        (r"\bAKIA[0-9A-Z]{16}\b", "aws_access_key"),
        (
            r"\b(ghp|github_pat|glpat)-?[A-Za-z0-9_]{20,}\b",
            "source_control_token",
        ),
        (r"\bsk-[A-Za-z0-9_-]{16,}\b", "api_key"),
        (
            r"\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\b",
            "jwt",
        ),
        (
            r"(?i)\b(password|passwd|secret|api[_ -]?key|access[_ -]?token)\s*[:=]\s*\S+",
            "assigned_secret",
        ),
        (
            r"(?m)(^|\s)(/Users/|/home/|[A-Za-z]:\\|\.env\b|~\/)",
            "local_path",
        ),
    ];
    for (pattern, reason) in patterns {
        if Regex::new(pattern)
            .expect("valid redaction regex")
            .is_match(trimmed)
        {
            reasons.push(reason.to_string());
        }
    }
    for term in sensitive_terms {
        if !term.is_empty() && trimmed.to_lowercase().contains(&term.to_lowercase()) {
            reasons.push("configured_sensitive_term".to_string());
            break;
        }
    }
    if contains_high_entropy_token(trimmed) {
        reasons.push("high_entropy_token".to_string());
    }
    if looks_like_code(trimmed) {
        reasons.push("code_like_content".to_string());
    }
    reasons.sort();
    reasons.dedup();
    RedactionResult {
        allowed: reasons.is_empty(),
        sanitized: reasons.is_empty().then(|| trimmed.to_string()),
        reasons,
    }
}

fn contains_high_entropy_token(input: &str) -> bool {
    input
        .split(|c: char| c.is_whitespace() || "\"'`()[]{}<>,;".contains(c))
        .filter(|token| {
            token.len() >= 28
                && token
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_-+/=".contains(c))
        })
        .any(|token| entropy(token.as_bytes()) > 4.35)
}

fn entropy(bytes: &[u8]) -> f64 {
    let mut counts = [0usize; 256];
    for byte in bytes {
        counts[*byte as usize] += 1;
    }
    let len = bytes.len() as f64;
    counts
        .iter()
        .filter(|v| **v > 0)
        .map(|count| {
            let p = *count as f64 / len;
            -p * p.log2()
        })
        .sum()
}

fn looks_like_code(input: &str) -> bool {
    let lines: Vec<&str> = input
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.len() < 2 {
        return false;
    }
    let code_lines = lines
        .iter()
        .filter(|line| {
            let line = line.trim();
            line.starts_with("use ")
                || line.starts_with("import ")
                || line.starts_with("fn ")
                || line.starts_with("def ")
                || line.starts_with("class ")
                || line.ends_with(";")
                || line.contains(" => ")
                || line.contains(" := ")
                || line.contains(" == ")
        })
        .count();
    code_lines * 2 >= lines.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_plain_handoff_prose() {
        let result = redact_prose(
            "The login flow is complete. Next, verify token rotation.",
            &[],
        );
        assert!(result.allowed);
    }

    #[test]
    fn blocks_secrets_code_and_paths() {
        for value in [
            "Use sk-test-placeholder-not-a-real-key for the request",
            "password=hunter2",
            "Read /Users/alice/project/.env before continuing",
            "```rust\nfn main() {}\n```",
        ] {
            assert!(
                !redact_prose(value, &[]).allowed,
                "unexpectedly allowed: {value}"
            );
        }
    }
}
