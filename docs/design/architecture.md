# AI Usage 系统架构

用量可见性系统：各宿主机上的采集端只读解析本机 AI 工具日志，归一化为统计后增量上报；独立部署的看板端接收多主机数据，落库、在查询时估算费用，并提供 Web 看板。两端为可独立发布的静态二进制，耦合是版本化 ingest 协议（`schema_version = 1`）与 agent 主动拉取的 join 接入。

定位是**可见性，不是结算凭证**。上报不含 prompt、补全、源码。

| 本文覆盖 | 本文不覆盖 |
| --- | --- |
| 双程序职责、部署拓扑、多主机身份 | crate / 模块拆分、表结构、CLI 细节 |
| 归一化数据契约与端到端数据流 | 解析器内部算法、UI 组件结构 |
| 费用估算在查询层的叠加方式 | 运维手册与发布流水线 |
| 宿主机污染边界与信任模型 | 未落地的采集源 |

需求中的「后端 / 前端」对应采集端 `ai-usage-agent` 与看板端 `ai-usage-dash`。

## 概念地图

```mermaid
mindmap
  root((AI Usage))
    采集端
      探测已安装工具
      只读解析日志
      两档整点对齐同步
      hash 增量上报
      本机回环配置面板
    看板端
      多主机 ingest
      按主机隔离存储
      查询时计价
      内嵌 Web UI
    契约
      schema_version
      Bucket / Session
      cache_read / cache_creation 分字段
      gzip + Bearer
      join 申请 / 领取
    约束
      不写工具目录
      不上报正文
      Agent 不容器化
      费用不是账单
```

## 系统全景

同一套二进制支持两种拓扑：本机看板只绑回环；集中看板放一台机器，各宿主机 agent 向外推送。同一采集端可同时向多个看板地址上报，各地址独立 ingest token 与增量 state；主机名与两档间隔为统一配置。Agent 必须读宿主机 `$HOME`，**不容器化**。看板可选容器，数据目录挂卷。

![系统全景：多宿主机采集，单看板聚合](assets/system-overview.svg)

| 程序 | 负责 | 不负责 |
| --- | --- | --- |
| `ai-usage-agent` | 发现已安装工具、只读解析、本地聚合成 Bucket / Session、增量上报、可选 user-level daemon 与本机配置面板 | 写入其它工具目录；上报 prompt / 代码；看板查询；估算费用 |
| `ai-usage-dash` | 鉴权接收、按主机落库、查询聚合、费用估算、内嵌静态 UI | 扫描宿主机 AI 日志；依赖 Postgres / Redis；运行时访问价目网站 |

默认看板地址 `127.0.0.1:3847`。绑定非回环地址时须设置 `ui_token`，或声明前面已有反向代理（`--behind-proxy`）。每个看板地址一把 ingest Bearer token；本机回环默认不强制 UI 登录。采集端填入看板 URL 后申请接入，看板设置页对照确认码批准，agent 轮询领取 token（dash 不主动连接宿主机、不下发配置）。采集端 daemon 另开本机面板（默认 `127.0.0.1:3848`），只绑回环，是配置主入口：看/改本机配置、增删看板地址（新地址全量同步，其后按地址增量）、管理 Cursor 采集账号（自动扫描展示、手动加入，采集严格用加入时那份凭证）。每个账号有账号级设置页：面板打开时的套餐用量自动刷新（可开关、可配周期）；登录会话逐条锁定（可信设备清单）与可开关、可配周期的会话监控——开启后 daemon 后台线程按周期核对该账号登录会话，自动撤销不在锁定清单里的会话（本采集端会话始终锁定），检测记录落 `cache/cursor-session-guard.json` 供排查。两档上报间隔按 Unix 钟面刻度对齐（5m → `:00/:05`，30m → `:00/:30`），不是上次同步后再等一段；启动后立刻同步一次；上报失败按退避重试、不推进钟面刻度。

## 数据契约

采集发生在宿主机。看板只接收**已归一化的统计**，不接收原始会话文件。

