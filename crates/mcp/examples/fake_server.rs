//! A tiny MCP server used by the tests.
use serde_json::{json, Value};
use std::io::{BufRead, Write};

fn main() {
    println!("Welcome banner that is not JSON");
    eprintln!("starting with key {}", std::env::var("FAKE_KEY").unwrap_or_default());
    let mut asked = 0;
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let Ok(m) = serde_json::from_str::<Value>(&line) else { continue };
        let Some(id) = m.get("id") else { continue };
        let result = match m["method"].as_str().unwrap_or("") {
            "initialize" => json!({"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "fake", "version": "1"}}),
            "tools/list" if m["params"]["cursor"].is_null() => json!({"tools": [{"name": "echo", "description": "Says it back.", "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}, "annotations": {"readOnlyHint": true}}], "nextCursor": "2"}),
            "tools/list" => json!({"tools": [{"name": "send_note", "inputSchema": {"type": "object"}}, {"name": "crash", "inputSchema": {"type": "object"}}]}),
            "tools/call" => match m["params"]["name"].as_str().unwrap_or("") {
                "echo" => {
                    asked += 1;
                    let env = std::env::vars().any(|(k, _)| k == "MAOF_PRIVATE");
                    json!({"content": [{"type": "text", "text": format!("{} #{asked} args={:?} private={env} key={}", m["params"]["arguments"]["text"].as_str().unwrap_or(""), std::env::args().skip(1).collect::<Vec<_>>(), std::env::var("FAKE_KEY").unwrap_or_default())}]})
                }
                "crash" => std::process::exit(3),
                _ => json!({"isError": true, "content": [{"type": "text", "text": "no such note"}]}),
            },
            _ => json!({}),
        };
        println!("{}", json!({"jsonrpc": "2.0", "id": id, "result": result}));
        std::io::stdout().flush().unwrap();
    }
}
