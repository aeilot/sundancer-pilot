//! Read-only quota sources. Never starts a thread or a model turn.
use crate::{Adapter, Observation, Window, now_ms, quota::Quota};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdout, Command},
    time::timeout,
};

const MAX_LINE: u64 = 1024 * 1024;

fn observation(
    pool: &str,
    window: &str,
    percent: &Value,
    reset: &Value,
    source: &str,
    now: i64,
) -> Result<Option<Observation>> {
    let Some(used) = percent.as_f64() else {
        return Ok(None);
    };
    ensure!((0.0..=100.0).contains(&used), "invalid quota percentage");
    let until = reset.as_i64().and_then(|s| s.checked_mul(1000));
    Ok(Some(Observation {
        pool: pool.into(),
        window: window.into(),
        state: if used >= 100. {
            Window::Exhausted
        } else {
            Window::Allowed
        },
        used_pct: Some(used),
        resets_ms: until,
        source: source.into(),
        observed_ms: now,
    }))
}

/// Extract only quota fields from a Claude Code status line. The caller
/// supplies stdin explicitly. No transcript, account or path fields persist.
pub fn claude_status(input: &Value, pool: &str, now: i64) -> Result<Vec<Observation>> {
    let mut out = Vec::new();
    for name in ["five_hour", "seven_day", "spend_limit"] {
        let row = &input["rate_limits"][name];
        if let Some(o) = observation(
            pool,
            name,
            &row["used_percentage"],
            &row["resets_at"],
            "claude:statusline",
            now,
        )? {
            out.push(o);
        }
    }
    Ok(out)
}

pub fn codex_windows(result: &Value, pool: &str, now: i64) -> Result<Vec<Observation>> {
    let mut out = Vec::new();
    let mut buckets = std::collections::BTreeMap::new();
    if let Some(map) = result["rateLimitsByLimitId"].as_object() {
        for (id, v) in map {
            if v.is_object() {
                buckets.insert(id.as_str(), v);
            }
        }
    }
    let legacy = &result["rateLimits"];
    if legacy.is_object() {
        buckets
            .entry(legacy["limitId"].as_str().unwrap_or("codex"))
            .or_insert(legacy);
    }
    for (id, quota) in buckets {
        // Separate model-specific buckets. A saturated optional model
        // should not make the entire subscription look exhausted.
        let key = if id == "codex" {
            pool.to_owned()
        } else {
            format!("{pool}/{id}")
        };
        for name in ["primary", "secondary"] {
            let row = &quota[name];
            let window = match row["windowDurationMins"].as_i64() {
                Some(300) => "five_hour".into(),
                Some(10080) => "seven_day".into(),
                Some(n) if n > 0 => format!("{name}_{n}m"),
                _ => name.to_owned(),
            };
            if let Some(o) = observation(
                &key,
                &window,
                &row["usedPercent"],
                &row["resetsAt"],
                "codex:app-server",
                now,
            )? {
                out.push(o);
            }
        }
    }
    Ok(out)
}

async fn response(rx: &mut BufReader<ChildStdout>, id: i64) -> Result<Value> {
    for _ in 0..128 {
        let mut line = String::new();
        let n = (&mut *rx).take(MAX_LINE).read_line(&mut line).await?;
        ensure!(
            n > 0 && line.ends_with('\n'),
            "Codex app-server response ended unexpectedly"
        );
        let msg: Value = serde_json::from_str(&line)?;
        if msg["id"].as_i64() != Some(id) || msg.get("method").is_some() {
            continue;
        }
        if let Some(error) = msg.get("error") {
            bail!(
                "Codex app-server declined the quota read (code {}). Check the CLI login.",
                error["code"].as_i64().unwrap_or(-1)
            );
        }
        return msg.get("result").cloned().context("missing Codex reply");
    }
    bail!("too many notifications while waiting for quota")
}

async fn read(home: &Path, adapter: &Adapter) -> Result<Vec<Observation>> {
    let mut child = crate::without_api_keys(&mut Command::new(&adapter.bin))
        .args(["app-server", "--listen", "stdio://"])
        .current_dir(home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("cannot start Codex app-server")?;
    let mut tx = child.stdin.take().context("missing stdin")?;
    let mut rx = BufReader::new(child.stdout.take().context("missing stdout")?);
    let result=async {
        let hello=json!({"method":"initialize","id":1,"params":{"clientInfo":{
            "name":"sundancer","title":"Sundancer","version":env!("CARGO_PKG_VERSION")}}});
        tx.write_all(format!("{hello}\n").as_bytes()).await?;
        response(&mut rx,1).await?;
        tx.write_all(b"{\"method\":\"initialized\",\"params\":{}}\n{\"method\":\"account/rateLimits/read\",\"id\":2}\n").await?;
        let reply=response(&mut rx,2).await?;
        let windows=codex_windows(&reply,&adapter.pool,now_ms())?;
        ensure!(!windows.is_empty(),"no metered Codex windows available for this login");
        Ok(windows)
    }.await;
    drop(tx);
    if timeout(Duration::from_millis(500), child.wait())
        .await
        .is_err()
    {
        let _ = child.kill().await;
    }
    result
}

/// Concurrent refreshes share a short lease. A failed probe never fabricates
/// a percentage, clears cached evidence, or launches an inference fallback.
pub async fn refresh(home: &Path, device: &str) -> Result<Value> {
    let adapter = Adapter::named("codex")?;
    let q = Quota::open(home)?;
    let now = now_ms();
    if !q.reserve_refresh(&adapter.pool, now)? {
        return Ok(json!({"source":"cache","windows":q.windows(&adapter.pool)?,"model_calls":0}));
    }
    let rows = timeout(Duration::from_secs(15), read(home, &adapter))
        .await
        .context("Codex quota request timed out")??;
    for o in &rows {
        q.observe(device, o)?;
    }
    if rows
        .iter()
        .any(|w| w.pool == adapter.pool && w.resets_ms.is_none_or(|until| until > now))
    {
        q.clear_old_refusal(&adapter.pool, now)?;
    }
    Ok(json!({"source":"codex:app-server","windows":rows,"model_calls":0}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_buckets_are_distinct_and_legacy_data_is_not_added_twice() -> Result<()> {
        let v = json!({"rateLimits":{"limitId":"codex","primary":{"usedPercent":99}},
            "rateLimitsByLimitId":{"codex":{"primary":{"usedPercent":33,"windowDurationMins":300,"resetsAt":42},
                "secondary":{"usedPercent":100,"windowDurationMins":10080}},
            "other":{"primary":{"usedPercent":60,"windowDurationMins":30}}}});
        let rows = codex_windows(&v, "shared", 5)?;
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].used_pct, Some(33.0));
        assert_eq!(rows[0].resets_ms, Some(42000));
        assert_eq!(rows[1].state, Window::Exhausted);
        assert_eq!(rows[2].pool, "shared/other");
        Ok(())
    }

    #[test]
    fn claude_missing_percent_is_unknown_and_one_means_one_percent() -> Result<()> {
        let v =
            json!({"rate_limits":{"five_hour":{"used_percentage":1,"resets_at":9},"seven_day":{}}});
        let rows = claude_status(&v, "a", 1)?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].used_pct, Some(1.0));
        assert!(claude_status(&json!({}), "a", 1)?.is_empty());
        Ok(())
    }
}
