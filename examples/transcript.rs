//! Replay a synthetic event stream. No executable, account or network is used.
use anyhow::{Context, Result, ensure};
use sundancer_pilot::{Status, parse_codex};

fn main() -> Result<()> {
    let events = include_str!("../fixtures/codex-success.jsonl");
    let outcome = parse_codex("codex", "local", events, 0);
    ensure!(outcome.status == Status::Completed);
    let output = outcome.output.context("missing structured output")?;
    let usage = outcome.usage.context("missing usage report")?;
    ensure!(output["summary"] == "ok");
    ensure!(usage.output == 200);
    println!("{} · {} output tokens", output["summary"], usage.output);
    Ok(())
}
