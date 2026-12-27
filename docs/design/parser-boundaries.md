# 解析计入边界

本文约束已接入采集源「扫哪里、计什么、明确不计什么」。系统拓扑、ingest 契约与费用估算见 [architecture.md](architecture.md)。解析器内部算法以 `crates/parsers` 为准。

| 本文覆盖 | 本文不覆盖 |
| --- | --- |
| 已接入源的扫描根与计入规则 | 未接入源的实现方案 |
| 本项目自定的计入 / 不计与不做 | crate 拆分、缓存文件格式 |
| 重开某条边界前须满足的条件 | 工具日志格式的跟踪说明 |

后续若要把某条「不计」改成「计」，先改本文再改代码。边界以本文为准，不跟随外部统计工具的覆盖面或实现复杂度。

## 判定原则

定位是用量可见性，不是结算凭证。计入规则优先满足：

1. **数字不可虚高**：同一段 token 被父会话与子文件各计一次，会抬高看板费用估算；漏计一块增量可接受。
2. **单文件可解析**：每个 rollout / jsonl 独立出数。禁止为对齐父会话而引入跨文件索引、fingerprint 匹配或禁止增量尾读的第二套解析器。
3. **边界自洽**：扫根、字段与是否计入由本文给出；新增源的准入见 [architecture.md](architecture.md) 本阶段范围。

`cache_read` 与 `cache_creation` 必须分字段保留。Anthropic `cache_creation` 约基价 1.25×、`cache_read` 约 0.1×，单价差 12.5 倍，折进 `input` 后费用无法回补。Codex 无 `cache_creation`，该字段为 0。`total_tokens` 为五项之和（含 `cache_read` / `cache_creation`）。单次请求粒度的源（Claude Code / Codex / Pi / Agy / Cursor）在聚合出桶时按 `input + cache_read + cache_creation` 超过固定档线 `200k` / `272k` 附带 `context_tiers` 子集；Grok 仅输出整轮聚合，明确不填 `context_tiers`，避免短请求误判高档导致费用虚高。

桶时间按 UTC 半小时对齐。Claude / Codex / Grok / Pi / Agy 的主机身份由 ingest token 派生，不进入解析维度。Cursor 是账号级源：解析器带上 `account_hash`，ingest 改写为 `acct:<hash>`。

## 已接入源

某一源失败不影响其它源。扫描根可通过 `AdapterEnv` 与对应环境变量覆盖；采集端默认跟环境变量与 `$HOME`，不另开第二套 Home，除非产品增加显式开关。

### Claude Code（`claude-code`）

**扫描根**：`~/.claude`、`$CLAUDE_CONFIG_DIR`、带 `projects/` 或 `transcripts/` 的 `~/.claude-*`。

**计入**：`projects/` 出 token 与 session；`transcripts/` 只补尚未在 `projects/` 出现的 session，不计 token。同一 `session_id` 多副本按体积与 mtime 取最完整一份。只从 `type=assistant` 且带 `message.usage` 的记录取 token；`message.id` + `requestId`（否则 `uuid`）去重，保留用量更大的一条。

**不计**：Claude Desktop Cowork 在 Electron user-data 下的 `local-agent-mode-sessions/**/.claude`。该路径属于 GUI 私有目录，不并入 `~/.claude` 扫描。

### Codex（`codex`）

**扫描根**：`$CODEX_HOME/sessions/` 与 `archived_sessions/`（缺省 `~/.codex`）。同一 `session_id` 在 live / archive / 多 root 下只留最完整一份物理文件。

**计入**：普通 rollout 的 `event_msg` / `token_count`。优先 `last_token_usage`，否则对 `total_token_usage` 做非负 delta；累计 `total_tokens` 未变则跳过。`input` 扣除 `cache_read`，`output` 扣除 reasoning。

**不计 token、仍出 session**：首条 `session_meta` 标明 fork 或 sub-agent 的文件——`forked_from_id` 有值，或 `thread_source` / `source` / `parent_thread_id` 表明 sub-agent。此类文件含父会话复制历史；本阶段不把复制段与子会话自身增量拆开，因此整文件不产生 Bucket。父会话文件仍按普通规则计入。看板可能看到子会话条目，其用量为 0。

**不做**：跨文件 replay 拆分（按 payload fingerprint 对齐父会话、对全部 session 建索引再裁子文件、对 fork / sub-agent 文件禁止增量尾读）。与「单文件可解析」冲突。

### Grok（`grok`）

