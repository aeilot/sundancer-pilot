# Pilot

If you already have an agent session and want it to call Sundancer, use the [MCP server](../../docs/mcp.md). Pilot covers the other direction, when Sundancer asks a selected CLI for a decision.

Pilot asks an installed Codex, Claude Code, Gemini CLI or OpenCode client for a decision. Use [backend and model selection](../../docs/pilot.md) to check local and delegated roles. The CLI owns its login. Pilot reads structured events, records reported token counts and keeps recent quota observations. Waiting for a job never starts an agent.

## Local decisions

`/design @codex @local @arch GOAL` asks a local CLI for one script, a finite parameter grid and named outputs. It shares the goal and a short capability summary. Sundancer chooses permissions independently of model output. Review the source and limits, let each recipient approve, then confirm the plan to start. For tasks on two devices, review the partitions and recipients. Use `@all` only when all paired devices and the local worker should be considered.

In `sundancer`, discuss a goal in Chat and use **Shift+Tab** to select Plan when ready. Review the model call. A planner can select approved programs, arguments, repeats and expected output names from the current catalog. The runtime validates the proposal and presents the resulting plan for a second confirmation. Use `/run` for a deterministic script-only flow.

Use `/agents` to pin one local CLI or choose Auto. Use `/model` for a saved model and `@` for a one-turn override. **Right** opens the model list. Gemini CLI and OpenCode require explicit local selection. A selection in the prompt overrides the local preference. For example, `@codex @arch/claude @mission-ffn Compare batch sizes 1 to 10 on both devices` makes the two CLIs eligible for this decision. Only explicitly named remote CLIs are considered. The default analysis order is Claude Code, then Codex, subject to observed availability.

```sh
sundancer analyze --run trial --question "Which batches completed?" --agent codex
sundancer quota show
```

Sundancer launches its one-shot planning, drafting and analysis processes with tools restricted. It removes common OpenAI and Anthropic API key overrides and cloud backend switches from the child environment. The CLI still owns its saved login and billing configuration. Check the active account before approving a call.

The CLI command itself authorizes an inference attempt. Actual cost depends on the selected CLI, account and provider settings. Local analysis can include verified result files when `--results` names the recorded run directory. It uses grouped measurements when available. The inline file allowance is 128 KiB total. Questions are limited to 4096 bytes. No analysis response can submit, cancel or restart an experiment.

## Draft a script

Ask for a script from the terminal with `/draft sh @codex GOAL` or `/draft python @claude GOAL`. This uses a local, one-shot CLI with the same restricted options as delegated decisions. You can choose one CLI to cap the number of launches at one. Auto can try the other local CLI after a failed decision.

```sh
sundancer draft --language sh --agent codex \
  --goal "Read one positive integer n and write its square to value.txt"
```

The response includes a local draft ID, a path, the selected agent, parameter names and output names. Sundancer accepts only the four model fields `source`, `summary`, `parameters` and `outputs`. It stores a non-executable file inside the private `drafts` directory. A schema check cannot establish that a script is safe or correct. Read and test the file before granting a remote device access.

Use `sundancer drafts` or `/drafts` to locate recent files. Use `/drafts ID` to reopen the original preview after leaving the terminal. It checks the saved file against the decision record and asks you to inspect the current file on disk if it has changed.

Use `--draft ID --interpreter /bin/sh` or `--draft ID --interpreter /absolute/path/to/python3` in place of `--script PATH` when approving a reviewed local file. The grant pins the bytes at approval time. Changes require a new grant. Drafting starts no job and never shares a file with another worker.

For the square example, review the generated source. If it accepts integers 1 through 5 and writes `value.txt`, start the worker with `/node` if needed. Replace `DRAFT_ID` with the `d-…` identifier. The following grant allows five inputs and one replay.

```text
/grant squares @local --draft DRAFT_ID --interpreter /bin/sh --arg 1..5 --output value.txt --max-runs 10 --timeout 30
/run squares n=1..5 @local --expect value.txt
/save five
/run five
```

