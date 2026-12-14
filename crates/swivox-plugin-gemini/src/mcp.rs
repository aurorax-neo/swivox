//! `~/.gemini/config/mcp_config.json` 结构化管理、MCP `tools/list` 工具元数据实时探测、
//! `Gemini.app` 本地 SwiftData（`custom-local-mcp-servers.store`）工具缓存水合与内置预设挂载。
//!
//! 背景（基于 `Gemini.app 1.153.4` 实机逆向验证）：
//! 1. `Gemini.app` 开启 `enableLocalMcpDirectTools` 后不再向模型注入 `client:list_mcp` / `client:execute_mcp`，
//!    而是在 `ChatQueryHandler` 中直接把各启用 MCP Server 的 `entry.supportedOperations` 展开为独立工具
//!    （`custom_local_mcp__<serverId>:<toolName>`）；若 `supportedOperations` 为空，该 MCP Server 会被静默跳过！
//! 2. `McpServerRegistry.loadMcpConfigFile()` 解析 `~/.gemini/config/mcp_config.json` 时默认不会主动连服务拉取 `tools/list`，
//!    仅从 `~/Library/Application Support/com.google.GeminiMacOS/Data/custom-local-mcp-servers.store`
//!    （`ZPERSISTENTCUSTOMLOCALMCPSERVER.ZSUPPORTEDOPERATIONSDATA`）继承同 `id` 已缓存的 `[McpOperationInfo]`。
//! 3. 此外，`Gemini.app` 主对话要求 `com.google.GeminiMacOS` UserDefaults 中 `<userAlias>_mcpTool_<id>_enabled = true`，
//!    且 `mcp_config.json` 中的 HTTP 类型仅接受本地回环地址（`127.0.0.1` / `localhost` / `::1`）。
//!
//! 因此本模块在无损维护 `~/.gemini/config/mcp_config.json`（兼容内置 Code Mode `Helpers/agy`）的同时，
//! 自动对已启用的 Stdio / HTTP MCP Server 执行 `initialize` + `tools/list` 握手探测，将工具名称、描述、
//! `readOnlyHint`、`destructiveHint` 与 `inputSchemaJSON` 同步写入 `custom-local-mcp-servers.store` 并联动启用开关。

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use swivox_core::mcp_config::{McpKeyValue, McpTransport};
use swivox_core::rusqlite::{self, OptionalExtension, params};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use url::Url;

use crate::process::{BUNDLED_HELPER_MCP_SPECS, discover_gemini_installation};

/// `Gemini.app` 内置 1P 保留 MCP Server ID（在 `custom-local-mcp-servers.store` 中固定为 `ZISBUNDLED = 1`，
/// 若以 `ZISBUNDLED = 0` 写入同 ID 会触发 `Deleting persisted non-bundled server with reserved 1P ID`）。
pub const GEMINI_RESERVED_1P_MCP_IDS: &[&str] = &[
    "git",
    "obsidian",
    "apple_calendar",
    "apple_reminders",
    "apple_notes",
    "apple_mail",
    "blender",
    "autodesk",
];

/// Apple `NSKeyedArchiver` 归档空 `NSArray` (`[] as [String]`) 的标准 164 字节 `bplist00` 常量（与 `Gemini.app` 原生存储逐字节一致）。
const EMPTY_NSKEYEDARCHIVER_NSARRAY_BPLIST: &[u8] = &[
    0x62, 0x70, 0x6C, 0x69, 0x73, 0x74, 0x30, 0x30, 0xD4, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07,
    0x0A, 0x58, 0x24, 0x76, 0x65, 0x72, 0x73, 0x69, 0x6F, 0x6E, 0x59, 0x24, 0x61, 0x72, 0x63, 0x68,
    0x69, 0x76, 0x65, 0x72, 0x54, 0x24, 0x74, 0x6F, 0x70, 0x58, 0x24, 0x6F, 0x62, 0x6A, 0x65, 0x63,
    0x74, 0x73, 0x12, 0x00, 0x01, 0x86, 0xA0, 0x5F, 0x10, 0x0F, 0x4E, 0x53, 0x4B, 0x65, 0x79, 0x65,
    0x64, 0x41, 0x72, 0x63, 0x68, 0x69, 0x76, 0x65, 0x72, 0xD1, 0x08, 0x09, 0x54, 0x72, 0x6F, 0x6F,
    0x74, 0x80, 0x01, 0xA3, 0x0B, 0x0C, 0x11, 0x55, 0x24, 0x6E, 0x75, 0x6C, 0x6C, 0xD2, 0x0D, 0x0E,
    0x0F, 0x10, 0x5A, 0x4E, 0x53, 0x2E, 0x6F, 0x62, 0x6A, 0x65, 0x63, 0x74, 0x73, 0x56, 0x24, 0x63,
    0x6C, 0x61, 0x73, 0x73, 0xA0, 0x80, 0x02, 0xD2, 0x12, 0x13, 0x14, 0x15, 0x5A, 0x24, 0x63, 0x6C,
    0x61, 0x73, 0x73, 0x6E, 0x61, 0x6D, 0x65, 0x58, 0x24, 0x63, 0x6C, 0x61, 0x73, 0x73, 0x65, 0x73,
    0x57, 0x4E, 0x53, 0x41, 0x72, 0x72, 0x61, 0x79, 0xA2, 0x14, 0x16, 0x58, 0x4E, 0x53, 0x4F, 0x62,
    0x6A, 0x65, 0x63, 0x74, 0x08, 0x11, 0x1A, 0x24, 0x29, 0x32, 0x37, 0x49, 0x4C, 0x51, 0x53, 0x57,
    0x5D, 0x62, 0x6D, 0x74, 0x75, 0x77, 0x7C, 0x87, 0x90, 0x98, 0x9B, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x17, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xA4,
];

thread_local! {
    static TEST_MCP_CONFIG_PATH: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    static TEST_MCP_SWIFTDATA_STORE_PATH: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[doc(hidden)]
pub fn set_gemini_mcp_config_path_for_tests(path: Option<PathBuf>) -> Option<PathBuf> {
    TEST_MCP_CONFIG_PATH.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), path))
}

#[doc(hidden)]
pub fn set_gemini_mcp_swiftdata_store_path_for_tests(path: Option<PathBuf>) -> Option<PathBuf> {
    TEST_MCP_SWIFTDATA_STORE_PATH.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), path))
}

fn is_mcp_test_override_active() -> bool {
    TEST_MCP_CONFIG_PATH.with(|slot| slot.borrow().is_some())
        || TEST_MCP_SWIFTDATA_STORE_PATH.with(|slot| slot.borrow().is_some())
        || crate::session_vault::is_in_test_sandbox()
}

pub fn effective_gemini_mcp_config_path() -> PathBuf {
    if let Some(p) = TEST_MCP_CONFIG_PATH.with(|slot| slot.borrow().clone()) {
        return p;
    }
    crate::accounts::effective_dot_gemini_dir()
        .join("config")
        .join("mcp_config.json")
}

/// 返回 `Gemini.app` 本地 SwiftData MCP 工具元数据存储路径（`custom-local-mcp-servers.store`）。
///
/// 若处于单测隔离环境且未显式注入 `TEST_MCP_SWIFTDATA_STORE_PATH` / `TEST_APP_SUPPORT_DIR`，
/// 返回 `None` 以严防单测触碰宿主真实数据库。
pub fn effective_gemini_mcp_swiftdata_store_path() -> Option<PathBuf> {
    if let Some(p) = TEST_MCP_SWIFTDATA_STORE_PATH.with(|slot| slot.borrow().clone()) {
        return Some(p);
    }
    if TEST_MCP_CONFIG_PATH.with(|slot| slot.borrow().is_some())
        && !crate::session_vault::is_in_test_sandbox()
    {
        return None;
    }
    crate::session_vault::effective_gemini_app_support_dir()
        .map(|dir| dir.join("Data").join("custom-local-mcp-servers.store"))
}

