//! Quota Manager: the latest observation per shared pool and window, token
//! accounting without double counting, and agent choice.
use crate::{Observation, Usage, Window};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior::Immediate, params};
use serde::Serialize;
use std::{fs, path::Path, time::Duration};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS quota_refreshes(
    pool TEXT PRIMARY KEY, next_ms INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS observations(
    pool TEXT NOT NULL,
    window TEXT NOT NULL,
    state TEXT NOT NULL,
    used_pct REAL,
    resets_ms INTEGER,
    source TEXT NOT NULL,
    device TEXT NOT NULL,
    observed_ms INTEGER NOT NULL,
    PRIMARY KEY (pool, window)
) STRICT;
-- An agent may reject a request, report no usage, or lose the connection
-- after submission. Count attempts separately from provider usage events.
CREATE TABLE IF NOT EXISTS agent_requests(
    id TEXT PRIMARY KEY,
    scope TEXT NOT NULL,
    agent TEXT NOT NULL,
    pool TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    status TEXT CHECK(status IN ('completed','failed','exhausted')),
    reported INTEGER CHECK(reported IN (0,1)),
    CHECK ((status IS NULL) = (reported IS NULL))
) STRICT;
CREATE INDEX IF NOT EXISTS pending_requests ON agent_requests(created_ms)
    WHERE status IS NULL;
CREATE TABLE IF NOT EXISTS usage_records(
    record TEXT PRIMARY KEY,
    agent TEXT NOT NULL,
    session TEXT NOT NULL,
    scope TEXT NOT NULL,
    input INTEGER NOT NULL,
    output INTEGER NOT NULL,
    cached_input INTEGER NOT NULL,
    cache_write INTEGER NOT NULL,
    created_ms INTEGER NOT NULL
) STRICT;
-- Last cumulative counters seen per session, for sources that report totals.
CREATE TABLE IF NOT EXISTS baselines(
    agent TEXT NOT NULL,
    session TEXT NOT NULL,
    input INTEGER NOT NULL,
    output INTEGER NOT NULL,
    cached_input INTEGER NOT NULL,
    cache_write INTEGER NOT NULL,
    PRIMARY KEY (agent, session)
) STRICT;
";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    /// At least one current observation and no exhausted window.
    Available,
    /// Nothing current is known. Never treated as full.
    Unknown,
    Exhausted,
}

#[derive(Debug, Serialize, Default, PartialEq, Eq)]
pub struct RequestCounts {
    pub attempts: u64,
    pub reported: u64,
    pub unreported: u64,
    pub unresolved: u64,
}

#[derive(Debug, Serialize)]
pub struct PendingRequest {
    pub id: String,
    pub agent: String,
    pub scope: String,
    pub created_ms: i64,
    #[serde(skip)]
    pub pool: String,
}

fn read_request(row: &rusqlite::Row<'_>) -> rusqlite::Result<PendingRequest> {
    Ok(PendingRequest {
        id: row.get(0)?,
        agent: row.get(1)?,
        scope: row.get(2)?,
        created_ms: row.get(3)?,
        pool: row.get(4)?,
    })
}

pub struct Quota {
    db: Connection,
}

fn state_name(w: Window) -> &'static str {
    match w {
        Window::Allowed => "allowed",
        Window::Warning => "warning",
        Window::Exhausted => "exhausted",
    }
}

impl Quota {
    pub fn open(home: &Path) -> Result<Self> {
        let dir = home.join("pilot");
        fs::create_dir_all(&dir)?;
        let db = Connection::open(dir.join("pilot.db"))?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(SCHEMA)?;
        Ok(Self { db })
    }

    pub(crate) fn reserve_refresh(&self, pool: &str, now: i64) -> Result<bool> {
        Ok(self.db.execute(
            "INSERT INTO quota_refreshes VALUES(?1,?2)
            ON CONFLICT(pool) DO UPDATE SET next_ms=excluded.next_ms WHERE next_ms<=?3",
            params![pool, now + 30_000, now],
        )? == 1)
    }

    pub(crate) fn clear_old_refusal(&self, pool: &str, before: i64) -> Result<()> {
        self.db.execute("DELETE FROM observations WHERE pool=?1 AND source='codex:turn.failed' AND window='usage' AND observed_ms<=?2",params![pool,before])?;
        Ok(())
    }

