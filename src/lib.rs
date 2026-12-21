//! Pilot: drives the official Claude Code and Codex CLIs for one decision at
//! a time, and reports sessions, token usage and quota observations.
//!
//! Login credentials stay with each CLI. Pilot never probes quota with blank
//! prompts; observations come only from turns that were needed anyway.
pub mod quota;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

/// One decision request.
#[derive(Clone, Debug)]
pub struct Turn {
    pub prompt: String,
    /// JSON Schema the final answer must satisfy.
    pub schema: Value,
    /// Session to continue, from an earlier outcome of the same adapter.
    pub resume: Option<String>,
    pub cwd: PathBuf,
    pub timeout: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Completed,
    /// The provider refused for quota. Another agent may take over.
    Exhausted,
    Failed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cached_input: u64,
    pub cache_write: u64,
}

impl Usage {
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cached_input + self.cache_write
    }
}

/// State of one quota window as last reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Window {
    Allowed,
    Warning,
    Exhausted,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    pub pool: String,
    pub window: String,
    pub state: Window,
    /// Only when the provider reported it. Never inferred from a warning.
    pub used_pct: Option<f64>,
    pub resets_ms: Option<i64>,
    pub source: String,
    pub observed_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Outcome {
    pub agent: String,
    pub session: Option<String>,
    pub status: Status,
    pub output: Option<Value>,
    pub message: Option<String>,
    pub usage: Option<Usage>,
    /// Identifies this turn's usage record, for deduplication on replay.
    pub record: Option<String>,
    pub limits: Vec<Observation>,
}

impl Outcome {
    fn new(agent: &str) -> Self {
        Self {
            agent: agent.into(),
            session: None,
            status: Status::Failed,
            output: None,
            message: None,
            usage: None,
            record: None,
            limits: Vec::new(),
        }
    }
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn quota_text(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    t.contains("usage limit") || t.contains("rate limit") || t.contains("quota")
}

/// Which CLI and which shared quota pool an agent uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Claude,
    Codex,
}

#[derive(Clone, Debug)]
pub struct Adapter {
    pub name: String,
    pub kind: Kind,
    pub bin: PathBuf,
    /// Accounts known to share a subscription use the same pool name.
    pub pool: String,
}

impl Adapter {
    /// `claude` or `codex`. The executable and pool can be overridden with
    /// `SUNDANCER_<NAME>_BIN` and `SUNDANCER_<NAME>_POOL`.
    pub fn named(name: &str) -> Result<Self> {
        let kind = match name {
            "claude" => Kind::Claude,
            "codex" => Kind::Codex,
            _ => bail!("unknown agent {name:?}; use claude or codex"),
        };
        let upper = name.to_ascii_uppercase();
        let bin = std::env::var_os(format!("SUNDANCER_{upper}_BIN"))
            .map(PathBuf::from)
            .unwrap_or_else(|| name.into());
        let pool = std::env::var(format!("SUNDANCER_{upper}_POOL")).unwrap_or_else(|_| name.into());
        Ok(Self {
            name: name.into(),
            kind,
            bin,
            pool,
        })
    }

    fn command(&self, turn: &Turn, schema_file: &Path) -> Command {
        let mut cmd = Command::new(&self.bin);
        match self.kind {
            Kind::Claude => {
                // No tools: an analysis turn reads only what the prompt carries.
                cmd.args([
                    "-p",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--tools",
                    "",
                ])
                .arg("--json-schema")
                .arg(turn.schema.to_string());
                if let Some(id) = &turn.resume {
                    cmd.arg("--resume").arg(id);
                }
            }
            Kind::Codex => {
                cmd.arg("exec");
                if let Some(id) = &turn.resume {
                    cmd.arg("resume").arg(id);
                } else {
                    cmd.args(["-s", "read-only"]);
                }
                cmd.args(["--json", "--skip-git-repo-check", "--output-schema"])
                    .arg(schema_file);
                if turn.resume.is_some() {
                    cmd.arg("-");
                }
            }
        }
        cmd.current_dir(&turn.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        cmd
    }

    /// Run one turn. A provider refusal is an outcome, not an error; errors
    /// mean the CLI could not be run or its output could not be read.
    pub async fn run(&self, turn: &Turn) -> Result<Outcome> {
        let schema_file = turn
            .cwd
            .join(format!(".sundancer-schema-{}.json", std::process::id()));
        std::fs::write(&schema_file, turn.schema.to_string())?;
        let result = async {
            let mut child = self
                .command(turn, &schema_file)
                .spawn()
                .with_context(|| format!("cannot start {}", self.bin.display()))?;
            let mut stdin = child.stdin.take().expect("stdin");
            stdin.write_all(turn.prompt.as_bytes()).await?;
            drop(stdin);
            let out = timeout(turn.timeout, child.wait_with_output())
                .await
                .context("agent timed out")??;
            let text = String::from_utf8_lossy(&out.stdout);
            let now = now_ms();
            Ok(match self.kind {
                Kind::Claude => parse_claude(&self.name, &self.pool, &text, now),
                Kind::Codex => parse_codex(&self.name, &self.pool, &text, now),
            })
        }
        .await;
        let _ = std::fs::remove_file(&schema_file);
        result
    }
}

fn lines(text: &str) -> impl Iterator<Item = Value> + '_ {
    text.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
}

