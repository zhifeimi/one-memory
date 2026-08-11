use crate::config::AppConfig;
use crate::db::Database;
use anyhow::Result;
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};

pub fn serve(db: &Database, app: &AppConfig) -> Result<()> {
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if request.get("id").is_none() {
            continue;
        }
        let response = handle(db, app, &request);
        serde_json::to_writer(&mut stdout, &response)?;
        writeln!(&mut stdout)?;
        stdout.flush()?;
    }
    Ok(())
}

fn handle(db: &Database, app: &AppConfig, request: &Value) -> Value {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let result = match request.get("method").and_then(Value::as_str).unwrap_or("") {
        "initialize" => Ok(json!({
            "protocolVersion":"2025-06-18",
            "capabilities":{"tools":{"listChanged":false}},
            "serverInfo":{"name":"one-memory","version":env!("CARGO_PKG_VERSION")}
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools()})),
        "tools/call" => call_tool(
            db,
            app,
            request
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or(""),
            request.pointer("/params/arguments").unwrap_or(&Value::Null),
        ),
        _ => Err(anyhow::anyhow!("method not found")),
    };
    match result {
        Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
        Err(error) => {
            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":error.to_string()}})
        }
    }
}

fn tools() -> Value {
    json!([
        {"name":"memory_search","description":"Search captured Claude Code and Codex prose. Read-only.","inputSchema":{"type":"object","properties":{"query":{"type":"string"},"project_id":{"type":"string"},"task_id":{"type":"string"},"provider":{"enum":["claude","codex"]},"from":{"type":"string"},"to":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":50}},"required":["query"]}},
        {"name":"memory_get","description":"Get one captured event by reference. Read-only.","inputSchema":{"type":"object","properties":{"event_id":{"type":"string"}},"required":["event_id"]}},
        {"name":"task_list","description":"List tasks for a project. Read-only.","inputSchema":{"type":"object","properties":{"project_id":{"type":"string"}},"required":["project_id"]}},
        {"name":"handoff_current","description":"Get the current handoff for a task. Read-only.","inputSchema":{"type":"object","properties":{"task_id":{"type":"string"}},"required":["task_id"]}}
    ])
}

fn call_tool(db: &Database, app: &AppConfig, name: &str, args: &Value) -> Result<Value> {
    let payload = match name {
        "memory_search" => {
            let query = required(args, "query")?;
            let hits = crate::cloud::hybrid_search(
                db,
                app,
                query,
                optional(args, "project_id"),
                optional(args, "task_id"),
                optional(args, "provider"),
                optional(args, "from"),
                optional(args, "to"),
                args.get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(10)
                    .min(50) as usize,
            )?;
            serde_json::to_string_pretty(&hits)?
        }
        "memory_get" => serde_json::to_string_pretty(&db.event(required(args, "event_id")?)?)?,
        "task_list" => serde_json::to_string_pretty(&db.tasks(required(args, "project_id")?)?)?,
        "handoff_current" => {
            serde_json::to_string_pretty(&db.latest_handoff(required(args, "task_id")?)?)?
        }
        _ => anyhow::bail!("unknown tool {name}"),
    };
    Ok(json!({"content":[{"type":"text","text":payload}],"isError":false}))
}

fn required<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("missing {key}"))
}
fn optional<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exposes_only_read_only_tools() {
        let definition = tools();
        let names = definition
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["name"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                "memory_search",
                "memory_get",
                "task_list",
                "handoff_current"
            ]
        );
    }
}