    /// A fresh read on a worker may supersede its own undated rejection.
    /// Never clear another device's observation or a duration-specific cap.
    pub fn clear_remote_refusal(&self, pool: &str, device: &str, before: i64) -> Result<()> {
        self.db.execute(
            "DELETE FROM observations WHERE pool=?1 AND device=?2
             AND source IN ('pilot.offer','pilot.result') AND window='usage'
             AND observed_ms<=?3",
            params![pool, device, before],
        )?;
        Ok(())
    }

    /// Keep the newest observation per pool and window, whichever device
    /// reported it. Devices sharing a subscription therefore never add up.
    pub fn observe(&self, device: &str, o: &Observation) -> Result<bool> {
        anyhow::ensure!(
            o.used_pct.is_none_or(|v| (0.0..=100.0).contains(&v)),
            "invalid usage percentage"
        );
        let n = self.db.execute(
            "INSERT INTO observations VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
             ON CONFLICT(pool, window) DO UPDATE SET
               state=excluded.state, used_pct=excluded.used_pct,
               resets_ms=excluded.resets_ms, source=excluded.source,
               device=excluded.device, observed_ms=excluded.observed_ms
             WHERE excluded.observed_ms >= observations.observed_ms",
            params![
                o.pool,
                o.window,
                state_name(o.state),
                o.used_pct,
                o.resets_ms,
                o.source,
                device,
                o.observed_ms
            ],
        )?;
        Ok(n == 1)
    }

