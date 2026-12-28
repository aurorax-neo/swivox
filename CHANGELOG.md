# Changelog

## 0.3.5 - 2026-12-28

- **修复插件中心线上拉不到 Gemini 等官方插件与目录缓存长期不刷新的问题**：
  - 修复冷启动与进入「插件中心」时跳过线上目录拉取的缺陷，为 `catalog-cache.json` 增加 15 分钟 TTL 与官方三插件（`Codex` / `Antigravity` / `Gemini`）完整性检查，冷启动无缓存、缓存过期或缺失官方插件时自动从线上拉取最新目录；
  - 修复 `legacy_placeholder_meta("gemini")` 仍声明仅支持 macOS 的问题，更新为 `macOS / Windows / Linux` 全平台并在冷启动无缓存时立即展示全部官方插件卡片，不再因旧版升级无 Gemini 本地数据而隐藏 Gemini 插件；
  - 升级插件安装与多端点拉取链路：`install_plugin_from_catalog` 在安装/更新前优先实时拉取最新线上目录（解决陈旧缓存导致旧版缺平台包或版本落后问题），支持 `plugins-catalog` → `raw.githubusercontent.com` → GitHub Contents API 自动补全缺失官方插件，并新增 `appSelfProxy = system` 下系统代理失效自动直连回退与脱敏错误诊断透出；
  - 修复显式点击「刷新目录 / 检查更新」在网络失败时静默回退旧缓存误报「已是最新版本」的缺陷；将 `.zip` 解压与安装移入 `spawn_blocking` 并将升级后 `plugin.ping` 冒烟超时放宽至 15 秒（改善 Windows Defender 首次扫描大体积插件的稳定性）。

## 0.3.4 - 2026-12-21

- **修复 Gemini 账号切换代理分裂、FST OAuth 登录与会话隔离问题（同步发布 `swivox-plugin-gemini v0.3.11`）**：
  - 修复 `"system"` 系统代理模式解析：在 macOS / Windows 上优先读取实时 OS 系统代理（`scutil --proxy` / 注册表）而非应用启动时继承的过期 `HTTP_PROXY` 环境变量，并补齐 macOS `SOCKSEnable` / `SOCKSProxy` / `SOCKSPort` 回退解析；
  - 对齐 `Gemini.app` PROD 原生 FST（Flexible Scope Token）浏览器 OAuth 流程（请求 `flexible-api` 根作用域并在 `refresh_token` 换取阶段按需下发 18 项 API 作用域，兼容旧版令牌 `invalid_scope` 自动无 `scope` 回退），解决切号/登录后 WebView 换取 Cookie 报 HTTP 400 的问题；
  - 新增 Gemini 代理环境预检诊断：在启动、切号与增强页实时探测本地代理端口可达性及 macOS 系统代理端口分裂冲突并给出明确告警；
  - 加固 Gemini 切号与会话生命周期：已绑定会话保险库的账号切号跳过钥匙串预热避免误弹窗，重新授权或更换 `refresh_token` 自动失效旧会话保险库，切号重启前同步水合已启用 MCP 工具缓存并清理 `Caches/com.google.GeminiMacOS/Gemini/<alias>/` 会话缓存，同时在 `SIGKILL` 后轮询确认旧进程完全退出。
- **精简宿主全局「关于」页版本展示**：
  - 移除全局「关于」页硬编码的 `Codex` 版本徽章，仅保留 Swivox 主体版本号，符合多服务商插件宿主定位。

## 0.3.3 - 2026-12-17

- **修复 Codex 供应商视图启动/切换仍自动登录官方账号的问题**：
  - 彻底隔离「供应商配置」与「官方账号」两条切换和启动入口：从「供应商配置」页切换、重新应用或独立多开纯 API 供应商时，自动净化持久化配置与实时 `auth.json` / `config.toml`（剥离残留官方 OAuth `tokens`、归一化 `auth_mode: "apikey"`、写入 `requires_openai_auth = false` 并清零当前激活官方号与钥匙串残留），即使有官方账号绑定了同一供应商，后续重启或重新应用也绝不会再次复活官登态；
  - 精简「供应商配置」视图界面：移除供应商卡片上的 `绑定: <email>` 徽章与编辑器内的官方账号绑定下拉框；当任意官方账号处于激活态时，供应商卡片不再误标「当前生效」，改为显示「切换使用」以清晰切入纯 API 模式；
  - 同步发布 `swivox-plugin-codex v0.3.2`，配套主体 `v0.3.3` 完整生效。
