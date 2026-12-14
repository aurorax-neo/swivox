# 第三方插件开发指南（Swivox Plugin API v1）

> 返回 [Swivox 主文档](../../README.md) · 官方插件参考：[Codex](codex.md) · [Antigravity](antigravity.md) · [Gemini](gemini.md)

**非常欢迎社区开发者为 Swivox 编写和分享第三方服务商插件！**

自 `v0.3.0` 起，Swivox 主体已全面解耦为纯净、轻量的原生 GPUI 宿主壳层。无论是新的 AI 编程助手、桌面大模型客户端、CLI Agent 还是私有研发工具，你都无需修改 Swivox 宿主任何一行源码，只要按照 **Swivox Plugin API v1（`--stdio-rpc` 行分隔 JSON-RPC 2.0）** 编写一个独立插件包，即可直接获得：

- **零前端负担的原生 GPUI 界面**：宿主根据插件声明的 `plugin.json` 自动渲染统一的「概览」「账号与配额」「启动与代理」「自定义交互向导卡片」「MCP 服务器」「Skills 技能」原生视图；
- **完全自由的开发语言**：Rust、Go、TypeScript / Node.js、Python、C# 等任意支持标准输入输出（`stdin` / `stdout`）的语言均可编写；
- **独立进程与数据沙箱**：每个插件运行在独立的常驻子进程中，拥有专属的数据目录（`~/.swivox/plugins/data/<id>/`），启停、崩溃自动拉起、升级冒烟探活与一键回滚均由宿主托管；
- **原生接入点灯人（Lamplighter）与全局代理池**：声明对应能力后，你的插件账号即可自动汇入全局点灯人额度曲线监控、5 小时窗口自动点火、告警推送及全局代理节点池。

---

## 1. 插件包目录结构

一个标准的 Swivox 插件包（`.zip` 压缩包或本地开发目录）根目录必须包含 `plugin.json` 清单文件及声明的可执行入口：

```text
my-provider-plugin/
├── plugin.json          # 必需：插件元数据与功能声明清单（API v1）
├── icon.svg             # 可选：插件矢量图标（包内相对路径）
├── bin/
│   └── my-plugin        # 必需：支持 --stdio-rpc 的可执行程序或脚本
└── runtime/             # 可选：插件随包携带的附属运行时资源
```

> **安全约束**：插件包内所有路径必须为相对路径，禁止包含 `..` 路径穿越或符号链接（Symlink）；压缩包体积上限为 200 MB（解压后上限 512 MB）。

---

## 2. `plugin.json` 清单规范

以下是一份完整的第三方插件 `plugin.json` 示例（第三方插件统一使用 `"uiMode": "standard"`）：

```json
{
  "apiVersion": 1,
  "id": "acme-agent",
  "name": "Acme Agent",
  "vendor": "Community Author",
  "version": "0.1.0",
  "minHostVersion": "0.3.0",
  "icon": "icon.svg",
  "entrypoint": {
    "any": "bin/acme-plugin"
  },
  "summaryZh": "Acme Agent 多账号配额监控、一键切号、隔离代理启动与 MCP 管理插件。",
  "summaryEn": "Multi-account quota, 1-click account switching, proxy launch & MCP manager for Acme Agent.",
  "capabilitiesZh": [
    "多账号 OAuth 与 Token 导入",
    "5h / 7d 实时配额监控",
    "一键切号与代理启动",
    "MCP 与 Skills 管理"
  ],
  "capabilitiesEn": [
    "Multi-Account OAuth & Import",
    "Live 5h / 7d Quota",
    "1-Click Account Switch",
    "MCP & Skills Manager"
  ],
  "uiMode": "standard",
  "features": {
    "accounts": {
      "oauth": true,
      "oauthClients": [
        {
          "key": "default",
          "labelZh": "OAuth 登录",
          "labelEn": "OAuth Sign-In"
        }
      ],
      "tokenImport": true,
      "localScanImportLabelZh": "读取本机登录",
      "localScanImportLabelEn": "Read Local Login",
      "export": true,
      "switchModes": [
        {
          "key": "restart",
          "labelZh": "切换并重启",
          "labelEn": "Switch & Restart",
          "primary": true
        },
        {
          "key": "write_only",
          "labelZh": "仅写凭据",
          "labelEn": "Write Credentials",
          "primary": false
        }
      ]
    },
    "launchTargets": [
      {
        "key": "main",
        "labelZh": "Acme 客户端",
        "labelEn": "Acme Client",
        "customPathPlaceholder": ""
      }
    ],
    "proxySlots": [
      {
        "slot": "acme_client",
        "labelZh": "Acme 客户端代理",
        "labelEn": "Acme Client Proxy"
      }
    ],
    "mcp": true,
    "skills": true,
    "lamplighter": {
      "clientId": "acme-agent",
      "supportsIgnition": true,
      "quotaGroups": ["Main"]
    }
  }
}
```