    pub fn windows(&self, pool: &str) -> Result<Vec<Observation>> {
        let mut stmt = self.db.prepare(
            "SELECT pool,window,state,used_pct,resets_ms,source,observed_ms
             FROM observations WHERE pool=?1 ORDER BY window",
        )?;
        let rows = stmt.query_map([pool], |r| {
            let state: String = r.get(2)?;
            Ok(Observation {
                pool: r.get(0)?,
                window: r.get(1)?,
                state: match state.as_str() {
                    "allowed" => Window::Allowed,
                    "warning" => Window::Warning,
                    _ => Window::Exhausted,
                },
                used_pct: r.get(3)?,
                resets_ms: r.get(4)?,
                source: r.get(5)?,
                observed_ms: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn pools(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .db
            .prepare("SELECT DISTINCT pool FROM observations ORDER BY pool")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// A window whose reset time has passed is unknown until observed again:
    /// it is not assumed to be back at 100%. A short window resetting never
    /// clears a longer one.
    pub fn availability(&self, pool: &str, now: i64) -> Result<Availability> {
        let mut live = 0;
        for w in self.windows(pool)? {
            if w.resets_ms.is_some_and(|t| t <= now) {
                continue;
            }
            if w.state == Window::Exhausted || w.used_pct == Some(100.0) {
                return Ok(Availability::Exhausted);
            }
            live += 1;
        }
        Ok(if live > 0 {
            Availability::Available
        } else {
            Availability::Unknown
        })
    }

    /// Order candidates `(agent, pool)`: exhausted ones are dropped, confirmed
    /// ones come before unknown ones. For a small task, a pool whose window
    /// resets soonest while it still has room goes first; otherwise the
    /// caller's order is kept.
    pub fn rank(
        &self,
        candidates: &[(String, String)],
        small: bool,
        now: i64,
    ) -> Result<Vec<(String, Availability)>> {
        let mut scored = Vec::new();
        for (i, (agent, pool)) in candidates.iter().enumerate() {
            let a = self.availability(pool, now)?;
            if a == Availability::Exhausted {
                continue;
            }
            let soonest = if small && a == Availability::Available {
                self.windows(pool)?
                    .iter()
                    .filter(|w| w.state != Window::Exhausted && w.used_pct.is_none_or(|u| u < 90.0))
                    .filter_map(|w| w.resets_ms.filter(|t| *t > now))
                    .min()
                    .unwrap_or(i64::MAX)
            } else {
                i64::MAX
            };
            let rank = (a != Availability::Available, soonest, i);
            scored.push((rank, agent.clone(), a));
        }
        scored.sort_by_key(|s| s.0);
        Ok(scored.into_iter().map(|(_, a, v)| (a, v)).collect())
    }

    /// Record one turn's usage. A record id seen before adds nothing. With
    /// `cumulative`, `usage` is a running session total and only the increase
    /// since the last total is counted.
    pub fn record_usage(
        &mut self,
        agent: &str,
        session: &str,
        record: &str,
        scope: &str,
        usage: Usage,
        cumulative: bool,
    ) -> Result<Usage> {
        let tx = self.db.transaction_with_behavior(Immediate)?;
        let seen: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM usage_records WHERE record=?1",
                [record],
                |r| r.get(0),
            )
            .optional()?;
        if seen.is_some() {
            return Ok(Usage::default());
        }
        let delta = if cumulative {
            let base: Option<Usage> = tx
                .query_row(
                    "SELECT input,output,cached_input,cache_write FROM baselines
                     WHERE agent=?1 AND session=?2",
                    [agent, session],
                    |r| {
                        Ok(Usage {
                            input: r.get(0)?,
                            output: r.get(1)?,
                            cached_input: r.get(2)?,
                            cache_write: r.get(3)?,
                        })
                    },
                )
                .optional()?;
            let base = base.unwrap_or_default();
            let next = Usage {
                input: usage.input.max(base.input),
                output: usage.output.max(base.output),
                cached_input: usage.cached_input.max(base.cached_input),
                cache_write: usage.cache_write.max(base.cache_write),
            };
            tx.execute(
                "INSERT OR REPLACE INTO baselines VALUES(?1,?2,?3,?4,?5,?6)",
                params![
                    agent,
                    session,
                    next.input,
                    next.output,
                    next.cached_input,
                    next.cache_write
                ],
            )?;
            Usage {
                input: next.input - base.input,
                output: next.output - base.output,
                cached_input: next.cached_input - base.cached_input,
                cache_write: next.cache_write - base.cache_write,
            }
        } else {
            usage
        };
        tx.execute(
            "INSERT INTO usage_records VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                record,
                agent,
                session,
                scope,
                delta.input,
                delta.output,
                delta.cached_input,
                delta.cache_write,
                crate::now_ms()
            ],
        )?;
        tx.commit()?;
        Ok(delta)
    }

    /// Total usage recorded under `scope`, or everywhere with `None`.
    pub fn usage(&self, scope: Option<&str>) -> Result<Usage> {
        Ok(self.db.query_row(
            "SELECT COALESCE(SUM(input),0),COALESCE(SUM(output),0),
                    COALESCE(SUM(cached_input),0),COALESCE(SUM(cache_write),0)
             FROM usage_records WHERE ?1 IS NULL OR scope=?1",
            [scope],
            |r| {
                Ok(Usage {
                    input: r.get(0)?,
                    output: r.get(1)?,
                    cached_input: r.get(2)?,
                    cache_write: r.get(3)?,
                })
            },
        )?)
    }

    /// Separate providers and devices while retaining the same replay keys.
    pub fn by_agent(&self) -> Result<std::collections::BTreeMap<String, Usage>> {
        let mut stmt = self.db.prepare(
            "SELECT agent,SUM(input),SUM(output),SUM(cached_input),SUM(cache_write)
             FROM usage_records GROUP BY agent ORDER BY agent",
        )?;
        Ok(stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    Usage {
                        input: r.get(1)?,
                        output: r.get(2)?,
                        cached_input: r.get(3)?,
                        cache_write: r.get(4)?,
                    },
                ))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Reserve locally before attempting a CLI launch or sending pilot.submit.
    /// An interrupted request remains visible even if it reports no tokens.
    pub fn begin_request(&self, id: &str, scope: &str, agent: &str, pool: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO agent_requests(id,scope,agent,pool,created_ms) VALUES(?1,?2,?3,?4,?5)",
            params![id, scope, agent, pool, crate::now_ms()],
        )?;
        Ok(())
    }

    pub fn finish_request(&self, id: &str, outcome: &crate::Outcome) -> Result<()> {
        self.settle_request(id, outcome.status, outcome.usage.is_some())
    }

    /// A worker explicitly declined a request before launching the model.
    /// Transport errors and unknown receipts must remain unresolved.
    pub fn refuse_request(&self, id: &str, exhausted: bool) -> Result<()> {
        let status = if exhausted {
            crate::Status::Exhausted
        } else {
            crate::Status::Failed
        };
        self.settle_request(id, status, false)
    }

    fn settle_request(&self, id: &str, status: crate::Status, reported: bool) -> Result<()> {
        let state = match status {
            crate::Status::Completed => "completed",
            crate::Status::Failed => "failed",
            crate::Status::Exhausted => "exhausted",
        };
        self.db.execute(
            "UPDATE agent_requests SET status=?2,reported=?3 WHERE id=?1 AND status IS NULL",
            params![id, state, reported],
        )?;
        Ok(())
    }

    pub fn requests(&self, scope: Option<&str>) -> Result<RequestCounts> {
        Ok(self.db.query_row(
            "SELECT COUNT(*), COUNT(*) FILTER (WHERE reported=1),
                COUNT(*) FILTER (WHERE reported=0), COUNT(*) FILTER (WHERE status IS NULL)
             FROM agent_requests WHERE ?1 IS NULL OR scope=?1",
            [scope],
            |r| {
                Ok(RequestCounts {
                    attempts: r.get(0)?,
                    reported: r.get(1)?,
                    unreported: r.get(2)?,
                    unresolved: r.get(3)?,
                })
            },
        )?)
    }

    pub fn request(&self, id: &str) -> Result<Option<PendingRequest>> {
        Ok(self.db.query_row(
            "SELECT id,agent,scope,created_ms,pool FROM agent_requests WHERE status IS NULL AND id=?1",
            [id], read_request,
        ).optional()?)
    }

    pub fn unresolved(&self) -> Result<Vec<PendingRequest>> {
        let mut stmt = self.db.prepare(
            "SELECT id,agent,scope,created_ms,pool FROM agent_requests WHERE status IS NULL
             ORDER BY created_ms DESC, id LIMIT 32",
        )?;
        Ok(stmt
            .query_map([], read_request)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Usage records under `scope`.
    pub fn turns(&self, scope: Option<&str>) -> Result<u64> {
        Ok(self.db.query_row(
            "SELECT COUNT(*) FROM usage_records WHERE ?1 IS NULL OR scope=?1",
            [scope],
            |r| r.get(0),
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(
        pool: &str,
        window: &str,
        state: Window,
        pct: Option<f64>,
        reset: Option<i64>,
        at: i64,
    ) -> Observation {
        Observation {
            pool: pool.into(),
            window: window.into(),
            state,
            used_pct: pct,
            resets_ms: reset,
            source: "test".into(),
            observed_ms: at,
        }
    }

    #[test]
    fn confirmed_refusals_settle_exactly_once_and_lost_receipts_stay_pending() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let q = Quota::open(dir.path())?;
        for id in ["refused", "depleted", "missing"] {
            q.begin_request(id, "test", "claude@worker", "worker")?;
        }
        q.refuse_request("refused", false)?;
        q.refuse_request("depleted", true)?;
        q.refuse_request("depleted", true)?;
        let counts = q.requests(Some("test"))?;
        assert_eq!(counts.attempts, 3);
        assert_eq!(counts.unreported, 2);
        assert_eq!(counts.unresolved, 1);
        assert_eq!(q.unresolved()?[0].id, "missing");
        assert_eq!(q.turns(None)?, 0);
        Ok(())
    }

    #[test]
    fn a_remote_refresh_only_retires_an_older_refusal_from_the_same_peer() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let q = Quota::open(dir.path())?;
        let mut refusal = obs("team", "usage", Window::Exhausted, None, None, 200);
        refusal.source = "pilot.result".into();
        q.observe("arch", &refusal)?;
        q.clear_remote_refusal("team", "mac", 300)?;
        q.clear_remote_refusal("team", "arch", 199)?;
        assert_eq!(q.availability("team", 300)?, Availability::Exhausted);
        q.observe(
            "arch",
            &obs(
                "team",
                "seven_day",
                Window::Allowed,
                Some(100.0),
                Some(1000),
                250,
            ),
        )?;
        q.clear_remote_refusal("team", "arch", 300)?;
        assert_eq!(q.windows("team")?.len(), 1);
        assert_eq!(q.availability("team", 300)?, Availability::Exhausted);
        assert_eq!(q.availability("team", 1000)?, Availability::Unknown);
        Ok(())
    }

    #[test]
    fn two_devices_on_one_pool_show_one_figure() {
        let dir = tempfile::tempdir().unwrap();
        let q = Quota::open(dir.path()).unwrap();
        q.observe(
            "mac",
            &obs(
                "team",
                "five_hour",
                Window::Allowed,
                Some(58.0),
                Some(9_000),
                100,
            ),
        )
        .unwrap();
        q.observe(
            "arch",
            &obs(
                "team",
                "five_hour",
                Window::Allowed,
                Some(58.0),
                Some(9_000),
                120,
            ),
        )
        .unwrap();
        // An older report arriving late does not overwrite a newer one.
        q.observe(
            "mac",
            &obs(
                "team",
                "five_hour",
                Window::Allowed,
                Some(10.0),
                Some(9_000),
                90,
            ),
        )
        .unwrap();
        let w = q.windows("team").unwrap();
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].used_pct, Some(58.0));
        // Switching devices does not escape exhaustion of the shared pool.
        q.observe(
            "arch",
            &obs(
                "team",
                "seven_day",
                Window::Exhausted,
                None,
                Some(50_000),
                130,
            ),
        )
        .unwrap();
        assert_eq!(
            q.availability("team", 200).unwrap(),
            Availability::Exhausted
        );
    }

    #[test]
    fn replayed_and_imported_cumulative_usage_counts_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut q = Quota::open(dir.path()).unwrap();
        let u = |n| Usage {
            input: n,
            ..Default::default()
        };
        for (i, n) in [1000, 1500, 2100].into_iter().enumerate() {
            q.record_usage("claude", "s1", &format!("r{i}"), "m", u(n), true)
                .unwrap();
        }
        // Replay of the last event, then a history import of the same session.
        q.record_usage("claude", "s1", "r2", "m", u(2100), true)
            .unwrap();
        q.record_usage("claude", "s1", "history-r1", "m", u(1500), true)
            .unwrap();
        q.record_usage("claude", "s1", "history-r2", "m", u(2100), true)
            .unwrap();
        assert_eq!(q.usage(Some("m")).unwrap().input, 2100);
    }

    #[test]
    fn a_short_window_reset_never_clears_a_weekly_limit() {
        let dir = tempfile::tempdir().unwrap();
        let q = Quota::open(dir.path()).unwrap();
        let now = 1_000_000;
        q.observe(
            "mac",
            &obs(
                "claude",
                "five_hour",
                Window::Allowed,
                Some(20.0),
                Some(now + 60_000),
                now,
            ),
        )
        .unwrap();
        q.observe(
            "mac",
            &obs(
                "claude",
                "seven_day",
                Window::Exhausted,
                None,
                Some(now + 86_400_000),
                now,
            ),
        )
        .unwrap();
        q.observe(
            "mac",
            &obs(
                "codex",
                "usage",
                Window::Allowed,
                Some(70.0),
                Some(now + 3_600_000),
                now,
            ),
        )
        .unwrap();
        let c = vec![
            ("claude".to_owned(), "claude".to_owned()),
            ("codex".to_owned(), "codex".to_owned()),
        ];
        let pick = |t| q.rank(&c, true, t).unwrap();
        assert_eq!(pick(now), [("codex".to_owned(), Availability::Available)]);
        // After the five-hour window resets, the weekly limit still applies.
        assert_eq!(
            pick(now + 120_000),
            [("codex".to_owned(), Availability::Available)]
        );
        // After the weekly reset, Claude is unknown, not assumed full.
        let later = q.rank(&c, true, now + 90_000_000).unwrap();
        assert!(later.contains(&("claude".to_owned(), Availability::Unknown)));
    }

    #[test]
    fn small_tasks_prefer_a_window_about_to_reset_and_unknown_comes_last() {
        let dir = tempfile::tempdir().unwrap();
        let q = Quota::open(dir.path()).unwrap();
        let now = 1_000;
        q.observe(
            "d",
            &obs(
                "a",
                "five_hour",
                Window::Allowed,
                Some(60.0),
                Some(now + 9_000_000),
                now,
            ),
        )
        .unwrap();
        q.observe(
            "d",
            &obs(
                "b",
                "five_hour",
                Window::Allowed,
                Some(60.0),
                Some(now + 600_000),
                now,
            ),
        )
        .unwrap();
        let c: Vec<(String, String)> = ["x", "a", "b"]
            .iter()
            .map(|p| (p.to_string(), p.to_string()))
            .collect();
        let small: Vec<String> = q
            .rank(&c, true, now)
            .unwrap()
            .into_iter()
            .map(|r| r.0)
            .collect();
        assert_eq!(small, ["b", "a", "x"]);
        let large: Vec<String> = q
            .rank(&c, false, now)
            .unwrap()
            .into_iter()
            .map(|r| r.0)
            .collect();
        assert_eq!(large, ["a", "b", "x"]);
    }
}