- **修复官方账号绑定第三方供应商且官方额度耗尽时无法对话的问题**：
  - 修复桥接 `/settings/get` 与渲染层额度门控策略判定：识别 `upstreamBaseUrl`、`activeRelayHasExternalApi` 与当前激活官方号绑定状态（`activeRelayBoundOfficialAccount`），解决 `RelayMode::PureApi` 协议转换供应商因 `apiKey`/`baseUrl` 留空而漏触发零额度解锁的问题；
  - 适配新版 ChatGPT / Codex 桌面端（`v26.1212+`）的 `rate-limit-status-pending` 查询键与 `premium_exhausted_at` 阻断字段，在官方额度归零但请求走绑定第三方 API 时准确放行发送并隐藏官方限额告警，同时保持 `spend_control` 与 `credits` 原样不被破坏。

## 0.3.2 - 2026-12-17

- **被拉起客户端与辅助进程系统权限独立归属（TCC 责任链解耦）与防僵尸回收**：
  - 新增原生进程责任解耦模块（`responsibility_spawnattrs_setdisclaim` + LaunchServices `--env` 隔离环境变量透传）：由 Swivox 拉起的 Codex 多开实例、Antigravity 桌面版与 IDE、Gemini 客户端及启动器、`ProxyBridge` 透明代理与外部 Stdio MCP 服务器在申请本地文件夹、自动化、日历/提醒或辅助功能权限时，系统授权弹窗均准确归属到**目标程序自身**，不再误归因到 Swivox；
  - 加固文件重定向描述符提升（`F_DUPFD_CLOEXEC >= 3`）、按子进程自身覆盖 `PATH` 解析裸命令及后台轻量回收线程，杜绝标准流碰撞、描述符泄漏与长期运行残留 `<defunct>` 僵尸子进程。
- **各插件增强页导航对齐、全链路代理凭据脱敏与英文国际化补齐**：
  - 所有标准服务商插件原「启动与免 TUN 代理」统一对齐至 Codex 同级**「扩展 → `<客户端> 增强` / `<Client> Enhance`」**分区与动态命名；
  - 代理节点池、客户端生效代理徽章、点灯人卡片及错误提示全面执行 `user:password@ -> ***@` 认证信息脱敏；
  - 补齐健康检查详情、实时运行徽章、账号扩展标签、插件生命周期提示与核心切号返回消息的英文翻译覆盖。
- **Lamplighter（点灯人）深度修复与准确性加固**：
  - **多窗口与长周期精准适配**：动态识别 Codex Free 等账号 30 天（`720h` / `30d`）配额窗口并在趋势图按实际存在窗口动态生成筛选按钮；修复夜间休眠时段对次日早晨后重置的活跃 5h 窗口误排期到 `start_hour` 的问题；
  - **动态点火模型与权重修复**：自动排除生图、音视频与世界模型（`banana` / `veo` / `lyria` / `chirp` / `music` / `video` / `genie`）；修复 Codex `Pro $100` / `Pro $200` / `Pro $500` 套餐权重二次解析幂等性及清除自定义权重后即时恢复默认权重；修复 `> 300s` 轮询间隔睡眠上限截断；
  - **冷启动即时水合、配置热生效与 `/mcp` 规范对齐**：支持冷启动从 `state.json` 即时还原各插件额度卡片、保存设置或切号点火后跨视图即时同步、被动响应头实时刷新内存与持久化窗口读数，以及本地 `/mcp` 对 JSON-RPC Notification 标准返回 `202 Accepted`。
- **三款官方独立服务商插件同步发版与 RPC 安全加固**：
  - `swivox-plugin-gemini v0.3.10`：修复慢速/挂起外部 Stdio MCP 探测缺少 `O_NONBLOCK` 阻塞 Tokio 线程问题，新增超时进程组强杀守卫、按条目自定义 `PATH`/`cwd` 解析命令、远程 HTTP MCP 代理透传与会话清理，以及 `GeminiAppLauncher` 有界退出等待；
  - `swivox-plugin-antigravity v0.3.1`：修复新实例启动时 CDP 端口占用误复用、`Auto` 目标重启误停非目标端、并发配额/切号状态覆盖与生命周期互斥锁；
  - `swivox-plugin-codex v0.3.1`：对齐点灯人单号显式代理槽位优先级与平台声明；`--stdio-rpc` 双端新增 32 MiB 单行帧上限保护，并将崩溃自动重拉起重试严格收敛至只读幂等方法。