### 核心字段说明

| 字段 | 必填 | 说明 |
| --- | --- | --- |
| `apiVersion` | 是 | 协议版本，当前固定为 `1` |
| `id` | 是 | 全局唯一插件 ID，正则规则 `^[a-z0-9][a-z0-9_-]{0,47}$` |
| `name` / `vendor` | 是 | 插件显示名称与作者/组织名称 |
| `version` | 是 | 严格遵循 SemVer 2.0（如 `"0.1.0"`） |
| `minHostVersion` / `maxHostVersion` | 否 | 兼容的 Swivox 主体 SemVer 区间（建议 `minHostVersion` 设为 `"0.3.0"`） |
| `entrypoint` | 是 | 可执行入口映射表；跨语言脚本或通用包可直接填 `{"any": "bin/your-entry"}`，原生编译包也可按架构键分别指定 |
| `uiMode` | 否 | 默认为 `"standard"`，由宿主渲染通用原生工作区面板 |
| `features.accounts` | 否 | 声明后解锁「账号与配额」视图（支持 OAuth、本机导入、Token 导入、多选导出、自定义切号按钮） |
| `features.launchTargets` | 否 | 声明客户端探活与启停目标，自动在顶栏和概览页生成启动/停止/重启控制栏 |
| `features.proxySlots` | 否 | 向宿主全局代理节点池动态注册专属代理槽位 |
| `features.mcp` / `features.skills` | 否 | 设为 `true` 解锁可视化 MCP 服务器管理页或 Skills 技能仓库页 |
| `features.lamplighter` | 否 | 声明后自动接入全局点灯人（Lamplighter）额度监控与可选的 5h 自动点火 |

---

## 3. `--stdio-rpc` 通信协议（JSON-RPC 2.0）

### 子进程启动参数

当插件启用后，Swivox 宿主会以如下命令行参数拉起插件入口进程：

```text
<entrypoint> --stdio-rpc --plugin-dir <插件安装目录> --data-dir <插件专属数据目录> --swivox-dir <Swivox状态根目录>
```

- **`--plugin-dir`**：只读的插件包解压目录（`~/.swivox/plugins/installed/<id>`），用于读取随包静态资源或 `runtime/`。
- **`--data-dir`**：可读写的插件专属持久化目录（`~/.swivox/plugins/data/<id>`）。**请将插件账号、状态与缓存统一存放在该目录下**，默认卸载（未勾选彻底清理）时宿主会自动为用户保留该目录数据。
- **帧格式**：**行分隔 JSON-RPC 2.0（NDJSON）**。每条请求与响应均为单行 UTF-8 JSON 并以 `\n` 结尾；**`stdout` 严禁输出非 JSON-RPC 杂音**，插件自身的调试日志请统一输出到 `stderr`（宿主会自动安全消费 `stderr` 而不干扰 RPC）。

### 方法契约总表

#### A. 基础生命周期（所有插件必选）

| `method` | 入参 `params` | 返回 `result` | 说明 |
| --- | --- | --- | --- |
| `plugin.ping` | `{}` | `{ "pong": true, "apiVersion": 1 }` | **必需**：安装与升级后的冒烟自检探针；探活失败时宿主会自动回滚至上一可用版本 |
| `lifecycle.shutdown` | `{}` | `{ "shutdown": true }` | 宿主关闭、插件停用或升级前发送；插件应在此清理自身托管的子进程或临时监听器并退出（同时建议在 `stdin` EOF 时执行相同清理） |
| `lifecycle.purge_data` | `{}` | `{ "purged": true }` | 用户在卸载时显式勾选「同时彻底清理数据」时调用，清理插件创建的运行产物 |

#### B. 客户端探活与启停控制

| `method` | 入参 `params` | 返回 `result` | 说明 |
| --- | --- | --- | --- |
| `host.detect` | `{}` | `HostClientDetection` | 返回目标客户端安装路径、版本号、运行状态 `running`、`targets` 及 `healthCards` 健康检查卡片 |
| `host.runtime_summary` | `{}` | `PluginRuntimeSummary` | 返回插件中心卡片摘要：`{ accountOrProfileCount, activeLabel, homeDir, running }` |
| `host.cache_roots` | `{}` | `PluginCacheRootSpec[]` | （可选）向宿主「AI Agent 缓存清理」模块注册可安全清理的缓存目录 |
| `host.launch` | `{ "target"?: string, "restartIfRunning"?: bool }` | `StandardLaunchOutcome` | 启动或重启目标客户端，返回 `{ restarted, proxyApplied, messageZh, messageEn }` |
| `host.stop` | `{ "target"?: string }` | `StandardActionResult` | 停止目标客户端，返回中英文提示消息与最新状态快照 |

