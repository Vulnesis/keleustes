//! What a harness prints in its JSON mode, read into transcript entries,
//! questions, usage and the end of the turn. A line or type this does not
//! know is skipped: the harnesses add new ones often.

use crate::profile::Kind;
use kls_core::belai::ModelUsage;
use kls_core::harness::{clean_block, clean_line};
use serde_json::{Value, json};

/// Longest text kept of one entry.
const MAX_TEXT: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The harness's own id for the session.
    Native(String),
    Model(String),
    Entry {
        role: &'static str,
        text: String,
        tool: String,
    },
    /// It waits for a yes or no.
    Ask {
        id: String,
        tool: String,
        title: String,
        input: Value,
    },
    /// It no longer waits for that answer.
    AskGone(String),
    /// What this turn used, to add to the session's.
    Used(ModelUsage),
    /// What the whole native session has used so far.
    Total(ModelUsage),
    /// The turn is over; the text says why it failed.
    Done(Result<(), String>),
}

pub fn entry(role: &'static str, text: &str, tool: &str) -> Event {
    Event::Entry {
        role,
        text: clean_block(text, MAX_TEXT),
        tool: clean_line(tool, 64),
    }
}

pub fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

pub fn n(v: &Value) -> i64 {
    v.as_i64().unwrap_or(0)
}

/// What a tool was asked to do, its main argument first.
pub fn call(input: &Value) -> String {
    let main = ["command", "file_path", "path", "pattern", "url", "query"];
    match main.iter().find_map(|k| input[k].as_str()) {
        Some(m) if input.as_object().is_some_and(|o| o.len() == 1) => m.to_string(),
        Some(m) => format!("{m}\n{input}"),
        None => input.to_string(),
    }
}

/// What a question is about: all of it, unless the tool's name says the rest
/// (the call itself is in the transcript).
fn asked(tool: &str, input: &Value) -> String {
    let main = match tool {
        "Bash" => &input["command"],
        "Write" | "Edit" | "Read" => &input["file_path"],
        "WebFetch" => &input["url"],
        _ => &Value::Null,
    };
    main.as_str().map_or_else(|| input.to_string(), Into::into)
}

/// The text of a content that is a string or a list of parts.
pub fn text(content: &Value) -> String {
    match content {
        Value::String(t) => t.clone(),
        Value::Array(parts) => {
            let parts = parts.iter().filter_map(|p| p["text"].as_str());
            parts.collect::<Vec<_>>().join("\n")
        }
        _ => String::new(),
    }
}

pub fn read(kind: Kind, line: &str) -> Vec<Event> {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    match kind {
        Kind::Claude => claude(&v),
        Kind::Codex => codex(&v),
        Kind::Pi => pi(&v),
    }
}

pub fn claude(v: &Value) -> Vec<Event> {
    match v["type"].as_str().unwrap_or_default() {
        "system" if v["subtype"] == "init" => vec![
            Event::Native(s(&v["session_id"])),
            Event::Model(s(&v["model"])),
        ],
        "assistant" => {
            let parts = v["message"]["content"].as_array().into_iter().flatten();
            parts
                .filter_map(|p| match p["type"].as_str()? {
                    "text" => Some(entry("assistant", p["text"].as_str()?, "")),
                    "tool_use" => Some(entry("tool", &call(&p["input"]), p["name"].as_str()?)),
                    _ => None,
                })
                .collect()
        }
        "user" => {
            let parts = v["message"]["content"].as_array().into_iter().flatten();
            parts
                .filter(|p| p["type"] == "tool_result")
                .map(|p| entry("tool_result", &text(&p["content"]), ""))
                .collect()
        }
        "control_request" if v["request"]["subtype"] == "can_use_tool" => {
            let r = &v["request"];
            let tool = clean_line(r["tool_name"].as_str().unwrap_or_default(), 64);
            let what = asked(&tool, &r["input"]);
            vec![Event::Ask {
                id: s(&v["request_id"]),
                title: format!("Claude Code asks to use {tool}: {}", clean_line(&what, 300)),
                tool,
                input: r["input"].clone(),
            }]
        }
        "control_cancel_request" => vec![Event::AskGone(s(&v["request_id"]))],
        "result" => {
            let models = v["modelUsage"].as_object().into_iter().flatten();
            let mut out: Vec<Event> = models
                .map(|(model, u)| {
                    Event::Used(ModelUsage {
                        provider: "anthropic".into(),
                        model: model.clone(),
                        input_tokens: n(&u["inputTokens"]),
                        output_tokens: n(&u["outputTokens"]),
                        cache_read_tokens: n(&u["cacheReadInputTokens"]),
                        cache_write_tokens: n(&u["cacheCreationInputTokens"]),
                        cost_usd: u["costUSD"].as_f64().unwrap_or(0.0),
                    })
                })
                .collect();
            out.push(Event::Done(if v["is_error"] == true {
                let why = [&v["result"], &v["errors"][0], &v["subtype"]];
                let why = why.iter().find_map(|w| w.as_str()).unwrap_or("failed");
                Err(clean_line(why, 1000))
            } else {
                Ok(())
            }));
            out
        }
        _ => Vec::new(),
    }
}