## 0.3.1 - 2026-12-17

- **托盘常驻、开机自启动与任务栏图标体验全面修复**：
  - 重构多平台托盘初始化、可见性保活与开机登录自启注册：统一收敛自启命令行与注册表/启动目录/系统服务项路径同步，补齐 Linux 独立 GTK 托盘事件循环线程与 `.deb` 运行库兼容依赖，修复开启「启动时最小化到托盘」或开机自启时不显示托盘图标的问题；
  - 优化状态栏 / 托盘图标点击交互：统一为**左键直接打开 / 聚焦主窗口**、**右键（或辅助点击）弹出快捷菜单**，并移除状态栏按钮自定义子视图引用环；
  - 修复浅色任务栏下托盘图标颜色隐身与边缘发白问题：支持实时读取系统任务栏深浅色与主题色设置，动态执行单色图元高对比反色与 32bpp 预乘 Alpha（Premultiplied Alpha）抗锯齿渲染。
- **Gemini 插件（`swivox-plugin-gemini v0.3.9`）能力升级与稳定性加固**：
  - **修复客户端无法识别插件配置的 MCP 工具问题**：对齐客户端本地工具元数据存储规范（`inputSchemaJSON` 标准 Base64 编码与实验开关自动同步），内置零配置 **HTTP / SSE ↔ Stdio 协议桥接器**（支持 `Mcp-Session-Id` 会话保持、404 自动重握手与流式通知透传）以及自动 `tools/list` 探测水合；
  - **新增「禁止 Gemini 开机自启动」增强守护**：零安装包签名改动、零提权要求，通过客户端偏好锁止、原生登录项注销通知与用户级自启动条目安全清理，阻止客户端及其后台启动器开机自动驻留；
  - **MCP 编辑器与代理桥接加固**：支持含空格路径参数的引号转义无损往返与编辑态 ID 锁定，修复 `ProxyBridge` 日志前导空字节（`\u0000`）污染，收紧凭据与运行状态文件 `0600` 权限及代理 URL 脱敏，补齐英文界面卡片与操作提示翻译。

## 0.3.0 - 2026-12-14

> **老版本升级提示**：从 `v0.2.5` 及更早版本升级后，Swivox 主体已解耦为纯净轻量宿主，您原有的 `~/.swivox/` 账号凭据、代理池、供应商配置与点灯人历史数据**100% 原地保留零丢失**。升级启动后请前往左侧顶部的**「插件中心」**一键安装所需的官方服务商插件（`Codex` / `Antigravity` / `Gemini`），历史账号将自动无损接管恢复。

- **插件化架构重构与独立「插件中心」**：
  - 主体应用解耦为轻量宿主壳层，所有具体服务商能力抽离为基于行分隔 JSON-RPC 2.0（`--stdio-rpc`，Plugin API v1）的独立跨进程插件（`swivox-plugin-codex`、`swivox-plugin-antigravity`、`swivox-plugin-gemini`），主体与各插件拥有各自独立的 SemVer 版本号与独立发版流水线；
  - 新增「插件中心」：支持从官方滚动仓库目录（`plugins-catalog`）按需下载安装、启停、卸载、批量检查更新，支持第三方 `.zip` / URL / 自定义插件源导入及风险确认；
  - 内置升级备份与 `--stdio-rpc` 冒烟探活（`plugin.ping`）校验：升级异常自动回滚至上一可用版本，并支持在界面一键手动回退旧版及校验 `minHostVersion` / `maxHostVersion` 兼容区间。
- **全新 Google `Gemini` 官方服务商插件（`swivox-plugin-gemini`）**：
  - 支持原生客户端与内置 Code Mode 多账号 OAuth PKCE `S256` 登录、二次确认重新授权、弹窗编辑、多选安全导出（`0600` 权限 / 剪贴板）与 `~/.gemini/` 凭据同步；
  - 支持原生 HTTP/2 gRPC（`RobinService/GetUsageInfo`）独立 5 小时 / 7 天额度与 AI Credits 实时监控（与 Antigravity 配额物理隔离），原生接入点灯人（Lamplighter）实时监控并具备独立额度监控代理槽位；
  - 支持原生 `ArgoLib` AES-256-GCM 加密凭据直写热切号（主密钥仅驻留内存不落盘，配合实时 GAIA ID 身份校验与加密会话保险箱自愈，实现一键「切换并重启」免浏览器重登直达）；
  - 集成开源 `ProxyBridge` 免 TUN 按进程透明代理引擎（解决客户端内部 `CURLOPT_NOPROXY="*"` 忽略系统/环境变量代理的问题）：无需开启全局 TUN 虚拟网卡、不改动系统 hosts、不与其他代理工具冲突，支持按进程精准路由与防 DNS 污染，并在停用插件或退出应用时自动优雅回收隧道进程；
  - 支持 `~/.gemini/config/mcp_config.json` 可视化管理、5 个内置官方辅助 MCP 服务一键挂载及 `~/.gemini/config/skills/` 技能仓库管理。