**扫描根**：`$GROK_HOME/sessions/<encoded-cwd>/<session-id>/`（缺省 `~/.grok`）。token 来自 `updates.jsonl` 的 `turn_completed.usage`；`modelUsage` 非空则按模型拆。`input` 扣除 `cache_read`，`output` 扣除 reasoning；`cacheCreationTokens` 写入 `cache_creation_input_tokens`，不折进 `input`。

**计入**：普通会话（无 `session_kind` 或非 `subagent`）的 `turn_completed.usage`。父会话 `usage` 已含子用量。

**不计 token、仍出 session**：`summary.json` 的 `session_kind == "subagent"`。此类目录与父会话同级；本阶段不读父目录 `subagents/` sidecar，也不按 fingerprint 从父用量里拆子增量，因此整目录不产生 Bucket。父会话文件仍按普通规则计入。看板可能看到子会话条目，其用量为 0。

**不计**：encoded cwd 超长时 group 目录 sidecar `.cwd`。有 `summary.json` 的 `info.cwd` 或 `git_root_dir` 时不依赖该文件。未出现真实超长路径前不增加扫描分支。

**不做**：跨文件 replay 拆分（按 fingerprint 对齐父会话、从父用量减去子增量）。与「单文件可解析」冲突。

### Pi（`pi`）

**扫描根**：默认 `~/.pi/agent/sessions/`，递归读取 JSONL；`PI_CODING_AGENT_DIR` 改为该目录下的 `sessions/`，`PI_CODING_AGENT_SESSION_DIR` 直接指定会话目录（优先于前者）。`AdapterEnv` 显式路径优先于进程环境，session 目录优先于 agent 目录。`--session-dir` / `--session` 放在其它位置的日志须给采集端配置对应环境变量；daemon 须在其服务环境设置，不能依赖启动 pi 的终端环境。无落盘的 `--no-session` / SDK 内存会话不计。

**计入**：支持 session format v1–v3。首行 session header 提供 `id` 与 `cwd`，项目只取 cwd 的目录名。同一 session ID 的多份物理文件按体积、mtime 取最完整一份。遍历整个文件（包括 `/tree` 离开的分支和压缩前历史），只从顶层 `message` 的 assistant `usage` 取单次请求用量，直接累加、不做累计 delta。单文件按 entry `id` 去重，保留用量较大者；v1 无 entry ID 时按物理位置区分。时间优先 entry 的 ISO 时间，缺省用 message 的 Unix 毫秒时间。

`input` / `cacheRead` / `cacheWrite` 分别直接映射 input / cache_read / cache_creation，input 不再扣缓存；`reasoning` 是 `output` 的子集，缺省 0，并限制在 `0..output`，从 output 中扣除后分字段保留。`cacheWrite1h` 是 cacheWrite 的子集，不额外相加；`totalTokens` 不参与累加，total 按归一化五项重算。模型优先 `responseModel`，缺省 `model`，不使用当前进程模型标记历史。忽略 `cost`，仍由看板估价。错误 / 中止消息保留已报告的非零 usage，`pending` 不计 token，全零 usage 不出桶。

**摘要**：顶层 `compaction.usage` 与 `branch_summary.usage` 计入，但未携带可靠模型归属，统一记 `model = unknown`，不借用当前模型估价。`tokensBefore` 是上下文大小，不计用量；不递归读取 `retainedTail`、`details` 等历史副本。Session 的消息数、时间只取 user / assistant / toolResult 消息，不将摘要、模型切换或 custom 记录算成对话消息。

**不计 token、仍出 session**：header 的 `parentSession` 非空（fork / clone / 其它派生会话）整文件不计 token，包括派生后新增请求，避免复制历史重复计入。普通会话中 `provider == "cursor-agent"` 的 assistant 消息也不计 token，仍保留会话时间与消息数；该规则不随 Cursor 账号是否启用改变。

**不计**：`toolResult.usage`（可能聚合另行落盘的子 agent 用量）、任意扩展私有统计、正文估算。没有 usage 的请求不猜 token。完整行损坏时跳过并告警，未换行的末尾记录留待下一轮；文件截断、重写或缓存算法变更后重新解析。工具目录始终只读，缓存只落本项目数据目录。

**不做**：跨文件 replay / 子 agent 对齐，不拆分 fork 的复制段与自身增量，不安装 hook，不拦截网络请求；因此不保证与 Pi `/session` 的汇总完全相同。

### Agy（`agy`）

