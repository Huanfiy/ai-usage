# AI Usage

采集端只读解析本机 AI 工具日志并增量上报；看板端接收多主机数据、落库、估算费用并内嵌 Web UI。两端为独立静态二进制，耦合是 ingest 协议与 agent 主动拉取的 join 接入。

[![CI](https://github.com/Huanfiy/ai-usage/actions/workflows/ci.yml/badge.svg)](https://github.com/Huanfiy/ai-usage/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Huanfiy/ai-usage)](https://github.com/Huanfiy/ai-usage/releases/latest)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Live Demo](https://img.shields.io/badge/demo-live-2ea44f)](https://usage.huanfly.com/public?range=today)

[在线预览（免认证只读看板）](https://usage.huanfly.com/public?range=today)

![看板：用量、费用估算、趋势、活跃热力图与多维分布](docs/assets/dashboard.png)

## 它做什么

- **只读采集**：解析本机日志，不上报 prompt、补全或源码
- **两套二进制**：`ai-usage-agent` 采集，`ai-usage-dash` 看板，可分开部署
- **多机聚合**：看板一台，各宿主机 agent 向外推送
- **多维可见性**：KPI 环比与缓存省钱估算、多模式趋势图、分时与日历热力图、四维分布联动筛选与 CSV/JSON 导出
- **费用是估算**：查询时叠加价目快照，不是账单

## 快速体验

从 [Releases](https://github.com/Huanfiy/ai-usage/releases/latest) 取 Linux x86_64 包（见下方安装），解压后：

```bash
./ai-usage-dash serve
./ai-usage-agent init --url http://127.0.0.1:3847
# 打印确认码；浏览器打开看板设置页批准
./ai-usage-agent daemon
```

浏览器打开 http://127.0.0.1:3847 。采集端本机面板在 http://127.0.0.1:3848 。

从源码开发用 `./run.sh dev` 一键启动隔离的看板与采集端一对（自动配对、不碰本机配置与运行中的主服务，退出即清理；改 UI 可加 `--ui`）。已装 user service 时用 `./run.sh agent reload` 更新重启，不要再开一条前台 daemon。全部命令见 `./run.sh help`。

## 安装（Linux x86_64）

当前发布只提供 **Linux x86_64 musl 静态二进制**，不依赖宿主机 glibc / Node / Python。其它平台尚未提供。

```bash
VER=0.11.0
BASE=https://github.com/Huanfiy/ai-usage/releases/download/v${VER}
curl -fLO "${BASE}/ai-usage-${VER}-x86_64-unknown-linux-musl.tar.gz"
curl -fLO "${BASE}/SHA256SUMS"
sha256sum -c SHA256SUMS --ignore-missing
tar -xzf "ai-usage-${VER}-x86_64-unknown-linux-musl.tar.gz"
install -m755 "ai-usage-${VER}-x86_64-unknown-linux-musl"/ai-usage-{agent,dash} ~/.local/bin/
```

包内 `deploy/` 有可选 systemd 单元；`ai-usage-agent daemon install` 会把二进制统一装到 `~/.local/bin` 并注册 user service。user service 跟随登录会话：无图形会话的服务器需 `loginctl enable-linger $USER`，否则开机不启动、登出即停止。Agent **不容器化**（必须读宿主机 `$HOME`）。看板可选 [deploy/Dockerfile.dash](deploy/Dockerfile.dash)。

## 说明

**采集源**：Claude Code、Codex、Grok、Pi、Agy、Cursor。Cursor 按账号幂等，不按机器累加。计入边界见 [docs/design/parser-boundaries.md](docs/design/parser-boundaries.md)。

**看板**：提供估算费用（含周期环比与按月折算）、Token 构成、Prompt 缓存命中与省钱估算、多模式趋势图（支持缩放与日柱下钻）、7×24 自适应分时热力图、半年/一年日历活跃图、四维分布联动筛选（模型附有效均价与效率透视）、可排序搜索的会话列表、全局显示时区（CST/UTC）、URL 状态同步、CSV/JSON 导出，以及独立的 Cursor 套餐页。

**自身文件**：只走 XDG（`~/.config/ai-usage`、`~/.local/share/ai-usage`），可用 `--config` / `--data-dir` 改。不写 `~/.claude`、`~/.codex` 等工具目录。

**看板暴露**：默认绑回环 `127.0.0.1:3847`。绑非回环须设 `ui_token`，或加 `--behind-proxy`。内置 `/public` 对外只读展示页（对应 `/v1/public/dashboard`），仅返回 KPI、趋势、分时/日历热力图及模型与工具分布，不含主机、项目与会话明细；配置了 `ui_token` 时须在 `dash.toml` 显式设 `public_enabled = true` 才放行，反向代理按路径鉴权时仅放行 `/public`、`/v1/public/dashboard`、`/assets/` 与 `/favicon.svg` 即可。

**费用**：查询时用构建期嵌入的 LiteLLM 价目快照（MIT）。快照随代码入库，`./run.sh build musl` 发版前自动刷新（也可直接运行 `scripts/update-pricing-snapshot.py`），看板运行不依赖外网。设置页点击「更新价目表」，由当前浏览器下载并上传到看板，看板主机无需访问外网。浏览器也不能访问上游时，可用「导入文件」上传已有的价目 JSON。两种方式都立即生效，无需重启。命令行仍可用 `ai-usage-dash pricing update` 从运行命令的主机下载，或用 `ai-usage-dash pricing import <file>` 导入文件。未知模型计入 token、排除出费用，并以 coverage 给出覆盖比例。细节见 [docs/design/architecture.md](docs/design/architecture.md)。

**多机**：看板部署到一台机器，各宿主机 agent 向外推送。同一采集端可同时向多个看板地址上报。

**升级**：新增采集源时先升级 dash，再升级 agent。旧 dash 会忽略未知来源；若反向升级，升级 dash 后须执行 `ai-usage-agent sync --full` 补报会话。

**开发与部署**：本机入口 `./run.sh`（含 `dev` / `build` / `test` / `deploy`；远端部署目标通过 `AI_USAGE_DASH_HOST` 与 `AI_USAGE_DASH_URL` 环境变量注入）。架构与约束见 [docs/design/architecture.md](docs/design/architecture.md)。

## 现状与后续

- [x] Linux x86_64 musl 发布
- [x] Claude Code / Codex / Grok / Pi / Agy / Cursor
- [ ] macOS / Windows / aarch64 发布
- [ ] 贡献指南与 Issue 模板
- [ ] SECURITY.md
- [ ] 英文 README
- [ ] crates.io

## 许可

[Apache License 2.0](LICENSE)。允许使用、修改与再分发；二次开发须保留版权声明与 `NOTICE`，并写明源自本项目。
