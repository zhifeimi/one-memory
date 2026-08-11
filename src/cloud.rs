use crate::config::{AppConfig, CloudConfig};
use crate::db::Database;
use crate::model::SearchHit;
use crate::privacy::{RedactionResult, redact_prose};
use crate::util::sha256_hex;
use anyhow::{Context, Result, bail};
use reqwest::blocking::Client;
use serde_json::{Value, json};
use std::time::Duration;

pub fn preview(
    db: &Database,
    app: &AppConfig,
    project_id: Option<&str>,
    chunks: &[String],
) -> Result<Vec<RedactionResult>> {
    let mut results = Vec::new();
    for chunk in chunks {
        let result = redact_prose(chunk, &app.sensitive_terms);
        db.audit_redaction(
            project_id,
            &sha256_hex(chunk.as_bytes()),
            if result.allowed { "allowed" } else { "blocked" },
            &result.reasons,
            chunk.len(),
        )?;
        results.push(result);
    }
    Ok(results)
}

pub fn summarize(
    db: &Database,
    app: &AppConfig,
    project_id: Option<&str>,
    prose: &[String],
) -> Result<Option<String>> {
    let Some(config) = app.cloud.as_ref().filter(|config| config.enabled) else {
        return Ok(None);
    };
    let allowed = filter_and_audit(db, app, project_id, prose)?;
    if allowed.is_empty() {
        return Ok(None);
    }
    let prompt = format!(
        "Create a concise coding-agent handoff. Use only the supplied prose. Separate completed work, decisions, investigations, blockers, and next actions. Do not invent tests, files, or commands.\n\n{}",
        allowed.join("\n\n")
    );
    let result = match config.provider.as_str() {
        "openai" | "openai-compatible" => summarize_openai(config, &prompt).map(Some),
        "anthropic" => summarize_anthropic(config, &prompt).map(Some),
        other => bail!("unsupported cloud provider: {other}"),
    }?;
    db.meta_increment("cloud:bytes-sent", prompt.len() as u64)?;
    Ok(result)
}

pub fn embed(
    db: &Database,
    app: &AppConfig,
    project_id: Option<&str>,
    prose: &str,
) -> Result<Option<Vec<f32>>> {
    let Some(config) = app.cloud.as_ref().filter(|config| config.enabled) else {
        return Ok(None);
    };
    let Some(model) = config.embedding_model.as_deref() else {
        return Ok(None);
    };
    if config.provider == "anthropic" {
        return Ok(None);
    }
    let mut allowed = filter_and_audit(db, app, project_id, &[prose.to_string()])?;
    let Some(prose) = allowed.pop() else {
        return Ok(None);
    };
    let key = api_key(config)?;
    let response: Value = client()
        .post(format!(
            "{}/v1/embeddings",
            config.base_url.trim_end_matches('/')
        ))
        .bearer_auth(key)
        .json(&json!({"model": model, "input": prose}))
        .send()?
        .error_for_status()?
        .json()?;
    let values = response
        .pointer("/data/0/embedding")
        .and_then(Value::as_array)
        .context("embedding response missing data[0].embedding")?;
    db.meta_increment("cloud:bytes-sent", prose.len() as u64)?;
    Ok(Some(
        values
            .iter()
            .map(|v| v.as_f64().unwrap_or_default() as f32)
            .collect(),
    ))
}