#### C. 账号、配额与自定义交互卡片（声明 `features.accounts` 时实现）

| `method` | 说明 |
| --- | --- |
| `accounts.snapshot` | 返回 `StandardAccountsSnapshot`：包含 `activeAccountId`、`accounts` 列表（含每个账号的 `quotaGroups` 进度条）、代理模式与 `customCards`（可在「启动与代理」页渲染带徽标、步骤信息行与自定义动作按钮的交互卡片） |
| `accounts.oauth_start` / `oauth_wait` / `oauth_manual` / `oauth_cancel` | 驱动浏览器 OAuth 登录、等待回调、手动粘贴回调 URL 与取消登录会话 |
| `accounts.import_local` / `accounts.import_tokens` | 一键扫描导入本机已有客户端登录态，或从用户粘贴的 JSON / Refresh Token 文本批量导入账号 |
| `accounts.export` | 支持多选账号导出（传入 `filePath` 时请以 `0600` 私有权限落盘，否则返回 JSON 文本供宿主写入剪贴板） |
| `accounts.switch` | 按用户在 UI 点击的 `mode`（对应 `switchModes[].key`）切换激活账号并返回 `StandardActionResult` |
| `accounts.refresh_quota` / `accounts.refresh_all_quotas` | 刷新单个账号或并发刷新全部账号的实时配额 |
| `accounts.update` / `accounts.delete` | 保存账号弹窗编辑（备注、独立出口代理、禁用状态）或删除指定账号 |
| `enhance.save_settings` | 保存客户端自定义路径或插件启动代理配置 |
| `custom.invoke` | 响应用户在 `StandardCustomCard` 自定义卡片上点击的按钮（入参 `{ "actionId": "..." }`），返回 `StandardActionResult` |

#### D. MCP、Skills 与点灯人（按 `features` 声明可选实现）

- **MCP 管理**（`features.mcp = true`）：`mcp.snapshot`、`mcp.upsert`、`mcp.toggle`、`mcp.delete`、`mcp.install_preset`、`mcp.import_json`。
- **Skills 管理**（`features.skills = true`）：`skills.snapshot`、`skills.install`、`skills.toggle`、`skills.uninstall`、`skills.restore_backup`、`skills.delete_backup`、`skills.upsert_repo`、`skills.delete_repo`。
- **点灯人（Lamplighter）接入**（声明 `features.lamplighter`）：
  - `lamplighter.accounts`：返回 `PluginLamplighterAccount[]` 账号列表；
  - `lamplighter.refresh_token`：按需刷新指定账号的访问令牌；
  - `lamplighter.fetch_quota`：返回 `StandardLamplighterQuotaGroup[]`（含 5h / 7d 窗口百分比与 `resetAt` 时间戳）；
  - `lamplighter.ignite`（当 `supportsIgnition = true` 时）：执行一次极小开销请求激活新的 5 小时计费窗口并返回 `StandardLamplighterIgniteResult`。

> 完整的强类型数据结构定义可直接参阅仓库内的 [`crates/swivox-plugin-api/src/lib.rs`](../../crates/swivox-plugin-api/src/lib.rs)（Rust 插件可直接依赖 `swivox-plugin-api` crate 并调用 `run_stdio_rpc_main` 一行启动并发 RPC 服务）。

---

## 4. 5 分钟极简可运行示例（零依赖 Node.js）

只需新建一个目录并放入 `plugin.json` 与 `bin/index.mjs`（赋予可执行权限 `chmod +x bin/index.mjs`），即可在 Swivox「插件中心 → 安装第三方插件 → 从本地目录离线安装」中立即加载运行：