![双轨归一化：Bucket 用量窗与 Session 元数据](assets/data-contract.svg)

两条轨道用途不同：

- **Bucket**（30 min 窗）：费用与趋势的计量单元。维度为 `source × model × project × bucket_start`。`cache_read` 与 `cache_creation` 必须分字段——Anthropic `cache_creation` 约基价 1.25×、`cache_read` 约 0.1×，单价差 12.5 倍，合并入库后费用无法回补。无 `cache_creation` 概念的源（如 Codex）该字段为 0。可选附带 `context_tiers`（additive 子集字段，`schema_version` 仍为 1），仅当桶内存在单次请求上下文（`input + cache_read + cache_creation`）严格超过固定档线 `200_000` 或 `272_000` 时上报对应子集（`(200k, 272k]` 归 `200_000`，`>272k` 归 `272_000`）；顶层五项仍为桶总量，不影响活窗口保护与双向兼容。
- **Session**：活跃度与明细列表。时间、条数与 token 分项（与 Bucket 五项同口径），没有正文。`project` 仅为目录名；采集端可关闭上传，看板也可强制显示为 `unknown`。Cursor 无 session。Codex fork / sub-agent、Pi / Agy 派生会话仍出条目，token 为 0。
- **Cursor 账号套餐快照**（`cursor_accounts`，additive 可选字段，schema_version 仍为 1）：agent 在 Cursor 档同步时对每个已加入账号拉 `usage-summary` 与 Bot/Sand 配额，归一化成数字（API / Auto / Bot 百分比、本账期总消耗、账期、重置时刻、`fetched_at`）随 ingest 上报，不含凭证与原始响应；web 型凭证调不了原生 RPC，Bot 字段留空。dash 按 `account_hash` 只存最新一份（`fetched_at` 新者胜，多机上报自动收敛），在独立的 Cursor 页展示，不参与费用与趋势。卡片可归档：手动归档写 `archived_at` 落库（快照上报不解归档，只有归档之后的新用量桶自动恢复）；快照超过 `cursor_stale_days`（dash.toml，默认 7 天）未更新的账号在 UI 自动折叠到「已归档」区，来新快照即回活跃。Cursor 的 token 桶另有每账号「统计起始」固定 cutoff（默认加入时刻，可改全部历史），避免全量 CSV 过统计。

幂等按主机隔离（`host_id` 由服务端 token 映射，不取自 payload）：

- Bucket：`host_id | source | model | project | bucket_start`
- Session：`host_id | source | session_hash`

同一 session 文件被同步到多台机器时，各自计入所在主机，不做跨机去重。未知 `source` 软丢弃，不因单项未知而拒绝整批。正在增长的 30 min 桶遵循**活窗口保护**：库中已有更大 token 快照时，较小上报不覆盖。

## 身份与多主机

主机身份以 ingest token 派生的 `host_id` 为准。payload 里的 `hostname` 只作显示名，允许重复、允许改名。采集端同时上报本机 UTC 偏移（如 `+08:00`），供会话墙钟展示；账号行不带时区。两台都叫 `ubuntu` 的机器不会串数据。跨主机「汇总」只发生在查询层；删除或吊销某一主机不改写其它主机的行。

账号级源（目前仅 Cursor）例外：ingest 用校验过的 `account_hash` 把桶写到 `acct:<hash>`，同一登录在多机上报时落同一行，全机 `SUM` 只计一次。吊销或删除某台机器不删除该账号行。

![token 派生 host_id，hostname 仅显示](assets/identity.svg)

查询接口同一套：不传 `host` 为全主机汇总，传入则为单机视图。看板提供 KPI（含窗口内消息与时长合计）、时间范围、工具 / 模型 / 项目 / 主机筛选、趋势、四维分布、分时热力图（Bucket 小时格）、session 列表、主机上次同步，以及接入审批、吊销与删除。已吊销的主机可删除：清掉该机 token、主机行与其用量，其它主机与 `acct:` 行不动。另有独立的 Cursor 页（不挂时间范围与筛选）展示各账号最新套餐快照。