**扫描根**：默认扫描 `~/.gemini/antigravity-cli`、`~/.gemini/antigravity`、`~/.gemini/antigravity-ide` 及 `~/.gemini/antigravity-*` 中含 `brain/` 子目录的根；`AGY_HOME` 单独覆盖扫描根，未处于 agent 子进程内（无 `ANTIGRAVITY_AGENT`）时的 `ANTIGRAVITY_APP_DATA_DIR` 补充为扫描根。`AdapterEnv` 显式路径（`agy_dirs` / `agy_home`）优先于进程环境。读取各根 `brain/<conversation_id>/.system_generated/logs/transcript.jsonl`，同一 `conversation_id` 在多根下按体积、mtime 取最完整一份。

**项目归属**：按根只读读取 `cache/conversation_metadata.json`（`summary.WorkspaceURIs`）与 `history.jsonl`；仅当 `conversation_summaries.db` 不存在 `-wal` / `-shm`（已干净关闭）时才以 `immutable=1` 只读打开，活跃数据库直接跳过以免 SQLite read-mark 写 `-shm`；未在索引登记的子 agent 沿 `parent_conversation_id` 或 `SYSTEM_MESSAGE` 的 `sender=<parent>` 继承父对话项目，其余记 `unknown`。`file://` URI 按 UTF-8 解码并始终取目录名，裸路径不经 URI 解码；每条记录的项目归属在首次尾读解析时按当时的可用元数据固化，不因后续元数据出现回写已缓存历史，避免同一用量跨 `project` 维度重复入账。

**计入**：遍历 `transcript.jsonl`（与 `transcript_full.jsonl` 用量字段等价，只读前者以避开截断前的大字段），按行尾 `\n` 增量尾读并做前缀 hash 校验。仅从 `PLANNER_RESPONSE` 提取用量：`input_tokens` / `output_tokens` / `cache_read_tokens` 分别映射 input / output / cache_read（`input_tokens` 已不含缓存，不再扣除）；可选字段 `cache_creation_tokens` / `cache_write_tokens` 映射 `cache_creation`，可选字段 `reasoning_tokens` / `thinking_tokens` 按 `0..output` 从 output 中扣除并分字段保留，缺省均为 0；`total` 按归一化五项重算。`DONE` / `CANCELED` 等非零用量计入，`RUNNING` / `PENDING` 与全零用量不出桶。模型取 `model`，缺省记 `unknown`。以 `(type, step_index, created_at)` 去重并保留较大用量：同时间戳重复落盘只计一次，`/rewind` 回退重跑因时间戳不同保留每次真实调用。子 agent 与 Swarm 成员各自独立落盘且不与父对话重复，全部计入。Session 消息数与时间取 `USER_INPUT` / `PLANNER_RESPONSE` / `GENERIC`（不计 `SYSTEM_MESSAGE` / `ERROR_MESSAGE`）。

**不计 token、仍出 session**：去除 `<SYSTEM_MESSAGE>` 外壳后、排除 `[Message]` 子 agent 正文的分支通知（`<fork_notice>\nThis conversation was branched from a previous conversation` 或 `Branched from conversation \`` 开头）整文件不计 token，避免把随轨迹复制的父对话历史重复计入；仍保留会话时间与消息数。因 `transcript.jsonl` 无文件头级分支标记，若分支标记晚于复制历史落盘并跨越采集周期，先前的复制段无法从看板撤回，本阶段不为此引入跨文件索引或内部 protobuf 解析。

**不做**：解析 `conversations/*.db` 内部 protobuf `gen_metadata`、跨文件拆分 fork 复制段与新增段、读取正文估算 token。完整行损坏时跳过并告警，未换行的末尾记录留待下一轮；文件截断、重写或缓存版本变更后重算。

### Cursor（`cursor`）

**扫描根**：本机 Cursor user-data 里的 `state.vscdb`（Linux `$XDG_CONFIG_HOME/Cursor/User/globalStorage/state.vscdb` 或 `~/.config/Cursor/…`；macOS Application Support；Windows `%APPDATA%\Cursor`）。可用 `CURSOR_STATE_DB_PATH` 覆盖。有该文件即视为已安装。只读打开，只取 `cursorAuth/accessToken` 与 `cursorAuth/cachedEmail`，禁止拷贝整库，禁止写回。

