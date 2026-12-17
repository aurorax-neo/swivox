//! `~/.gemini/config/mcp_config.json` 结构化管理、MCP `tools/list` 工具元数据实时探测、
//! `Gemini.app` 本地 SwiftData（`custom-local-mcp-servers.store`）工具缓存水合与内置 HTTP-Stdio 协议桥接。
//!
//! 背景（基于 `Gemini.app 1.153.4` 实机逆向验证）：
//! 1. `ChatQueryHandler` 与 `RemoteControlServiceImpl.registerDevice()` 在 `addMcpAndBrowserTools` 中直接把各启用
//!    自定义 MCP Server 的 `entry.supportedOperations` 展开为独立工具（`custom_local_mcp__<serverId>:<toolName>`）；
//!    若 `supportedOperations` 为空或反序列化失败，该 MCP Server 会被静默跳过。
//! 2. `McpOperationInfo`（`0x106329438`）中的 `inputSchemaJSON` 字段类型为 Swift `Foundation.Data?` 而非 `String?`：
//!    `Foundation.JSONEncoder` / `JSONDecoder` 默认按标准 Base64 编解码 `Data`，若直接写入裸 JSON 字符串会导致
//!    `DecodingError.dataCorrupted` 并使整组 `supportedOperations` 回退为空数组 `[]`。
//! 3. `McpServerRegistry.loadMcpConfigFile()` 启动时默认将 `mcp_config.json` 条目的 `supportedOperations` 置空，
//!    而 `loadPersistedServers()`（`custom-local-mcp-servers.store`）虽会加载 `ZSUPPORTEDOPERATIONSDATA`，但
//!    `PersistentCustomLocalMcpServer.toEntry()` 仅支持 `.stdio(command: ZCOMMAND, args: ZARGUMENTS, env: ZENVIRONMENTVARIABLES)`。
//!
//! 因此本模块在无损维护标准 `~/.gemini/config/mcp_config.json`（兼容内置 Code Mode `Helpers/agy`）的同时：
//! - 自动对已启用的 Stdio / HTTP MCP Server 执行 `initialize` + `tools/list` 握手探测；
//! - 将工具元数据（含 Base64 编码的 `inputSchemaJSON` `Data`）与 `NSKeyedArchiver` 参数同步写入
//!   `custom-local-mcp-servers.store`（对 HTTP / SSE 类型自动挂载 `swivox-plugin-gemini --mcp-http-stdio-bridge --url <url>`
//!   零配置桥接入口，请求头通过环境变量安全透传）；
//! - 同步写入 UserDefaults `<userAlias>_mcpTool_<id>_enabled` 启用状态。

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use swivox_core::mcp_config::{McpKeyValue, McpTransport};
use swivox_core::rusqlite::{self, OptionalExtension, params};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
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
pub const EMPTY_NSKEYEDARCHIVER_NSARRAY_BPLIST: &[u8] = &[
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

/// HTTP-Stdio 桥接子进程用于传递自定义 HTTP 请求头的环境变量键名（避免敏感 Token 出现在命令行参数中）。
pub const MCP_BRIDGE_HEADERS_ENV_KEY: &str = "SWIVOX_MCP_BRIDGE_HEADERS_JSON";

/// 校验字符串是否为合法的 Base64 编码 JSON 对象（对应 Swift `McpOperationInfo.inputSchemaJSON: Foundation.Data?`）。
pub fn is_valid_base64_json_object(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok(bytes) = BASE64_STANDARD.decode(trimmed) else {
        return false;
    };
    serde_json::from_slice::<Value>(&bytes).is_ok_and(|v| v.is_object())
}

/// 将任意合法 JSON 对象字符串或已是 Base64 的 `inputSchemaJSON` 归一化为标准 Base64 `Data` 字符串。
pub fn normalize_input_schema_base64(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if is_valid_base64_json_object(trimmed) {
        return Some(trimmed.to_string());
    }
    let parsed = serde_json::from_str::<Value>(trimmed).ok()?;
    if !parsed.is_object() {
        return None;
    }
    let canonical = serde_json::to_vec(&parsed).ok()?;
    Some(BASE64_STANDARD.encode(canonical))
}

enum BplistObj {
    Int(u64),
    Uid(u32),
    Str(String),
    Array(Vec<usize>),
    Dict(Vec<(usize, usize)>),
}

fn write_bplist_uint(buf: &mut Vec<u8>, val: u64) {
    if val <= 0xFF {
        buf.push(0x10);
        buf.push(val as u8);
    } else if val <= 0xFFFF {
        buf.push(0x11);
        buf.extend_from_slice(&(val as u16).to_be_bytes());
    } else if val <= 0xFFFF_FFFF {
        buf.push(0x12);
        buf.extend_from_slice(&(val as u32).to_be_bytes());
    } else {
        buf.push(0x13);
        buf.extend_from_slice(&val.to_be_bytes());
    }
}

fn write_bplist_type_and_count(buf: &mut Vec<u8>, marker_hi: u8, count: usize) {
    if count < 15 {
        buf.push((marker_hi << 4) | (count as u8));
    } else {
        buf.push((marker_hi << 4) | 0x0F);
        write_bplist_uint(buf, count as u64);
    }
}

fn write_bplist_obj_ref(buf: &mut Vec<u8>, idx: usize, ref_size: u8) {
    match ref_size {
        1 => buf.push(idx as u8),
        2 => buf.extend_from_slice(&(idx as u16).to_be_bytes()),
        _ => buf.extend_from_slice(&(idx as u32).to_be_bytes()),
    }
}

/// 将字符串切片编码为 Apple `NSKeyedArchiver` 二进制 plist（`bplist00`）格式的 `NSArray<NSString *>`，
/// 供 `Gemini.app` `PersistentCustomLocalMcpServer.ZARGUMENTS` 原生反序列化。
pub fn encode_nskeyedarchiver_string_array_bplist(args: &[String]) -> Vec<u8> {
    let n = args.len();
    let class_uid_idx = 16 + n;
    let first_str_idx = 17 + n;
    let class_dict_idx = 17 + 2 * n;

    let mut top_objects_refs = Vec::with_capacity(3 + n);
    top_objects_refs.push(11);
    top_objects_refs.push(12);
    for i in 0..n {
        top_objects_refs.push(first_str_idx + i);
    }
    top_objects_refs.push(class_dict_idx);

    let ns_objects_uid_refs: Vec<usize> = (0..n).map(|i| 16 + i).collect();

    let mut objs = Vec::with_capacity(23 + 2 * n);
    objs.push(BplistObj::Dict(vec![(1, 5), (2, 6), (3, 7), (4, 10)])); // 0
    objs.push(BplistObj::Str("$version".to_string())); // 1
    objs.push(BplistObj::Str("$archiver".to_string())); // 2
    objs.push(BplistObj::Str("$top".to_string())); // 3
    objs.push(BplistObj::Str("$objects".to_string())); // 4
    objs.push(BplistObj::Int(100_000)); // 5
    objs.push(BplistObj::Str("NSKeyedArchiver".to_string())); // 6
    objs.push(BplistObj::Dict(vec![(8, 9)])); // 7
    objs.push(BplistObj::Str("root".to_string())); // 8
    objs.push(BplistObj::Uid(1)); // 9
    objs.push(BplistObj::Array(top_objects_refs)); // 10
    objs.push(BplistObj::Str("$null".to_string())); // 11
    objs.push(BplistObj::Dict(vec![(13, 15), (14, class_uid_idx)])); // 12
    objs.push(BplistObj::Str("NS.objects".to_string())); // 13
    objs.push(BplistObj::Str("$class".to_string())); // 14
    objs.push(BplistObj::Array(ns_objects_uid_refs)); // 15
    for i in 0..n {
        objs.push(BplistObj::Uid((2 + i) as u32)); // 16 + i
    }
    objs.push(BplistObj::Uid((2 + n) as u32)); // 16 + n (class_uid_idx)
    for s in args {
        objs.push(BplistObj::Str(s.clone())); // 17 + n + i
    }
    objs.push(BplistObj::Dict(vec![
        (class_dict_idx + 1, class_dict_idx + 3),
        (class_dict_idx + 2, class_dict_idx + 4),
    ])); // class_dict_idx
    objs.push(BplistObj::Str("$classname".to_string())); // class_dict_idx + 1
    objs.push(BplistObj::Str("$classes".to_string())); // class_dict_idx + 2
    objs.push(BplistObj::Str("NSArray".to_string())); // class_dict_idx + 3
    objs.push(BplistObj::Array(vec![
        class_dict_idx + 3,
        class_dict_idx + 5,
    ])); // class_dict_idx + 4
    objs.push(BplistObj::Str("NSObject".to_string())); // class_dict_idx + 5

    let num_objects = objs.len();
    let ref_size: u8 = if num_objects <= 256 {
        1
    } else if num_objects <= 65_536 {
        2
    } else {
        4
    };

    let mut out = Vec::with_capacity(256 + n * 32);
    out.extend_from_slice(b"bplist00");
    let mut offsets = Vec::with_capacity(num_objects);

    for obj in &objs {
        offsets.push(out.len());
        match obj {
            BplistObj::Int(v) => write_bplist_uint(&mut out, *v),
            BplistObj::Uid(u) => {
                if *u <= 0xFF {
                    out.push(0x80);
                    out.push(*u as u8);
                } else if *u <= 0xFFFF {
                    out.push(0x81);
                    out.extend_from_slice(&(*u as u16).to_be_bytes());
                } else {
                    out.push(0x83);
                    out.extend_from_slice(&u.to_be_bytes());
                }
            }
            BplistObj::Str(s) => {
                if s.is_ascii() {
                    write_bplist_type_and_count(&mut out, 0x5, s.len());
                    out.extend_from_slice(s.as_bytes());
                } else {
                    let units: Vec<u16> = s.encode_utf16().collect();
                    write_bplist_type_and_count(&mut out, 0x6, units.len());
                    for u in units {
                        out.extend_from_slice(&u.to_be_bytes());
                    }
                }
            }
            BplistObj::Array(items) => {
                write_bplist_type_and_count(&mut out, 0xA, items.len());
                for idx in items {
                    write_bplist_obj_ref(&mut out, *idx, ref_size);
                }
            }
            BplistObj::Dict(pairs) => {
                write_bplist_type_and_count(&mut out, 0xD, pairs.len());
                for (k, _) in pairs {
                    write_bplist_obj_ref(&mut out, *k, ref_size);
                }
                for (_, v) in pairs {
                    write_bplist_obj_ref(&mut out, *v, ref_size);
                }
            }
        }
    }

    let offset_table_start = out.len();
    let offset_int_size: u8 = if offset_table_start <= 0xFF {
        1
    } else if offset_table_start <= 0xFFFF {
        2
    } else if offset_table_start <= 0xFFFF_FFFF {
        4
    } else {
        8
    };

    for &off in &offsets {
        match offset_int_size {
            1 => out.push(off as u8),
            2 => out.extend_from_slice(&(off as u16).to_be_bytes()),
            4 => out.extend_from_slice(&(off as u32).to_be_bytes()),
            _ => out.extend_from_slice(&(off as u64).to_be_bytes()),
        }
    }

    out.extend_from_slice(&[0u8; 6]);
    out.push(offset_int_size);
    out.push(ref_size);
    out.extend_from_slice(&(num_objects as u64).to_be_bytes());
    out.extend_from_slice(&0u64.to_be_bytes());
    out.extend_from_slice(&(offset_table_start as u64).to_be_bytes());
    out
}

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

/// 校验 HTTP MCP URL 是否为合法的 `http://` 或 `https://` 地址。
pub fn is_valid_http_mcp_url(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url.trim()) else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some_and(|h| !h.is_empty())
}