To request review of the same draft on another paired device, enter `/send squares @arch n=1..5 --draft DRAFT_ID`. The recipient chooses its own interpreter and independently approves the source. For inputs that span several files, [share a snapshot](../strata/README.md#share-with-another-device).

## Hand off to another device

This continues the [CPU walkthrough](../../docs/quick-start.md). The mission is `compare` and the run is `first`. For the [GPU walkthrough](../runtime/README.md#two-machine-setup), use `ffn` and `trial` instead. Run `sundancer node id` on each device to get its complete ID. Set `MAC` on the workstation to the Mac's ID, and `ARCH` on the Mac to the workstation's ID.

On the workstation, allow the Mac one Claude Code analysis call within the next hour. The worker needs access to its own logged-in CLI.

```sh
sundancer agent allow --peer "$MAC" --mission compare --agent claude --calls 1 --ttl 3600
sundancer agent list
```

On the Mac, reopen the run with `/watch first` and enter `/analyze @codex @arch/claude Which input had the largest gap?`. The equivalent shell command is below.

```sh
sundancer analyze --run first --results "${SUNDANCER_HOME:-$HOME/.sundancer}/results/first" \
  --agent codex --agent "claude@$ARCH" --question "Which input had the largest gap?"
```

To let the same workstation propose a plan, issue a separate grant on that workstation.

```sh
sundancer agent allow --peer "$MAC" --mission compare --agent claude --scope plan --calls 1 --ttl 3600
```

On the Mac, enter `@arch/claude @mission-compare Compare 1 and 2 MiB on both devices and collect benchmark.json`. Confirm the call, then review the proposed matrix. Escape cancels the proposal without starting jobs. The controller checks the selected grants again. A planning grant cannot run a program, read a result or spend an analysis call.

- Remote planning receives the goal and one mission's program catalog including aliases, platform, allowed parameters and output names. Select only grants whose names and argument choices you can share. Absolute path arguments are rejected. The catalog is limited to 32 KiB. A planner returns indices into this catalog, parameter values, repeats, mode and expected outputs. It cannot specify a command or change the retry budget.
- Remote analysis receives the question, run and mission identifiers, sample counts, up to 100 aggregate groups separated by stage, and the previous decision's status when applicable. Arguments and hardware labels can contain sensitive information. Inspect them before sharing.
- `/followup @arch/claude QUESTION` also passes the displayed excerpt from the same run, up to 1000 characters each for the previous question and summary. The CLI equivalent is `analyze --follow-up`. The excerpt itself may contain sensitive information. `/analyze` omits it. The handoff does not attach raw files, session IDs, private notes, credentials or previous error messages. `/history` and `/note` operate locally.
- The worker uses a fixed prompt and response schema for each decision type in a fresh work directory. The controller cannot supply a command, CLI flags, a session to resume, or a working path. Claude Code runs with tools disabled and strict MCP settings. Codex uses read-only mode, ephemeral execution and disables the shell tool for delegated calls. Unsupported CLI options can cause a failed call.
- The grant is scoped to the caller, its membership revision, mission, CLI and scope. The default scope is `analysis`. A new grant replaces the previous one for the same scope. Existing analysis grants retain their scope after an upgrade. Each launch reservation counts against the limit, including failures and uncertain results. `--calls` limits launches. The provider determines token usage and actual charges.
- A lost acknowledgment triggers receipt lookup only. If a result is uncertain, use `sundancer agent result --from "$ARCH" --id "$RECEIPT"`. Expired or revoked grants cannot read receipts. `sundancer agent revoke "$GRANT_ID"` blocks future access without terminating a turn already in progress.

## Quota and accounting

| Command | Effect |
| --- | --- |
| `sundancer quota show` | Read cached pools, resets, request counts, unresolved receipts and per-agent usage |
| `sundancer quota refresh` | Run a short-lived Codex app-server and request `account/rateLimits/read` over stdio |
| `sundancer quota claude-status` | Accept a Claude status-line JSON object on stdin and extract only the supported `rate_limits` fields |
| `sundancer quota record --help` | Inspect the explicit import interface for known observations |

The refresh path has a 30-second per-pool lease. It sends no inference prompt. Claude status-line ingestion is optional and does not edit CLI settings. The CLI's `rate_limit_event` can also supply window observations during normal use. Missing percentages stay unknown. A reset invalidates the old window and does not establish a new balance.

Pilot excludes exhausted pools, prefers known availability over unknown availability and uses the next relevant reset to rank small decisions. A short reset never clears an exhausted weekly window. Ties preserve the caller's order. A failed or quota-limited CLI can hand off to the next eligible candidate. Once submitted, an uncertain remote call stops the chain.

Set `SUNDANCER_CODEX_BIN` or `SUNDANCER_CLAUDE_BIN` to override executable paths. Use the same explicit non-default `SUNDANCER_CODEX_POOL` or `SUNDANCER_CLAUDE_POOL` on both devices when they share a subscription for that CLI. The worker and controller must inherit the setting. Otherwise, a remote agent has its own pool. Each pool keeps the newest observation for each window. Percentages are never added across devices.

The request counter is separate from token usage. Pilot writes a request record before a local launch attempt or remote submission. A rejected CLI can report no usage. An interrupted request can remain unresolved. Neither case proves that the request was free. `quota show` reports `requests.attempts`, `reported`, `unreported` and `unresolved`. The top-level `unresolved` list shows the 32 most recent pending records. The controller and delegate each record their side of the same request. Do not add their totals together. Earlier installations retain their original usage records. Request counts start when this feature is installed.

Check an interrupted remote request with `sundancer agent result --from "$ARCH" --id "$RECEIPT"`. Reading the original receipt settles missing usage at most once and never replays a decision. `turns` counts deduplicated usage records.

Token use comes from CLI events, independently of subscription percentages. The four counters separate ordinary input, cached reads, cache writes and output. Pilot subtracts both cache categories from Codex input and uses the separate fields from Claude Code. Reasoning tokens are already included in output. See the [Codex event fields](https://github.com/openai/codex/blob/main/codex-rs/exec/src/exec_events.rs) and [input breakdown](https://github.com/openai/codex/blob/main/codex-rs/codex-api/src/sse/responses.rs). The ledger deduplicates records and accounts for deltas from cumulative counters. Missing, null or incomplete usage counters stay unknown. A successful final Codex turn takes precedence over a transient retry event. Use the provider's billing records to check actual charges. Historical transcript scanning is disabled and no credentials are imported.

## Check the installed CLIs without a subscription

On macOS with `sandbox-exec` and both CLIs on PATH, build Sundancer and run `python3 dev/m6/cli.py` from the repository root. The test gives each CLI an empty home and restricts connections to a local server. The fixed replies exercise structured drafts, cache accounting and a handoff after an HTTP 429. The next request skips the exhausted CLI. Drafts stay unapproved. A separate test pairs two temporary workers over loopback QUIC. A Codex plan starts four samples of a known script after confirmation. Claude Code on the second worker handles analysis without receiving the original files. Both analyses leave the attempt count at four. The replies and token counts are synthetic.

See the [fixtures](fixtures/README.md), [handoff tests](../cli/tests/agent.rs), [local analysis tests](../cli/tests/pilot.rs), [Codex App Server reference](https://learn.chatgpt.com/docs/app-server) and [Claude status-line documentation](https://code.claude.com/docs/en/statusline).
