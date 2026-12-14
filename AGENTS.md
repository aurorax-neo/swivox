# AGENTS.md

本文件为 Swivox 的工作规范，指导 agent 在本仓库工作。

## 项目概述

本仓库是用户自己的 [Swivox](https://github.com/aurorax-neo/swivox) 仓库。自 `v0.3.0` 起采用**轻量原生宿主 + 独立服务商插件中心（`--stdio-rpc` Plugin API v1）**架构：

- **Swivox 主体宿主**：提供插件中心（按需安装、启停、独立发版升级、冒烟自检与历史回退，开放支持任意语言编写的第三方服务商插件）、**Lamplighter（点灯人）**多服务额度监控与 5 小时窗口重置自动点火（动态选用低延迟可用模型、Bark / Webhook 推送及本地 `/mcp` 服务）、全局网络代理节点池以及 AI Agent 缓存清理。
- **官方独立服务商插件**：
  - `swivox-plugin-codex`（[文档](docs/plugins/codex.md)）：Codex 多官方账号管理与配额查询、官方账号绑定第三方 API、纯 API / 聚合供应商切换、独立多开、按模型粒度配置上下文窗口与自动压缩阈值（`model_catalog_json`，如 `deepseek-v4-pro[1M]`）、MCP / Skills / 会话管理与客户端增强；
  - `swivox-plugin-antigravity`（[文档](docs/plugins/antigravity.md)）：Antigravity 双通道 OAuth 多账号、三端点 5h / 7d 实时配额、桌面版无感热切号与 IDE 切换、设备指纹隔离、免 TUN 代理启动与 5h 分组自动点火；
  - `swivox-plugin-gemini`（[文档](docs/plugins/gemini.md)）：Gemini 原生客户端与内置 Code Mode 多账号 OAuth、独立 5h / 7d 额度与积分监控、原生加密凭据直写免登录热切号与 `~/.gemini/` 同步、ProxyBridge 免 TUN 按进程透明代理托管及内置官方 MCP / Skills 管理。
- **第三方插件开发规范**：见 [docs/plugins/plugin-development.md](docs/plugins/plugin-development.md)。

## 仓库结构

- `crates/swivox-plugin-api/` — 跨进程插件清单契约、SemVer 兼容矩阵、通用 DTO 与 `--stdio-rpc` JSON-RPC 2.0 服务端
- `crates/swivox-core/` — 核心 Rust 库（插件安装器与工作进程池、Lamplighter 引擎、代理节点池、配置生成、catalog 解析、协议代理、数据模型）
- `crates/swivox-plugin-codex/` — Codex 独立服务商插件（产生物理二进制 `swivox-plugin-codex`）
- `crates/swivox-plugin-antigravity/` — Antigravity 独立服务商插件（产生物理二进制 `swivox-plugin-antigravity`）
- `crates/swivox-plugin-gemini/` — Gemini 独立服务商插件（产生物理二进制 `swivox-plugin-gemini`）
- `crates/swivox-backend/` — 纯 Rust 业务服务、命令集、中英 i18n 与 UI 规则层
- `apps/swivox-gpui/` — GPUI 原生桌面管理应用（产生物理二进制 `swivox` 与 `swivox-legacy-shim`）
- `apps/swivox-launcher/` — Codex 进程启动、单实例唤醒与协议代理守护
- `crates/swivox-data/` — 数据持久化与会话 SQLite 管理
- `assets/` — 编译期嵌入的注入脚本与模型元数据
- `scripts/` — 插件版本治理（`plugin-version.mjs`）、插件归档打包（`package-plugins.mjs`）、安装包打包与渲染脚本组装工具
- `plugins/` — 官方插件仓库索引目录（`plugins/index.json`）
- `site/` — 项目静态官网（由 `pages.yml` 部署）
- `docs/` — 项目文档、各插件独立文档（`docs/plugins/`）、调研与设计方案

## 关键代码位置

- 插件协议与契约：`crates/swivox-plugin-api/src/{lib.rs, rpc_server.rs, semver.rs}`
- 插件安装器、注册中心与进程池：`crates/swivox-core/src/{plugin_installer.rs, plugin_registry.rs, plugin_runner.rs}`
- 插件中心与通用插件界面：`crates/swivox-backend/src/plugin_commands.rs`、`apps/swivox-gpui/src/views/{plugin_center.rs, gemini_accounts.rs, gemini_enhance.rs, gemini_mcp.rs, gemini_skills.rs}`
- 数据模型与配置生成：`crates/swivox-core/src/settings.rs`（`RelayProfile`）、`crates/swivox-core/src/relay_config.rs`（`apply_context_limits_to_config` / `apply_relay_profile_to_home_with_switch_rules`）、`crates/swivox-core/src/model_catalog.rs`
- 前端模型窗口表：`apps/swivox-gpui/src/views/relay.rs` 与 `crates/swivox-backend/src/phase3_rules.rs`
- Antigravity 核心与插件：`crates/swivox-core/src/antigravity/`、`crates/swivox-plugin-antigravity/src/lib.rs`、`apps/swivox-gpui/src/views/{antigravity_accounts.rs, antigravity_enhance.rs}`
- Gemini 插件核心：`crates/swivox-plugin-gemini/src/{lib.rs, accounts.rs, argo_crypt.rs, session_vault.rs, proxy_bridge.rs, quota.rs, oauth.rs}`
- Lamplighter 核心与界面：`crates/swivox-core/src/lamplighter/`、`crates/swivox-backend/src/lamplighter_commands.rs`、`apps/swivox-gpui/src/views/lamplighter.rs`

## 安全规则

- 禁止批量删除、rm -rf、rmdir /s
- 删除只能单个文件，删除前确认
- 禁止 sudo、提权、curl | bash
- 禁止泄露密钥、.env、auth.json、config.toml 凭据
- 不擅自改 Cargo.toml、package.json、.gitignore（除非任务必需）

## 命令执行

- 不运行未知脚本、不擅自装依赖
- 测试用 cargo test，不另起工具链

## 编码规范

- 对话用中文，代码可用英文，注释尽量中文
- 保持现有代码风格统一（Rust 标准、GPUI 组件化）
- 状态根目录统一使用 `~/.swivox/`（含 `user_scripts`、`lamplighter`），本地默认端口为 `58318`（可选 MCP）/ `58319` / `58320` / `58321`，与上游 `codex++` 完全隔离
- 改动隔离 + opt-in，不破坏现有 per-profile 单值行为
- 不做需求外的操作

## 拓展接口约定

`window.swivox` 是开放给第三方用户脚本的接口层（`assets/inject/renderer-inject/91-extension-api.js`）。
改动这里要遵守：

- **已发布的类名与 `swivox.constants` 不再更名**，新增用新名字。第三方脚本按字面量依赖它们。
- **路由默认不开放**。`swivoxExtensionRoutes` 是白名单，新增路由时要显式决定是否放给拓展；
  `/settings/set`、`/delete` 这类写能力不开放。契约测试会守住这条。
- **注册表持久、DOM 瞬态**。消费方不能缓存 DOM 引用，每次重建都要从注册中心读数据。
  见 `01-registry.js` 顶部的生命周期说明。
- **扫描调度**：拓展插入的节点必须带 `data-swivox-ext` 属性，否则会触发自喂扫描循环
  （issue #1960）。选择器按「有归属/无归属」两档登记，不要按脚本逐个登记，会耗尽配额。
- 改分片后必须跑 `node scripts/assemble-renderer-inject.mjs` 重新组装产物。

## 测试约定

- 沿用现有 `#[test]` + tempfile 风格（见 `crates/swivox-core/tests/relay_config.rs`）
- 断言读 config.toml 文本，如 `assert!(config.contains("model_catalog_json"))`
- 改行为要同步改/加对应测试

## 改完即构建启动（硬性要求）

每次改动完成、测试通过后，必须构建并启动本地实例，供用户在应用里实测：

1. `cargo build --release -p swivox-gpui --bin swivox`
2. 把 `target/release/swivox` 装入本地 `.app`（如 `dist/local-build-*/Swivox.app/Contents/MacOS/Swivox`），
   `codesign --force --deep --sign - <app>` 后 `open`，确认进程与 `manager.start` 日志正常，并通过自截屏走查界面视觉表现

不要在只跑完测试就交付；构建启动属于交付的一部分。

## 提交与合入

- 默认直接提交并合入 `main`。
- 仅在用户明确要求时创建 PR。