/// 解析内置 `--mcp-http-stdio-bridge` 桥接可执行文件路径（优先取已安装插件目录 `bin/swivox-plugin-gemini`）。
pub fn resolve_gemini_plugin_bridge_binary_path() -> PathBuf {
    let exe_name = if cfg!(windows) {
        "swivox-plugin-gemini.exe"
    } else {
        "swivox-plugin-gemini"
    };
    if let Some(plugin_dir) = crate::accounts::current_runtime_plugin_dir() {
        let cand = plugin_dir.join("bin").join(exe_name);
        if cand.is_file() {
            return cand;
        }
    }
    if !is_mcp_test_override_active() {
        let installed = swivox_core::paths::default_plugin_installed_dir("gemini")
            .join("bin")
            .join(exe_name);
        if installed.is_file() {
            return installed;
        }
        if let Ok(cur) = std::env::current_exe()
            && cur
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.starts_with("swivox-plugin-gemini"))
        {
            return cur;
        }
    }
    swivox_core::paths::default_plugin_installed_dir("gemini")
        .join("bin")
        .join(exe_name)
}

fn build_augmented_search_paths() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !p.as_os_str().is_empty() && !dirs.contains(&p) {
            dirs.push(p);
        }
    };

    if let Some(os_path) = std::env::var_os("PATH") {
        for p in std::env::split_paths(&os_path) {
            push_unique(p);
        }
    }

    if let Some(base) = directories::BaseDirs::new() {
        let home = base.home_dir();
        for rel in [
            ".local/bin",
            ".cargo/bin",
            ".bun/bin",
            ".deno/bin",
            ".volta/bin",
            ".pyenv/shims",
            ".asdf/shims",
            "Library/pnpm",
            ".local/share/pnpm",
            "Library/Application Support/fnm/aliases/default/bin",
            ".local/share/fnm/aliases/default/bin",
        ] {
            let cand = home.join(rel);
            if cand.is_dir() {
                push_unique(cand);
            }
        }
        let nvm_nodes = home.join(".nvm/versions/node");
        if let Ok(rd) = std::fs::read_dir(nvm_nodes) {
            let mut versions: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path().join("bin"))
                .filter(|p| p.is_dir())
                .collect();
            versions.sort();
            if let Some(latest_bin) = versions.pop() {
                push_unique(latest_bin);
            }
        }
    }

    #[cfg(unix)]
    for sys in [
        "/opt/homebrew/bin",
        "/opt/homebrew/sbin",
        "/usr/local/bin",
        "/usr/local/sbin",
        "/usr/bin",
        "/bin",
        "/usr/sbin",
        "/sbin",
    ] {
        push_unique(PathBuf::from(sys));
    }

    dirs
}

/// 按单个 MCP 条目的自定义 `env["PATH"]`、`cwd` 与系统增强目录解析 Stdio 命令绝对路径与最终 `PATH`。
pub fn resolve_stdio_command_for_entry(entry: &GeminiMcpServerEntry) -> (String, String) {
    let raw_cmd = entry.command.trim();
    let custom_env_path = entry
        .env
        .iter()
        .find(|kv| kv.key.trim() == "PATH")
        .map(|kv| kv.value.trim())
        .filter(|v| !v.is_empty());

    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Some(custom_p) = custom_env_path {
        for dir in std::env::split_paths(custom_p) {
            if !dir.as_os_str().is_empty() && !search_dirs.contains(&dir) {
                search_dirs.push(dir);
            }
        }
    }
    for dir in build_augmented_search_paths() {
        if !search_dirs.contains(&dir) {
            search_dirs.push(dir);
        }
    }

    let joined_path = std::env::join_paths(&search_dirs)
        .ok()
        .and_then(|os| os.into_string().ok())
        .unwrap_or_default();

    if raw_cmd.is_empty() {
        return (String::new(), joined_path);
    }

    let expanded = if let Some(rest) = raw_cmd.strip_prefix("~/")
        && let Some(base) = directories::BaseDirs::new()
    {
        base.home_dir().join(rest).display().to_string()
    } else {
        raw_cmd.to_string()
    };

    if expanded.contains('/') || expanded.contains('\\') {
        let exp_path = Path::new(&expanded);
        let cwd_trimmed = entry.cwd.trim();
        if exp_path.is_relative() && !cwd_trimmed.is_empty() {
            let clean_rel = exp_path.strip_prefix("./").unwrap_or(exp_path);
            let cwd_joined = Path::new(cwd_trimmed).join(clean_rel);
            if cwd_joined.is_file() {
                return (cwd_joined.display().to_string(), joined_path);
            }
        }
        return (expanded, joined_path);
    }

    #[cfg(windows)]
    let exts: &[&str] = &["", ".exe", ".cmd", ".bat"];
    #[cfg(not(windows))]
    let exts: &[&str] = &[""];

    let cwd_opt = {
        let c = entry.cwd.trim();
        (!c.is_empty()).then(|| Path::new(c))
    };

    for dir in &search_dirs {
        let base_dir = if dir.is_relative() {
            match cwd_opt {
                Some(cwd) => cwd.join(dir),
                None => dir.clone(),
            }
        } else {
            dir.clone()
        };
        for ext in exts {
            let cand = base_dir.join(format!("{expanded}{ext}"));
            if cand.is_file() {
                return (cand.display().to_string(), joined_path);
            }
        }
    }

    (expanded, joined_path)
}

