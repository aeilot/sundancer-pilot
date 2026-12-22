//! A separate, transient channel for public reasoning summaries. Never copy
//! free-form reasoning text, thoughts, raw content blocks or tool input.
use super::{Kind, Progress};
use serde_json::Value;
use std::future::Future;
use tokio::sync::watch;

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub enum Reasoning {
    #[default]
    Idle,
    Thinking,
    Summary(String),
}

tokio::task_local! {
    static SUMMARY: watch::Sender<Reasoning>;
}

/// Observe answer previews and explicitly labelled public summary events.
/// No summary is added to the final outcome or persisted by Pilot.
pub async fn observe_with_summaries<F: Future>(
    output: watch::Sender<Progress>,
    summaries: watch::Sender<Reasoning>,
    f: F,
) -> F::Output {
    SUMMARY.scope(summaries, super::observe(output, f)).await
}

pub(crate) fn observing_summaries() -> bool {
    SUMMARY.try_with(|_| ()).is_ok()
}

pub(super) fn reset() {
    let _ = SUMMARY.try_with(|tx| tx.send_replace(Reasoning::Idle));
}

const MAX_BYTES: usize = 4096;

fn update(tx: &watch::Sender<Reasoning>, text: &str, delta: bool) {
    if text.is_empty() || text.len() > MAX_BYTES {
        return;
    }
    tx.send_if_modified(|value| {
        if delta && let Reasoning::Summary(current) = value {
            if current.len() + text.len() > MAX_BYTES {
                return false;
            }
            current.push_str(text);
        } else {
            *value = Reasoning::Summary(text.into());
        }
        true
    });
}

pub(super) fn observe_event(kind: Kind, msg: &Value) {
    let _ = SUMMARY.try_with(|tx| {
        let thinking = || {
            tx.send_if_modified(|state| {
                if *state != Reasoning::Idle {
                    return false;
                }
                *state = Reasoning::Thinking;
                true
            })
        };
        match kind {
            Kind::Codex => match msg["type"].as_str() {
                Some("response.reasoning_summary_text.delta") => {
                    if let Some(text) = msg["delta"].as_str() {
                        update(tx, text, true);
                    }
                }
                Some("item.started" | "item.updated" | "item.completed")
                    if msg["item"]["type"] == "reasoning" =>
                {
                    thinking();
                    // Only the summary array is public. "text" or "content"
                    // on a reasoning item can contain private model output.
                    if let Some(parts) = msg["item"]["summary"].as_array() {
                        let mut text = String::new();
                        for part in parts {
                            let Some(s) = part.as_str().or_else(|| {
                                (part["type"] == "summary_text")
                                    .then(|| part["text"].as_str())
                                    .flatten()
                            }) else {
                                continue;
                            };
                            if s.is_empty() {
                                continue;
                            }
                            if text.len().saturating_add(s.len()) + usize::from(!text.is_empty())
                                > MAX_BYTES
                            {
                                break;
                            }
                            if !text.is_empty() {
                                text.push('\n');
                            }
                            text.push_str(s);
                        }
                        update(tx, &text, false);
                    }
                }
                None if msg["method"] == "item/reasoning/summaryTextDelta" => {
                    if let Some(text) = msg["params"]["delta"].as_str() {
                        update(tx, text, true);
                    }
                }
                _ => {}
            },
            Kind::Claude if msg["type"] == "stream_event" => {
                let event = &msg["event"];
                if (event["type"] == "content_block_start"
                    && event["content_block"]["type"] == "thinking")
                    || (event["type"] == "content_block_delta"
                        && event["delta"]["type"] == "thinking_delta")
                {
                    thinking();
                }
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn summary_scope_is_bounded_and_excludes_raw_text() {
        let (out, _) = watch::channel(Progress::default());
        let (tx, rx) = watch::channel(Reasoning::Idle);
        observe_with_summaries(out,tx,async {
            assert!(observing_summaries());
            for msg in [
                json!({"method":"item/reasoning/textDelta","params":{"delta":"secret"}}),
                json!({"type":"response.reasoning_text.delta","delta":"secret"}),
                json!({"type":"item.completed","item":{"type":"command_execution","summary":["secret"]}}),
                json!({"type":"item.updated","item":{"type":"reasoning","text":"secret","content":["secret"],"summary":[{"type":"reasoning_text","text":"secret"}]}}),
            ] {observe_event(Kind::Codex,&msg);}
            assert_eq!(*rx.borrow(), Reasoning::Thinking);
            reset();
            observe_event(Kind::Claude, &json!({"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"secret"}}}));
            assert_eq!(*rx.borrow(),Reasoning::Thinking);
            observe_event(Kind::Codex, &json!({"method":"item/reasoning/summaryTextDelta","params":{"delta":"Review "}}));
            observe_event(Kind::Codex, &json!({"type":"response.reasoning_summary_text.delta","delta":"inputs"}));
            observe_event(Kind::Codex, &json!({"type":"response.reasoning_summary_text.delta","delta":"字".repeat(1500)}));
            assert_eq!(*rx.borrow(),Reasoning::Summary("Review inputs".into()));
            observe_event(Kind::Codex, &json!({"type":"item.completed","item":{"type":"reasoning","text":"private","summary":[{"type":"summary_text","text":"Checked"},"One stage"]}}));
            assert_eq!(*rx.borrow(),Reasoning::Summary("Checked\nOne stage".into()));
            reset();
        }).await;
        assert!(!observing_summaries());
        assert_eq!(*rx.borrow(), Reasoning::Idle);
    }
}
