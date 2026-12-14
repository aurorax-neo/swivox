<p align="center">
  <img src="docs/images/readme-preview/hero.svg" alt="Swivox — 原生 Rust + GPUI 模块化 AI 客户端管理与额度监控中心" width="100%">
</p>

<p align="center">
  <strong>轻量原生宿主 · 模块化服务商插件中心 · 多服务额度监控与 5h 自动点火</strong><br>
  基于原生 Rust + GPUI 构建的 AI 客户端统一控制中心：按需安装 Codex、Antigravity、Gemini 官方插件或接入任意语言编写的第三方服务商插件。
</p>

<p align="center">
  <a href="https://github.com/aurorax-neo/swivox/releases"><img src="https://img.shields.io/github/v/release/aurorax-neo/swivox?style=flat-square&amp;color=6366f1&amp;label=release" alt="最新版本"></a>
  <a href="https://github.com/aurorax-neo/swivox/stargazers"><img src="https://img.shields.io/github/stars/aurorax-neo/swivox?style=flat-square&amp;color=e8b86d" alt="GitHub Stars"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-838da8?style=flat-square" alt="许可证 AGPL-3.0-only"></a>
  <img src="https://img.shields.io/badge/plugin%20api-v1%20stdio--rpc-10b981?style=flat-square" alt="Plugin API v1">
  <img src="https://img.shields.io/badge/built%20with-Rust%20%2B%20GPUI-4cc9f0?style=flat-square" alt="使用原生 Rust + GPUI 构建">
</p>

<p align="center">
  <a href="https://github.com/aurorax-neo/swivox/releases"><strong>下载最新版 ↗</strong></a> &nbsp; · &nbsp;
  <a href="#核心特性">核心特性</a> &nbsp; · &nbsp;
  <a href="#官方服务商插件与独立文档">各插件文档</a> &nbsp; · &nbsp;
  <a href="#开放插件生态欢迎编写第三方插件">编写第三方插件</a> &nbsp; · &nbsp;
  <a href="#快速上手">快速上手</a> &nbsp; · &nbsp;
  <a href="https://github.com/aurorax-neo/swivox/issues">反馈与交流</a> &nbsp; · &nbsp;
  <a href="README_EN.md">English</a>
</p>

**Swivox** 是全栈采用 **Rust + GPUI** 构建的原生 GPU 加速 AI 客户端管理与增强中心（无 WebView 内存开销，常驻内存约 50 MB）。主体解耦为纯净轻量宿主，统一提供**插件中心**、**Lamplighter（点灯人）**多服务额度监控与 5 小时窗口重置自动点火、**全局网络代理节点池**及 **AI Agent 缓存清理**；各服务商能力以独立版本插件形式按需下载、启停、升级与回退，无需篡改官方客户端安装包文件，且状态目录（`~/.swivox`）与本地端口（`58318–58321`）完全独立隔离。

---

## 核心特性

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>🧩 模块化插件中心与独立发版</h3>
      主体与各服务商插件各自拥有独立 SemVer 版本体系；支持从官方滚动仓库按需一键安装、启停、检查更新与手动回退历史版本，内置升级前备份与 <code>--stdio-rpc</code> 冒烟探活（异常自动回滚），关闭或卸载后立即释放后台进程。
    </td>
    <td width="50%" valign="top">
      <h3>🏮 Lamplighter（点灯人）额度监控与自动点火</h3>
      动态聚合所有已启用服务商插件及外部通道的实时配额，提供 <strong>5 小时窗口重置自动点火</strong>（动态选用低延迟可用模型、活跃时段控制、7d 耗尽保护、退避熔断与手动立即点火）、加权耗尽预测曲线、Bark / 飞书 / 钉钉 / Telegram / ntfy 告警推送及本地脱敏 <code>127.0.0.1:58318/mcp</code> 服务。
    </td>
  </tr>
  <tr>
    <td valign="top">
      <h3>🌐 全局代理节点池与免 TUN 隔离路由</h3>
      内置统一网络代理资源池与节点并发测速；宿主自身、各客户端实例、OAuth 登录及后台点火监控拥有各自物理隔离的代理槽位，支持单账号覆盖专属出口代理及免全局虚拟网卡（免 TUN）按进程定向代理。
    </td>
    <td valign="top">
      <h3>🛠️ 开放第三方插件协议（Plugin API v1）</h3>
      基于跨语言行分隔 JSON-RPC 2.0（<code>--stdio-rpc</code>），支持使用任意编程语言编写第三方服务商插件，直接复用宿主原生 GPUI 工作区面板、代理池、缓存清理与点灯人监控能力，支持本地包、HTTPS 直链及自定义插件源安装。
    </td>
  </tr>
</table>

---

## 官方服务商插件与独立文档