/// 将裸命令名（如 `npx`、`uvx`、`python3`）解析为磁盘绝对路径（若存在），并返回增强后的 `PATH` 字符串，
/// 避免 Finder / LaunchServices 启动的 GUI 进程因默认 `PATH` 过窄而找不到工具链。
pub fn resolve_stdio_command_and_default_path(raw_cmd: &str) -> (String, String) {
    let dummy = GeminiMcpServerEntry {
        command: raw_cmd.to_string(),
        ..Default::default()
    };
    resolve_stdio_command_for_entry(&dummy)
}

fn serialize_bridge_headers_json(headers: &[McpKeyValue]) -> Option<String> {
    let mut hdr_map = Map::new();
    for kv in headers {
        let k = kv.key.trim();
        if !k.is_empty() {
            hdr_map.insert(k.to_string(), Value::String(kv.value.trim().to_string()));
        }
    }
    if hdr_map.is_empty() {
        None
    } else {
        serde_json::to_string(&Value::Object(hdr_map)).ok()
    }
}

/// 计算给定 MCP Server 写入 `custom-local-mcp-servers.store` 时的权威 `(ZCOMMAND, ZARGUMENTS_BPLIST, ZENVIRONMENTVARIABLES_MAP)`。
fn compute_swiftdata_launch_spec(
    entry: &GeminiMcpServerEntry,
) -> (String, Vec<u8>, Map<String, Value>) {
    let mut env_obj = Map::new();
    for kv in &entry.env {
        let k = kv.key.trim();
        if !k.is_empty() {
            env_obj.insert(k.to_string(), Value::String(kv.value.clone()));
        }
    }

    match entry.transport {
        McpTransport::Http => {
            let bridge_bin = resolve_gemini_plugin_bridge_binary_path()
                .display()
                .to_string();
            let bridge_args = vec![
                "--mcp-http-stdio-bridge".to_string(),
                "--url".to_string(),
                entry.url.trim().to_string(),
            ];
            if let Some(hdr_json) = serialize_bridge_headers_json(&entry.headers) {
                env_obj.insert(
                    MCP_BRIDGE_HEADERS_ENV_KEY.to_string(),
                    Value::String(hdr_json),
                );
            }
            (
                bridge_bin,
                encode_nskeyedarchiver_string_array_bplist(&bridge_args),
                env_obj,
            )
        }
        McpTransport::Stdio => {
            let (resolved_cmd, augmented_path) = resolve_stdio_command_for_entry(entry);
            let clean_args: Vec<String> = entry
                .args
                .iter()
                .map(|a| a.trim().to_string())
                .filter(|a| !a.is_empty())
                .collect();
            if !entry.bundled_helper
                && !env_obj.contains_key("PATH")
                && !augmented_path.is_empty()
            {
                env_obj.insert("PATH".to_string(), Value::String(augmented_path));
            }
            (
                resolved_cmd,
                encode_nskeyedarchiver_string_array_bplist(&clean_args),
                env_obj,
            )
        }
    }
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
        let _ = swivox_core::settings::atomic_write_private(&path, &bytes);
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

#[derive(Debug, Clone, Default)]
struct SwiftDataCachedMcpRow {
    tool_count: usize,
    is_bundled: bool,
    command: String,
    arguments_blob: Vec<u8>,
    env_blob: Vec<u8>,
    sandbox_is_null: bool,
    operations: Vec<GeminiCachedMcpOperation>,
    server_description: String,
}

fn swiftdata_row_matches_entry_spec(
    row: &SwiftDataCachedMcpRow,
    entry: &GeminiMcpServerEntry,
) -> bool {
    if row.is_bundled || is_reserved_1p_mcp_id(&entry.id) {
        return row.tool_count > 0;
    }
    if row.tool_count == 0 || row.operations.is_empty() || !row.sandbox_is_null {
        return false;
    }
    if !row.operations.iter().all(|op| {
        op.input_schema_json
            .as_deref()
            .is_none_or(is_valid_base64_json_object)
    }) {
        return false;
    }
    let (exp_cmd, exp_args, exp_env) = compute_swiftdata_launch_spec(entry);
    if row.command != exp_cmd || row.arguments_blob != exp_args {
        return false;
    }
    let actual_env: Map<String, Value> =
        serde_json::from_slice(&row.env_blob).unwrap_or_default();
    for (k, exp_v) in &exp_env {
        if k == "PATH" && entry.env.iter().all(|kv| kv.key.trim() != "PATH") {
            if actual_env
                .get("PATH")
                .and_then(Value::as_str)
                .unwrap_or("")
                .is_empty()
            {
                return false;
            }
            continue;
        }
        if actual_env.get(k) != Some(exp_v) {
            return false;
        }
    }
    if entry.transport == McpTransport::Http
        && entry.headers.is_empty()
        && actual_env.contains_key(MCP_BRIDGE_HEADERS_ENV_KEY)
    {
        return false;
    }
    true
}

fn read_swiftdata_cached_rows_at(store_path: &Path) -> BTreeMap<String, SwiftDataCachedMcpRow> {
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
    let Ok(mut stmt) = conn.prepare(
        "SELECT ZID,
                COALESCE(ZISBUNDLED, 0),
                COALESCE(ZCOMMAND, ''),
                ZARGUMENTS,
                ZENVIRONMENTVARIABLES,
                ZSANDBOXCONFIGDATA,
                ZSUPPORTEDOPERATIONSDATA,
                COALESCE(ZSERVERDESCRIPTION, '')
         FROM ZPERSISTENTCUSTOMLOCALMCPSERVER",
    ) else {
        return out;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        let id: Option<String> = row.get(0)?;
        let is_bundled: i64 = row.get(1)?;
        let cmd: String = row.get(2)?;
        let args_blob: Option<Vec<u8>> = row.get(3)?;
        let env_blob: Option<Vec<u8>> = row.get(4)?;
        let sbx_blob: Option<Vec<u8>> = row.get(5)?;
        let ops_blob: Option<Vec<u8>> = row.get(6)?;
        let desc: String = row.get(7)?;
        Ok((id, is_bundled, cmd, args_blob, env_blob, sbx_blob, ops_blob, desc))
    }) else {
        return out;
    };
    for r in rows.flatten() {
        let Some(id) = r.0.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
            continue;
        };
        let operations = r
            .6
            .as_deref()
            .and_then(|bytes| serde_json::from_slice::<Vec<GeminiCachedMcpOperation>>(bytes).ok())
            .unwrap_or_default();
        let tool_count = if !operations.is_empty() {
            operations.len()
        } else {
            r.6.as_deref()
                .and_then(|bytes| serde_json::from_slice::<Vec<Value>>(bytes).ok())
                .map(|arr| arr.len())
                .unwrap_or(0)
        };
        out.insert(
            id,
            SwiftDataCachedMcpRow {
                tool_count,
                is_bundled: r.1 != 0,
                command: r.2,
                arguments_blob: r.3.unwrap_or_default(),
                env_blob: r.4.unwrap_or_default(),
                sandbox_is_null: r.5.is_none(),
                operations,
                server_description: r.7,
            },
        );
    }
    out
}

/// 将探测到的 MCP 工具元数据与启动参数写入 `Gemini.app` 本地 SwiftData SQLite 存储（`ZPERSISTENTCUSTOMLOCALMCPSERVER`）。
///
/// 安全约束：
/// - 仅在 `store_path` 已存在且包含 `ZPERSISTENTCUSTOMLOCALMCPSERVER` 表时写入，不伪造空壳 CoreData 库；
/// - 绝不覆盖 `ZISBUNDLED = 1` 或保留 1P ID（`git`、`obsidian`、`blender`、`autodesk`、`apple_*`）；
/// - 对 HTTP / SSE MCP 自动挂载 `swivox-plugin-gemini --mcp-http-stdio-bridge --url <url>`，并将 `ZSANDBOXCONFIGDATA` 置为 `NULL`；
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

    let normalized_ops: Vec<GeminiCachedMcpOperation> = operations
        .iter()
        .map(|op| {
            let mut cloned = op.clone();
            cloned.input_schema_json = cloned
                .input_schema_json
                .as_deref()
                .and_then(normalize_input_schema_base64);
            cloned
        })
        .collect();
    let ops_json = serde_json::to_vec(&normalized_ops)?;
    let (command_col, args_bplist, env_obj) = compute_swiftdata_launch_spec(entry);
    let env_json = serde_json::to_vec(&Value::Object(env_obj))?;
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
                 ZARGUMENTS = ?5,
                 ZENVIRONMENTVARIABLES = ?6,
                 ZSANDBOXCONFIGDATA = NULL,
                 ZSUPPORTEDOPERATIONSDATA = ?7
             WHERE Z_PK = ?8 AND COALESCE(ZISBUNDLED, 0) = 0",
            params![
                z_opt.saturating_add(1),
                id,
                command_col,
                desc_col,
                args_bplist,
                env_json,
                ops_json,
                pk
            ],
        )?;
    } else {
        let ent_and_max: Option<(i64, i64)> = tx
            .query_row(
                "SELECT Z_ENT, COALESCE(Z_MAX, 0) FROM Z_PRIMARYKEY WHERE Z_NAME = 'PersistentCustomLocalMcpServer' LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((z_ent, z_max_pk)) = (match ent_and_max {
            Some(pair) => Some(pair),
            None => tx
                .query_row(
                    "SELECT Z_ENT FROM ZPERSISTENTCUSTOMLOCALMCPSERVER LIMIT 1",
                    [],
                    |r| Ok((r.get::<_, i64>(0)?, 0i64)),
                )
                .optional()?,
        }) else {
            return Ok(false);
        };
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
                args_bplist,
                env_json,
                Option::<&[u8]>::None,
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