fn codex(v: &Value) -> Vec<Event> {
    let item = &v["item"];
    match v["type"].as_str().unwrap_or_default() {
        "thread.started" => vec![Event::Native(s(&v["thread_id"]))],
        "item.started" if item["type"] == "command_execution" => {
            vec![entry("tool", &s(&item["command"]), "shell")]
        }
        "item.completed" => match item["type"].as_str().unwrap_or_default() {
            "agent_message" => vec![entry("assistant", &s(&item["text"]), "")],
            "command_execution" => {
                vec![entry(
                    "tool_result",
                    &s(&item["aggregated_output"]),
                    "shell",
                )]
            }
            // Warnings about its settings come as error items; a turn that
            // fails says so with turn.failed.
            "error" => vec![entry("system", &s(&item["message"]), "")],
            "reasoning" | "" => Vec::new(),
            other => {
                let mut rest = item.clone();
                if let Some(o) = rest.as_object_mut() {
                    o.remove("id");
                    o.remove("type");
                }
                vec![entry("tool", &rest.to_string(), other)]
            }
        },
        "turn.completed" => {
            let u = &v["usage"];
            let cached = n(&u["cached_input_tokens"]);
            vec![
                Event::Total(ModelUsage {
                    provider: "openai".into(),
                    input_tokens: (n(&u["input_tokens"]) - cached).max(0),
                    output_tokens: n(&u["output_tokens"]),
                    cache_read_tokens: cached,
                    cache_write_tokens: n(&u["cache_write_input_tokens"]),
                    ..Default::default()
                }),
                Event::Done(Ok(())),
            ]
        }
        "turn.failed" => {
            let why = v["error"]["message"].as_str().unwrap_or("the turn failed");
            vec![Event::Done(Err(clean_line(why, 1000)))]
        }
        _ => Vec::new(),
    }
}

pub fn pi(v: &Value) -> Vec<Event> {
    match v["type"].as_str().unwrap_or_default() {
        "session" => vec![Event::Native(s(&v["id"]))],
        "message_end" => {
            let m = &v["message"];
            match m["role"].as_str().unwrap_or_default() {
                "assistant" => {
                    let parts = m["content"].as_array().into_iter().flatten();
                    let mut out: Vec<Event> = parts
                        .filter_map(|p| match p["type"].as_str()? {
                            "text" => Some(entry("assistant", p["text"].as_str()?, "")),
                            "toolCall" => {
                                Some(entry("tool", &call(&p["arguments"]), p["name"].as_str()?))
                            }
                            _ => None,
                        })
                        .collect();
                    let model = s(&m["model"]).trim_start_matches('~').to_string();
                    let u = &m["usage"];
                    out.push(Event::Model(model.clone()));
                    out.push(Event::Used(ModelUsage {
                        provider: s(&m["provider"]),
                        model,
                        input_tokens: n(&u["input"]),
                        output_tokens: n(&u["output"]),
                        cache_read_tokens: n(&u["cacheRead"]),
                        cache_write_tokens: n(&u["cacheWrite"]),
                        cost_usd: u["cost"]["total"].as_f64().unwrap_or(0.0),
                    }));
                    out
                }
                "toolResult" => {
                    let tool = m["toolName"].as_str().unwrap_or_default();
                    vec![entry("tool_result", &text(&m["content"]), tool)]
                }
                _ => Vec::new(),
            }
        }
        // After an error pi may try again: the last of these counts.
        "agent_end" => {
            let last = v["messages"].as_array().and_then(|m| m.last());
            let last = last.unwrap_or(&Value::Null);
            vec![Event::Done(if last["stopReason"] == "error" {
                let why = last["errorMessage"].as_str().unwrap_or("the model failed");
                Err(clean_line(why, 1000))
            } else {
                Ok(())
            })]
        }
        _ => Vec::new(),
    }
}

/// What goes to the harness's stdin for a prompt. Only Claude Code takes
/// more after it, so the others get the end of input at once.
pub fn prompt(kind: Kind, text: &str) -> String {
    match kind {
        Kind::Claude => {
            let content = json!([{"type": "text", "text": text}]);
            let v = json!({"type": "user", "message": {"role": "user", "content": content}});
            format!("{v}\n")
        }
        Kind::Codex | Kind::Pi => text.to_string(),
    }
}