/// `Gemini.app` `McpOperationInfo` 持久化 JSON 结构（严格对齐二进制 `0x106329494` 的 5 个 `CodingKeys`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeminiCachedMcpOperation {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(
        rename = "readOnlyHint",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub read_only_hint: Option<bool>,
    #[serde(
        rename = "destructiveHint",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub destructive_hint: Option<bool>,
    #[serde(
        rename = "inputSchemaJSON",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub input_schema_json: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiMcpServerEntry {
    pub id: String,
    #[serde(default)]
    pub transport: McpTransport,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: Vec<McpKeyValue>,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub headers: Vec<McpKeyValue>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub bundled_helper: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced_tool_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_badge_zh: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_badge_en: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_tone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning_zh: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning_en: Option<String>,
}

fn default_true() -> bool {
    true
}

impl Default for GeminiMcpServerEntry {
    fn default() -> Self {
        Self {
            id: String::new(),
            transport: McpTransport::Stdio,
            command: String::new(),
            args: Vec::new(),
            env: Vec::new(),
            cwd: String::new(),
            url: String::new(),
            headers: Vec::new(),
            enabled: true,
            bundled_helper: false,
            synced_tool_count: None,
            status_badge_zh: None,
            status_badge_en: None,
            status_tone: None,
            warning_zh: None,
            warning_en: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiBundledMcpPresetStatus {
    pub preset_id: String,
    pub binary_name: String,
    pub binary_path: String,
    pub description_zh: String,
    pub description_en: String,
    pub available_on_disk: bool,
    pub installed: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiMcpSnapshot {
    pub config_path: String,
    pub servers: Vec<GeminiMcpServerEntry>,
    pub bundled_presets: Vec<GeminiBundledMcpPresetStatus>,
    pub raw_json: String,
    #[serde(default)]
    pub client_running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync_note_zh: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync_note_en: Option<String>,
}

pub fn is_reserved_1p_mcp_id(id: &str) -> bool {
    let trimmed = id.trim();
    GEMINI_RESERVED_1P_MCP_IDS
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(trimmed))
}

/// 校验 HTTP MCP URL 是否符合 `Gemini.app` `McpServerRegistry` 的本地回环限制（`127.0.0.1` / `localhost` / `::1`）。
pub fn is_gemini_loopback_http_url(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url.trim()) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let clean = host.trim_start_matches('[').trim_end_matches(']');
    if clean.eq_ignore_ascii_case("localhost") {
        return true;
    }
    clean
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

fn local_probed_ops_cache_path() -> PathBuf {
    if let Some(cfg_path) = TEST_MCP_CONFIG_PATH.with(|slot| slot.borrow().clone()) {
        return cfg_path.with_file_name("swivox_mcp_probed_ops_cache.json");
    }
    let acc_path = crate::accounts::effective_gemini_accounts_path();
    acc_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("mcp-operations-cache.json")
}

fn read_local_probed_ops_cache() -> BTreeMap<String, Vec<GeminiCachedMcpOperation>> {
    let path = local_probed_ops_cache_path();
    let Ok(raw) = std::fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

fn write_local_probed_ops_cache(cache: &BTreeMap<String, Vec<GeminiCachedMcpOperation>>) {
    let path = local_probed_ops_cache_path();
    if let Ok(bytes) = serde_json::to_vec_pretty(cache) {
        let _ = swivox_core::settings::atomic_write(&path, &bytes);
    }
}

fn update_local_probed_ops_cache(server_id: &str, ops: Option<&[GeminiCachedMcpOperation]>) {
    let mut cache = read_local_probed_ops_cache();
    match ops {
        Some(list) => {
            cache.insert(server_id.to_string(), list.to_vec());
        }
        None => {
            cache.remove(server_id);
        }
    }
    write_local_probed_ops_cache(&cache);
}

fn read_swiftdata_cached_rows_at(store_path: &Path) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    if !store_path.is_file() {
        return out;
    }
    let Ok(conn) = rusqlite::Connection::open_with_flags(
        store_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return out;
    };
    let _ = conn.busy_timeout(Duration::from_millis(800));
    let Ok(mut stmt) =
        conn.prepare("SELECT ZID, ZSUPPORTEDOPERATIONSDATA FROM ZPERSISTENTCUSTOMLOCALMCPSERVER")
    else {
        return out;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        let id: Option<String> = row.get(0)?;
        let ops_blob: Option<Vec<u8>> = row.get(1)?;
        Ok((id, ops_blob))
    }) else {
        return out;
    };
    for r in rows.flatten() {
        let Some(id) = r.0.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
            continue;
        };
        let tool_count = r
            .1
            .as_deref()
            .and_then(|bytes| serde_json::from_slice::<Vec<Value>>(bytes).ok())
            .map(|arr| arr.len())
            .unwrap_or(0);
        out.insert(id, tool_count);
    }
    out
}

/// 将探测到的 MCP 工具元数据写入 `Gemini.app` 本地 SwiftData SQLite 存储（`ZPERSISTENTCUSTOMLOCALMCPSERVER`）。
///
/// 安全约束：
/// - 仅在 `store_path` 已存在且包含 `ZPERSISTENTCUSTOMLOCALMCPSERVER` 表时写入，不伪造空壳 CoreData 库；
/// - 绝不覆盖 `ZISBUNDLED = 1` 或保留 1P ID（`git`、`obsidian`、`blender`、`autodesk`、`apple_*`）；
/// - 同步推进 `Z_PRIMARYKEY` 中 `PersistentCustomLocalMcpServer` 的 `Z_MAX`，保证 CoreData 主键分配器一致。
pub fn upsert_swiftdata_mcp_operations_at(
    store_path: &Path,
    entry: &GeminiMcpServerEntry,
    operations: &[GeminiCachedMcpOperation],
    server_description: Option<&str>,
) -> anyhow::Result<bool> {
    let id = entry.id.trim();
    if id.is_empty() || is_reserved_1p_mcp_id(id) || !store_path.is_file() {
        return Ok(false);
    }
    let mut conn = rusqlite::Connection::open(store_path)
        .with_context(|| format!("打开 {} 失败", store_path.display()))?;
    conn.busy_timeout(Duration::from_millis(1500))?;

    let table_exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'ZPERSISTENTCUSTOMLOCALMCPSERVER' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if table_exists.is_none() {
        return Ok(false);
    }

    let ops_json = serde_json::to_vec(operations)?;
    let mut env_obj = Map::new();
    for kv in &entry.env {
        let k = kv.key.trim();
        if !k.is_empty() {
            env_obj.insert(k.to_string(), Value::String(kv.value.clone()));
        }
    }
    let env_json = serde_json::to_vec(&Value::Object(env_obj))?;
    let command_col = match entry.transport {
        McpTransport::Stdio => entry.command.trim().to_string(),
        McpTransport::Http => entry.url.trim().to_string(),
    };
    let desc_col = server_description
        .map(str::trim)
        .unwrap_or("")
        .to_string();

    let tx = conn.transaction()?;
    let existing: Option<(i64, i64, i64)> = tx
        .query_row(
            "SELECT Z_PK, COALESCE(ZISBUNDLED, 0), COALESCE(Z_OPT, 1) FROM ZPERSISTENTCUSTOMLOCALMCPSERVER WHERE ZID = ?1 LIMIT 1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;

    if let Some((pk, is_bundled, z_opt)) = existing {
        if is_bundled != 0 {
            return Ok(false);
        }
        tx.execute(
            "UPDATE ZPERSISTENTCUSTOMLOCALMCPSERVER
             SET Z_OPT = ?1,
                 ZNAME = ?2,
                 ZCOMMAND = ?3,
                 ZSERVERDESCRIPTION = CASE WHEN ?4 = '' THEN COALESCE(ZSERVERDESCRIPTION, '') ELSE ?4 END,
                 ZENVIRONMENTVARIABLES = ?5,
                 ZSUPPORTEDOPERATIONSDATA = ?6
             WHERE Z_PK = ?7 AND COALESCE(ZISBUNDLED, 0) = 0",
            params![
                z_opt.saturating_add(1),
                id,
                command_col,
                desc_col,
                env_json,
                ops_json,
                pk
            ],
        )?;
    } else {
        let (z_ent, z_max_pk): (i64, i64) = tx
            .query_row(
                "SELECT Z_ENT, COALESCE(Z_MAX, 0) FROM Z_PRIMARYKEY WHERE Z_NAME = 'PersistentCustomLocalMcpServer' LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .unwrap_or((1, 0));
        let max_table_pk: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(Z_PK), 0) FROM ZPERSISTENTCUSTOMLOCALMCPSERVER",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let next_pk = z_max_pk.max(max_table_pk) + 1;

        tx.execute(
            "INSERT INTO ZPERSISTENTCUSTOMLOCALMCPSERVER (
                Z_PK, Z_ENT, Z_OPT, ZISBUNDLED, ZCOMMAND, ZID, ZNAME, ZSERVERDESCRIPTION,
                ZARGUMENTS, ZENVIRONMENTVARIABLES, ZSANDBOXCONFIGDATA, ZSUPPORTEDOPERATIONSDATA
            ) VALUES (?1, ?2, 1, 0, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                next_pk,
                z_ent,
                command_col,
                id,
                id,
                desc_col,
                EMPTY_NSKEYEDARCHIVER_NSARRAY_BPLIST,
                env_json,
                &[] as &[u8],
                ops_json
            ],
        )?;
        let _ = tx.execute(
            "UPDATE Z_PRIMARYKEY SET Z_MAX = ?1 WHERE Z_ENT = ?2 AND COALESCE(Z_MAX, 0) < ?1",
            params![next_pk, z_ent],
        );
    }

    tx.commit()?;
    Ok(true)
}

pub fn delete_swiftdata_mcp_server_at(store_path: &Path, server_id: &str) -> anyhow::Result<bool> {
    let id = server_id.trim();
    if id.is_empty() || is_reserved_1p_mcp_id(id) || !store_path.is_file() {
        return Ok(false);
    }
    let conn = rusqlite::Connection::open(store_path)?;
    conn.busy_timeout(Duration::from_millis(1200))?;
    let affected = conn
        .execute(
            "DELETE FROM ZPERSISTENTCUSTOMLOCALMCPSERVER WHERE ZID = ?1 AND COALESCE(ZISBUNDLED, 0) = 0",
            params![id],
        )
        .unwrap_or(0);
    Ok(affected > 0)
}

/// 同步 macOS `com.google.GeminiMacOS` UserDefaults 中的 `<userAlias>_mcpTool_<id>_enabled` 偏好开关，
/// 确保用户在 Swivox 中新建/开启/关闭 MCP Server 时无需再去 `Gemini.app` 设置面板二次勾选。
fn sync_macos_gemini_user_defaults_mcp_enabled(server_id: &str, enabled: Option<bool>) {
    if is_mcp_test_override_active() {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let clean_id = server_id.trim();
        if clean_id.is_empty() {
            return;
        }
        let mut aliases = Vec::new();
        if let Some(app_support) = crate::session_vault::effective_gemini_app_support_dir()
            && let Ok(rd) = std::fs::read_dir(app_support.join("Data"))
        {
            for entry in rd.flatten() {
                if entry.path().is_dir()
                    && let Some(name) = entry.file_name().to_str()
                    && name.starts_with("user")
                    && name[4..].chars().all(|c| c.is_ascii_digit())
                {
                    aliases.push(name.to_string());
                }
            }
        }
        if aliases.is_empty() {
            aliases.push("user1".to_string());
        }
        aliases.sort();
        aliases.dedup();

        // 若是 `apple-apps` 二进制，同时联动 4 个 1P Apple 工具组；常规 ID 写入 `<alias>_mcpTool_<id>_enabled`
        let target_ids: Vec<&str> = if clean_id == "apple-apps" {
            vec![
                "apple-apps",
                "apple_calendar",
                "apple_reminders",
                "apple_notes",
                "apple_mail",
            ]
        } else {
            vec![clean_id]
        };

        for alias in &aliases {
            for tid in &target_ids {
                let key = format!("{alias}_mcpTool_{tid}_enabled");
                match enabled {
                    Some(flag) => {
                        let _ = std::process::Command::new("/usr/bin/defaults")
                            .args([
                                "write",
                                "com.google.GeminiMacOS",
                                &key,
                                "-bool",
                                if flag { "true" } else { "false" },
                            ])
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status();
                    }
                    None => {
                        if !is_reserved_1p_mcp_id(tid) {
                            let _ = std::process::Command::new("/usr/bin/defaults")
                                .args(["delete", "com.google.GeminiMacOS", &key])
                                .stdout(Stdio::null())
                                .stderr(Stdio::null())
                                .status();
                        }
                    }
                }
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (server_id, enabled);
    }
}

/// 将标准 MCP `tools/list` 返回的 `tools` JSON 数组转换为 `Gemini.app` 所需的 `[GeminiCachedMcpOperation]`。
pub fn convert_mcp_tools_json_to_operations(tools: &[Value]) -> Vec<GeminiCachedMcpOperation> {
    let mut ops = Vec::with_capacity(tools.len());
    for tool in tools {
        let Some(obj) = tool.as_object() else {
            continue;
        };
        let Some(name) = obj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let description = obj
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let annotations = obj.get("annotations").and_then(Value::as_object);
        let read_only_hint = annotations
            .and_then(|a| a.get("readOnlyHint"))
            .or_else(|| obj.get("readOnlyHint"))
            .and_then(Value::as_bool);
        let destructive_hint = annotations
            .and_then(|a| a.get("destructiveHint"))
            .or_else(|| obj.get("destructiveHint"))
            .and_then(Value::as_bool);
        let input_schema_json = obj
            .get("inputSchema")
            .or_else(|| obj.get("input_schema"))
            .filter(|v| v.is_object())
            .and_then(|schema| serde_json::to_string(schema).ok());

        ops.push(GeminiCachedMcpOperation {
            name: name.to_string(),
            description,
            read_only_hint,
            destructive_hint,
            input_schema_json,
        });
    }
    ops
}

/// 从 HTTP JSON 或 `text/event-stream` (`data: {...}`) 响应体中提取指定 `expected_id`（或首条）JSON-RPC 响应对象。
pub fn parse_mcp_http_rpc_body(raw_body: &str, expected_id: u64) -> anyhow::Result<Value> {
    let trimmed = raw_body.trim();
    if trimmed.is_empty() {
        bail!("MCP 服务端返回空响应体");
    }
    if trimmed.starts_with('{')
        && let Ok(val) = serde_json::from_str::<Value>(trimmed)
    {
        return Ok(val);
    }

    let mut fallback: Option<Value> = None;
    let mut data_buf = String::new();
    for line in trimmed.lines().chain(std::iter::once("")) {
        let l = line.trim_end_matches('\r');
        if let Some(rest) = l.strip_prefix("data:") {
            if !data_buf.is_empty() {
                data_buf.push('\n');
            }
            data_buf.push_str(rest.trim_start());
        } else if l.trim().is_empty() && !data_buf.is_empty() {
            if let Ok(val) = serde_json::from_str::<Value>(&data_buf) {
                if val.get("id").and_then(Value::as_u64) == Some(expected_id) {
                    return Ok(val);
                }
                if val.get("result").is_some() || val.get("error").is_some() {
                    fallback = Some(val);
                }
            }
            data_buf.clear();
        }
    }
    if let Some(val) = fallback {
        return Ok(val);
    }
    serde_json::from_str::<Value>(trimmed).context("解析 MCP JSON-RPC 响应失败")
}

async fn probe_http_mcp_operations(
    entry: &GeminiMcpServerEntry,
) -> anyhow::Result<(Vec<GeminiCachedMcpOperation>, Option<String>)> {
    let target_url = entry.url.trim();
    if target_url.is_empty() {
        bail!("HTTP MCP URL 为空");
    }
    let parsed = Url::parse(target_url).with_context(|| format!("非法 URL: {target_url}"))?;
    let is_loopback = parsed
        .host_str()
        .map(|h| {
            let clean = h.trim_start_matches('[').trim_end_matches(']');
            clean.eq_ignore_ascii_case("localhost")
                || clean.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
        })
        .unwrap_or(false);

    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(8));
    if is_loopback {
        builder = builder.no_proxy();
    }
    let client = builder.build().context("初始化 MCP HTTP 探测客户端失败")?;

    let apply_headers = |mut req: reqwest::RequestBuilder, session_id: Option<&str>| {
        req = req
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        if let Some(sid) = session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        for kv in &entry.headers {
            let k = kv.key.trim();
            if !k.is_empty() {
                req = req.header(k, kv.value.trim());
            }
        }
        req
    };

    let init_payload = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {
                "name": "Swivox-Gemini-MCP-Sync",
                "version": env!("CARGO_PKG_VERSION")
            }
        }
    });

    let init_resp = apply_headers(client.post(target_url), None)
        .body(serde_json::to_vec(&init_payload)?)
        .send()
        .await
        .with_context(|| format!("连接 MCP 服务 {target_url} 失败"))?;
    let init_status = init_resp.status();
    let session_id = init_resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let init_body = init_resp.text().await.unwrap_or_default();
    if !init_status.is_success() {
        bail!("initialize 返回 HTTP {init_status}");
    }
    let init_val = parse_mcp_http_rpc_body(&init_body, 1)?;
    if let Some(err) = init_val.get("error") {
        bail!("initialize 返回错误: {err}");
    }
    let instructions = init_val
        .pointer("/result/instructions")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let notif_payload = json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    });
    let _ = apply_headers(client.post(target_url), session_id.as_deref())
        .body(serde_json::to_vec(&notif_payload)?)
        .send()
        .await;

    let mut all_tools = Vec::new();
    let mut cursor: Option<String> = None;
    for page in 0..10u64 {
        let req_id = 2 + page;
        let params_val = match cursor.as_deref() {
            Some(c) => json!({ "cursor": c }),
            None => json!({}),
        };
        let list_payload = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "tools/list",
            "params": params_val
        });
        let resp = apply_headers(client.post(target_url), session_id.as_deref())
            .body(serde_json::to_vec(&list_payload)?)
            .send()
            .await
            .with_context(|| format!("请求 {target_url} tools/list 失败"))?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            bail!("tools/list 返回 HTTP {status}");
        }
        let val = parse_mcp_http_rpc_body(&body, req_id)?;
        if let Some(err) = val.get("error") {
            bail!("tools/list 返回错误: {err}");
        }
        if let Some(arr) = val.pointer("/result/tools").and_then(Value::as_array) {
            all_tools.extend(arr.iter().cloned());
        }
        cursor = val
            .pointer("/result/nextCursor")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if cursor.is_none() {
            break;
        }
    }

    Ok((convert_mcp_tools_json_to_operations(&all_tools), instructions))
}