#[cfg(target_os = "macos")]
fn discover_macos_gemini_user_aliases() -> Vec<String> {
    let mut aliases = vec!["user1".to_string()];
    let mut collect_from_data_dir = |data_dir: &Path| {
        if let Ok(rd) = std::fs::read_dir(data_dir) {
            for entry in rd.flatten() {
                if entry.path().is_dir()
                    && let Some(name) = entry.file_name().to_str()
                    && name.starts_with("user")
                    && !name[4..].is_empty()
                    && name[4..].chars().all(|c| c.is_ascii_digit())
                {
                    aliases.push(name.to_string());
                }
            }
        }
    };

    if let Some(app_support) = crate::session_vault::effective_gemini_app_support_dir() {
        collect_from_data_dir(&app_support.join("Data"));
    }
    let vaults_root = crate::session_vault::effective_app_sessions_root();
    if let Ok(rd) = std::fs::read_dir(vaults_root) {
        for v in rd.flatten() {
            if v.path().is_dir() {
                collect_from_data_dir(&v.path().join("data"));
            }
        }
    }

    aliases.sort();
    aliases.dedup();
    aliases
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
        let aliases = discover_macos_gemini_user_aliases();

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
            .and_then(|schema| serde_json::to_vec(schema).ok())
            .map(|bytes| BASE64_STANDARD.encode(bytes));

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

/// 从 HTTP JSON 或 `text/event-stream` (`data: {...}`) 响应体中提取匹配 `expected_id`（支持数字或字符串 ID）的 JSON-RPC 对象。
pub fn parse_mcp_http_rpc_body_for_id(
    raw_body: &str,
    expected_id: Option<&Value>,
) -> anyhow::Result<Value> {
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
                if let Some(exp) = expected_id
                    && val.get("id") == Some(exp)
                {
                    return Ok(val);
                }
                if val.get("result").is_some()
                    || val.get("error").is_some()
                    || (expected_id.is_none() && val.get("method").is_some())
                {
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

/// 从 HTTP JSON 或 `text/event-stream` (`data: {...}`) 响应体中提取指定 `expected_id`（或首条）JSON-RPC 响应对象。
pub fn parse_mcp_http_rpc_body(raw_body: &str, expected_id: u64) -> anyhow::Result<Value> {
    let id_val = Value::from(expected_id);
    parse_mcp_http_rpc_body_for_id(raw_body, Some(&id_val))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StdioRpcFraming {
    Newline,
    ContentLength,
}

const MAX_STDIO_JSONRPC_FRAME_BYTES: usize = 32 * 1024 * 1024;

async fn write_stdio_jsonrpc_with_framing<W: tokio::io::AsyncWrite + Unpin>(
    output: &mut W,
    val: &Value,
    _framing: StdioRpcFraming,
) -> anyhow::Result<()> {
    // MCP 2024-11-05 / 2025-03-26 Stdio Transport 规范规定 stdout 统一采用无内嵌换行的单行 JSON + '\n' 分帧。
    let mut line = serde_json::to_vec(val)?;
    line.push(b'\n');
    output.write_all(&line).await?;
    output.flush().await?;
    Ok(())
}

/// 读取单行字节流并限制最大长度（32 MiB），防止无换行畸形输入引发内存膨胀。
async fn read_bounded_line_bytes<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
) -> anyhow::Result<usize> {
    buf.clear();
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(total);
        }
        if let Some(nl_pos) = available.iter().position(|&b| b == b'\n') {
            let take = nl_pos + 1;
            if total.saturating_add(take) > MAX_STDIO_JSONRPC_FRAME_BYTES {
                reader.consume(take);
                bail!("MCP stdio 单行超过 32 MiB 安全上限");
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(total + take);
        }
        let chunk_len = available.len();
        if total.saturating_add(chunk_len) > MAX_STDIO_JSONRPC_FRAME_BYTES {
            reader.consume(chunk_len);
            bail!("MCP stdio 单行超过 32 MiB 安全上限");
        }
        buf.extend_from_slice(available);
        reader.consume(chunk_len);
        total += chunk_len;
    }
}

/// 从 Stdio 输入流读取下一条 JSON-RPC 消息及其原始分帧方式（同时兼容换行分隔 JSON 与 `Content-Length:` 帧头格式）。
async fn read_next_stdio_jsonrpc_framed_message<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
) -> anyhow::Result<Option<(Result<Value, String>, StdioRpcFraming)>> {
    let mut line_bytes = Vec::new();
    loop {
        let n = read_bounded_line_bytes(reader, &mut line_bytes).await?;
        if n == 0 {
            return Ok(None);
        }
        let line_str = String::from_utf8_lossy(&line_bytes);
        let trimmed = line_str.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((hdr_k, hdr_v)) = trimmed.split_once(':')
            && hdr_k.trim().eq_ignore_ascii_case("content-length")
            && let Ok(content_len) = hdr_v.trim().parse::<usize>()
        {
            if content_len > MAX_STDIO_JSONRPC_FRAME_BYTES {
                bail!("MCP stdio Content-Length 超过 32 MiB 安全上限");
            }
            loop {
                let hn = read_bounded_line_bytes(reader, &mut line_bytes).await?;
                if hn == 0 || String::from_utf8_lossy(&line_bytes).trim().is_empty() {
                    break;
                }
            }
            let mut body = vec![0u8; content_len];
            reader.read_exact(&mut body).await?;
            let parsed = serde_json::from_slice::<Value>(&body)
                .map_err(|e| format!("解析 Content-Length JSON-RPC 失败: {e}"));
            return Ok(Some((parsed, StdioRpcFraming::ContentLength)));
        }
        let parsed = serde_json::from_str::<Value>(trimmed)
            .map_err(|e| format!("解析单行 JSON-RPC 失败: {e}"));
        return Ok(Some((parsed, StdioRpcFraming::Newline)));
    }
}

/// 从 Stdio 输入流读取下一条有效 JSON-RPC 消息（供本地 Stdio 子进程握手探测复用）。
async fn read_next_stdio_jsonrpc_message<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
) -> anyhow::Result<Option<Value>> {
    while let Some((res, _framing)) = read_next_stdio_jsonrpc_framed_message(reader).await? {
        if let Ok(val) = res {
            return Ok(Some(val));
        }
    }
    Ok(None)
}