- **Lamplighter（点灯人）配额误报治理与全局体验打磨**：
  - 修复配额告警状态机：新增套餐降级连续采样与时间跨度防抖、上游副本回退（`hit_ended_reset` / `backward_reset_jump`）抑制、空闲滚动窗口识别与阈值容差，消除额度误报通知；
  - 点灯人提升为宿主一级全局导航入口，动态聚合所有已启用服务商插件的额度快照；
  - 统一全平台官方插件顶栏与操作按钮命名、图标、配色层级及根级模态弹窗挂载，修复深浅双主题勾选控件 Token 同步与停止按钮对比度问题；
  - 加固插件包下载流式限长、ZIP 实际解压字节防炸弹校验、HTTPS 传输校验及外部导出凭据 `0600` 权限收口。

## 0.2.5 - 2026-12-07

- **全平台账号管理升级（Codex 官方账号 & Antigravity）**：
  - 新增账号「重新授权」能力：自动预填 `login_hint`、继承目标账号独立出口代理并回传刷新令牌，发起前增加二次确认弹窗，防止误覆盖当前凭据；
  - 账号编辑由内联下拉改为居中模态弹窗（`modal_content_overlay`），交互与布局更清晰；
  - 账号导出升级为多选导出弹窗，支持勾选目标账号并通过原生文件保存对话框导出至本地 JSON（`0600` 原子写入）或一键复制到剪贴板。
- **Lamplighter（点灯人）动态模型发现与配额准确性深度优化**：
  - 点火模型改由实时拉取各账号当前可用模型动态决策与自动容错切换（不再锁死固定模型 ID）；
  - Antigravity 配额端点锁定单一环境 `daily-cloudcode-pa.googleapis.com`（消除 `cloudcode-pa` 跨环境配额串扰），新增 `five_hour_window_active` 精确窗口信号消除 Gemini 40 分钟幻影重置偏移；
  - 完善 401 鉴权失败 60 分钟自动退避、窗口结束宽限分钟数（`end_grace_minutes`）界面配置、并发探测合并（probe coalescing）与僵尸分组自动清理。
- **macOS 切号静默化、Antigravity 精简与界面修复**：
  - 进一步消除切号时的 macOS 钥匙串密码弹窗；
  - 移除 Antigravity CDP 界面汉化与上下文监控圆环（官方已原生支持），同时保留启动期一次性历史注入 DOM 清理并移除遗留汉化词典资源；
  - 修复测试第三方 API 供应商时弹窗消息溢出的问题。
- **代码质量与工程健康度清理**：
  - 清理全仓僵尸代码与遗留孤立模块（累计净删近 5,000 行代码/废弃资源），清零全仓 `cargo clippy --workspace --all-targets -- -D warnings` 全部报错与警告。

## 0.2.4 - 2026-11-24

- **修复 Antigravity（反重力）`2.34.0+` 上下文监控圆环展示异常**：
  - 适配 Antigravity `2.34.0+` 移除 `language_server` 命令行 `--csrf_token` 参数的变化，Hub 页面改为同源携带 Session Cookie 与 `agy_session_csrf_token` 直连 Connect-RPC，并支持已打开窗口免重启原地热升级组件；
  - 切换至轻量增量接口 `GetCascadeTrajectoryGeneratorMetadata`（带游标增量拉取，空闲轮询零重算，旧版自动回退 `GetCascadeTrajectory`），彻底消除长对话拉取数十 MB 轨迹载荷导致的卡顿；
  - 修正 `.agy-composer-footer` 工具栏插入锚点使其紧贴模型选择器右侧，升级为等高胶囊进度环与百分比标签，补齐亮/暗主题自适应卡片样式、顶部水位条、`M`/`K` 单位格式化以及点击外部 / `Escape` 关闭。