各官方插件均在「插件中心」按需独立安装，详细配置、接入模式与数据隔离路径请参阅对应插件的独立文档：

| 插件名称 | 插件 ID | 核心能力概览 | 独立文档 |
| --- | --- | --- | --- |
| **Codex** | `codex` | 多官方账号 OAuth 与实时配额、官方账号绑定 API、25+ 预设纯 API / 故障转移 / 模型聚合与协议转换代理、每模型上下文窗口（`deepseek-v4-pro[1M]`）、独立实例多开、会话 / MCP / Skills 管理、客户端增强与 `window.swivox` 用户脚本、5h 自动点火 | **[阅读 Codex 插件文档 →](docs/plugins/codex.md)** |
| **Antigravity** | `antigravity` | 个人与 Workspace 双通道 OAuth 多账号、三端点 5h / 7d 分组实时配额与等级识别、桌面版无感热切号与 IDE 切换、每账号独立设备指纹隔离与基线恢复、免 TUN 隔离代理启动、5h 分组自动点火 | **[阅读 Antigravity 插件文档 →](docs/plugins/antigravity.md)** |
| **Gemini** | `gemini` | Gemini 原生客户端与内置 Code Mode 多账号 OAuth、独立 5h / 7d 额度与积分实时监控、原生加密凭据直写免登录热切号与 `~/.gemini/` 同步、ProxyBridge 免 TUN 按进程透明代理与防 DNS 污染、内置官方 MCP 一键挂载与 Skills 仓库管理 | **[阅读 Gemini 插件文档 →](docs/plugins/gemini.md)** |

---

## 开放插件生态：欢迎编写第三方插件

我们非常欢迎社区开发者基于 **Swivox Plugin API v1** 为更多 AI 客户端、Agent 工具或自有服务编写并分享第三方插件！

- **不限编程语言**：只要可执行程序或脚本能够通过标准输入输出（`stdin` / `stdout`）收发行分隔 JSON-RPC 2.0 消息（Rust、Go、Node.js / TypeScript、Python 等皆可），即可接入；
- **开箱即用原生 UI**：无需编写前端界面，通过 `plugin.json` 声明功能开关即可直接使用 Swivox 原生 GPUI 账号卡片、配额进度条、自定义向导动作卡片、MCP / Skills 管理器与点灯人监控；
- **灵活分发与自动更新**：支持本地目录或 `.zip` 离线调试导入、HTTPS `.zip` 直链（带 SHA-256 校验）安装，或托管自定义 `index.json` 插件仓库源实现应用内一键检查更新与兼容版本回退。

