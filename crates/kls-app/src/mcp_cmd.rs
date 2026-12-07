//! `keleustes mcp`: an MCP server on stdin and stdout (JSON-RPC, one message
//! a line), for harnesses that take tools rather than shell commands. Its one
//! tool is `keleustes checkpoint link` (docs/checkpoints.md).

use anyhow::{Context, Result};
use kls_core::{Core, ask_links};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Protocol versions this server speaks, newest first.
const VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
const LINK: &str = "link_checkpoint";

fn tools() -> Value {
    json!([{
        "name": LINK,
        "description": "Link a question this session is waiting on to the issue or pull request \
                        that carries it, so a member's comment there answers it. The issue or \
                        pull request must be in the session's own repository.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "ask_id": { "type": "string", "description": "The question's id." },
                "url": { "type": "string",
                         "description": "https link of the issue or pull request." },
            },
            "required": ["ask_id", "url"],
            "additionalProperties": false,
        },
    }])
}

async fn link(core: &Core, args: &Value) -> Result<String> {
    let arg = |k: &str| args[k].as_str().with_context(|| format!("{k} is missing"));
    let l = ask_links::link_ask(core, arg("ask_id")?, arg("url")?, "mcp").await?;
    Ok(format!("linked question {} to {}", l.ask_id, l.url))
}

/// The answer to one message; `None` for a notification.
async fn answer(core: &Core, line: &str) -> Option<Value> {
    let error = |id: Value, code: i64, message: &str| {
        Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }))
    };
    let Ok(m) = serde_json::from_str::<Value>(line) else {
        return error(Value::Null, -32700, "not JSON");
    };
    let id = m.get("id")?.clone();
    let p = &m["params"];
    let result = match m["method"].as_str() {
        Some("initialize") => {
            let asked = p["protocolVersion"].as_str().unwrap_or("");
            let v = VERSIONS.iter().find(|v| **v == asked);
            json!({ "protocolVersion": v.unwrap_or(&VERSIONS[0]),
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "keleustes", "version": env!("CARGO_PKG_VERSION") } })
        }
        Some("ping") => json!({}),
        Some("tools/list") => json!({ "tools": tools() }),
        Some("tools/call") if p["name"] == LINK => {
            let (text, failed) = match link(core, &p["arguments"]).await {
                Ok(t) => (t, false),
                Err(e) => (format!("{e:#}"), true),
            };
            json!({ "content": [{ "type": "text", "text": text }], "isError": failed })
        }
        Some("tools/call") => return error(id, -32602, "unknown tool"),
        _ => return error(id, -32601, "unknown method"),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

/// Serves until stdin closes.
pub async fn run(core: &Core) -> Result<i32> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut out = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(a) = answer(core, &line).await {
            out.write_all(format!("{a}\n").as_bytes()).await?;
            out.flush().await?;
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_link_tool_is_offered_and_checked() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(dir.path(), None).await.unwrap();
        let s = kls_store::sessions::Session {
            id: "s1".into(),
            state: "waiting".into(),
            repo: "acme/api".into(),
            pending_question_id: "a1".into(),
            pending_question: "Which schema?".into(),
            ..Default::default()
        };
        core.session_upsert("n1", s).await.unwrap();
        let say = async |m: Value| answer(&core, &m.to_string()).await;
        let call = async |url: &str| {
            let args = json!({ "ask_id": "a1", "url": url });
            let m = json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                            "params": { "name": LINK, "arguments": args } });
            say(m).await.unwrap()["result"].clone()
        };
        let hi = json!({ "id": 1, "method": "initialize",
                         "params": { "protocolVersion": "2025-03-26" } });
        let hi = say(hi).await.unwrap();
        assert_eq!(hi["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(
            say(json!({ "method": "notifications/initialized" })).await,
            None
        );
        let list = say(json!({ "id": 2, "method": "tools/list" })).await;
        assert_eq!(list.unwrap()["result"]["tools"][0]["name"], LINK);

        let no = call("https://github.com/other/repo/issues/1").await;
        assert_eq!(no["isError"], true);
        let url = "https://github.com/acme/api/issues/7";
        assert_eq!(call(url).await["isError"], false);
        let l = core.store().ask_link("s1", "a1").await.unwrap().unwrap();
        assert_eq!((l.url.as_str(), l.source.as_str()), (url, "mcp"));

        let code = |v: Option<Value>| v.unwrap()["error"]["code"].clone();
        assert_eq!(
            code(say(json!({ "id": 4, "method": "nope" })).await),
            -32601
        );
        assert_eq!(code(answer(&core, "{").await), -32700);
    }
}