- **大幅提速 Lamplighter（点灯人）手动点火与多账号配额刷新**：
  - 重构候选模型低延迟分档排序（优先选用 `flash-lite`、`haiku`、`sonnet-*-low` 等低首包延迟模型，规避慢速 `tiered` / `thinking` 模型）；
  - 重构 SSE 流式截断器（跨包行缓冲，命中首个生成分片或结束标记即刻断开连接，移除 2 秒硬等待）与渐进式快速确认（`350ms` 起步，Codex 支持响应头零等待确认），并移除手动点火末尾冗余的全客户端串行重轮询；
  - Antigravity 三端点配额查询（`loadCodeAssist` / `retrieveUserQuotaSummary` / `fetchAvailableModels`）与多账号轮询全面改为并发执行。

## 0.2.3 - 2026-11-23

- **修复 Lamplighter（点灯人）休眠唤醒后自动点火报 `HTTP 401: {` 误触发熔断问题**：
  - 修复配额轮询通过 `refresh_account_quota` 刷新落盘新 `access_token` 后未同步回写内存凭据的问题，避免同轮自动点火仍携带旧过期 Token 触发 `HTTP 401`；
  - 点火前新增主动 Token 有效期校验（`ensure_fresh_account_token` / `is_access_token_expired_or_near_expiry`），并在流式点火遇到偶发 `HTTP 401` 时自动强制刷新 Token 重试一次，同时补充 Cloud Code 备用端点回退；
  - 新增 `summarize_upstream_error_body` 自动提取多行 JSON 响应中的 `error.message`（杜绝首行截断为 `HTTP 401: {`），优化熔断策略（仅永久权限/吊销错误立即熔断，偶发错误走阶梯退避），并在配额查询恢复正常时自动自愈解除历史 `HTTP 401` 误暂停。

## 0.2.2 - 2026-11-20

- **修复 Antigravity（反重力）切换账号失效（macOS & Windows）**：对齐新版 `language_server` 的 `StoredToken` 结构（省略已弃用的超长 `LegacyIDToken`，避免超限截断），补齐 Windows Credential Manager 的 `go-keyring-base64:` 编解码与 `CredReadW` / `CredWriteW` / `CredDeleteW` 完整支持，优先落盘 `~/.gemini/` 文件级回退凭据，并在切号时透传账号专属代理、补齐 Windows 停止进程锁释放等待及新增「切换并重启桌面版」选项。
- **根治 macOS 钥匙串频繁弹出 `security` 密码授权窗口**：移除全仓生产代码中的 `/usr/bin/security` 子进程调用，重构为纯原生 `Security.framework` 进程内静默读写（全程包裹 `SecKeychainSetUserInteractionAllowed(false)`，在内存中直接构造 `-A` 免确认 ACL 且解除 4096 字节行长上限），并仅在 `config.toml` 显式启用 `keychain` 存储时同步 `Codex Auth`。
- **开机自启迁移至全局「设置」并新增「启动到托盘」**：将开机自启开关从「安装维护」迁移至全局「设置 -> 启动与系统托盘」，提供「登录时自动启动」与「启动到托盘」两个独立开关（支持中英双语切换与静默驻留托盘启动）。

## 0.2.1 - 2026-11-19

- **修复 Windows 点击关闭按钮 (`X`) 导致程序全部退出与托盘消失**：主程序显式启用 `QuitMode::Explicit` 并在窗口关闭后自动清理句柄，点击关闭按钮仅隐藏到系统托盘、保留后台守护与托盘图标常驻；同时优化 Windows 托盘为左键点击直接恢复主窗口、右键弹出「显示主窗口 / 退出程序」菜单。
- **修复 Windows 下官方 ChatGPT / Codex 任务栏图标被替换问题**：移除启动官方打包版 Codex 后通过 `WM_SETICON` 与 `PKEY_AppUserModel_*` 覆盖其窗口及任务栏图标/名称的遗留行为，完整保留官方应用的原生任务栏图标与分组。
- **macOS 分架构独立打包与仓库精简**：macOS 发布产物拆分为 `arm64`（Apple Silicon）与 `x64`（Intel）独立 DMG，单包体积减半并由应用内更新器按本机架构自动匹配；同步清理仓库内未编译孤立模块、历史废弃皮肤资产与零调用后端封装。

## 0.2.0 - 2026-11-18

