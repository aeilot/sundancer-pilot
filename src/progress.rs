//! Optional, lossy display of a decision in progress. This stream never
//! supplies a result. Only the normal parser and caller can accept a turn.
mod summary;
use crate::{Kind, Turn};
use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};
use serde_json::Value;
use std::{
    fmt,
    future::Future,
    time::{Duration, Instant},
};
pub(crate) use summary::observing_summaries;
pub use summary::{Reasoning, observe_with_summaries};
use tokio::sync::watch;

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Progress {
    pub agent: String,
    pub preview: String,
    pub receiving: bool,
}

tokio::task_local! {
    static UI: watch::Sender<Progress>;
}

/// Scope previews to this future. No listener in other requests, subprocesses,
/// MCP clients or independently spawned tasks. Slow renderers only see the latest.
pub async fn observe<F: Future>(output: watch::Sender<Progress>, f: F) -> F::Output {
    UI.scope(output, f).await
}

pub(crate) struct Stream {
    agent: String,
    kind: Kind,
    field: Option<&'static str>,
    block: Option<(u64, bool)>,
    partial: String,
    last: Option<Instant>,
    tx: watch::Sender<Progress>,
}

impl Stream {
    pub(crate) fn current(agent: &str, kind: Kind, turn: &Turn) -> Option<Self> {
        let tx = UI.try_with(Clone::clone).ok()?;
        let field = ["answer", "summary"]
            .into_iter()
            .find(|key| turn.schema["properties"][key]["type"] == "string");
        Some(Self::new(agent, kind, field, tx))
    }

    fn new(
        agent: &str,
        kind: Kind,
        field: Option<&'static str>,
        tx: watch::Sender<Progress>,
    ) -> Self {
        summary::reset();
        tx.send_replace(Progress {
            agent: agent.into(),
            ..Progress::default()
        });
        Self {
            agent: agent.into(),
            kind,
            field,
            block: None,
            partial: String::new(),
            last: None,
            tx,
        }
    }

    pub(crate) fn partial_messages(&self) -> bool {
        matches!(self.kind, Kind::Claude) && self.field.is_some()
    }

    pub(crate) fn line(&mut self, line: &[u8]) {
        let Ok(msg) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        if !self.tx.borrow().receiving {
            self.tx.send_modify(|p| p.receiving = true);
        }
        summary::observe_event(self.kind, &msg);
        let Some(field) = self.field else { return };
        match (self.kind, msg["type"].as_str()) {
            (Kind::Codex, Some("item.updated" | "item.completed"))
                if msg["item"]["type"] == "agent_message" =>
            {
                if let Some(text) = msg["item"]["text"].as_str() {
                    self.show(field, text);
                }
            }
            (Kind::Gemini, Some("message")) if msg["role"] == "assistant" => {
                if let Some(text) = msg["content"].as_str()
                    && self.partial.len() + text.len() <= 65536
                {
                    self.partial.push_str(text);
                    self.show(field, &self.partial);
                }
            }
            (Kind::OpenCode, Some("text")) => {
                if let Some(text) = msg["part"]["text"].as_str() {
                    self.show(field, text);
                }
            }
            (Kind::Claude, Some("stream_event")) => {
                let e = &msg["event"];
                if e["type"] == "message_start" {
                    self.block = None;
                    return;
                }
                let Some(index) = e["index"].as_u64() else {
                    return;
                };
                match e["type"].as_str() {
                    Some("content_block_start") => {
                        let b = &e["content_block"];
                        self.block = match b["type"].as_str() {
                            Some("text") => Some((index, false)),
                            Some("tool_use") if b["name"] == "StructuredOutput" => {
                                Some((index, true))
                            }
                            _ => None,
                        };
                        self.partial.clear();
                        self.last = None;
                    }
                    Some("content_block_delta") => {
                        let d = &e["delta"];
                        let chunk = match (self.block, d["type"].as_str()) {
                            (Some((i, false)), Some("text_delta")) if i == index => {
                                d["text"].as_str()
                            }
                            (Some((i, true)), Some("input_json_delta")) if i == index => {
                                d["partial_json"].as_str()
                            }
                            _ => None,
                        };
                        if let Some(s) = chunk {
                            if self.partial.len() + s.len() > 65536 {
                                self.block = None;
                                return;
                            }
                            self.partial.push_str(s);
                            // Don't repeatedly parse a growing response for every token.
                            if self
                                .last
                                .is_none_or(|at| at.elapsed() >= Duration::from_millis(45))
                            {
                                self.show(field, &self.partial);
                                self.last = Some(Instant::now());
                            }
                        }
                    }
                    Some("content_block_stop") if self.block.is_some_and(|(i, _)| i == index) => {
                        self.show(field, &self.partial);
                        self.block = None;
                    }
                    _ => {}
                }
            }
            (Kind::Claude, Some("result")) if msg["is_error"] == false => {
                if let Some(s) = msg["structured_output"][field].as_str() {
                    self.preview(s);
                }
            }
            _ => {}
        }
    }

