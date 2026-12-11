//! `~/.gemini/config/mcp_config.json` 结构化管理与 `/Applications/Gemini.app/Contents/Helpers/*_mcp_server` 一键预设挂载。
//!
//! 读写遵循无损合并原则：保留顶层与单个 MCP Server 条目下的全部未知字段，
//! 并使用 `"disabled": true`（启用时移除或设为 `false`）对齐 Gemini Code Mode (`Helpers/agy`) 的配置约定。

use std::path::PathBuf;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use swivox_core::mcp_config::{McpKeyValue, McpTransport};

use crate::process::{BUNDLED_HELPER_MCP_SPECS, discover_gemini_installation};

thread_local! {
    static TEST_MCP_CONFIG_PATH: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[doc(hidden)]
pub fn set_gemini_mcp_config_path_for_tests(path: Option<PathBuf>) -> Option<PathBuf> {
    TEST_MCP_CONFIG_PATH.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), path))
}

pub fn effective_gemini_mcp_config_path() -> PathBuf {
    if let Some(p) = TEST_MCP_CONFIG_PATH.with(|slot| slot.borrow().clone()) {
        return p;
    }
    swivox_core::paths::default_user_dot_gemini_dir()
        .join("config")
        .join("mcp_config.json")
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
    }
}

fn apply_entry_to_server_map(entry: &GeminiMcpServerEntry, existing: Option<&Map<String, Value>>) -> anyhow::Result<Map<String, Value>> {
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
                out.insert("cwd".to_string(), Value::String(entry.cwd.trim().to_string()));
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

    let mut servers = Vec::with_capacity(servers_obj.len());
    for (id, val) in &servers_obj {
        if let Some(obj) = val.as_object() {
            servers.push(parse_server_entry(id, obj));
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
            s.id == *preset_id
                || s.id == *bin_name
                || s.command.trim().ends_with(bin_name)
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
    servers_obj.insert(entry.id, Value::Object(updated_map));
    write_root_document(&root)?;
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
        imported += 1;
    }
    if imported == 0 {
        bail!("未识别到合法的 MCP Server 配置对象。");
    }

    write_root_document(&root)?;
    load_gemini_mcp_snapshot(custom_app_path)
}
