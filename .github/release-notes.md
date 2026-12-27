<!-- 每次发布就地替换「本次变更」一节，历史版本由 git log 与既往 Release 承载，本文件不累积。 -->
## 本次变更（v0.10.0）

**长上下文阶梯计价（200k / 272k）：补齐超长上下文请求的准确费用估算。**

- **采集与协议**：`UsageBucket` 新增可选 additive 子集字段 `context_tiers`（固定切分 `200k` 与 `272k` 两档），顶层五项总量语义不变、`schema_version` 维持 1；单请求粒度采集源（Claude Code / Codex / Pi / Agy / Cursor）在聚合出桶时自动记录超阈值请求子集，`grok` 整轮聚合显式豁免不虚高。
- **价目与存储**：解析并随快照嵌入 LiteLLM 标准按量阶梯价（`*_above_200k_tokens` / `*_above_272k_tokens`，覆盖 GPT-5.4 / GPT-6.x、Gemini、Grok 等模型，同步刷新内置价目快照）；看板新增单张稀疏附表 `usage_bucket_tiers`，主表主键与活窗口保护不变，新旧采集端混用同一桶时若五项 token 相同且无阶梯字段自动保留既有阶梯。
- **查询全链路一致**：`summary`、`series`、`breakdown`、`distributions`、`activity`、`calendar` 与 `dashboard` 均按「基础价(总量) + 阶梯差额(子集)」计价。

**从 v0.9.0 升级**：**请先升级 `ai-usage-dash`，再升级 `ai-usage-agent`**；升级后磁盘上仍在的近期长上下文日志会随采集端首次同步自动增量回填阶梯数据（若反向升级，升级看板后可执行一次 `ai-usage-agent sync --full` 补算）。现有配置、接入 token 与历史数据库无需手工迁移。

---

Linux x86_64 静态二进制（musl），不依赖宿主机 glibc / Node / Python。

本版本只提供 Linux x86_64。macOS / Windows / aarch64 尚未发布。

校验：

```bash
sha256sum -c SHA256SUMS --ignore-missing
```

用法见 [README](https://github.com/Huanfiy/ai-usage#快速体验)。
