# Gemini 插件文档（`swivox-plugin-gemini`）

> 返回 [Swivox 主文档](../../README.md) · 参阅 [第三方插件开发指南](plugin-development.md)

`swivox-plugin-gemini` 是面向 **Google Gemini** 原生客户端及其内置 **Code Mode** 的官方服务商插件，与 Antigravity 插件账号池及配额体系完全物理隔离，支持在「插件中心」独立下载、启停、升级与版本回退。插件提供原生 OAuth PKCE 多账号管理、独立 5 小时 / 7 天额度与积分监控、原生加密凭据直写免登录热切号、ProxyBridge 免 TUN 按进程透明代理托管以及 MCP / Skills 一站式管理。

---

## 核心能力一览

| 模块 | 功能说明 |
| --- | --- |
| **Gemini 原生 OAuth 多账号** | 采用官方客户端同源 OAuth PKCE `S256` 授权链路，支持多 Google 账号登录、手动回调解析、二次确认重新授权、弹窗编辑独立代理与备注、Token / JSON 导入及多选安全导出（`0600` 权限） |
| **独立 5h / 7d 额度与积分监控** | 通过原生 HTTP/2 gRPC 额度接口实时查询 Gemini 独立的 **5 小时** 与 **7 天** 窗口剩余百分比、重置倒计时、AI Credits 积分余额与订阅等级（如 Basic / Pro / Ultra），并原生同步至全局点灯人（Lamplighter）监控 |
| **原生加密凭据直写与会话热切** | 支持按客户端原生加密容器格式（AES-256-GCM）直接注入目标账号凭据并维护每账号独立的加密会话保险箱，配合实时 GAIA ID 身份核验与错号自愈，点击「切换并重启」即可免浏览器重登直达目标账号，同时自动同步 `~/.gemini/` Code Mode 凭据 |
| **ProxyBridge 免 TUN 按进程代理** | 针对官方客户端底层网络库强制忽略环境变量与系统代理（`CURLOPT_NOPROXY="*"`）的特性，深度集成开源 **ProxyBridge** 按进程透明代理引擎：无需开启全局 TUN 虚拟网卡、不改动系统 hosts、不与其他代理工具冲突，仅精准接管 Gemini 进程流量并支持远程域名解析防 DNS 污染，随客户端启停与切号自动托管及回收 |
| **禁止 Gemini 开机自启动守护** | 在「启动与免 TUN 代理」页提供一键禁止自启动守护：无需修改客户端签名包内容，自动锁止客户端防注册偏好、通过原生机制注销系统登录项并清理用户级外部自启项，且在每次启动、切号或停止客户端时持续防止反弹注册 |
| **MCP 服务器与官方预设挂载** | 可视化管理 `~/.gemini/config/mcp_config.json`（支持 `stdio` 与 `http` / SSE 传输协议新增、编辑、启停、JSON 导入），自动执行 `tools/list` 工具元数据探测、客户端本地缓存同步、内置 HTTP-Stdio 透明协议桥接与客户端启用开关同步，并支持一键挂载客户端内置的 5 个官方辅助 MCP 服务 |
| **Skills 技能仓库管理** | 可视化管理 `~/.gemini/config/skills/` 技能目录，支持自定义 GitHub 技能仓库源拉取、一键安装/启停/卸载及历史备份恢复 |

---

## 快速接入与多账号热切工作流

1. **添加账号与查询独立配额**
   - 进入 Gemini 插件「账号与配额」页，点击 **「OAuth 登录」** 完成浏览器授权（自动拉取该账号的订阅等级与 5h / 7d 实时配额）；
   - 可在账号编辑弹窗中为不同账号分配独立的代理池节点（切号时透明代理会自动热切换至该账号绑定的上游节点）。
2. **配置免 TUN 按进程代理（网络受限环境）**
   - 进入「启动与免 TUN 代理」页，按向导卡片 3 步指引选择上游 HTTP / SOCKS5 代理节点并启用 ProxyBridge 免 TUN 代理引擎；
   - 开启「随启动联动」后，每次启动客户端或切换账号都会自动按进程定向流量，停止客户端、关闭插件或退出 Swivox 时自动清理透明代理进程。
3. **一键免登录切换账号**
   - **切换并重启**：优雅停止当前客户端、校验并归档当前会话、注入目标账号原生加密凭据并同步 `~/.gemini/`，随后以目标账号对应的代理配置自动拉起客户端，直达已登录状态；
   - **仅写凭据**：仅更新激活账号并同步写入 `~/.gemini/` 与离线凭据，不打断正在运行的窗口。

---

## 网络代理槽位

Gemini 插件提供两个独立的代理槽位，支持在全局代理池中自由指派：

- **`gemini_app`（Gemini 客户端代理）**：用于客户端启动与 ProxyBridge 免 TUN 按进程透明代理定向（若当前激活账号配置了账号专属代理，则优先使用账号专属代理）。
- **`gemini_ignition`（Gemini 额度监控代理）**：专用于后台拉取 Gemini 独立 5h / 7d 配额与点灯人定时轮询。

---

## MCP 工具同步与使用说明

1. **工具元数据同步与重启生效**
   - Gemini 客户端在启动时从本地工具缓存加载直连 MCP 工具定义（`tools/list` 名称、描述与 Base64 编码的参数 Schema 数据）。在 Swivox 中新增、编辑或开启 MCP 服务器时，插件会自动探测工具清单、写入客户端本地缓存并同步启用开关；若配置时目标服务尚未启动，启动服务后点击 **「同步工具」** 或 **「同步并重启生效」** 即可完成注入。
2. **Stdio 与 HTTP / SSE 双协议原生兼容**
   - 插件在保持 `~/.gemini/config/mcp_config.json` 标准格式（供内置 Code Mode 直接读取）的同时，会自动为 `http` / SSE 类型的 MCP 服务器挂载内置的 `--mcp-http-stdio-bridge` 协议桥接器（自定义请求头通过环境变量安全透传，兼容 `application/json`、`text/event-stream` 流式事件及会话过期自动重握手），使客户端主对话与 Code Mode 均可无缝调用本地或远端 HTTP MCP 服务。
3. **会话调用与 `@` 工具提及**
   - 同步并重启客户端后，**新建对话**即可将所有已启用 MCP 工具直接注入模型上下文供自动调用，也可在输入框中输入 `@` 唤出工具提及选择器进行指定调用（已打开的旧会话标签页不会热加载新接入的工具，建议新开会话使用）。

---

## 数据存储与隔离路径

| 数据项 | 默认路径 |
| --- | --- |
| Gemini 插件独立账号池与代理状态 | `~/.swivox/plugins/data/gemini/accounts.json` |
| 每账号加密会话保险箱 | `~/.swivox/plugins/data/gemini/app-sessions/<account-id>/` |
| ProxyBridge 托管运行态与配置 | `~/.swivox/plugins/data/gemini/swivox-gemini.pbprofile`、`proxy-bridge-state.json` |
| Code Mode 同步凭据目录 | `~/.gemini/` |
| MCP 与 Skills 配置目录 | `~/.gemini/config/mcp_config.json`、`~/.gemini/config/skills/` |
| 已安装插件包与回退槽位 | `~/.swivox/plugins/installed/gemini/`、`~/.swivox/plugins/rollback/gemini/` |
