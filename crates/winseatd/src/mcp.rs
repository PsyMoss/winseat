//! MCP door over stdio: JSON-RPC 2.0, one message per line (newline-delimited, UTF-8).
//! Implements `initialize`, `ping`, `tools/list`, `tools/call`; notifications are accepted and
//! ignored. stdout carries only protocol messages; logs go to stderr.

use std::io::{BufRead, Write};

use anyhow::Result;
use serde_json::{Value, json};

use crate::registry::Core;
use crate::tools;

const SUPPORTED_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

fn ok(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn err(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message.into() } })
}

/// Handle one incoming line. Returns the response to write, or None (notifications, responses,
/// blank lines).
pub fn handle_line(core: &Core, line: &str) -> Option<Value> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let msg: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => return Some(err(Value::Null, PARSE_ERROR, format!("parse error: {e}"))),
    };
    let Some(obj) = msg.as_object() else {
        return Some(err(Value::Null, INVALID_REQUEST, "expected a JSON-RPC object (batches are not supported)"));
    };
    let id = obj.get("id").cloned();
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        // A response to something we never sent, or garbage.
        if obj.contains_key("result") || obj.contains_key("error") {
            return None;
        }
        return Some(err(id.unwrap_or(Value::Null), INVALID_REQUEST, "missing method"));
    };
    let params = obj.get("params").cloned().unwrap_or(Value::Null);
    let Some(id) = id else {
        // Notification (notifications/initialized, notifications/cancelled, ...): no reply.
        return None;
    };
    Some(match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
            let version = if SUPPORTED_VERSIONS.contains(&asked) { asked } else { SUPPORTED_VERSIONS[0] };
            ok(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": "winseatd", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": "Winseat drives one app window with its own virtual mouse, keyboard and focus, without touching the user's real cursor. Typical flow: list_windows -> attach (Windows; on Linux: launch, which starts the app in its own invisible seat) -> screenshot -> click/key -> screenshot. Coordinates: space=px (client pixels) or space=grid (0..1000).",
                }),
            )
        }
        "ping" => ok(id, json!({})),
        "tools/list" => ok(id, json!({ "tools": tools::specs() })),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(err(id, INVALID_PARAMS, "tools/call needs params.name"));
            };
            if !tools::is_tool(name) {
                return Some(err(id, INVALID_PARAMS, format!("unknown tool: {name}")));
            }
            let args = params.get("arguments").cloned().unwrap_or(Value::Null);
            ok(id, call_result(core, name, &args))
        }
        other => err(id, METHOD_NOT_FOUND, format!("method not found: {other}")),
    })
}

/// MCP `CallToolResult`: image content for screenshots, JSON text otherwise; tool failures are
/// reported with `isError: true` and the text `{"ok":false,"code":"...","error":"..."}` (same
/// object as the HTTP door) so both the model and a program can read it.
fn call_result(core: &Core, name: &str, args: &Value) -> Value {
    match core.call(name, args) {
        Ok(out) => {
            let text = Value::Object(out.data).to_string();
            let mut content = Vec::new();
            if let Some(img) = out.image {
                content.push(json!({ "type": "image", "data": img.base64, "mimeType": img.mime }));
            }
            content.push(json!({ "type": "text", "text": text }));
            json!({ "content": content, "isError": false })
        }
        Err(e) => json!({
            "content": [{ "type": "text", "text": crate::error::error_json(&e).to_string() }],
            "isError": true,
        }),
    }
}

/// Serve MCP on stdin/stdout until stdin closes.
pub fn run(core: &Core) -> Result<()> {
    eprintln!("winseatd: MCP on stdio");
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if let Some(resp) = handle_line(core, &line) {
            // serde_json never emits raw newlines inside a message.
            writeln!(stdout, "{resp}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(core: &Core, msg: Value) -> Option<Value> {
        handle_line(core, &msg.to_string())
    }

    #[test]
    fn initialize_and_list() {
        let c = Core::new(None);
        let r = call(&c, json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"0"}}})).unwrap();
        assert_eq!(r["id"], 1);
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(r["result"]["serverInfo"]["name"], "winseatd");

        assert!(call(&c, json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_none());

        let r = call(&c, json!({"jsonrpc":"2.0","id":"a","method":"tools/list"})).unwrap();
        assert_eq!(r["id"], "a");
        let tools = r["result"]["tools"].as_array().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "screenshot"));
        assert!(tools.iter().all(|t| t["inputSchema"]["type"] == "object"));
    }

    #[test]
    fn errors() {
        let c = Core::new(None);
        let r = call(&c, json!({"jsonrpc":"2.0","id":2,"method":"resources/list"})).unwrap();
        assert_eq!(r["error"]["code"], METHOD_NOT_FOUND);
        let r = handle_line(&c, "{not json").unwrap();
        assert_eq!(r["error"]["code"], PARSE_ERROR);
        assert!(r["id"].is_null());
        let r = handle_line(&c, "[]").unwrap();
        assert_eq!(r["error"]["code"], INVALID_REQUEST);
        let r = call(&c, json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"rm_rf"}})).unwrap();
        assert_eq!(r["error"]["code"], INVALID_PARAMS);
        assert!(handle_line(&c, "   ").is_none());
    }

    #[test]
    fn tool_failure_is_result_with_is_error() {
        let c = Core::new(None);
        let r = call(&c, json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"scroll","arguments":{"app_id":"app-1","amount":1}}})).unwrap();
        assert_eq!(r["result"]["isError"], true);
        let text = r["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("unknown app_id"));
        let v: Value = serde_json::from_str(text).unwrap();
        assert_eq!(v["ok"], false);
        assert_eq!(v["code"], "not_found");

        let r = call(&c, json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"list_devices","arguments":{}}})).unwrap();
        assert_eq!(r["result"]["isError"], false);
        let text = r["result"]["content"][0]["text"].as_str().unwrap();
        let v: Value = serde_json::from_str(text).unwrap();
        assert_eq!(v["devices"][0]["device_id"], "vmouse-1");
    }
}
