<!-- 每次发布就地替换「本次变更」一节，历史版本由 git log 与既往 Release 承载，本文件不累积。 -->
## 本次变更（v0.8.0）

**采集端：新增 Agy 用量采集源。**

- 协议、解析器、采集面板与看板全面接入 `agy` 来源，支持增量尾行续读、活跃 WAL 跳过与 SQLite 只读访问、记录级项目归属冻结、`step_key` 去重及派生会话零计费识别。

**看板：支持全局显示时区切换与浏览器端更新价目表。**

- 设置页新增显示时区切换（CST UTC+8 / UTC，默认 CST，持久化到浏览器），统一趋势图、7×24 分时活跃图、会话列表、Cursor 账期页及设置页时间展示，并按所选时区对齐「今天」与自定义日期零点。
- 设置页「更新价目表」改由当前浏览器拉取上游 LiteLLM 价目并上传到看板，看板主机无需直连外网；内置 LiteLLM 价目快照同步刷新至最新。

**开发与运维：新增隔离 dev 沙箱与 `run.sh deploy` 通用部署入口。**

- `./run.sh dev` 一键启动隔离端口与临时目录的 `dash + agent` 沙箱并自动配对，退出即清理，不碰本机配置与主服务。
- 新增 `./run.sh deploy dash / local / pricing`，默认从 GitHub Release 拉取并校验 musl 包，远端目标通过 `AI_USAGE_DASH_HOST` / `AI_USAGE_DASH_URL` 环境变量注入。

**从 v0.7.0 升级**：因新增 `agy` 采集源，**请先升级 `ai-usage-dash`，再升级 `ai-usage-agent`**；旧版 dash 会软忽略未知来源（若反向升级，升级 dash 后需执行 `ai-usage-agent sync --full` 补报）。配置、接入 token 与历史数据继续有效，ingest schema 仍为 1。

---

Linux x86_64 静态二进制（musl），不依赖宿主机 glibc / Node / Python。

本版本只提供 Linux x86_64。macOS / Windows / aarch64 尚未发布。

校验：

```bash
sha256sum -c SHA256SUMS --ignore-missing
```

用法见 [README](https://github.com/Huanfiy/ai-usage#快速体验)。