👉 **完整协议规范、50 行最小可运行示例与仓库源配置请参阅：[第三方插件开发指南（Plugin API v1）](docs/plugins/plugin-development.md)**。欢迎在 [GitHub Issues](https://github.com/aurorax-neo/swivox/issues) 分享你的插件或交流接入方案！

---

## 快速上手

1. **安装并打开 Swivox**
   前往 [GitHub Releases](https://github.com/aurorax-neo/swivox/releases) 下载最新版安装包并启动 **Swivox**。
2. **按需安装服务商插件**
   进入左侧顶部的 **「插件中心」**，按需一键下载开启 **Codex**、**Antigravity**、**Gemini** 官方插件，或通过右上角 **「+ 安装第三方插件 / 插件源」** 导入社区插件。
   > 从早期单体版本升级的用户无需重新配置：原有的本地账号凭据、供应商配置、代理池与点灯人历史记录均完好保留，安装对应插件后即自动无损恢复。
3. **管理账号、代理与自动点火**
   在对应插件工作区添加或导入账号、分配代理节点并一键启动或切换客户端；前往左侧 **「点灯人」** 即可统一查看所有已启用服务的实时额度曲线与 5 小时自动点火计划。

---

## 数据目录与隔离设计

Swivox 所有自有配置、插件沙箱、日志与本地服务端口均采用独立命名空间，可与其他工具安全共存：

| 数据项 | 默认位置 / 端口 |
| --- | --- |
| **Swivox 状态根目录** | `~/.swivox/`（可通过 `SWIVOX_STATE_DIR` 覆盖，含 `settings.json`、`network-proxies.json`、`ui-preferences.json`、`swivox.log`） |
| **插件安装、回退与专属数据** | `~/.swivox/plugins/installed/<id>/`、`~/.swivox/plugins/rollback/<id>/`、`~/.swivox/plugins/data/<id>/`、`~/.swivox/plugins/registry.json` |
| **Lamplighter 状态与历史** | `~/.swivox/lamplighter/`（含 `config.json`、`clients/<id>/state.json`、`clients/<id>/history/YYYY-MM-DD.jsonl`） |
| **Swivox 默认本地端口** | Lamplighter MCP `58318`（可选开启）、管理端单实例锁 `58319`、启动器锁 `58320`、本地协议转换代理 `58321`（可通过 `SWIVOX_PROTOCOL_PROXY_PORT` 覆盖） |

---

## 开发与构建

Swivox 工作区采用纯 Rust + GPUI 构建，配套零外部依赖的 Node 插件版本与打包治理脚本：

```bash
# 1. 查看主体与各官方插件独立版本矩阵并执行一致性校验
node scripts/plugin-version.mjs list
node scripts/plugin-version.mjs verify
node --test scripts/tests/plugin-tooling.test.mjs

# 2. 运行全工作区静态检查与自动化测试
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

# 3. 编译 Release 主体与官方独立插件二进制
cargo build --release --locked \
  -p swivox-gpui --bin swivox \
  -p swivox-plugin-codex \
  -p swivox-plugin-antigravity \
  -p swivox-plugin-gemini

# 4. 打包独立服务商插件归档（输出至 dist/plugins/）
node scripts/package-plugins.mjs --plugin all --bin-dir target/release
```

> 若修改了 `assets/inject/renderer-inject/` 下的注入脚本分片，请运行 `node scripts/assemble-renderer-inject.mjs` 重新组装 `assets/inject/renderer-inject.js`。

---

## 鸣谢与开源许可合规

### 1. 致谢（Credits）
- **[BigPizzaV3/CodexPlusPlus](https://github.com/BigPizzaV3/CodexPlusPlus)**（`AGPL-3.0-only`）：早期启动器、协议转换、模型目录生成与 Codex 渲染层增强机制衍生基础。
- **[longbridge/gpui-kit](https://github.com/longbridge/gpui-kit)** & **[zed-industries/zed](https://github.com/zed-industries/zed)**（`Apache-2.0`）：提供原生 GPU 加速界面框架 GPUI 与基础组件能力。
- **[jlcodes99/cockpit-tools](https://github.com/jlcodes99/cockpit-tools)**（`CC-BY-NC-SA-4.0`）：多官方账号 OAuth PKCE 登录管理、Token 自动续期、实时配额查询与网络代理工作流设计参考。
- **[lbjlaq/Antigravity-Manager](https://github.com/lbjlaq/Antigravity-Manager)** & **[DSDS-CMHL/EasyAntigravity](https://github.com/DSDS-CMHL/EasyAntigravity)**（`MIT`）：Antigravity 多账号 OAuth、配额查询、状态库凭据热同步、设备指纹隔离与免 TUN 代理启动参考。
- **[InterceptSuite/ProxyBridge](https://github.com/InterceptSuite/ProxyBridge)**（`MIT`）：Gemini 插件免 TUN 按进程透明代理与远程 DNS 防污染联动引擎。
- **[PosvdM/cpa-plugin-lamplighter](https://github.com/PosvdM/cpa-plugin-lamplighter)**（`MIT`）：Lamplighter（点灯人）多服务额度监控、5 小时窗口重置自动点火、加权趋势预测、告警推送与本地脱敏 `/mcp` 服务设计参考。
- **[MeteorNOX/DeepSeek-Balance-Whale-Widget](https://github.com/MeteorNOX/DeepSeek-Balance-Whale-Widget)**（代码 `MIT`）与 **[Yang-huai406/Codex-Whale-Public](https://github.com/Yang-huai406/Codex-Whale-Public)**：可选用量挂件相关代码与素材来源，详见 [上游 LICENSE](assets/inject/upstream/whale-widget/LICENSE) 与 [PROVENANCE.md](assets/inject/upstream/whale-widget/PROVENANCE.md)。

### 2. 许可证与声明（License & Disclaimer）
- **开源许可证**：本项目基于 [GNU Affero General Public License v3.0](LICENSE)（SPDX: `AGPL-3.0-only`）开源，完整第三方来源与许可声明见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
- **版权声明**：
  - `Copyright (C) 2026 BigPizzaV3 and contributors`（上游基础代码）
  - `Copyright (C) 2026 aurorax-neo`（Swivox 原生 GPUI 重构、模块化插件架构与新增实现）
- **免责声明**：OpenAI、ChatGPT、Codex、Google、Gemini、Antigravity 等相关商标与官方客户端归各自权利人所有，Swivox 为独立开源项目，与上述厂商无任何隶属或官方背书关系。

---

<p align="center">
  <img src="docs/images/swivox.png" alt="Swivox" width="52"><br>
  <strong>Swivox</strong> · Modular Native Rust + GPUI AI Client Hub.<br>
  <sub><a href="https://github.com/aurorax-neo/swivox">github.com/aurorax-neo/swivox</a> · <a href="LICENSE">AGPL-3.0-only</a> · <a href="THIRD_PARTY_NOTICES.md">Third-Party Notices</a></sub>
</p>