```javascript
#!/usr/bin/env node
// bin/index.mjs — 最小可运行 Swivox Plugin API v1 示例
import readline from "node:readline";

const rl = readline.createInterface({ input: process.stdin, terminal: false });

function reply(id, result) {
  process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id, result }) + "\n");
}

function replyErr(id, message, code = -32000) {
  process.stdout.write(
    JSON.stringify({ jsonrpc: "2.0", id, error: { code, message } }) + "\n",
  );
}

function cleanup() {
  // 在此清理插件拉起的任何后台子进程或临时资源
}
process.stdin.on("end", cleanup);

rl.on("line", (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;

  let req;
  try {
    req = JSON.parse(trimmed);
  } catch (e) {
    return replyErr(null, `Parse error: ${e.message}`, -32700);
  }

  switch (req.method) {
    case "plugin.ping":
      return reply(req.id, { pong: true, apiVersion: 1 });

    case "lifecycle.shutdown":
      cleanup();
      reply(req.id, { shutdown: true });
      return process.exit(0);

    case "lifecycle.purge_data":
      return reply(req.id, { purged: true });

    case "host.detect":
      return reply(req.id, {
        found: true,
        running: false,
        version: "1.0.0",
        path: "acme-agent",
        targets: [
          {
            key: "main",
            labelZh: "Acme 客户端",
            labelEn: "Acme Client",
            found: true,
            running: false,
            version: "1.0.0",
            customPathValue: "",
          },
        ],
        healthCards: [
          {
            id: "acme-status",
            titleZh: "Acme 服务状态",
            titleEn: "Acme Status",
            detail: "客户端已就绪",
            status: "ready",
          },
        ],
      });

    case "host.runtime_summary":
      return reply(req.id, {
        accountOrProfileCount: 1,
        activeLabel: "demo@example.com",
        homeDir: "~/.acme",
        running: false,
      });

    case "accounts.snapshot":
      return reply(req.id, {
        activeAccountId: "acc-1",
        accounts: [
          {
            id: "acc-1",
            email: "demo@example.com",
            tierLabel: "Pro",
            tierTone: "good",
            quotaGroups: [
              {
                groupId: "main",
                displayName: "Main Quota",
                windows: [
                  { id: "5h", shortLabel: "5h", remainingPercent: 88.0 },
                  { id: "7d", shortLabel: "7d", remainingPercent: 95.0 },
                ],
              },
            ],
          },
        ],
        launchProxyMode: "inherit",
        launchProxyUrl: "",
        effectiveProxyByTarget: { main: "直连 (direct)" },
        customPathsByTarget: { main: "" },
        customCards: [],
      });

    default:
      return replyErr(req.id, `Unsupported method: ${req.method}`, -32601);
  }
});
```

---

## 5. 分发、更新与自定义插件仓库源

开发完成后，你可以通过以下三种方式将插件分发给用户：

### 方式一：本地目录或 `.zip` 离线包导入（适合本地开发与私享）
在 Swivox「插件中心」点击右上角 **「+ 安装第三方插件 / 插件源」**，直接选择包含 `plugin.json` 的本地开发文件夹或打包好的 `.zip` 文件即可秒级安装并启动冒烟自检。

### 方式二：HTTPS `.zip` 直链 + SHA-256 校验安装
将打包好的 `.zip` 发布至 GitHub Releases 或任意支持 **HTTPS** 的静态托管服务，用户粘贴 `.zip` 下载直链与可选的 64 位 SHA-256 校验值即可直接下载安装。

### 方式三：托管自定义插件仓库源（支持应用内自动检查更新与版本回退）
在你的 GitHub 仓库或 HTTPS 站点托管一份 `index.json`（Schema v1），用户在「插件中心 → 管理插件仓库源」添加该 `index.json` 的 HTTPS 地址后，即可像官方插件一样浏览你的插件列表、一键安装、接收版本更新推送，并在宿主版本较低时自动回退匹配 `previousReleases` 中的历史兼容版本：

```json
{
  "schemaVersion": 1,
  "repository": "your-org/swivox-plugins",
  "updatedAt": "2026-12-14T00:00:00Z",
  "plugins": [
    {
      "id": "acme-agent",
      "name": "Acme Agent",
      "vendor": "Community Author",
      "version": "0.1.0",
      "apiVersion": 1,
      "minHostVersion": "0.3.0",
      "changelogZh": "首发版本：支持多账号配额查询与一键切换。",
      "changelogEn": "Initial release with multi-account quota and 1-click switching.",
      "summaryZh": "Acme Agent 多账号与配额管理插件。",
      "summaryEn": "Multi-account & quota manager for Acme Agent.",
      "capabilitiesZh": ["多账号配额", "一键切号"],
      "capabilitiesEn": ["Multi-Account Quota", "1-Click Switch"],
      "packages": {
        "any": {
          "url": "https://github.com/your-org/swivox-plugins/releases/download/v0.1.0/swivox-plugin-acme-agent-v0.1.0.zip",
          "sha256": "填写64位十六进制SHA256摘要",
          "sizeBytes": 1048576
        }
      }
    }
  ]
}
```

---

## 6. 欢迎交流与分享

如果你编写了新的第三方服务商插件或搭建了社区插件源，欢迎在 [Swivox GitHub Issues](https://github.com/aurorax-neo/swivox/issues) 分享你的作品，或提出 Plugin API 扩展建议，一起丰富 Swivox 的开放插件生态！