fn int(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

/// Claude Code `--output-format stream-json`.
pub fn parse_claude(agent: &str, pool: &str, text: &str, now: i64) -> Outcome {
    let mut out = Outcome::new(agent);
    let mut rejected = false;
    let mut result_seen = false;
    for e in lines(text) {
        if let Some(id) = e.get("session_id").and_then(Value::as_str) {
            out.session = Some(id.to_owned());
        }
        match e.get("type").and_then(Value::as_str) {
            Some("rate_limit_event") => {
                let info = &e["rate_limit_info"];
                let state = match info.get("status").and_then(Value::as_str) {
                    Some("allowed") => Window::Allowed,
                    Some("allowed_warning") => Window::Warning,
                    Some("rejected") => {
                        rejected = true;
                        Window::Exhausted
                    }
                    _ => continue,
                };
                let used_pct = info
                    .get("utilization")
                    .and_then(Value::as_f64)
                    .map(|u| if u <= 1.0 { u * 100.0 } else { u });
                out.limits.push(Observation {
                    pool: pool.into(),
                    window: info
                        .get("rateLimitType")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                        .into(),
                    state,
                    used_pct,
                    resets_ms: info
                        .get("resetsAt")
                        .and_then(Value::as_i64)
                        .map(|s| s * 1000),
                    source: "claude:rate_limit_event".into(),
                    observed_ms: now,
                });
            }
            Some("result") => {
                result_seen = true;
                out.record = e.get("uuid").and_then(Value::as_str).map(str::to_owned);
                if let Some(u) = e.get("usage") {
                    out.usage = Some(Usage {
                        input: int(u, "input_tokens"),
                        output: int(u, "output_tokens"),
                        cached_input: int(u, "cache_read_input_tokens"),
                        cache_write: int(u, "cache_creation_input_tokens"),
                    });
                }
                let message = e.get("result").and_then(Value::as_str).unwrap_or("");
                if e.get("is_error").and_then(Value::as_bool) == Some(false) {
                    out.output = e
                        .get("structured_output")
                        .cloned()
                        .or_else(|| serde_json::from_str(message).ok());
                    out.status = if out.output.is_some() {
                        Status::Completed
                    } else {
                        out.message = Some("answer did not match the schema".into());
                        Status::Failed
                    };
                } else {
                    let status = e.get("api_error_status").and_then(Value::as_u64);
                    out.status = if rejected || status == Some(429) || quota_text(message) {
                        Status::Exhausted
                    } else {
                        Status::Failed
                    };
                    out.message = Some(message.chars().take(500).collect());
                }
            }
            _ => {}
        }
    }
    if !result_seen {
        out.status = if rejected {
            Status::Exhausted
        } else {
            Status::Failed
        };
        out.message
            .get_or_insert_with(|| "no result from claude".into());
    }
    out
}

/// `codex exec --json`.
pub fn parse_codex(agent: &str, pool: &str, text: &str, now: i64) -> Outcome {
    let mut out = Outcome::new(agent);
    let mut answer: Option<String> = None;
    let mut failure: Option<String> = None;
    let mut completed = false;
    for e in lines(text) {
        match e.get("type").and_then(Value::as_str) {
            Some("thread.started") => {
                out.session = e
                    .get("thread_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            Some("item.completed") => {
                let item = &e["item"];
                if item.get("type").and_then(Value::as_str) == Some("agent_message") {
                    answer = item.get("text").and_then(Value::as_str).map(str::to_owned);
                }
            }
            Some("turn.completed") => {
                completed = true;
                if let Some(u) = e.get("usage") {
                    out.usage = Some(Usage {
                        input: int(u, "input_tokens").saturating_sub(int(u, "cached_input_tokens")),
                        output: int(u, "output_tokens"),
                        cached_input: int(u, "cached_input_tokens"),
                        cache_write: 0,
                    });
                }
            }
            Some("turn.failed") => {
                failure = e["error"]["message"]
                    .as_str()
                    .map(str::to_owned)
                    .or(failure);
            }
            Some("error") => {
                failure = failure.or_else(|| e["message"].as_str().map(str::to_owned));
            }
            _ => {}
        }
    }
    if let Some(msg) = failure {
        out.status = if quota_text(&msg) {
            out.limits.push(Observation {
                pool: pool.into(),
                window: "usage".into(),
                state: Window::Exhausted,
                used_pct: None,
                resets_ms: retry_at(&msg, now),
                source: "codex:turn.failed".into(),
                observed_ms: now,
            });
            Status::Exhausted
        } else {
            Status::Failed
        };
        out.message = Some(msg.chars().take(500).collect());
    } else if completed {
        out.output = answer.as_deref().and_then(|a| serde_json::from_str(a).ok());
        out.status = if out.output.is_some() {
            Status::Completed
        } else {
            out.message = Some("answer did not match the schema".into());
            Status::Failed
        };
    } else {
        out.message = Some("no result from codex".into());
    }
    // Codex has no per-turn id; the same transcript replayed yields the same key.
    if let Some(s) = &out.session {
        out.record = Some(format!("{s}#{:016x}", fnv(text)));
    }
    out
}

fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf29ce484222325, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100000001b3)
    })
}