    fn show(&self, field: &str, text: &str) {
        if text.len() <= 65536
            && let Some(s) = public_text(field, text)
        {
            self.preview(&s);
        }
    }

    fn preview(&self, s: &str) {
        if s.is_empty() || s.len() > 8192 {
            return;
        }
        self.tx.send_if_modified(|p| {
            if p.agent != self.agent || p.preview == s {
                return false;
            }
            p.preview = s.to_owned();
            true
        });
    }
}

// Ask serde for a top-level string only. A truncated record may end inside
// that string, or after it. Incomplete escapes wait for the next event.
// Never search substrings in prompts, nested tool arguments or source code.
fn public_text(field: &str, text: &str) -> Option<String> {
    struct PublicField<'a>(&'a str, &'a mut Option<String>);
    impl<'de> Visitor<'de> for PublicField<'_> {
        type Value = ();
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a structured decision")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
            while let Some(key) = map.next_key::<String>()? {
                if key == self.0 {
                    *self.1 = Some(map.next_value::<String>()?);
                    break;
                }
                map.next_value::<IgnoredAny>()?;
            }
            Ok(())
        }
    }
    let mut result = None;
    let mut end = String::from(text);
    end.push('"');
    let mut de = serde_json::Deserializer::from_str(&end);
    let _ = de.deserialize_map(PublicField(field, &mut result));
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_top_level_json_strings_are_exposed() {
        assert_eq!(
            public_text("answer", r#"{"answer":"It \"works\" \u4e2d"#).as_deref(),
            Some("It \"works\" 中")
        );
        assert_eq!(
            public_text("answer", r#"{"answer":"done","stages":[{"source":"secret"#).as_deref(),
            Some("done")
        );
        for s in [
            r#"{"answer":"hi\u00"#,
            r#"{"answer":["secret"]}"#,
            r#"{"meta":{"answer":"hidden"}}"#,
            r#"{"code":"\"answer\":\"hidden\""}"#,
            "raw output",
        ] {
            assert_eq!(public_text("answer", s), None);
        }
    }

    #[test]
    fn partial_claude_never_displays_thinking_or_arbitrary_tool_arguments() {
        let (tx, rx) = watch::channel(Progress::default());
        let mut stream = Stream::new("claude", Kind::Claude, Some("summary"), tx);
        let mut send = |event: Value| {
            stream.line(
                json!({"type":"stream_event","event":event})
                    .to_string()
                    .as_bytes(),
            )
        };
        for name in ["other", "StructuredOutput"] {
            send(
                json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","name":name}}),
            );
            send(
                json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hidden"}}),
            );
            let piece = if name == "other" {
                r#"{"summary":"hidden"#
            } else {
                r#"{"summary":"visible"#
            };
            send(
                json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":piece}}),
            );
            assert_eq!(
                rx.borrow().preview,
                if name == "other" { "" } else { "visible" }
            );
        }
        send(
            json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"hidden"}}),
        );
        send(json!({"type":"content_block_stop","index":0}));
        assert_eq!(rx.borrow().preview, "visible");
    }

    #[test]
    fn codex_uses_message_items_only() {
        let (tx, rx) = watch::channel(Progress::default());
        let mut stream = Stream::new("codex", Kind::Codex, Some("answer"), tx);
        for kind in ["command_execution", "reasoning", "agent_message"] {
            stream.line(
                json!({"type":"item.updated","item":{"type":kind,"text":"{\"answer\":\"Hello"}})
                    .to_string()
                    .as_bytes(),
            );
            assert_eq!(
                rx.borrow().preview,
                if kind == "agent_message" { "Hello" } else { "" }
            );
        }
    }
}