## 端到端数据流

安静机器上，content-hash 与本地 state 一致则不上报（0 字节；例外：已加入 Cursor 账号的机器在 Cursor 档会附带一个仅含套餐快照的小请求——快照是当前状态，不参与增量 hash）。成功批次才把 hash 写入 agent state。本地日志被删除时，只修剪 agent state，**不自动删看板历史**，避免解析短暂失败被当成「全量重传」。

```mermaid
flowchart LR
  logs[Claude / Codex / Grok / Pi / Agy 日志] -->|只读| parse[本机解析]
  cursor[Cursor：已加入账号的 CSV] -->|只读| parse
  parse --> norm[Bucket + Session]
  norm --> diff{相对本地 state<br/>content-hash}
  diff -->|未变| skip[不上报]
  diff -->|变化| push["gzip POST /v1/ingest"]
  push --> id[token → host_id]
  id --> store[幂等写入]
  store --> q[查询聚合]
  price[报价表] -.->|查询时叠加| q
  q --> ui[Web UI]
```

```mermaid
sequenceDiagram
  participant A as 采集端
  participant D as 看板端
  A->>D: POST /v1/ingest<br/>Authorization: Bearer token<br/>Content-Encoding: gzip
  D->>D: token → host_id<br/>不信 payload 自报
  alt 更大或新快照
    D->>D: 写入并计入该主机
  else 较小的活窗口
    D->>D: 保留已有快照（protected）
  else 未知 source
    D->>D: 软丢弃该项
  end
  D-->>A: ingested / protected / dropped
  A->>A: 成功项写入本地 content-hash
```

## 费用估算

采集端**不上报费用**。历史 token 行不因改价而重写。未知模型计入 token、排除出费用，并以 coverage 给出覆盖比例。这是估算，不是账单。

权威默认源为 LiteLLM 价目表（MIT）：构建期裁成精简快照并嵌入看板，`serve` 不依赖网络。快照由 `scripts/update-pricing-snapshot.py` 从 `https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json` 生成（GitHub raw 不通时回退 jsDelivr 镜像），随代码入库；`./run.sh build musl` 发版前自动刷新（CI 从已提交的快照构建，不刷新），所以发布产物自带当时的价目，看板主机不需要外网。价目表除基础五项外，仅保留标准按量长上下文阶梯（`*_above_200k_tokens` 与 `*_above_272k_tokens`），不解析 `batches / flex / priority / ultrafast / above_1hr` 及媒体阶梯；看板仅在单张稀疏附表 `usage_bucket_tiers` 中记录高档子集（不另建日汇总附表），查询时按「基础价(总量) + Σ(档位价 − 基础价)(高档子集)」叠加，模型无对应阶梯时差额自动为 0（`cache_savings_usd` 仍按基础价估算）。升级顺序建议先升看板再升采集端（反序升级后补算阶梯价可手动执行一次 `sync --full`）；新旧采集端混用同一桶时，若五项 token 完全相同且来包无 `context_tiers`，保留已有阶梯不被抹掉。

发版间隙只在手动操作时刷新，所有方式写同一份数据目录缓存：

- 设置页「更新价目表」由当前浏览器从 GitHub raw 下载（失败回退 jsDelivr），再 `POST /v1/pricing/import` 到看板；「导入文件」通过同一接口上传 LiteLLM 原始 JSON 或精简快照。看板验证并热替换价目表，无需出网或重启。
- `POST /v1/pricing/update` 仍可显式触发看板主机下载；它与导入接口共用更新锁。
- `ai-usage-dash pricing update` 在运行命令的主机上下载，`ai-usage-dash pricing import <file>` 从文件导入；CLI 写的缓存在下次启动时生效。

缓存的 `updated_at` 早于嵌入快照时忽略缓存，发版带来的新快照不会被某次手动刷新留下的老缓存盖住。费用按查询时的价目折算，所以刷新后历史数据一并重算。LiteLLM 没有的 Cursor 自有模型（Composer 2.5、Cursor Grok 4.5/4.6 及 Fast 档）用构建期嵌入的官方列表价补缺（`crates/dash/pricing/cursor-models.json`），不随 `pricing update` 刷新，随本仓库版本更新。再可选本地 override，后者覆盖前者。不做运行时爬官方价目页，不依赖 OpenRouter。

