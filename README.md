# Pilot

[![Rust CI](https://github.com/aeilot/sundancer-pilot/actions/workflows/ci.yml/badge.svg)](https://github.com/aeilot/sundancer-pilot/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/sundancer-pilot.svg)](https://crates.io/crates/sundancer-pilot)
[API reference](https://docs.rs/sundancer-pilot) · [MIT](LICENSE)

Run a decision through Codex CLI, Claude Code, Gemini CLI or OpenCode, then inspect a typed outcome. Pilot also parses saved events, reports token usage and stores quota observations. Use the parsers alone to test integrations offline.

## Get started

Add the library to a Rust project using a current stable compiler on macOS or Linux.

```sh
cargo add sundancer-pilot
```

To try it from this repository, run the following command.

```sh
cargo run --locked --example transcript
```

The [transcript example](examples/transcript.rs) parses a [synthetic Codex session](fixtures/codex-success.jsonl) and checks its JSON output and token count. It runs without an installed agent, account or inference request.

## Read a saved transcript

```rust
use sundancer_pilot::{Status, parse_codex};

fn summary(events: &str) -> Option<String> {
    let result = parse_codex("codex", "local", events, 0);
    if result.status != Status::Completed {
        return None;
    }
    result.output?["summary"].as_str().map(str::to_owned)
}
```

For recorded Claude Code events use `parse_claude`. The [fixture notes](fixtures/README.md) identify which streams are synthetic. Treat an absent usage report or quota observation as unknown.

## Run a live decision

Choose an `Adapter` with `Adapter::named`. Construct a `Turn` with the prompt, expected JSON schema, working directory, timeout and optional session ID. Use `run_once` for a single invocation and inspect the outcome before taking an action.

The selected CLI owns its login, account and billing settings. A live turn can send data to a provider and incur charges. Review the prompt and working directory, validate the returned data and authorize any resulting actions separately. Use sanitized fixtures in issues and tests.

### Effort and public progress

With Codex or Claude Code, use `adapter.run_once_with_effort(&turn, Some(Effort::High)).await` to request a level for one decision. `Effort::parse` accepts only known levels for the adapter. Availability depends on its model and account. Pass `None` or use `run_once` to leave the provider default in effect. The setting changes neither the account pool nor the permission scope.

For a live display, pass two Tokio watch senders and the decision future to `progress::observe_with_summaries`. The first sender carries ordinary `Progress`. The other carries `Reasoning::Idle`, `Thinking` or `Summary(String)`. Only explicitly labelled Codex public summary fields and deltas can populate a summary. Older CLI versions may provide phase changes alone. Claude thinking events indicate activity without forwarding their text. Render these strings as untrusted, provisional text, discard them at completion, and use the final validated outcome for any decision.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo doc --locked --no-deps
```

This is the standalone home of `sundancer-pilot`. Its initial library source matches version 1.5.0 on crates.io. [Sundancer](https://github.com/aeilot/sundancer) uses the public crate. You can build and test this repository independently.

Please include a regression test with behavioral changes. For private reports see [Security](SECURITY.md).
