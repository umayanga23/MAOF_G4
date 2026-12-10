//! Model Context Protocol server (JSON-RPC 2.0 over stdio, one message per line).
//! Implements `initialize`, `ping`, `tools/list`, `tools/call`, `resources/list`
//! and `resources/read`. Tool annotations tell MCP clients which tools are
//! read-only or destructive, so the client can ask its user before calling.
//! When the policy requires confirmation, a call must also carry
//! `"confirm": true` in its arguments (set by the client after the user agrees).
use crate::Controller;
use domain::prototype::ToolRisk;
use serde_json::{json, Value};
use std::io::{BufRead, Write};

pub const PROTOCOL_VERSION: &str = "2025-06-18";

fn tool_json(t: &domain::prototype::ToolSpec) -> Value {
    let mut schema: Value = serde_json::from_str(&t.input_schema).unwrap_or(json!({"type": "object"}));
    if t.risk != ToolRisk::Observe {
        schema["properties"]["confirm"] = json!({"type": "boolean", "description": "Set to true after the user approved this action (needed when the desktop policy asks for confirmation)."});
    }
    json!({
        "name": t.name,
        "description": t.description,
        "inputSchema": schema,
        "annotations": {
            "readOnlyHint": t.risk == ToolRisk::Observe,
            "destructiveHint": t.risk == ToolRisk::Destructive,
            "openWorldHint": false,
        },
    })
}

/// Handles one JSON-RPC message; returns the response (None for notifications).
pub fn handle(ctl: &Controller, msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg["method"].as_str().unwrap_or("");
    let id = id?; // notifications (e.g. notifications/initialized) get no reply
    let result: Result<Value, (i64, String)> = match method {
        "initialize" => Ok(json!({
            "protocolVersion": msg["params"]["protocolVersion"].as_str().filter(|v| !v.is_empty()).unwrap_or(PROTOCOL_VERSION),
            "capabilities": {"tools": {"listChanged": false}, "resources": {"listChanged": false}},
            "serverInfo": {"name": "maof-desktop", "version": env!("CARGO_PKG_VERSION")},
            "instructions": "Generic Windows desktop control. Discover before acting: search_applications / list_windows / find_element. Every action reports 'verified'; observe again when it is false or null.",
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": ctl.catalog().iter().map(tool_json).collect::<Vec<_>>()})),
        "tools/call" => {
            let name = msg["params"]["name"].as_str().unwrap_or_default();
            let mut args = msg["params"]["arguments"].clone();
            if args.is_null() {
                args = json!({});
            }
            let confirmed = args["confirm"].as_bool() == Some(true);
            if let Some(o) = args.as_object_mut() {
                o.remove("confirm");
            }
            let reply = ctl.call("mcp", name, &args, confirmed).to_value();
            Ok(json!({
                "content": [{"type": "text", "text": reply.to_string()}],
                "structuredContent": reply,
                "isError": reply["success"] != json!(true),
            }))
        }
        "resources/list" => Ok(json!({"resources": [
            {"uri": "desktop://policy", "name": "Desktop policy", "mimeType": "application/json"},
            {"uri": "desktop://audit", "name": "Recent tool calls (audit log)", "mimeType": "application/x-ndjson"},
        ]})),
        "resources/read" => match msg["params"]["uri"].as_str() {
            Some("desktop://policy") => Ok(json!({"contents": [{"uri": "desktop://policy", "mimeType": "application/json", "text": serde_json::to_string_pretty(&ctl.policy()).unwrap()}]})),
            Some("desktop://audit") => {
                let text = std::fs::read_to_string(ctl.audit_path()).unwrap_or_default();
                let tail: Vec<&str> = text.lines().rev().take(200).collect::<Vec<_>>().into_iter().rev().collect();
                Ok(json!({"contents": [{"uri": "desktop://audit", "mimeType": "application/x-ndjson", "text": tail.join("\n")}]}))
            }
            _ => Err((-32002, "Resource not found".into())),
        },
        _ => Err((-32601, format!("Method not found: {method}"))),
    };
    Some(match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err((code, message)) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}),
    })
}

/// Serves MCP on stdin/stdout until stdin closes. Logs go to stderr only.
pub fn serve(ctl: &Controller) {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(&line) {
            Ok(Value::Array(batch)) => {
                let replies: Vec<Value> = batch.iter().filter_map(|m| handle(ctl, m)).collect();
                (!replies.is_empty()).then(|| Value::Array(replies))
            }
            Ok(msg) => handle(ctl, &msg),
            Err(e) => Some(json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": format!("Parse error: {e}")}})),
        };
        if let Some(r) = response {
            if writeln!(out, "{r}").and_then(|_| out.flush()).is_err() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ctl() -> Controller {
        let dir = std::env::temp_dir().join(format!("maof-mcp-test-{}", std::process::id()));
        Controller::open(&dir).unwrap()
    }
    #[test]
    fn protocol_basics() {
        let c = ctl();
        let init = handle(&c, &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}})).unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "maof-desktop");
        assert!(handle(&c, &json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_none());
        let list = handle(&c, &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        if cfg!(windows) {
            let kill = tools.iter().find(|t| t["name"] == "kill_process").unwrap();
            assert_eq!(kill["annotations"]["destructiveHint"], true);
            assert!(kill["inputSchema"]["properties"]["confirm"].is_object());
            // Destructive call without confirmation is refused before anything runs.
            let r = handle(&c, &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"kill_process","arguments":{"process":"999999"}}})).unwrap();
            assert_eq!(r["result"]["isError"], true);
            assert_eq!(r["result"]["structuredContent"]["error"]["code"], "ConfirmationRequired");
        }
        let bad = handle(&c, &json!({"jsonrpc":"2.0","id":4,"method":"nope"})).unwrap();
        assert_eq!(bad["error"]["code"], -32601);
        let unknown = handle(&c, &json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"no_such_tool"}})).unwrap();
        assert_eq!(unknown["result"]["structuredContent"]["error"]["code"], "UnknownTool");
    }
}