- **品牌升级与原生 GPUI 架构重构**：全面升级为 **Swivox**（状态目录 `~/.swivox/`、本地端口 `58318–58321` 完全独立隔离），桌面管理端全量迁移至纯 Rust 原生 **GPUI** 并彻底移除旧版 Tauri 前端与构建依赖，显著降低内存占用并提升启动与渲染响应速度。
- **原生 Antigravity 一等公民支持**：
  - 支持与官方客户端 1:1 对齐的 Google OAuth PKCE `S256` 双通道登录（`personal` / `gcp`）、手动回调解析及本机凭据一键导入导出；
  - 支持三端点 5 小时 / 7 天配额查询、`state.vscdb` + 系统 Keychain/凭据库热切号与单号独立设备指纹（Machine ID）隔离及本机原始基线恢复；
  - 支持桌面版与 IDE 各自独立的免 TUN 代理启动、自动发现 `DevToolsActivePort` 回环调试端口、零文件修改可逆界面汉化（关闭瞬间还原英文并自动避开代码块与消息正文），以及实时上下文占用百分比圆环与 `tok/s` 生成速度监控。
- **原生 Lamplighter（点灯人）额度监控与自动点火**：支持多客户端隔离额度曲线记录、5 小时窗口重置后自动极小流点火计时、Codex / Antigravity 各自独立的点火隔离代理、熔断保护、Bark / 通用 Webhook（飞书 / 钉钉 / Telegram / ntfy）告警推送，以及常量时间鉴权的本地只读脱敏 `/mcp` 接口。
- **供应商模型目录与网络代理池增强**：
  - 支持统一代理节点池（Proxy Pool），本程序自身、Codex 客户端、Codex 点火、Antigravity 桌面版、Antigravity IDE 与 Antigravity 点火代理完全独立隔离与独立测速；
  - 上游模型拉取严格保留原始模型 ID，支持只读剥离渠道前缀与变体后缀匹配 `models.dev` / 内置窗口，未命中模型默认 1M 上下文窗口，并支持一键清空模型列表。
- **安全与跨平台稳定性加固**：
  - `~/.swivox` 目录与凭据文件强制 `0700`/`0600` 原子落盘，损坏 JSON 状态文件自动隔离备份防静默清空，macOS Keychain 改走 `stdin` 传参防命令行泄露；
  - 主世界 CDP 桥接启用私有令牌封存隔离，`/settings/get` 与诊断报告递归脱敏全部密钥，`/llm-proxy` 补齐防 DNS Rebinding 校验，应用内更新强制官方发布域名与安装包 SHA-256 完整性校验并复用应用内代理配置。

## 0.1.0 - 2026-10-15

- 新增「官方账号」管理页：支持多官方账号 OAuth PKCE 浏览器登录、手动回调解析、从本机 `auth.json` 与 macOS Keychain 导入，以及 JSON / Token 批量导入导出；支持实时查询 5 小时 / 周 / 月订阅配额、Token 临期自动刷新与免重登一键切换（同步写入 RFC3339 `last_refresh` 与 macOS Keychain `"Codex Auth"`）。
- 支持官方账号按账号粒度独立绑定第三方 API 供应商，并将「供应商配置」统一简化为纯 API 与聚合供应商模式；激活官方账号与激活纯 API 供应商状态严格互斥，纯官方模式下自动清理第三方模型目录覆盖以展示官方原生模型列表。
- 统一点击「使用」后的生效方式选择弹窗：在「官方账号」或「供应商配置」点击「使用」时，弹窗提供「取消 / 仅使用（重启生效） / 使用并重启 Codex」三个选项。
- 「Codex多开」支持官方账号与 API 供应商多开：支持选择任意已登录官方账号（含纯官方账号及绑定了第三方 API 供应商的官方账号）或 API 供应商启动相互隔离的 Codex 实例。
- 顶栏新增红色「停止 Codex」按钮（位于「重启 Codex」左侧），并将主实例运行状态探测、停止与重启操作和多开实例彻底隔离，主动停止不触发意外停止误报。
- 「设置」页内置全局网络代理配置（跟随系统代理 / 自定义代理 / 直连）与代理资源池，统一作用于官方账号 OAuth 登录与配额查询、插件/拓展市场拉取及 Codex 启动代理注入。
- 支持按模型配置上下文窗口（如 `deepseek-v4-pro[1M]`）与自动压缩阈值、Responses / Chat Completions 协议转换、会话管理、MCP / Skills / Codex 插件市场管理、用户脚本热重载与界面增强。