/// 内置 MCP Stdio ↔ Streamable HTTP / SSE 协议桥接核心（支持任意异步读写流，便于单元测试全链路验证）。
///
/// 协议特性：
/// - 自动维护 `Mcp-Session-Id` 会话头，并在退出时尽力发送 `DELETE` 释放远端会话；
/// - 正确处理通知帧与客户端响应帧（如 `notifications/initialized` 或 `sampling`/`roots` 客户端响应返回 `202 Accepted` 空体时不向 stdout 输出伪错误）；
/// - 自动保持输入/输出分帧一致（换行分隔 JSON 或 `Content-Length:`），单帧畸形返回 `-32700` 不崩溃；
/// - 同时兼容 `application/json` 单次响应与 `text/event-stream` 流式事件（含中间服务端通知实时透传）；
/// - 当本地 HTTP MCP 服务重启导致旧 `Mcp-Session-Id` 返回 `404` 时，自动重放 `initialize` 自愈会话；
/// - 网络故障或非 2xx 错误时返回标准 JSON-RPC `error` 对象，绝不挂死 `Gemini.app` 调用协程。
pub async fn run_mcp_http_stdio_bridge_io<R, W>(
    target_url: &str,
    headers: &[McpKeyValue],
    input: R,
    mut output: W,
) -> anyhow::Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let clean_url = target_url.trim();
    if clean_url.is_empty() {
        bail!("MCP bridge URL 不能为空");
    }
    let parsed = Url::parse(clean_url).with_context(|| format!("非法 MCP URL: {clean_url}"))?;
    let is_loopback = parsed
        .host_str()
        .map(|h| {
            let clean = h.trim_start_matches('[').trim_end_matches(']');
            clean.eq_ignore_ascii_case("localhost")
                || clean.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
        })
        .unwrap_or(false);

    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(300));
    if is_loopback {
        builder = builder.no_proxy();
    } else {
        let has_env_proxy = [
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
            "all_proxy",
        ]
        .iter()
        .any(|k| {
            std::env::var_os(k)
                .is_some_and(|v| !v.to_string_lossy().trim().is_empty())
        });
        if !has_env_proxy {
            let state = crate::accounts::load_gemini_state();
            let active_acc = state
                .active_account_id
                .as_deref()
                .and_then(|id| state.accounts.iter().find(|a| a.id == id));
            let resolved_px =
                crate::accounts::effective_proxy_for_gemini_account(active_acc, &state)
                    .ok()
                    .flatten()
                    .or_else(|| {
                        swivox_core::network_proxies::resolve_client_proxy_spec("gemini_app")
                    });
            if let Some(px_spec) = resolved_px {
                let trimmed_px = px_spec.trim();
                if trimmed_px.eq_ignore_ascii_case("direct") {
                    builder = builder.no_proxy();
                } else if !trimmed_px.is_empty()
                    && let Ok(px) = reqwest::Proxy::all(trimmed_px)
                {
                    builder = builder.proxy(px);
                }
            }
        }
    }
    let client = builder.build().context("构建 MCP HTTP 桥接客户端失败")?;

    let build_post = |sid: Option<&str>| -> reqwest::RequestBuilder {
        let mut req = client
            .post(clean_url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        if let Some(s) = sid {
            req = req.header("Mcp-Session-Id", s);
        }
        for kv in headers {
            let k = kv.key.trim();
            if !k.is_empty() {
                req = req.header(k, kv.value.trim());
            }
        }
        req
    };

    let mut reader = BufReader::new(input);
    let mut session_id: Option<String> = None;
    let mut last_init_request: Option<Value> = None;

    while let Some((msg_res, framing)) = read_next_stdio_jsonrpc_framed_message(&mut reader).await? {
        let msg = match msg_res {
            Ok(m) => m,
            Err(parse_err) => {
                let err_obj = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {
                        "code": -32700,
                        "message": parse_err
                    }
                });
                write_stdio_jsonrpc_with_framing(&mut output, &err_obj, framing).await?;
                continue;
            }
        };

        let req_id = msg.get("id").filter(|v| !v.is_null()).cloned();
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let has_method = !method.trim().is_empty();
        // 仅标准 JSON-RPC Request（同时含 method 与非 null id）需要服务端返回对应响应；
        // Notification（无 id）与 Client-to-Server Response（无 method，服务端常回 202 空体）不应伪造错误响应。
        let expects_reply = has_method && req_id.is_some();
        let is_init = method == "initialize";
        if is_init {
            last_init_request = Some(msg.clone());
        }

        let payload_bytes = match serde_json::to_vec(&msg) {
            Ok(b) => b,
            Err(err) => {
                if expects_reply
                    && let Some(id) = req_id
                {
                    let err_obj = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {
                            "code": -32700,
                            "message": format!("Serialize MCP request failed: {err}")
                        }
                    });
                    write_stdio_jsonrpc_with_framing(&mut output, &err_obj, framing).await?;
                }
                continue;
            }
        };

        let mut resp_res = build_post(if is_init {
            None
        } else {
            session_id.as_deref()
        })
        .body(payload_bytes.clone())
        .send()
        .await;

        // 若本地 HTTP MCP 服务曾重启导致旧 Mcp-Session-Id 失效返回 404，自动重放握手恢复一次会话
        if let Ok(ref resp) = resp_res
            && resp.status().as_u16() == 404
            && !is_init
            && session_id.is_some()
            && let Some(ref init_req) = last_init_request
        {
            session_id = None;
            if let Ok(init_bytes) = serde_json::to_vec(init_req)
                && let Ok(reinit_resp) = build_post(None).body(init_bytes).send().await
                && reinit_resp.status().is_success()
            {
                if let Some(new_sid) = reinit_resp
                    .headers()
                    .get("mcp-session-id")
                    .and_then(|v| v.to_str().ok())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                {
                    session_id = Some(new_sid);
                }
                let _ = reinit_resp.bytes().await;
                let notif_bytes = serde_json::to_vec(&json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/initialized"
                }))
                .unwrap_or_default();
                let _ = build_post(session_id.as_deref())
                    .body(notif_bytes)
                    .send()
                    .await;
                resp_res = build_post(session_id.as_deref())
                    .body(payload_bytes)
                    .send()
                    .await;
            }
        }

        let mut resp = match resp_res {
            Ok(r) => r,
            Err(err) => {
                if expects_reply
                    && let Some(id) = req_id
                {
                    let err_obj = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {
                            "code": -32000,
                            "message": format!("MCP HTTP connection failed ({clean_url}): {err}")
                        }
                    });
                    write_stdio_jsonrpc_with_framing(&mut output, &err_obj, framing).await?;
                }
                continue;
            }
        };

        if let Some(new_sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            session_id = Some(new_sid);
        }

        let status = resp.status();
        let is_sse = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));

        if !status.is_success() {
            let err_body = resp.text().await.unwrap_or_default();
            if expects_reply
                && let Some(id) = req_id
            {
                if let Ok(mut rpc_err) = parse_mcp_http_rpc_body_for_id(&err_body, Some(&id))
                    && rpc_err.get("error").is_some()
                {
                    if let Some(obj) = rpc_err.as_object_mut() {
                        obj.insert("id".to_string(), id);
                    }
                    write_stdio_jsonrpc_with_framing(&mut output, &rpc_err, framing).await?;
                } else {
                    let snippet: String = err_body.trim().chars().take(280).collect();
                    let err_obj = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {
                            "code": -32000,
                            "message": if snippet.is_empty() {
                                format!("MCP HTTP server returned {status}")
                            } else {
                                format!("MCP HTTP server returned {status}: {snippet}")
                            }
                        }
                    });
                    write_stdio_jsonrpc_with_framing(&mut output, &err_obj, framing).await?;
                }
            }
            continue;
        }

        if is_sse {
            let mut line_buf: Vec<u8> = Vec::new();
            let mut data_lines: Vec<String> = Vec::new();
            let mut matched = false;
            let mut fallback_val: Option<Value> = None;
            let mut stream_err_msg: Option<String> = None;

            let flush_event = |data_lines: &mut Vec<String>,
                               fallback_val: &mut Option<Value>|
             -> Option<Value> {
                if data_lines.is_empty() {
                    return None;
                }
                let joined = data_lines.join("\n");
                data_lines.clear();
                let Ok(val) = serde_json::from_str::<Value>(&joined) else {
                    return None;
                };
                if expects_reply
                    && let Some(ref exp_id) = req_id
                    && val.get("id") == Some(exp_id)
                {
                    return Some(val);
                }
                if val.get("method").is_some() {
                    return Some(val);
                }
                if expects_reply
                    && (val.get("result").is_some() || val.get("error").is_some())
                    && (val.get("id").is_none() || val.get("id") == req_id.as_ref())
                {
                    *fallback_val = Some(val);
                }
                None
            };

            'sse_chunks: loop {
                match resp.chunk().await {
                    Ok(Some(chunk)) => {
                        for &b in chunk.as_ref() {
                            if b == b'\n' {
                                let line_str = String::from_utf8_lossy(&line_buf)
                                    .trim_end_matches('\r')
                                    .to_string();
                                line_buf.clear();
                                if let Some(rest) = line_str.strip_prefix("data:") {
                                    data_lines
                                        .push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
                                } else if line_str.trim().is_empty()
                                    && let Some(ev_val) =
                                        flush_event(&mut data_lines, &mut fallback_val)
                                {
                                    let is_final = expects_reply
                                        && req_id
                                            .as_ref()
                                            .is_some_and(|exp| ev_val.get("id") == Some(exp));
                                    write_stdio_jsonrpc_with_framing(&mut output, &ev_val, framing)
                                        .await?;
                                    if is_final {
                                        matched = true;
                                        break 'sse_chunks;
                                    }
                                }
                            } else {
                                line_buf.push(b);
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        stream_err_msg = Some(err.to_string());
                        break;
                    }
                }
            }

            if !matched {
                if !line_buf.is_empty() {
                    let tail_str = String::from_utf8_lossy(&line_buf)
                        .trim_end_matches('\r')
                        .to_string();
                    if let Some(rest) = tail_str.strip_prefix("data:") {
                        data_lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
                    }
                }
                if let Some(ev_val) = flush_event(&mut data_lines, &mut fallback_val) {
                    let is_final = expects_reply
                        && req_id
                            .as_ref()
                            .is_some_and(|exp| ev_val.get("id") == Some(exp));
                    write_stdio_jsonrpc_with_framing(&mut output, &ev_val, framing).await?;
                    if is_final {
                        matched = true;
                    }
                }
            }

            if !matched && expects_reply {
                if let Some(fb) = fallback_val {
                    write_stdio_jsonrpc_with_framing(&mut output, &fb, framing).await?;
                } else if let Some(id) = req_id {
                    let msg_txt = match stream_err_msg {
                        Some(e) => format!("MCP SSE stream read error: {e}"),
                        None => "MCP SSE stream closed without returning a response".to_string(),
                    };
                    let err_obj = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {
                            "code": -32000,
                            "message": msg_txt
                        }
                    });
                    write_stdio_jsonrpc_with_framing(&mut output, &err_obj, framing).await?;
                }
            }
        } else {
            let body = resp.text().await.unwrap_or_default();
            if body.trim().is_empty() {
                if expects_reply
                    && let Some(id) = req_id
                {
                    let err_obj = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {
                            "code": -32000,
                            "message": "MCP HTTP server returned an empty response body"
                        }
                    });
                    write_stdio_jsonrpc_with_framing(&mut output, &err_obj, framing).await?;
                }
                continue;
            }
            match parse_mcp_http_rpc_body_for_id(&body, if expects_reply { req_id.as_ref() } else { None }) {
                Ok(val) => {
                    if expects_reply || val.get("method").is_some() {
                        write_stdio_jsonrpc_with_framing(&mut output, &val, framing).await?;
                    }
                }
                Err(err) => {
                    if expects_reply
                        && let Some(id) = req_id
                    {
                        let err_obj = json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": {
                                "code": -32700,
                                "message": format!("Invalid MCP JSON-RPC response: {err}")
                            }
                        });
                        write_stdio_jsonrpc_with_framing(&mut output, &err_obj, framing).await?;
                    }
                }
            }
        }
    }

    if let Some(sid) = session_id {
        let mut del_req = client
            .delete(clean_url)
            .header("Mcp-Session-Id", sid)
            .timeout(Duration::from_millis(1200));
        for kv in headers {
            let k = kv.key.trim();
            if !k.is_empty() {
                del_req = del_req.header(k, kv.value.trim());
            }
        }
        let _ = del_req.send().await;
    }

    Ok(())
}