async fn read_stdio_rpc_response<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    expected_id: u64,
) -> anyhow::Result<Value> {
    let mut line = String::new();
    for _ in 0..128 {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            bail!("MCP 子进程提前关闭了 stdout");
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<Value>(trimmed)
            && val.get("id").and_then(Value::as_u64) == Some(expected_id)
        {
            return Ok(val);
        }
    }
    bail!("未能在 MCP 子进程输出中读取到 id={expected_id} 的 JSON-RPC 响应")
}

async fn probe_stdio_mcp_operations(
    entry: &GeminiMcpServerEntry,
) -> anyhow::Result<(Vec<GeminiCachedMcpOperation>, Option<String>)> {
    let cmd_str = entry.command.trim();
    if cmd_str.is_empty() {
        bail!("Stdio MCP command 为空");
    }
    let mut cmd = tokio::process::Command::new(cmd_str);
    cmd.args(&entry.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        cmd.creation_flags(swivox_core::windows_create_no_window());
    }
    if !entry.cwd.trim().is_empty() {
        cmd.current_dir(entry.cwd.trim());
    }
    for kv in &entry.env {
        let k = kv.key.trim();
        if !k.is_empty() {
            cmd.env(k, &kv.value);
        }
    }

    let mut child = cmd
        .spawn()
        .with_context(|| format!("启动 MCP 子进程 `{cmd_str}` 失败"))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("无法获取 MCP 子进程 stdin"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("无法获取 MCP 子进程 stdout"))?;
    let mut reader = BufReader::new(stdout);

    let handshake = async {
        let init_line = format!(
            "{}\n",
            serde_json::to_string(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": {
                        "name": "Swivox-Gemini-MCP-Sync",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }))?
        );
        stdin.write_all(init_line.as_bytes()).await?;
        stdin.flush().await?;

        let init_val = read_stdio_rpc_response(&mut reader, 1).await?;
        if let Some(err) = init_val.get("error") {
            bail!("initialize 返回错误: {err}");
        }
        let instructions = init_val
            .pointer("/result/instructions")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let notif_and_list = format!(
            "{}\n{}\n",
            serde_json::to_string(&json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized"
            }))?,
            serde_json::to_string(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/list",
                "params": {}
            }))?
        );
        stdin.write_all(notif_and_list.as_bytes()).await?;
        stdin.flush().await?;

        let list_val = read_stdio_rpc_response(&mut reader, 2).await?;
        if let Some(err) = list_val.get("error") {
            bail!("tools/list 返回错误: {err}");
        }
        let tools = list_val
            .pointer("/result/tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok::<(Vec<GeminiCachedMcpOperation>, Option<String>), anyhow::Error>((
            convert_mcp_tools_json_to_operations(&tools),
            instructions,
        ))
    };

    let result = tokio::time::timeout(Duration::from_secs(8), handshake)
        .await
        .context("探测 Stdio MCP 工具列表超时（8s）")?;
    let _ = child.start_kill();
    result
}

