<!-- 每次发布就地替换「本次变更」一节，历史版本由 git log 与既往 Release 承载，本文件不累积。 -->
## 本次变更（v0.11.0）

**对外公开展示页 `/public`：免认证分享非敏感用量概览。**

- **脱敏聚合接口**：看板后端新增 `GET /v1/public/dashboard`，仅返回 KPI（不含主机数）、趋势、分时/日历热力图与模型/工具分布，服务端剥离主机列表、项目维度与会话明细，并忽略 `host`/`project` 查询参数防止探测。
- **鉴权门禁**：`dash.toml` 新增 `public_enabled`（默认 `false`），启用 `ui_token` 时默认仍受保护、显式开启才免鉴权；使用反向代理按路径鉴权（如 Nginx mTLS）时仅放行 `/public`、`/v1/public/dashboard`、`/assets/` 与 `/favicon.svg` 即可。
- **公开视图 UI**：新增 `/public` 只读页面，完整展示时间范围切换、Token/费用切换、KPI 卡片、趋势图、分时与日历热力图及模型/工具分布联动筛选，内置 `CST / UTC` 时区切换，移除管理导航、终端状态、项目/终端筛选、导出菜单与会话列表。

**从 v0.10.0 升级**：仅涉及看板查询与前端升级，采集端、ingest 协议（`schema_version = 1`）、数据库表结构、配置与接入 token 完全兼容，无升级先后顺序要求。

---

Linux x86_64 静态二进制（musl），不依赖宿主机 glibc / Node / Python。

本版本只提供 Linux x86_64。macOS / Windows / aarch64 尚未发布。

校验：

```bash
sha256sum -c SHA256SUMS --ignore-missing
```

用法见 [README](https://github.com/Huanfiy/ai-usage#快速体验)。