/// 启动基于标准输入/输出（`stdin` / `stdout`）的 MCP HTTP 桥接守护循环。
pub async fn run_mcp_http_stdio_bridge(
    target_url: &str,
    headers: &[McpKeyValue],
) -> anyhow::Result<()> {
    use std::io::{Read as _, Write as _};

    let (mut stdin_tx_stream, bridge_stdin) = tokio::io::duplex(256 * 1024);
    let (bridge_stdout, mut stdout_rx_stream) = tokio::io::duplex(256 * 1024);

    let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(32);
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut handle = stdin.lock();
        let mut buf = [0u8; 16 * 1024];
        loop {
            match handle.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if chunk_tx.blocking_send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let stdin_pump = tokio::spawn(async move {
        while let Some(chunk) = chunk_rx.recv().await {
            if stdin_tx_stream.write_all(&chunk).await.is_err() {
                break;
            }
            let _ = stdin_tx_stream.flush().await;
        }
        drop(stdin_tx_stream);
    });

    let stdout_pump = tokio::spawn(async move {
        let mut buf = [0u8; 16 * 1024];
        while let Ok(n) = stdout_rx_stream.read(&mut buf).await {
            if n == 0 {
                break;
            }
            let data = buf[..n].to_vec();
            let write_ok = tokio::task::spawn_blocking(move || {
                let stdout = std::io::stdout();
                let mut out = stdout.lock();
                out.write_all(&data).and_then(|_| out.flush())
            })
            .await;
            if !matches!(write_ok, Ok(Ok(()))) {
                break;
            }
        }
    });

    let bridge_res =
        run_mcp_http_stdio_bridge_io(target_url, headers, bridge_stdin, bridge_stdout).await;
    let _ = stdout_pump.await;
    stdin_pump.abort();
    bridge_res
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
    } else {
        let state = crate::accounts::load_gemini_state();
        let active_acc = state
            .active_account_id
            .as_deref()
            .and_then(|id| state.accounts.iter().find(|a| a.id == id));
        let resolved_px =
            crate::accounts::effective_proxy_for_gemini_account(active_acc, &state)
                .ok()
                .flatten()
                .or_else(|| swivox_core::network_proxies::resolve_client_proxy_spec("gemini_app"));
        if let Some(px_spec) = resolved_px {
            let trimmed_px = px_spec.trim();
            if trimmed_px.eq_ignore_ascii_case("direct") {
                builder = builder.no_proxy();
            } else if !trimmed_px.is_empty()
                && let Ok(px) = reqwest::Proxy::all(trimmed_px)
            {
                builder = builder.proxy(px);
            }
        }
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

    if let Some(ref sid) = session_id {
        let _ = tokio::time::timeout(
            Duration::from_millis(1200),
            apply_headers(client.delete(target_url), Some(sid)).send(),
        )
        .await;
    }

    Ok((convert_mcp_tools_json_to_operations(&all_tools), instructions))
}

async fn read_stdio_rpc_response<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    expected_id: u64,
) -> anyhow::Result<Value> {
    for _ in 0..128 {
        let Some(val) = read_next_stdio_jsonrpc_message(reader).await? else {
            bail!("MCP 子进程提前关闭了 stdout");
        };
        if val.get("id").and_then(Value::as_u64) == Some(expected_id) {
            return Ok(val);
        }
    }
    bail!("未能在 MCP 子进程输出中读取到 id={expected_id} 的 JSON-RPC 响应")
}

#[cfg(not(target_os = "macos"))]
async fn terminate_probed_stdio_child(child: &mut tokio::process::Child, child_pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = child_pid {
        // 向整个独立进程组（-pgid）发送 SIGKILL，杜绝 npx / uvx / shell 包装器遗留孙进程。
        let _ = std::process::Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(windows)]
    if let Some(pid) = child_pid {
        use std::os::windows::process::CommandExt as _;
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(swivox_core::windows_create_no_window())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill().await;
}

async fn run_stdio_mcp_handshake<W, R>(
    stdin: &mut W,
    reader: &mut BufReader<R>,
) -> anyhow::Result<(Vec<GeminiCachedMcpOperation>, Option<String>)>
where
    W: AsyncWriteExt + Unpin,
    R: tokio::io::AsyncRead + Unpin,
{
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

    let init_val = read_stdio_rpc_response(reader, 1).await?;
    if let Some(err) = init_val.get("error") {
        bail!("initialize 返回错误: {err}");
    }
    let instructions = init_val
        .pointer("/result/instructions")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let notif_line = format!(
        "{}\n",
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))?
    );
    stdin.write_all(notif_line.as_bytes()).await?;
    stdin.flush().await?;

    let mut all_tools = Vec::new();
    let mut cursor: Option<String> = None;
    for req_id in (2u64..).take(16) {
        let params_obj = match cursor.as_deref() {
            Some(c) => json!({ "cursor": c }),
            None => json!({}),
        };
        let list_line = format!(
            "{}\n",
            serde_json::to_string(&json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "method": "tools/list",
                "params": params_obj
            }))?
        );
        stdin.write_all(list_line.as_bytes()).await?;
        stdin.flush().await?;

        let list_val = read_stdio_rpc_response(reader, req_id).await?;
        if let Some(err) = list_val.get("error") {
            bail!("tools/list 返回错误: {err}");
        }
        if let Some(tools) = list_val.pointer("/result/tools").and_then(Value::as_array) {
            all_tools.extend(tools.iter().cloned());
        }
        cursor = list_val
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