```mermaid
flowchart TB
  snap[嵌入快照 · 离线可用] --> merge[查询时价目表]
  cache[数据目录 pricing.json · 上游拉取或文件导入] --> merge
  cursor[嵌入 Cursor 自有模型价 · 仅补缺] --> merge
  over[pricing.override.json] --> merge
  tokens[已存 token 行] --> cost[估算 USD]
  merge --> cost
  cost --> out[费用 + coverage]
```

模型 id 两条独立管道，入库都保留原始 slug。查询展示与筛选只走展示名：去掉 effort / thinking（`xhigh`/`high`/`medium`/`low`/`max`/`thinking`）、渠道前缀 `cursor-` 与快照后缀 `-build`，Fast 档单独成项。计价只看原始 slug：先去 `anthropic/`、`openai/` 等前缀；`composer-*` / `cursor-grok-*` 只去掉 effort 后再匹配 Fast 与标准档，避免前缀误把 Fast 算成标准价，也不走展示折叠。匹配失败记入 uncovered，不中断查询。

## 部署拓扑

```mermaid
flowchart TB
  subgraph local [拓扑 A · 本机]
    la["ai-usage-agent"] -->|127.0.0.1:3847| ld["ai-usage-dash"]
    b1[浏览器] --> ld
    b1 -.->|127.0.0.1:3848 配置| la
  end
  subgraph remote [拓扑 B · 集中看板]
    a1[Host1 agent] --> sd["ai-usage-dash"]
    a2[Host2 agent] --> sd
    a3[HostN agent] --> sd
    b2[浏览器] --> sd
  end
```

- **拓扑 A**：看板绑回环，本机 agent 上报。接入走申请-审批-领取（本机也要人批）。`ai-usage-agent daemon` 提供本机配置面板。
- **拓扑 B**：看板一台、agent 多台。Agent 跑在用户会话里（可选 user systemd / launchd），不装 system 服务。各机自己的面板只在该机回环可开。看板可选 `deploy/Dockerfile.dash`（默认 `--bind 0.0.0.0:3847 --behind-proxy`），卷挂载数据目录。

## 污染边界与信任

对宿主机其它工具零写入；自身文件只走 XDG，或用 `--config` / `--data-dir` 整体搬迁。静态 musl 二进制不要求宿主机安装 Node / Python。不向各 AI 工具目录安装 skill。

![工具目录只读，自身文件走 XDG](assets/isolation.svg)

| 通道 | 鉴权 |
| --- | --- |
| ingest | 每机一把 Bearer token，可吊销；吊销后该主机无法再报。已吊销的主机可删除其用量 |
| join | agent 申请、人在看板批准、agent 领取；领取密钥绑定申请方。申请限流、10 分钟过期 |
| UI / 查询 | 回环默认开放；非回环须 `ui_token` 或反向代理 TLS |
| 公开展示页 | `/public` 与 `/v1/public/dashboard` 仅返回脱敏聚合数据（不含主机、项目与会话明细），忽略 `host`/`project` 过滤；启用 `ui_token` 时须在 `dash.toml` 显式设 `public_enabled = true` 才免鉴权，反向代理按路径放行即可 |
| agent 面板 | 只绑回环；Cursor 额外 JWT 只存在该机数据目录，不上报看板 |

## 本阶段范围

已接入的采集源：Claude Code、Codex、Grok、Pi、Agy、Cursor。各源扫描根、计入与明确不计见 [parser-boundaries.md](parser-boundaries.md)。某一源失败不影响其它源。

明确不做：
- 排行榜、设备码浏览器登录、往各工具写 `SKILL.md`
- MITM / 网络拦截计量
- Postgres 集群、多租户 SaaS
- 把 agent 放进 Docker 当作默认安装方式