/// 探测单个 MCP Server 的 `tools/list` 工具元数据（支持 HTTP JSON / SSE 与 Stdio）。
pub async fn probe_mcp_server_operations(
    entry: &GeminiMcpServerEntry,
) -> anyhow::Result<(Vec<GeminiCachedMcpOperation>, Option<String>)> {
    match entry.transport {
        McpTransport::Http => probe_http_mcp_operations(entry).await,
        McpTransport::Stdio => probe_stdio_mcp_operations(entry).await,
    }
}

/// 探测单个 MCP Server 并将结果同步写入本地缓存、`custom-local-mcp-servers.store`（如存在）及 UserDefaults 启用开关。
pub async fn probe_and_persist_single_server(
    entry: &GeminiMcpServerEntry,
) -> anyhow::Result<usize> {
    sync_macos_gemini_user_defaults_mcp_enabled(&entry.id, Some(entry.enabled));
    if is_reserved_1p_mcp_id(&entry.id) {
        if let Some(store_path) = effective_gemini_mcp_swiftdata_store_path() {
            let rows = read_swiftdata_cached_rows_at(&store_path);
            if let Some(&cnt) = rows.get(&entry.id) {
                return Ok(cnt);
            }
        }
    }
    let (ops, instructions) = probe_mcp_server_operations(entry).await?;
    let count = ops.len();
    update_local_probed_ops_cache(&entry.id, Some(&ops));
    if let Some(store_path) = effective_gemini_mcp_swiftdata_store_path() {
        let _ = upsert_swiftdata_mcp_operations_at(
            &store_path,
            entry,
            &ops,
            instructions.as_deref(),
        )?;
    }
    Ok(count)
}