async fn probe_stdio_mcp_operations(
    entry: &GeminiMcpServerEntry,
) -> anyhow::Result<(Vec<GeminiCachedMcpOperation>, Option<String>)> {
    let cmd_raw = entry.command.trim();
    if cmd_raw.is_empty() {
        bail!("Stdio MCP command 为空");
    }
    let (resolved_cmd, augmented_path) = resolve_stdio_command_for_entry(entry);

    #[cfg(target_os = "macos")]
    {
        struct ScopedMcpChildGuard(Option<swivox_core::macos_spawn::DisclaimedChild>);

        impl Drop for ScopedMcpChildGuard {
            fn drop(&mut self) {
                if let Some(mut c) = self.0.take() {
                    let _ = c.kill_process_group(9);
                    let _ = c.kill();
                    swivox_core::macos_spawn::spawn_detached_reaper(c);
                }
            }
        }

        // macOS 上探测任意第三方 Stdio MCP（如 apple_apps_mcp_server / npx / uvx）时，
        // 必须通过带 responsibility_spawnattrs_setdisclaim 的 posix_spawn 启动，
        // 防止外部 MCP 进程在初始化阶段申请通讯录/日历/提醒/辅助功能权限时归因到 Swivox.app。
        let mut cmd = swivox_core::macos_spawn::DisclaimedCommand::new(&resolved_cmd);
        cmd.args(&entry.args)
            .stdin(swivox_core::macos_spawn::DisclaimedStdio::Piped)
            .stdout(swivox_core::macos_spawn::DisclaimedStdio::Piped)
            .stderr(swivox_core::macos_spawn::DisclaimedStdio::Null)
            .new_process_group(true);
        if !entry.cwd.trim().is_empty() {
            cmd.current_dir(entry.cwd.trim());
        }
        if !augmented_path.is_empty() && entry.env.iter().all(|kv| kv.key.trim() != "PATH") {
            cmd.env("PATH", &augmented_path);
        }
        for kv in &entry.env {
            let k = kv.key.trim();
            if !k.is_empty() {
                cmd.env(k, &kv.value);
            }
        }
        let mut child = cmd
            .spawn()
            .with_context(|| format!("启动 MCP 子进程 `{resolved_cmd}` 失败"))?;
        let stdin_file = child
            .stdin
            .take()
            .ok_or_else(|| anyhow::anyhow!("无法获取 MCP 子进程 stdin"))?;
        let stdout_file = child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("无法获取 MCP 子进程 stdout"))?;
        let mut child_guard = ScopedMcpChildGuard(Some(child));

        // 必须使用 `from_file`（而非 `from_file_unchecked`）为父进程侧管道设置 `O_NONBLOCK`：
        // `pipe(2)` 的父子两端拥有独立的内核 open file description，父端设为非阻塞不会影响子进程标准流，
        // 同时防止慢速/挂起的外部 MCP 子进程在 Tokio PollEvented 中同步阻塞 OS 工作线程。
        let mut stdin = tokio::net::unix::pipe::Sender::from_file(stdin_file)
            .context("包装 MCP 子进程异步 stdin 失败")?;
        let stdout = tokio::net::unix::pipe::Receiver::from_file(stdout_file)
            .context("包装 MCP 子进程异步 stdout 失败")?;
        let mut reader = BufReader::new(stdout);

        let timeout_res = tokio::time::timeout(
            Duration::from_secs(8),
            run_stdio_mcp_handshake(&mut stdin, &mut reader),
        )
        .await;
        drop(stdin);
        drop(reader);
        if let Some(mut c) = child_guard.0.take() {
            // 向整个独立进程组发送 SIGKILL 并回收子进程，杜绝 npx / uvx 遗留孙进程与僵尸进程
            let _ = c.kill_process_group(9);
            let _ = c.kill();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = c.wait();
            })
            .await;
        }
        timeout_res.context("探测 Stdio MCP 工具列表超时（8s）")?
    }

    #[cfg(not(target_os = "macos"))]
    {
        let mut cmd = tokio::process::Command::new(&resolved_cmd);
        cmd.args(&entry.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(unix)]
        {
            cmd.process_group(0);
        }
        #[cfg(windows)]
        {
            cmd.creation_flags(swivox_core::windows_create_no_window());
        }
        if !entry.cwd.trim().is_empty() {
            cmd.current_dir(entry.cwd.trim());
        }
        if !augmented_path.is_empty() && entry.env.iter().all(|kv| kv.key.trim() != "PATH") {
            cmd.env("PATH", &augmented_path);
        }
        for kv in &entry.env {
            let k = kv.key.trim();
            if !k.is_empty() {
                cmd.env(k, &kv.value);
            }
        }

        let mut child = cmd
            .spawn()
            .with_context(|| format!("启动 MCP 子进程 `{resolved_cmd}` 失败"))?;
        let child_pid = child.id();
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow::anyhow!("无法获取 MCP 子进程 stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("无法获取 MCP 子进程 stdout"))?;
        let mut reader = BufReader::new(stdout);

        let timeout_res = tokio::time::timeout(
            Duration::from_secs(8),
            run_stdio_mcp_handshake(&mut stdin, &mut reader),
        )
        .await;
        drop(stdin);
        terminate_probed_stdio_child(&mut child, child_pid).await;
        timeout_res.context("探测 Stdio MCP 工具列表超时（8s）")?
    }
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
    if is_reserved_1p_mcp_id(&entry.id)
        && let Some(store_path) = effective_gemini_mcp_swiftdata_store_path()
    {
        let rows = read_swiftdata_cached_rows_at(&store_path);
        if let Some(row) = rows.get(&entry.id) {
            return Ok(row.tool_count);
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

fn lock_mcp_config() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn write_root_document(root: &Map<String, Value>) -> anyhow::Result<()> {
    let path = effective_gemini_mcp_config_path();
    let pretty = serde_json::to_string_pretty(&Value::Object(root.clone()))?;
    swivox_core::settings::atomic_write_private(&path, format!("{pretty}\n").as_bytes())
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
    swiftdata_rows: &BTreeMap<String, SwiftDataCachedMcpRow>,
    local_cache: &BTreeMap<String, Vec<GeminiCachedMcpOperation>>,
    has_swiftdata_store: bool,
) {
    let is_http = entry.transport == McpTransport::Http;
    let invalid_http = is_http && !is_valid_http_mcp_url(&entry.url);
    let reserved_1p = is_reserved_1p_mcp_id(&entry.id);

    let swiftdata_row = swiftdata_rows.get(&entry.id);
    let count = if has_swiftdata_store {
        swiftdata_row.map(|r| r.tool_count)
    } else {
        local_cache.get(&entry.id).map(Vec::len)
    };
    entry.synced_tool_count = count;

    if invalid_http {
        entry.status_badge_zh = Some("URL 格式无效".to_string());
        entry.status_badge_en = Some("Invalid URL".to_string());
        entry.status_tone = Some("warn".to_string());
        entry.warning_zh = Some(
            "HTTP MCP 地址必须是以 http:// 或 https:// 开头的有效 URL。".to_string(),
        );
        entry.warning_en = Some(
            "HTTP MCP URL must be a valid http:// or https:// endpoint.".to_string(),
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

    if has_swiftdata_store
        && let Some(row) = swiftdata_row
        && row.tool_count > 0
        && !swiftdata_row_matches_entry_spec(row, entry)
    {
        entry.status_badge_zh = Some("待更新桥接参数".to_string());
        entry.status_badge_en = Some("Bridge Sync Pending".to_string());
        entry.status_tone = Some("warn".to_string());
        entry.warning_zh = Some(
            "检测到客户端缓存的启动参数或协议桥接尚未对齐最新配置：请点击「同步并重启生效」完成刷新。"
                .to_string(),
        );
        entry.warning_en = Some(
            "Cached launch arguments or bridge settings differ from current config: click 'Sync & Restart Client'."
                .to_string(),
        );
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
    {
        let _cfg_guard = lock_mcp_config();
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
    }
    sync_macos_gemini_user_defaults_mcp_enabled(&entry.id, Some(entry.enabled));
    load_gemini_mcp_snapshot(custom_app_path)
}

pub fn set_gemini_mcp_server_enabled(
    server_id: &str,
    enabled: bool,
    custom_app_path: Option<&str>,
) -> anyhow::Result<GeminiMcpSnapshot> {
    let target = server_id.trim();
    {
        let _cfg_guard = lock_mcp_config();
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
    }
    if !enabled
        && let Some(store_path) = effective_gemini_mcp_swiftdata_store_path()
    {
        let _ = delete_swiftdata_mcp_server_at(&store_path, target);
    }
    sync_macos_gemini_user_defaults_mcp_enabled(target, Some(enabled));
    load_gemini_mcp_snapshot(custom_app_path)
}

pub fn delete_gemini_mcp_server(
    server_id: &str,
    custom_app_path: Option<&str>,
) -> anyhow::Result<GeminiMcpSnapshot> {
    let target = server_id.trim();
    {
        let _cfg_guard = lock_mcp_config();
        let mut root = read_root_document()?;
        if let Some(servers_obj) = root.get_mut("mcpServers").and_then(Value::as_object_mut) {
            servers_obj.remove(target);
        }
        write_root_document(&root)?;
    }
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

    let mut imported_states = Vec::new();
    {
        let _cfg_guard = lock_mcp_config();
        let mut root = read_root_document()?;
        let servers_val = root
            .entry("mcpServers".to_string())
            .or_insert_with(|| json!({}));
        let dest = servers_val
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("mcpServers 字段不是对象"))?;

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
            imported_states.push((clean_id.to_string(), parsed_entry.enabled));
        }
        if imported_states.is_empty() {
            bail!("未识别到合法的 MCP Server 配置对象。");
        }

        write_root_document(&root)?;
    }
    for (clean_id, enabled) in imported_states {
        sync_macos_gemini_user_defaults_mcp_enabled(&clean_id, Some(enabled));
    }
    load_gemini_mcp_snapshot(custom_app_path)
}

fn entry_eligible_for_schema_probe(entry: &GeminiMcpServerEntry) -> bool {
    if !entry.enabled {
        return false;
    }
    if is_reserved_1p_mcp_id(&entry.id) && !entry.bundled_helper {
        return false;
    }
    if entry.transport == McpTransport::Http && !is_valid_http_mcp_url(&entry.url) {
        return false;
    }
    true
}

/// 在后台自动补齐或迁移所有「已启用但客户端尚未缓存工具清单（或旧版桥接参数过期）」的 MCP Server，
/// 并确保 UserDefaults 中的实验开关 `overriddenValue` 与启用状态同步就绪。
pub async fn ensure_enabled_gemini_mcp_tools_hydrated(custom_app_path: Option<&str>) -> usize {
    let Ok(snap) = load_gemini_mcp_snapshot(custom_app_path) else {
        return 0;
    };
    let store_path = effective_gemini_mcp_swiftdata_store_path();
    let swiftdata_rows = store_path
        .as_deref()
        .map(read_swiftdata_cached_rows_at)
        .unwrap_or_default();
    let local_cache = read_local_probed_ops_cache();

    let mut hydrated = 0usize;
    for srv in &snap.servers {
        if !srv.enabled {
            sync_macos_gemini_user_defaults_mcp_enabled(&srv.id, Some(false));
            if let Some(ref sp) = store_path {
                let _ = delete_swiftdata_mcp_server_at(sp, &srv.id);
            }
            continue;
        }
        if !entry_eligible_for_schema_probe(srv) {
            continue;
        }

        let row_healthy = match (&store_path, swiftdata_rows.get(&srv.id)) {
            (Some(sp), Some(row)) if sp.is_file() => swiftdata_row_matches_entry_spec(row, srv),
            (Some(sp), None) if sp.is_file() => false,
            _ => srv.synced_tool_count.unwrap_or(0) > 0,
        };

        if row_healthy {
            sync_macos_gemini_user_defaults_mcp_enabled(&srv.id, Some(true));
            continue;
        }

        let probe_res = tokio::time::timeout(
            Duration::from_secs(4),
            probe_and_persist_single_server(srv),
        )
        .await;
        match probe_res {
            Ok(Ok(cnt)) if cnt > 0 => {
                hydrated += 1;
            }
            _ => {
                // 若目标 MCP 服务暂未启动，但旧 SwiftData 行或本地缓存已有历史工具定义，依然原地修复启动命令与桥接参数
                if let Some(ref sp) = store_path
                    && sp.is_file()
                {
                    let fallback_ops = swiftdata_rows
                        .get(&srv.id)
                        .filter(|r| !r.operations.is_empty())
                        .map(|r| (r.operations.clone(), r.server_description.clone()))
                        .or_else(|| {
                            local_cache
                                .get(&srv.id)
                                .filter(|ops| !ops.is_empty())
                                .map(|ops| (ops.clone(), String::new()))
                        });
                    if let Some((ops, desc)) = fallback_ops
                        && upsert_swiftdata_mcp_operations_at(sp, srv, &ops, Some(&desc))
                            .unwrap_or(false)
                    {
                        hydrated += 1;
                    }
                }
            }
        }
    }

    hydrated
}

/// 加载快照并对尚未水合工具清单（或旧桥接参数待迁移）的已启用 MCP 自动补齐一次（设置 6 秒总预算，绝不拖慢页面打开或触发前端 RPC 超时）。
pub async fn load_and_heal_gemini_mcp_snapshot(
    custom_app_path: Option<&str>,
) -> anyhow::Result<GeminiMcpSnapshot> {
    let hydrated = tokio::time::timeout(
        Duration::from_secs(6),
        ensure_enabled_gemini_mcp_tools_hydrated(custom_app_path),
    )
    .await
    .unwrap_or(0);
    let mut snap = load_gemini_mcp_snapshot(custom_app_path)?;
    if hydrated > 0 {
        let restart_tail_zh = if snap.client_running {
            "；检测到 Gemini.app 正在运行，请点击「同步并重启生效」使其加载新配置"
        } else {
            ""
        };
        let restart_tail_en = if snap.client_running {
            "; restart Gemini.app to load the updated MCP configuration"
        } else {
            ""
        };
        snap.last_sync_note_zh = Some(format!(
            "已自动为 {hydrated} 个 MCP 服务同步工具清单与客户端桥接配置{restart_tail_zh}。"
        ));
        snap.last_sync_note_en = Some(format!(
            "Auto-synced tool metadata and bridge config for {hydrated} MCP server(s){restart_tail_en}."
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
                "，请点击「同步并重启生效」（或重启 Gemini.app）后新建对话使用"
            } else {
                "，启动 Gemini.app 后新建对话即可直接使用"
            };
            snap.last_sync_note_zh = Some(format!(
                "已保存「{id}」并同步 {cnt} 个 MCP 工具至客户端{restart_zh}。"
            ));
            snap.last_sync_note_en = Some(format!(
                "Saved '{id}' and synced {cnt} MCP tools (restart Gemini.app and open a new chat to use)."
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
            if let Some(store_path) = effective_gemini_mcp_swiftdata_store_path() {
                let _ = delete_swiftdata_mcp_server_at(&store_path, &srv.id);
            }
            continue;
        }

        if srv.transport == McpTransport::Http && !is_valid_http_mcp_url(&srv.url) {
            failed_servers.push(format!("{}（HTTP URL 格式无效）", srv.id));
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
                "MCP 工具探测失败：{}。请确认对应 MCP 服务已启动且地址可访问。",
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
            "；已重启 Gemini.app，现在新建对话即可直接调用或通过 @名称 提及"
        } else if snap.client_running {
            "；请点击「同步并重启生效」（或重启 Gemini.app）后新建对话即可生效"
        } else {
            "；启动 Gemini.app 后新建对话即可直接调用"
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

#[cfg(test)]
mod mcp_unit_tests {
    use super::*;

    #[test]
    fn resolve_stdio_command_for_entry_respects_entry_env_path_and_cwd() {
        let tmp = tempfile::TempDir::new().unwrap();
        let custom_bin = tmp.path().join("bin");
        let work_dir = tmp.path().join("work");
        std::fs::create_dir_all(&custom_bin).unwrap();
        std::fs::create_dir_all(&work_dir).unwrap();

        let tool_file = custom_bin.join("my_mcp_bin");
        std::fs::write(&tool_file, "#!/bin/sh\n").unwrap();
        let rel_file = work_dir.join("local_mcp.sh");
        std::fs::write(&rel_file, "#!/bin/sh\n").unwrap();

        let entry_env = GeminiMcpServerEntry {
            id: "test1".to_string(),
            transport: McpTransport::Stdio,
            command: "my_mcp_bin".to_string(),
            env: vec![McpKeyValue {
                key: "PATH".to_string(),
                value: custom_bin.display().to_string(),
            }],
            ..Default::default()
        };
        let (resolved1, _) = resolve_stdio_command_for_entry(&entry_env);
        assert_eq!(resolved1, tool_file.display().to_string());

        let entry_rel = GeminiMcpServerEntry {
            id: "test2".to_string(),
            transport: McpTransport::Stdio,
            command: "./local_mcp.sh".to_string(),
            cwd: work_dir.display().to_string(),
            ..Default::default()
        };
        let (resolved2, _) = resolve_stdio_command_for_entry(&entry_rel);
        assert_eq!(resolved2, rel_file.display().to_string());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn hung_stdio_mcp_probe_does_not_block_single_thread_tokio() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let started = std::time::Instant::now();
        rt.block_on(async {
            let entry = GeminiMcpServerEntry {
                id: "hung-sleep".to_string(),
                transport: McpTransport::Stdio,
                command: "/bin/sleep".to_string(),
                args: vec!["30".to_string()],
                enabled: true,
                ..Default::default()
            };
            let res = tokio::time::timeout(
                Duration::from_millis(250),
                probe_stdio_mcp_operations(&entry),
            )
            .await;
            assert!(
                res.is_err(),
                "hung stdio MCP probe must yield to Tokio timer instead of blocking OS thread"
            );
        });
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "single-threaded Tokio runtime was blocked for {:?}",
            started.elapsed()
        );
    }
}
