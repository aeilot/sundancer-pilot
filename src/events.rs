//! Gemini CLI and OpenCode 1.x emit events rather than a schema-checked
//! document. Only the final assistant text can become a decision. A tool
//! request, error, truncated event or ambiguous completion invalidates it.
use super::{Adapter, Kind, Outcome, Status, Usage};
use serde_json::Value;

fn usage(kind: Kind, data: &Value) -> Option<Usage> {
    let (input, output, cached_input, cache_write) = match kind {
        Kind::Gemini => {
            let cached = data.get("cached").map_or(Some(0), Value::as_u64)?;
            (
                data["input_tokens"].as_u64()?.checked_sub(cached)?,
                data["output_tokens"].as_u64()?,
                cached,
                0,
            )
        }
        Kind::OpenCode => (
            data["input"].as_u64()?,
            data["output"].as_u64()?,
            data["cache"]["read"].as_u64()?,
            data["cache"]["write"].as_u64()?,
        ),
        _ => return None,
    };
    let total = input
        .checked_add(output)?
        .checked_add(cached_input)?
        .checked_add(cache_write)?;
    (total <= i64::MAX as u64).then_some(Usage {
        input,
        output,
        cached_input,
        cache_write,
    })
}

pub(super) fn parse(agent: &Adapter, stream: &str, success: bool) -> Outcome {
    let mut out = Outcome::new(&agent.name);
    let mut reply = String::new();
    let mut complete = false;
    let mut failed = !success;
    for line in stream.lines().filter(|s| !s.trim().is_empty()) {
        let Ok(e) = serde_json::from_str::<Value>(line) else {
            failed = true;
            break;
        };
        let kind = agent.kind;
        let key = if kind == Kind::Gemini {
            "session_id"
        } else {
            "sessionID"
        };
        if let Some(id) = e[key].as_str() {
            if out.session.as_ref().is_some_and(|s| s != id)
                || id.len() > 256
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
            {
                failed = true;
                break;
            }
            out.session = Some(id.to_owned());
        }
        if complete {
            failed = true;
            break;
        }
        match (kind, e["type"].as_str()) {
            (Kind::Gemini, Some("init")) | (Kind::OpenCode, Some("step_start" | "reasoning")) => {}
            (Kind::Gemini, Some("message")) if e["role"] == "user" => {}
            (Kind::Gemini, Some("message")) if e["role"] == "assistant" => {
                if let Some(text) = e["content"].as_str() {
                    reply.push_str(text);
                } else {
                    failed = true;
                }
            }
            (Kind::OpenCode, Some("text")) => {
                if let Some(text) = e["part"]["text"].as_str() {
                    reply.push_str(text);
                } else {
                    failed = true;
                }
            }
            (Kind::Gemini, Some("result")) if e["status"] == "success" => {
                complete = true;
                failed |= e["stats"]["tool_calls"].as_u64().is_some_and(|n| n != 0);
                out.usage = usage(kind, &e["stats"]);
            }
            (Kind::OpenCode, Some("step_finish")) if e["part"]["reason"] == "stop" => {
                complete = true;
                out.usage = usage(kind, &e["part"]["tokens"]);
            }
            _ => {
                failed = true;
                if e["error"]["code"] == 429 || e["error"]["data"]["statusCode"] == 429 {
                    out.status = Status::Exhausted;
                }
            }
        }
    }
    if complete && !failed && reply.len() <= 65536 {
        out.output = serde_json::from_str::<Value>(reply.trim())
            .ok()
            .filter(Value::is_object);
        if out.output.is_some() {
            out.status = Status::Completed;
            return out;
        }
    }
    out.message = Some(format!(
        "{} did not return one complete JSON decision. Check CLI version, model and login.",
        agent.name
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_final_assistant_json_can_be_a_decision() {
        for (name, start, text, end) in [
            (
                "gemini",
                json!({"type":"message","role":"user","content":"do not echo"}),
                json!({"type":"message","role":"assistant","content":"{\"answer\":\"ok\"}"}),
                json!({"type":"result","status":"success","stats":{"input_tokens":11,"cached":2,"output_tokens":4,"tool_calls":0}}),
            ),
            (
                "opencode",
                json!({"type":"step_start"}),
                json!({"type":"text","part":{"text":"{\"answer\":\"ok\"}"}}),
                json!({"type":"step_finish","part":{"reason":"stop","tokens":{"input":9,"output":4,"cache":{"read":2,"write":0}}}}),
            ),
        ] {
            let a = Adapter::named(name).unwrap();
            let valid = format!("{start}\n{text}\n{end}\n");
            let ok = parse(&a, &valid, true);
            assert_eq!(ok.output, Some(json!({"answer":"ok"})));
            assert_eq!(ok.usage.unwrap().total(), 15);
            assert!(parse(&a, &valid, false).output.is_none());
            for bad in [
                format!("{text}\n"),
                format!("{valid}{text}"),
                format!("{text}\n{valid}"),
                format!("{{\"type\":\"tool_use\"}}\n{valid}"),
                format!("garbage\n{valid}"),
            ] {
                assert_eq!(parse(&a, &bad, true).status, Status::Failed);
            }
        }
    }
}