**采集为手动加入制**：解析器只采集已加入的账号（数据目录 `cursor-accounts.toml`，权限 0600）。IDE 登录只自动扫描并在面板展示，不自动加入采集；经「导入当前 IDE 登录」、粘贴 JWT / `WorkosCursorSessionToken`、或上传账号导出 JSON（只提取 `access_token` / `accessToken` 与邮箱）加入后才计入，不登录 IDE 也能采。采集严格使用加入时存储的那份 JWT，不跟随 IDE 换发、不自动覆盖；检测到 IDE 已换发时面板仅提示并提供手动「更新凭证」。无已加入账号时该源视为未启用（skipped，不算错误、不剪增量 state）。套餐消耗现拉 `GET cursor.com/api/usage-summary`，Bot/Sand 配额另走 `api2.cursor.sh` 原生 RPC `GetSandUsageStatus`（Bearer 原生 token；`type=web` 的网站 JWT 调不通，Bot 字段留空不算错误）。面板卡片 API / Auto / Bot 只标百分比，不带金额；另标一行「已用量 $x」= `plan.used` + `breakdown.bonus`：`used` 到 `limit` 封顶，之后的消耗累计在 `bonus` 里随用随涨，两者相加为本账期总消耗（随账期重置）。`limit` / `included` / `total` 与各百分比的分母不作展示；网页 Credits 卡的信用余额不采集。账号登录会话走 `GET /api/auth/sessions` 与 `POST /api/auth/sessions/revoke`（`type` 为数字枚举：WEB=1 / CLIENT=2 / MOBILE=10 / CHROME_EXTENSION=11），面板可查看并撤销；采集端自己那条由 JWT `time` 声明与 `createdAt` 同秒认出并标记，撤销它会使该账号采集 401，前端二次确认但不拦。会话撤销为服务端异步生效，只在本机面板操作，不经 ingest。本机面板在页面可见时每 60 秒主动拉取画在卡片上，不写入 secrets 文件；另由 agent 在 Cursor 同步周期拉取一次归一化快照（无凭证、无原始 JSON）随 ingest 上报，见 [architecture.md](architecture.md) 数据契约。套餐展示对与 IDE 同号的账号可用 IDE 实时 token（仅展示，采集凭证不受影响）。失败则卡片标异常并停止该账号自动拉取，手动刷新成功后恢复；页面不可见时不拉。v1 不调用 Cursor oauth 续期；JWT `exp` 约 60 天（从签发起算），401 后重新导入。

**计入**：`GET cursor.com/api/dashboard/export-usage-events-csv?strategy=tokens` 的全量 CSV。`Input (w/o Cache Write)` → `input`；`Input (w/ Cache Write)` → `cache_creation`（两列不相交，禁止折进 `input`）；`Cache Read` → `cache_read`；`Output Tokens` → `output`。`project = unknown`。五项全 0 的行跳过。`Cost` 忽略。每个桶带同一 `account_hash` / `account_label`（邮箱优先 `cachedEmail`，否则 JWT `email`，再否则短 hash）。CSV 禁止按滚动时间窗截断；每账号可设「统计起始」**固定 cutoff**（默认加入时刻，可改任意日期或全部历史），cutoff 前的条目不计入——固定点不会像滚动窗那样让桶反复进出 live 集。

**不计**：本地 `bubbleId`、`agent-transcripts`、session。不做 hook，不加采集开关。

**失败**：某一账号 401/403 记 warning（请重新导入），不拖垮其它账号；全部失败才 `skipped`（不入 `ok_sources`、不剪增量 state）。超时 / 5xx / 网络对单账号同样跳过。部分成功时只按成功账号的 `account_hash` 修剪 state。

## 未接入

新增采集源的准入写在 [architecture.md](architecture.md) 本阶段范围，不在本文展开实现。不追求全量 AI 编码工具覆盖。

## 重开条件

同时满足再改对应小节，否则保持本文：

| 边界 | 重开条件 |
| --- | --- |
| Codex fork / sub-agent 整文件不计 token | 目标机器上此类文件成为用量主体，且有对账级精度需求；实现仍须保持单文件可解析，或单独论证跨文件索引的维护成本 |
| Claude Desktop Cowork 扫描 | 存在以 Cowork 为主要日志位置的使用者，且扫描范围可限制在可枚举的 app-data 根下 |
| Grok subagent 不计 token | 父会话 `turn_completed.usage` 不再聚合子用量，跳过子目录会漏计 |
| Grok `.cwd` | 出现 summary 无 cwd、且 group 目录带 `.cwd` 的真实会话 |
| Pi 派生会话 / 工具 usage 不计 token | 存在可证明不重复的单文件增量标记或工具用量归属，且这部分成为用量主体 |
| Agy fork 派生对话不计 token | 存在可靠单文件边界可证明不包含父对话复制步骤，且分支后增量成为用量主体 |

重开后删除或改写本节对应行，不另留「已过时」段落。