/// "try again at 7:51 PM" as the next such local time. Anything else: unknown.
pub fn retry_at(message: &str, now_ms: i64) -> Option<i64> {
    use chrono::{Local, NaiveTime, TimeZone};
    let lower = message.to_ascii_lowercase();
    let at = lower.split("try again at ").nth(1)?;
    let clock: String = at
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == ':' || *c == ' ')
        .collect();
    let time = NaiveTime::parse_from_str(clock.trim(), "%I:%M %p").ok()?;
    let now = Local.timestamp_millis_opt(now_ms).single()?;
    let mut day = now.date_naive();
    for _ in 0..2 {
        let candidate = Local.from_local_datetime(&day.and_time(time)).earliest()?;
        if candidate.timestamp_millis() > now_ms {
            return Some(candidate.timestamp_millis());
        }
        day = day.succ_opt()?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("{}/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    #[test]
    fn a_real_claude_login_failure_is_a_failure_not_exhaustion() {
        let o = parse_claude("claude", "claude", &fixture("claude-auth-failed.jsonl"), 1);
        assert_eq!(o.status, Status::Failed);
        assert!(o.message.unwrap().contains("authenticate"));
        assert!(o.limits.is_empty());
        assert_eq!(
            o.session.as_deref(),
            Some("00000000-0000-4000-8000-000000000001")
        );
    }

    #[test]
    fn a_real_codex_usage_limit_is_exhaustion_with_a_reset_time() {
        let now = chrono::Local::now().timestamp_millis();
        let o = parse_codex("codex", "codex", &fixture("codex-usage-limit.jsonl"), now);
        assert_eq!(o.status, Status::Exhausted);
        assert_eq!(o.limits.len(), 1);
        let l = &o.limits[0];
        assert_eq!((l.state, l.used_pct), (Window::Exhausted, None));
        let reset = l.resets_ms.unwrap();
        assert!(reset > now && reset <= now + 24 * 3600 * 1000);
    }

    #[test]
    fn claude_success_reports_answer_usage_and_windows() {
        let o = parse_claude("claude", "team", &fixture("claude-success.jsonl"), 7);
        assert_eq!(o.status, Status::Completed);
        assert_eq!(o.output.unwrap()["summary"], "ok");
        assert_eq!(o.usage.unwrap().total(), 2300);
        assert_eq!(o.limits.len(), 2);
        assert_eq!(o.limits[0].window, "five_hour");
        assert_eq!(o.limits[0].used_pct, Some(42.0));
        assert_eq!(o.limits[0].resets_ms, Some(1_798_000_000_000));
        // A warning carries no percentage, and none is invented.
        assert_eq!(
            (o.limits[1].state, o.limits[1].used_pct),
            (Window::Warning, None)
        );
        assert!(o.limits.iter().all(|l| l.pool == "team"));
    }

    #[test]
    fn claude_rate_limit_rejection_is_exhaustion() {
        let o = parse_claude("claude", "claude", &fixture("claude-rate-limited.jsonl"), 7);
        assert_eq!(o.status, Status::Exhausted);
        assert_eq!(o.limits[0].state, Window::Exhausted);
    }

    #[test]
    fn codex_success_parses_the_final_message() {
        let o = parse_codex("codex", "codex", &fixture("codex-success.jsonl"), 7);
        assert_eq!(o.status, Status::Completed);
        assert_eq!(o.output.unwrap()["findings"][0], "b");
        let u = o.usage.unwrap();
        assert_eq!((u.input, u.cached_input, u.output), (800, 100, 200));
    }

    #[test]
    fn unknown_retry_wording_leaves_the_reset_unknown() {
        assert_eq!(retry_at("try again later", 0), None);
        assert_eq!(retry_at("You've hit your usage limit.", 0), None);
    }
}