#[allow(clippy::too_many_arguments)]
pub fn hybrid_search(
    db: &Database,
    app: &AppConfig,
    query: &str,
    project_id: Option<&str>,
    task_id: Option<&str>,
    provider: Option<&str>,
    from: Option<&str>,
    to: Option<&str>,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let lexical = db
        .search(
            query,
            project_id,
            task_id,
            provider,
            from,
            to,
            limit.saturating_mul(2),
        )
        .unwrap_or_default();
    let semantic = match (
        app.cloud
            .as_ref()
            .and_then(|v| v.embedding_model.as_deref()),
        embed(db, app, project_id, query).ok().flatten(),
    ) {
        (Some(model), Some(vector)) => db
            .semantic_search(
                &vector,
                model,
                project_id,
                task_id,
                provider,
                from,
                to,
                limit.saturating_mul(2),
            )
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    let mut ranked = std::collections::HashMap::<String, (SearchHit, f64)>::new();
    for (rank, hit) in lexical.into_iter().enumerate() {
        ranked.insert(hit.event_id.clone(), (hit, 1.0 / (60.0 + rank as f64)));
    }
    for (rank, hit) in semantic.into_iter().enumerate() {
        ranked
            .entry(hit.event_id.clone())
            .and_modify(|entry| entry.1 += 1.0 / (60.0 + rank as f64))
            .or_insert((hit, 1.0 / (60.0 + rank as f64)));
    }
    let mut values = ranked.into_values().collect::<Vec<_>>();
    values.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    values.truncate(limit);
    Ok(values
        .into_iter()
        .map(|(mut hit, score)| {
            hit.score = score;
            hit
        })
        .collect())
}

fn filter_and_audit(
    db: &Database,
    app: &AppConfig,
    project_id: Option<&str>,
    chunks: &[String],
) -> Result<Vec<String>> {
    let mut allowed = Vec::new();
    for chunk in chunks {
        let result = redact_prose(chunk, &app.sensitive_terms);
        db.audit_redaction(
            project_id,
            &sha256_hex(chunk.as_bytes()),
            if result.allowed { "allowed" } else { "blocked" },
            &result.reasons,
            chunk.len(),
        )?;
        if let Some(value) = result.sanitized {
            allowed.push(value);
        }
    }
    Ok(allowed)
}

fn summarize_openai(config: &CloudConfig, prompt: &str) -> Result<String> {
    let response: Value = client()
        .post(format!(
            "{}/v1/chat/completions",
            config.base_url.trim_end_matches('/')
        ))
        .bearer_auth(api_key(config)?)
        .json(&openai_summary_body(config, prompt))
        .send()?
        .error_for_status()?
        .json()?;
    response
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .context("OpenAI-compatible response missing choices[0].message.content")
}

fn openai_summary_body(config: &CloudConfig, prompt: &str) -> Value {
    json!({"model": config.summary_model, "messages": [{"role":"user","content":prompt}]})
}

fn summarize_anthropic(config: &CloudConfig, prompt: &str) -> Result<String> {
    let response: Value = client().post(format!("{}/v1/messages", config.base_url.trim_end_matches('/')))
        .header("x-api-key", api_key(config)?)
        .header("anthropic-version", "2023-06-01")
        .json(&json!({"model": config.summary_model, "max_tokens": 1200, "messages": [{"role":"user","content":prompt}]}))
        .send()?.error_for_status()?.json()?;
    response
        .pointer("/content/0/text")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .context("Anthropic response missing content[0].text")
}

fn api_key(config: &CloudConfig) -> Result<String> {
    std::env::var(&config.api_key_env).with_context(|| format!("{} is not set", config.api_key_env))
}

fn client() -> Client {
    Client::builder()
        .timeout(Duration::from_secs(45))
        .build()
        .expect("valid HTTP client")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CloudConfig;
    use crate::db::Database;

    #[test]
    fn cloud_payload_never_contains_blocked_chunks() -> Result<()> {
        let _guard = crate::config::TEST_ENV_LOCK.lock().unwrap();
        let temp = tempfile::tempdir()?;
        let db = Database::open(&temp.path().join("index.sqlite"))?;
        let app = AppConfig {
            schema_version: 1,
            cloud: Some(CloudConfig {
                enabled: true,
                provider: "openai-compatible".into(),
                base_url: "https://example.invalid".into(),
                summary_model: "test".into(),
                embedding_model: None,
                api_key_env: "ONE_MEMORY_CLOUD_TEST_KEY".into(),
                policy: "prose-only-fail-closed".into(),
            }),
            ..Default::default()
        };
        let allowed = filter_and_audit(
            &db,
            &app,
            Some("project"),
            &[
                "Rotation is complete.".into(),
                "Use sk-test-placeholder-not-a-real-key".into(),
            ],
        )?;
        let request =
            openai_summary_body(app.cloud.as_ref().unwrap(), &allowed.join("\n")).to_string();
        assert!(request.contains("Rotation is complete"));
        assert!(!request.contains("sk-test-placeholder-not-a-real-key"));
        assert_eq!(db.redaction_counts()?, (1, 1));
        Ok(())
    }
}