fn read_root_document() -> anyhow::Result<Map<String, Value>> {
    let path = effective_gemini_mcp_config_path();
    if !path.is_file() {
        let mut root = Map::new();
        root.insert("mcpServers".to_string(), Value::Object(Map::new()));
        return Ok(root);
    }
    let raw = std::fs::read_to_string(&path)
        .with_context(|| format!("读取 {} 失败", path.display()))?;
    if raw.trim().is_empty() {
        let mut root = Map::new();
        root.insert("mcpServers".to_string(), Value::Object(Map::new()));
        return Ok(root);
    }
    let val: Value = serde_json::from_str(&raw)
        .with_context(|| format!("解析 {} JSON 失败", path.display()))?;
    let mut obj = val
        .as_object()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("mcp_config.json 顶层必须是 JSON 对象"))?;
    if !obj.contains_key("mcpServers") {
        obj.insert("mcpServers".to_string(), Value::Object(Map::new()));
    }
    Ok(obj)
}

fn write_root_document(root: &Map<String, Value>) -> anyhow::Result<()> {
    let path = effective_gemini_mcp_config_path();
    let pretty = serde_json::to_string_pretty(&Value::Object(root.clone()))?;
    swivox_core::settings::atomic_write(&path, format!("{pretty}\n").as_bytes())
        .with_context(|| format!("写入 {} 失败", path.display()))
}

fn is_bundled_helper_command(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    BUNDLED_HELPER_MCP_SPECS
        .iter()
        .any(|(_, bin, _, _)| trimmed.ends_with(bin))
}

fn parse_kv_list(val: Option<&Value>) -> Vec<McpKeyValue> {
    let Some(obj) = val.and_then(Value::as_object) else {
        return Vec::new();
    };
    obj.iter()
        .filter_map(|(k, v)| {
            let s = match v {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                _ => return None,
            };
            Some(McpKeyValue {
                key: k.clone(),
                value: s,
            })
        })
        .collect()
}