/// The answer to an [`Event::Ask`].
pub fn answer(id: &str, input: &Value, allow: bool) -> String {
    let said = if allow {
        json!({"behavior": "allow", "updatedInput": input})
    } else {
        json!({"behavior": "deny", "message": "The owner said no."})
    };
    let r = json!({"subtype": "success", "request_id": id, "response": said});
    format!("{}\n", json!({"type": "control_response", "response": r}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(kind: Kind, lines: &str) -> Vec<Event> {
        lines.lines().flat_map(|l| read(kind, l)).collect()
    }

    fn said(evs: &[Event]) -> Vec<String> {
        evs.iter()
            .filter_map(|e| match e {
                Event::Entry { role, text, tool } => {
                    let first = text.lines().next().unwrap_or_default();
                    Some(format!("{role}|{tool}|{first:.40}"))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn claude_code_as_recorded() {
        let evs = all(
            Kind::Claude,
            include_str!("../tests/fixtures/claude-2.1.346.jsonl"),
        );
        assert_eq!(
            evs[0],
            Event::Native("24316458-d928-4d63-8cda-7e2c2b04ead8".into())
        );
        assert_eq!(
            said(&evs),
            [
                "tool|Write|/work/proj/note.txt",
                "tool_result||File created successfully at: /work/proj",
                "assistant||done"
            ]
        );
        let ask = evs.iter().find_map(|e| match e {
            Event::Ask { id, input, .. } => Some((id, input)),
            _ => None,
        });
        let (id, input) = ask.unwrap();
        // What was sent when this was recorded, and taken.
        assert_eq!(
            serde_json::from_str::<Value>(&answer(id, input, true)).unwrap(),
            json!({"type": "control_response", "response": {
                "subtype": "success", "request_id": "0a391a8b-2123-4d99-b6b0-598a07e82cf2",
                "response": {"behavior": "allow",
                    "updatedInput": {"file_path": "/work/proj/note.txt", "content": "ok"}}}})
        );
        assert!(matches!(&evs[evs.len() - 2], Event::Used(u)
            if u.model == "claude-haiku-5-5" && u.output_tokens == 106 && u.cost_usd > 0.003));
        assert_eq!(evs.last(), Some(&Event::Done(Ok(()))));
    }

    #[test]
    fn codex_as_recorded() {
        let evs = all(
            Kind::Codex,
            include_str!("../tests/fixtures/codex-0.177.3.jsonl"),
        );
        assert_eq!(
            said(&evs)[2..],
            [
                "tool|shell|/usr/bin/bash -lc 'cat readme.txt'",
                "tool_result|shell|hello",
                "assistant||done"
            ]
        );
        assert!(matches!(&evs[evs.len() - 2], Event::Total(u)
            if u.input_tokens == 19591 - 4864 && u.cache_read_tokens == 4864));
        let last = evs.last();
        assert_eq!(last, Some(&Event::Done(Ok(()))), "a warning is no failure");
    }

    #[test]
    fn pi_as_recorded() {
        let evs = all(Kind::Pi, include_str!("../tests/fixtures/pi-1.8.0.jsonl"));
        assert_eq!(
            said(&evs),
            [
                "tool|read|readme.txt",
                "tool_result|read|hello",
                "assistant||done"
            ]
        );
        let used = evs.iter().filter(|e| matches!(e, Event::Used(_))).count();
        assert_eq!(used, 2);
        assert_eq!(evs.last(), Some(&Event::Done(Ok(()))));
    }

    #[test]
    fn a_failure_says_why_and_the_rest_is_skipped() {
        let failed = |k, l: &str, why: &str| {
            assert_eq!(read(k, l).pop(), Some(Event::Done(Err(why.into()))));
        };
        let l = r#"{"type":"result","is_error":true,"result":"Credit balance is too low"}"#;
        failed(Kind::Claude, l, "Credit balance is too low");
        let l = r#"{"type":"turn.failed","error":{"message":"usage limit"}}"#;
        failed(Kind::Codex, l, "usage limit");
        let l = r#"{"type":"agent_end","messages":[{"stopReason":"error","errorMessage":"429"}]}"#;
        failed(Kind::Pi, l, "429");
        let odd = [
            "",
            "not json",
            "[]",
            r#"{"type":"new"}"#,
            r#"{"type":"assistant"}"#,
        ];
        for l in odd {
            for k in [Kind::Claude, Kind::Codex, Kind::Pi] {
                assert_eq!(read(k, l), [], "{l}");
            }
        }
    }
}
