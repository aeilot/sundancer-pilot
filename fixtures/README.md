# CLI event fixtures

`claude-auth-failed.jsonl` and `codex-usage-limit.jsonl` came from local runs on 2026-12-20 with Claude Code 2.1.337 and codex-cli 0.166.0. They retain only the fields used by the parsers. Session identifiers have been replaced.

`claude-success.jsonl`, `claude-rate-limited.jsonl` and `codex-success.jsonl` are constructed examples. They power deterministic tests without spending a subscription. On macOS, [the installed CLI test](https://github.com/aeilot/sundancer/blob/v1.5.0/dev/m6/cli.py) also exercises both real executables against a loopback server with synthetic responses, including a usage-limit error. A live provider response still requires an account.