fn parse_server_entry(id: &str, obj: &Map<String, Value>) -> GeminiMcpServerEntry {
    let url = obj
        .get("url")
        .or_else(|| obj.get("serverUrl"))
        .or_else(|| obj.get("httpUrl"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let command = obj
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let transport = if !url.is_empty() && command.is_empty() {
        McpTransport::Http
    } else {
        McpTransport::Stdio
    };
    let args = obj
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default();
    let cwd = obj
        .get("cwd")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let env = parse_kv_list(obj.get("env"));
    let headers = parse_kv_list(obj.get("headers").or_else(|| obj.get("httpHeaders")));
    let disabled = obj
        .get("disabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let enabled_flag = obj.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    let enabled = !disabled && enabled_flag;
    let bundled_helper = is_bundled_helper_command(&command);

    GeminiMcpServerEntry {
        id: id.to_string(),
        transport,
        command,
        args,
        env,
        cwd,
        url,
        headers,
        enabled,
        bundled_helper,
        synced_tool_count: None,
        status_badge_zh: None,
        status_badge_en: None,
        status_tone: None,
        warning_zh: None,
        warning_en: None,
    }
}

fn decorate_entry_sync_metadata(
    entry: &mut GeminiMcpServerEntry,
    swiftdata_rows: &BTreeMap<String, usize>,
    local_cache: &BTreeMap<String, Vec<GeminiCachedMcpOperation>>,
    has_swiftdata_store: bool,
) {
    let is_http = entry.transport == McpTransport::Http;
    let non_loopback_http = is_http && !is_gemini_loopback_http_url(&entry.url);
    let reserved_1p = is_reserved_1p_mcp_id(&entry.id);

    let count = if has_swiftdata_store {
        swiftdata_rows.get(&entry.id).copied()
    } else {
        local_cache.get(&entry.id).map(Vec::len)
    };
    entry.synced_tool_count = count;

    if non_loopback_http {
        entry.status_badge_zh = Some("仅 Code Mode 可用".to_string());
        entry.status_badge_en = Some("Code Mode Only".to_string());
        entry.status_tone = Some("warn".to_string());
        entry.warning_zh = Some(
            "Gemini.app 主对话仅加载本地回环（127.0.0.1 / localhost / ::1）HTTP MCP；远端 URL 仅内置 Code Mode 可读取。"
                .to_string(),
        );
        entry.warning_en = Some(
            "Gemini.app main chat only loads loopback (127.0.0.1 / localhost / ::1) HTTP MCP URLs; remote URLs only apply to Code Mode."
                .to_string(),
        );
        return;
    }

    if reserved_1p && !entry.bundled_helper {
        entry.status_badge_zh = Some("与内置 1P 标识冲突".to_string());
        entry.status_badge_en = Some("Reserved 1P ID".to_string());
        entry.status_tone = Some("warn".to_string());
        entry.warning_zh = Some(format!(
            "`{}` 为 Gemini.app 保留的内置连接器标识，自定义 MCP 请改用其他 ID（如 `{}-custom`）。",
            entry.id, entry.id
        ));
        entry.warning_en = Some(format!(
            "`{}` is a reserved built-in Gemini.app connector ID; rename custom servers (e.g. `{}-custom`).",
            entry.id, entry.id
        ));
        return;
    }

    if !entry.enabled {
        return;
    }

    match count {
        Some(n) if n > 0 => {
            entry.status_badge_zh = Some(format!("已同步 {n} 个工具"));
            entry.status_badge_en = Some(format!("{n} tools synced"));
            entry.status_tone = Some("good".to_string());
        }
        _ => {
            if has_swiftdata_store {
                entry.status_badge_zh = Some("待同步工具清单".to_string());
                entry.status_badge_en = Some("Tools Not Synced".to_string());
                entry.status_tone = Some("warn".to_string());
                entry.warning_zh = Some(
                    "Gemini.app 尚未缓存该 MCP 的工具元数据（会话中将不可见）：请确认该服务已启动，点击右侧「探测同步工具」后重启 Gemini.app。"
                        .to_string(),
                );
                entry.warning_en = Some(
                    "Gemini.app has no cached tool metadata for this MCP yet: ensure the server is running, click Sync Tools, and restart Gemini.app."
                        .to_string(),
                );
            }
        }
    }
}

fn apply_entry_to_server_map(
    entry: &GeminiMcpServerEntry,
    existing: Option<&Map<String, Value>>,
) -> anyhow::Result<Map<String, Value>> {
    let mut out = existing.cloned().unwrap_or_default();
    for known in [
        "command",
        "args",
        "env",
        "cwd",
        "url",
        "serverUrl",
        "httpUrl",
        "headers",
        "httpHeaders",
        "disabled",
        "enabled",
    ] {
        out.remove(known);
    }

    match entry.transport {
        McpTransport::Stdio => {
            let cmd = entry.command.trim();
            if cmd.is_empty() {
                bail!("Stdio 类型的 MCP Server 必须填写启动命令（command）。");
            }
            out.insert("command".to_string(), Value::String(cmd.to_string()));
            let args: Vec<Value> = entry
                .args
                .iter()
                .map(|a| a.trim())
                .filter(|a| !a.is_empty())
                .map(|a| Value::String(a.to_string()))
                .collect();
            out.insert("args".to_string(), Value::Array(args));
            if !entry.cwd.trim().is_empty() {
                out.insert(
                    "cwd".to_string(),
                    Value::String(entry.cwd.trim().to_string()),
                );
            }
            let mut env_map = Map::new();
            for kv in &entry.env {
                let k = kv.key.trim();
                if !k.is_empty() {
                    env_map.insert(k.to_string(), Value::String(kv.value.clone()));
                }
            }
            if !env_map.is_empty() {
                out.insert("env".to_string(), Value::Object(env_map));
            }
        }
        McpTransport::Http => {
            let url = entry.url.trim();
            if url.is_empty() {
                bail!("HTTP / SSE 类型的 MCP Server 必须填写服务端 URL。");
            }
            out.insert("url".to_string(), Value::String(url.to_string()));
            let mut hdr_map = Map::new();
            for kv in &entry.headers {
                let k = kv.key.trim();
                if !k.is_empty() {
                    hdr_map.insert(k.to_string(), Value::String(kv.value.clone()));
                }
            }
            if !hdr_map.is_empty() {
                out.insert("headers".to_string(), Value::Object(hdr_map));
            }
        }
    }

    if !entry.enabled {
        out.insert("disabled".to_string(), Value::Bool(true));
    }

    Ok(out)
}

pub fn load_gemini_mcp_snapshot(custom_app_path: Option<&str>) -> anyhow::Result<GeminiMcpSnapshot> {
    let path = effective_gemini_mcp_config_path();
    let root = read_root_document()?;
    let servers_obj = root
        .get("mcpServers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    let store_path = effective_gemini_mcp_swiftdata_store_path();
    let has_swiftdata_store = store_path.as_deref().is_some_and(Path::is_file);
    let swiftdata_rows = store_path
        .as_deref()
        .map(read_swiftdata_cached_rows_at)
        .unwrap_or_default();
    let local_cache = read_local_probed_ops_cache();

    let mut servers = Vec::with_capacity(servers_obj.len());
    for (id, val) in &servers_obj {
        if let Some(obj) = val.as_object() {
            let mut entry = parse_server_entry(id, obj);
            decorate_entry_sync_metadata(
                &mut entry,
                &swiftdata_rows,
                &local_cache,
                has_swiftdata_store,
            );
            servers.push(entry);
        }
    }

    let install = discover_gemini_installation(custom_app_path);
    let helpers_dir_fallback = install
        .bundle_path
        .as_deref()
        .map(|b| PathBuf::from(b).join("Contents/Helpers"))
        .unwrap_or_else(|| PathBuf::from("/Applications/Gemini.app/Contents/Helpers"));

    let mut bundled_presets = Vec::with_capacity(BUNDLED_HELPER_MCP_SPECS.len());
    for (preset_id, bin_name, desc_zh, desc_en) in BUNDLED_HELPER_MCP_SPECS {
        let disk_helper = install
            .bundled_mcp_helpers
            .iter()
            .find(|h| h.preset_id == *preset_id);
        let binary_path = disk_helper
            .map(|h| h.binary_path.clone())
            .unwrap_or_else(|| helpers_dir_fallback.join(bin_name).display().to_string());
        let matched = servers.iter().find(|s| {
            s.id == *preset_id || s.id == *bin_name || s.command.trim().ends_with(bin_name)
        });
        bundled_presets.push(GeminiBundledMcpPresetStatus {
            preset_id: (*preset_id).to_string(),
            binary_name: (*bin_name).to_string(),
            binary_path,
            description_zh: (*desc_zh).to_string(),
            description_en: (*desc_en).to_string(),
            available_on_disk: disk_helper.is_some(),
            installed: matched.is_some(),
            enabled: matched.is_some_and(|s| s.enabled),
        });
    }

    let raw_json = serde_json::to_string_pretty(&Value::Object(root))?;
    Ok(GeminiMcpSnapshot {
        config_path: path.display().to_string(),
        servers,
        bundled_presets,
        raw_json,
        client_running: install.running,
        last_sync_note_zh: None,
        last_sync_note_en: None,
    })
}

pub fn upsert_gemini_mcp_server(
    mut entry: GeminiMcpServerEntry,
    custom_app_path: Option<&str>,
) -> anyhow::Result<GeminiMcpSnapshot> {
    entry.id = entry.id.trim().to_string();
    if entry.id.is_empty() {
        bail!("MCP Server 标识（ID）不能为空。");
    }
    let mut root = read_root_document()?;
    let servers_val = root
        .entry("mcpServers".to_string())
        .or_insert_with(|| json!({}));
    let servers_obj = servers_val
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("mcpServers 字段不是对象"))?;
    let existing = servers_obj.get(&entry.id).and_then(Value::as_object);
    let updated_map = apply_entry_to_server_map(&entry, existing)?;
    servers_obj.insert(entry.id.clone(), Value::Object(updated_map));
    write_root_document(&root)?;
    sync_macos_gemini_user_defaults_mcp_enabled(&entry.id, Some(entry.enabled));
    load_gemini_mcp_snapshot(custom_app_path)
}

pub fn set_gemini_mcp_server_enabled(
    server_id: &str,
    enabled: bool,
    custom_app_path: Option<&str>,
) -> anyhow::Result<GeminiMcpSnapshot> {
    let target = server_id.trim();
    let mut root = read_root_document()?;
    let servers_obj = root
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| anyhow::anyhow!("未找到 mcpServers 配置段"))?;
    let entry_obj = servers_obj
        .get_mut(target)
        .and_then(Value::as_object_mut)
        .with_context(|| format!("未找到 MCP Server: {target}"))?;
    entry_obj.remove("enabled");
    if enabled {
        entry_obj.remove("disabled");
    } else {
        entry_obj.insert("disabled".to_string(), Value::Bool(true));
    }
    write_root_document(&root)?;
    sync_macos_gemini_user_defaults_mcp_enabled(target, Some(enabled));
    load_gemini_mcp_snapshot(custom_app_path)
}

pub fn delete_gemini_mcp_server(
    server_id: &str,
    custom_app_path: Option<&str>,
) -> anyhow::Result<GeminiMcpSnapshot> {
    let target = server_id.trim();
    let mut root = read_root_document()?;
    if let Some(servers_obj) = root.get_mut("mcpServers").and_then(Value::as_object_mut) {
        servers_obj.remove(target);
    }
    write_root_document(&root)?;
    update_local_probed_ops_cache(target, None);
    if let Some(store_path) = effective_gemini_mcp_swiftdata_store_path() {
        let _ = delete_swiftdata_mcp_server_at(&store_path, target);
    }
    sync_macos_gemini_user_defaults_mcp_enabled(target, None);
    load_gemini_mcp_snapshot(custom_app_path)
}

/// 一键挂载（或启用）`/Applications/Gemini.app/Contents/Helpers/` 内置官方 MCP Server 预设。
pub fn install_bundled_mcp_preset(
    preset_id: &str,
    custom_app_path: Option<&str>,
) -> anyhow::Result<GeminiMcpSnapshot> {
    let target = preset_id.trim();
    let spec = BUNDLED_HELPER_MCP_SPECS
        .iter()
        .find(|(id, bin, _, _)| *id == target || *bin == target)
        .with_context(|| format!("未知的 Gemini 内置 MCP 预设: {target}"))?;

    let install = discover_gemini_installation(custom_app_path);
    let binary_path = install
        .bundled_mcp_helpers
        .iter()
        .find(|h| h.preset_id == spec.0)
        .map(|h| h.binary_path.clone())
        .unwrap_or_else(|| {
            let base = install
                .bundle_path
                .as_deref()
                .unwrap_or("/Applications/Gemini.app");
            PathBuf::from(base)
                .join("Contents/Helpers")
                .join(spec.1)
                .display()
                .to_string()
        });

    let entry = GeminiMcpServerEntry {
        id: spec.0.to_string(),
        transport: McpTransport::Stdio,
        command: binary_path,
        args: Vec::new(),
        env: Vec::new(),
        cwd: String::new(),
        url: String::new(),
        headers: Vec::new(),
        enabled: true,
        bundled_helper: true,
        ..Default::default()
    };
    upsert_gemini_mcp_server(entry, custom_app_path)
}

/// 批量导入标准 Claude / Gemini `mcpServers` JSON（支持顶层带 `mcpServers` 或直接传 `{ "<id>": { ... } }`）。
pub fn import_gemini_mcp_json(
    raw_json: &str,
    custom_app_path: Option<&str>,
) -> anyhow::Result<GeminiMcpSnapshot> {
    let trimmed = raw_json.trim();
    if trimmed.is_empty() {
        bail!("导入的 MCP JSON 内容不能为空。");
    }
    let parsed: Value = serde_json::from_str(trimmed).context("解析导入的 MCP JSON 失败")?;
    let obj = parsed
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("MCP JSON 顶层必须是对象"))?;

    let incoming_servers = if let Some(inner) = obj.get("mcpServers").and_then(Value::as_object) {
        inner
    } else {
        obj
    };
    if incoming_servers.is_empty() {
        bail!("未在 JSON 中找到任何 MCP Server 条目。");
    }

    let mut root = read_root_document()?;
    let servers_val = root
        .entry("mcpServers".to_string())
        .or_insert_with(|| json!({}));
    let dest = servers_val
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("mcpServers 字段不是对象"))?;

    let mut imported = 0usize;
    for (id, val) in incoming_servers {
        let clean_id = id.trim();
        let Some(server_obj) = val.as_object() else {
            continue;
        };
        if clean_id.is_empty() {
            continue;
        }
        let parsed_entry = parse_server_entry(clean_id, server_obj);
        let merged = apply_entry_to_server_map(&parsed_entry, Some(server_obj))?;
        dest.insert(clean_id.to_string(), Value::Object(merged));
        sync_macos_gemini_user_defaults_mcp_enabled(clean_id, Some(parsed_entry.enabled));
        imported += 1;
    }
    if imported == 0 {
        bail!("未识别到合法的 MCP Server 配置对象。");
    }

    write_root_document(&root)?;
    load_gemini_mcp_snapshot(custom_app_path)
}

