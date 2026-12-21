# Pilot · Agent 适配与额度

Pilot 每次需要推理时调用一次设备上的官方 CLI，汇报会话、Token 用量和额度观测。登录凭据留在各 CLI 中，Pilot 不读取。设计见 [Pilot](../../docs/pilot.md) 与[额度](../../docs/quota.md)。

- **Claude Code：** `claude -p --output-format stream-json --verbose --tools "" --json-schema <schema>`，提示词从标准输入传入，续接会话用 `--resume`。读取 `rate_limit_event`（状态、窗口类型、重置时间，只有返回了利用率才记百分比）和 `result`（结构化答案、用量、错误）。429、`rejected` 或额度类错误记为耗尽，登录失败等记为普通失败。
- **Codex：** `codex exec -s read-only --json --skip-git-repo-check --output-schema <file>`，续接用 `codex exec resume <id>`。读取 `thread.started`、最后一条 `agent_message`、`turn.completed` 的用量；`turn.failed` 中的 usage limit 记为耗尽，能解析出「try again at 7:51 PM」时记为下一个对应的本地时间，否则重置时间未知。`codex exec` 不提供额度百分比。
- **Quota Manager：** `pilot/pilot.db` 按额度池和窗口只保留最新一次观测，多台设备共用一个池时不叠加。窗口的重置时间过后记为未知，不当作已恢复；短窗口重置不会清除周限额。选择 Agent 时排除已耗尽的池，已确认可用的排在未知之前；小任务优先用即将重置且仍有余量的窗口。
- **Token 记账：** 按原生记录标识去重。累计型来源只计相对上次的增量，重放和历史补录不会重复计数。

可执行文件和额度池名可用 `SUNDANCER_CLAUDE_BIN`、`SUNDANCER_CODEX_BIN`、`SUNDANCER_CLAUDE_POOL`、`SUNDANCER_CODEX_POOL` 覆盖。共用同一订阅的设备应使用相同的池名。

[事件样本](fixtures/README.md)中两份来自真实运行，其余按已知格式构造，尚未与真实的成功输出核对。