fn entry_eligible_for_schema_probe(entry: &GeminiMcpServerEntry) -> bool {
    if !entry.enabled {
        return false;
    }
    if is_reserved_1p_mcp_id(&entry.id) && !entry.bundled_helper {
        return false;
    }
    if entry.transport == McpTransport::Http && !is_gemini_loopback_http_url(&entry.url) {
        return false;
    }
    true
}

/// 在后台自动补齐所有「已启用但客户端尚未缓存工具清单」的 MCP Server（用于 `mcp.snapshot` 自愈与启动前水合）。
pub async fn ensure_enabled_gemini_mcp_tools_hydrated(custom_app_path: Option<&str>) -> usize {
    let Ok(snap) = load_gemini_mcp_snapshot(custom_app_path) else {
        return 0;
    };
    let mut hydrated = 0usize;
    for srv in &snap.servers {
        if !entry_eligible_for_schema_probe(srv) {
            continue;
        }
        if srv.synced_tool_count.unwrap_or(0) > 0 {
            // 即便已有工具缓存，也确保 UserDefaults 中启用开关一致
            sync_macos_gemini_user_defaults_mcp_enabled(&srv.id, Some(true));
            continue;
        }
        if let Ok(cnt) = probe_and_persist_single_server(srv).await
            && cnt > 0
        {
            hydrated += 1;
        }
    }
    hydrated
}

/// 加载快照并对尚未水合工具清单的已启用 MCP 自动探测补齐一次。
pub async fn load_and_heal_gemini_mcp_snapshot(
    custom_app_path: Option<&str>,
) -> anyhow::Result<GeminiMcpSnapshot> {
    let hydrated = ensure_enabled_gemini_mcp_tools_hydrated(custom_app_path).await;
    let mut snap = load_gemini_mcp_snapshot(custom_app_path)?;
    if hydrated > 0 {
        let restart_tail_zh = if snap.client_running {
            "；检测到 Gemini.app 正在运行，请点击「同步并重启客户端」使其加载新工具"
        } else {
            ""
        };
        let restart_tail_en = if snap.client_running {
            "; restart Gemini.app to load the newly synced tools"
        } else {
            ""
        };
        snap.last_sync_note_zh = Some(format!(
            "已自动为 {hydrated} 个 MCP 服务补齐工具元数据缓存{restart_tail_zh}。"
        ));
        snap.last_sync_note_en = Some(format!(
            "Auto-synced tool metadata for {hydrated} MCP server(s){restart_tail_en}."
        ));
    }
    Ok(snap)
}

/// 保存单个 MCP Server 并立即探测同步其 `tools/list` 元数据。
pub async fn upsert_and_sync_gemini_mcp_server(
    entry: GeminiMcpServerEntry,
    custom_app_path: Option<&str>,
) -> anyhow::Result<GeminiMcpSnapshot> {
    let id = entry.id.trim().to_string();
    let snap_initial = upsert_gemini_mcp_server(entry, custom_app_path)?;
    let Some(saved) = snap_initial.servers.iter().find(|s| s.id == id).cloned() else {
        return Ok(snap_initial);
    };
    if !entry_eligible_for_schema_probe(&saved) {
        return Ok(snap_initial);
    }

    let probe_res = probe_and_persist_single_server(&saved).await;
    let mut snap = load_gemini_mcp_snapshot(custom_app_path)?;
    match probe_res {
        Ok(cnt) => {
            let restart_zh = if snap.client_running {
                "，请重启 Gemini.app 后在「任务（Task）模式」或 Code Mode 中使用"
            } else {
                "，启动 Gemini.app 后可在「任务（Task）模式」或 Code Mode 中直接使用"
            };
            snap.last_sync_note_zh = Some(format!(
                "已保存「{id}」并同步 {cnt} 个 MCP 工具至客户端{restart_zh}。"
            ));
            snap.last_sync_note_en = Some(format!(
                "Saved '{id}' and synced {cnt} MCP tools (restart Gemini.app and use Task mode or Code Mode)."
            ));
        }
        Err(err) => {
            snap.last_sync_note_zh = Some(format!(
                "已保存「{id}」，但暂未探测到工具清单（{err}）。请确认该 MCP 服务已启动后点击「同步工具」。"
            ));
            snap.last_sync_note_en = Some(format!(
                "Saved '{id}', but tool probe failed ({err}). Start the MCP server and click Sync Tools."
            ));
        }
    }
    Ok(snap)
}

/// 切换 MCP Server 启停状态并在启用时自动同步工具元数据与客户端开关。
pub async fn toggle_and_sync_gemini_mcp_server(
    server_id: &str,
    enabled: bool,
    custom_app_path: Option<&str>,
) -> anyhow::Result<GeminiMcpSnapshot> {
    let target = server_id.trim().to_string();
    let snap_initial = set_gemini_mcp_server_enabled(&target, enabled, custom_app_path)?;
    if !enabled {
        let mut snap = snap_initial;
        if snap.client_running {
            snap.last_sync_note_zh = Some(format!(
                "已停用 MCP Server：{target}（重启 Gemini.app 后完全卸载）。"
            ));
            snap.last_sync_note_en = Some(format!(
                "Disabled MCP Server: {target} (restart Gemini.app to apply)."
            ));
        }
        return Ok(snap);
    }
    let Some(saved) = snap_initial
        .servers
        .iter()
        .find(|s| s.id == target)
        .cloned()
    else {
        return Ok(snap_initial);
    };
    if !entry_eligible_for_schema_probe(&saved) {
        return Ok(snap_initial);
    }
    let probe_res = probe_and_persist_single_server(&saved).await;
    let mut snap = load_gemini_mcp_snapshot(custom_app_path)?;
    if let Ok(cnt) = probe_res {
        let restart_zh = if snap.client_running {
            "（请重启 Gemini.app 生效）"
        } else {
            ""
        };
        snap.last_sync_note_zh = Some(format!(
            "已启用「{target}」并同步 {cnt} 个工具{restart_zh}。"
        ));
        snap.last_sync_note_en = Some(format!("Enabled '{target}' ({cnt} tools synced)."));
    }
    Ok(snap)
}

/// 一键挂载内置预设并同步工具元数据。
pub async fn install_and_sync_bundled_mcp_preset(
    preset_id: &str,
    custom_app_path: Option<&str>,
) -> anyhow::Result<GeminiMcpSnapshot> {
    let snap_initial = install_bundled_mcp_preset(preset_id, custom_app_path)?;
    let target = preset_id.trim();
    if let Some(saved) = snap_initial
        .servers
        .iter()
        .find(|s| s.id == target || s.command.ends_with(target))
        .cloned()
    {
        let _ = probe_and_persist_single_server(&saved).await;
    }
    load_gemini_mcp_snapshot(custom_app_path)
}

/// 批量导入 JSON 并同步所有已启用 MCP Server 的工具元数据。
pub async fn import_and_sync_gemini_mcp_json(
    raw_json: &str,
    custom_app_path: Option<&str>,
) -> anyhow::Result<GeminiMcpSnapshot> {
    let _ = import_gemini_mcp_json(raw_json, custom_app_path)?;
    sync_gemini_mcp_tools(None, false, custom_app_path).await
}

/// 主动探测（单个或全部已启用）MCP Server 的 `tools/list`，同步写入 `Gemini.app` SwiftData 工具缓存，
/// 并支持可选一键重启 `Gemini.app` 使最新工具立即在客户端生效。
pub async fn sync_gemini_mcp_tools(
    target_server_id: Option<&str>,
    restart_client: bool,
    custom_app_path: Option<&str>,
) -> anyhow::Result<GeminiMcpSnapshot> {
    let initial = load_gemini_mcp_snapshot(custom_app_path)?;
    let filter_id = target_server_id.map(str::trim).filter(|s| !s.is_empty());

    // 若用户请求「同步并重启客户端」，先优雅停止运行中的 Gemini.app 再写 SQLite WAL，彻底消除 CoreData 内存缓存覆盖或锁竞争
    let was_running = initial.client_running;
    if restart_client && was_running {
        let custom_owned = custom_app_path.unwrap_or("").to_string();
        let _ = tokio::task::spawn_blocking(move || {
            crate::process::stop_gemini_app(Some(&custom_owned))
        })
        .await;
    }

    let mut ok_servers = Vec::new();
    let mut failed_servers = Vec::new();

    for srv in &initial.servers {
        if let Some(fid) = filter_id {
            if srv.id != fid {
                continue;
            }
        } else if !srv.enabled {
            sync_macos_gemini_user_defaults_mcp_enabled(&srv.id, Some(false));
            continue;
        }

        if srv.transport == McpTransport::Http && !is_gemini_loopback_http_url(&srv.url) {
            failed_servers.push(format!("{}（非本地回环 HTTP URL）", srv.id));
            continue;
        }

        match probe_and_persist_single_server(srv).await {
            Ok(cnt) => ok_servers.push((srv.id.clone(), cnt)),
            Err(err) => failed_servers.push(format!("{}（{err}）", srv.id)),
        }
    }

    let mut restarted_now = false;
    if restart_client {
        crate::accounts::launch_active_gemini_client(true).await?;
        restarted_now = true;
    }

    let mut snap = load_gemini_mcp_snapshot(custom_app_path)?;
    let total_tools: usize = ok_servers.iter().map(|(_, c)| *c).sum();
    let ok_desc = ok_servers
        .iter()
        .map(|(id, c)| format!("{id}: {c}"))
        .collect::<Vec<_>>()
        .join(", ");

    let (note_zh, note_en) = if ok_servers.is_empty() && !failed_servers.is_empty() {
        (
            format!(
                "MCP 工具探测失败：{}。请确认对应本地 MCP 服务已启动且端口可访问。",
                failed_servers.join("；")
            ),
            format!("MCP tool sync failed: {}.", failed_servers.join("; ")),
        )
    } else if ok_servers.is_empty() {
        (
            "当前没有处于启用状态的可同步 MCP 服务器。".to_string(),
            "No enabled MCP servers to sync.".to_string(),
        )
    } else {
        let tail_zh = if restarted_now {
            "；已重启 Gemini.app，现在可在新会话切至「任务（Task）模式」直接使用"
        } else if snap.client_running {
            "；请点击「同步并重启客户端」或重启 Gemini.app 后在「任务（Task）模式」使用"
        } else {
            "；启动 Gemini.app 后在「任务（Task）模式」或 Code Mode 中即可直接调用"
        };
        let fail_tail_zh = if failed_servers.is_empty() {
            String::new()
        } else {
            format!("（部分未就绪：{}）", failed_servers.join("；"))
        };
        (
            format!(
                "已同步 {} 个 MCP 服务共 {total_tools} 个工具（{ok_desc}）{tail_zh}{fail_tail_zh}。",
                ok_servers.len()
            ),
            format!(
                "Synced {} MCP server(s), {total_tools} tools total ({ok_desc}){}.",
                ok_servers.len(),
                if restarted_now {
                    "; restarted Gemini.app"
                } else {
                    ""
                }
            ),
        )
    };

    snap.last_sync_note_zh = Some(note_zh);
    snap.last_sync_note_en = Some(note_en);
    Ok(snap)
}
