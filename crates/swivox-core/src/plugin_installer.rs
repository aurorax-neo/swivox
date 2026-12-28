//! 插件仓库目录拉取（`aurorax-neo/swivox` + 自定义第三方源）、SHA-256 校验与安全 `.zip` / 本地目录安装器。

use std::collections::BTreeMap;
use std::io::{Cursor, Read as _};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use swivox_plugin_api::{
    PLUGIN_API_VERSION, PluginHostCompatibility, PluginLifecycleState, PluginPackageManifest,
    RemoteCatalogIndex, RemotePackageAsset, RemotePluginEntry, SemVer, current_platform_target,
    evaluate_host_compatibility, is_semver_newer, is_valid_plugin_id,
};
use url::Url;
use uuid::Uuid;

pub const OFFICIAL_PLUGIN_REPO: &str = "aurorax-neo/swivox";
pub const OFFICIAL_PLUGIN_RELEASE_INDEX_URL: &str =
    "https://github.com/aurorax-neo/swivox/releases/download/plugins-catalog/plugins-index.json";
pub const OFFICIAL_PLUGIN_INDEX_RAW_URL: &str =
    "https://raw.githubusercontent.com/aurorax-neo/swivox/main/plugins/index.json";
pub const OFFICIAL_PLUGIN_INDEX_API_URL: &str =
    "https://api.github.com/repos/aurorax-neo/swivox/contents/plugins/index.json?ref=main";
pub const PLUGIN_INDEX_ENV_OVERRIDE: &str = "SWIVOX_PLUGIN_INDEX_URL";

const MAX_COMPRESSED_ZIP_BYTES: usize = 200 * 1024 * 1024;
const MAX_UNCOMPRESSED_ZIP_BYTES: u64 = 512 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 4096;
/// 远程插件目录本地缓存默认有效期（15 分钟）；过期或缺失任一官方插件时自动重新从线上拉取。
const CATALOG_CACHE_TTL_SECS: i64 = 15 * 60;
/// 升级后 `plugin.ping` 冒烟自检超时（留足 Windows Defender 首次扫描大型插件可执行文件的时间）。
const SMOKE_PING_TIMEOUT_SECS: u64 = 15;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSourceConfig {
    pub id: String,
    pub name: String,
    pub index_url: String,
    #[serde(default)]
    pub official: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

impl PluginSourceConfig {
    pub fn official_default() -> Self {
        let index_url = std::env::var(PLUGIN_INDEX_ENV_OVERRIDE)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| OFFICIAL_PLUGIN_INDEX_RAW_URL.to_string());
        Self {
            id: "official".to_string(),
            name: "Swivox Official (aurorax-neo/swivox)".to_string(),
            index_url,
            official: true,
            enabled: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedRemoteCatalogEntry {
    pub source_id: String,
    pub source_name: String,
    pub official_source: bool,
    pub entry: RemotePluginEntry,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedCatalogCache {
    pub updated_at: i64,
    pub entries: Vec<CachedRemoteCatalogEntry>,
}

pub fn load_plugin_sources() -> Vec<PluginSourceConfig> {
    let path = crate::paths::default_plugin_sources_path();
    let mut custom: Vec<PluginSourceConfig> = if path.is_file() {
        crate::settings::load_json_state_or_quarantine(&path)
    } else {
        Vec::new()
    };
    custom.retain(|s| !s.official && s.id != "official" && !s.index_url.trim().is_empty());

    let mut all = vec![PluginSourceConfig::official_default()];
    all.extend(custom);
    all
}

fn save_custom_sources(sources: &[PluginSourceConfig]) -> anyhow::Result<()> {
    let filtered: Vec<&PluginSourceConfig> = sources
        .iter()
        .filter(|s| !s.official && s.id != "official")
        .collect();
    let json = serde_json::to_string_pretty(&filtered)?;
    crate::settings::atomic_write(&crate::paths::default_plugin_sources_path(), json.as_bytes())
}

pub fn upsert_plugin_source(name: &str, index_url: &str) -> anyhow::Result<Vec<PluginSourceConfig>> {
    let clean_name = name.trim();
    let clean_url = index_url.trim();
    if clean_name.is_empty() || clean_url.is_empty() {
        bail!("插件源名称与索引地址不能为空");
    }
    if clean_url.starts_with("https://") || clean_url.starts_with("http://") {
        validate_remote_http_url_security(clean_url)?;
    } else if !(clean_url.starts_with("file://") || Path::new(clean_url).is_absolute()) {
        bail!("插件源索引地址须为 https://（或本机回环 http://）、file:// 或本地绝对路径");
    }
    let mut list = load_plugin_sources();
    if let Some(existing) = list
        .iter_mut()
        .find(|s| !s.official && s.index_url.eq_ignore_ascii_case(clean_url))
    {
        existing.name = clean_name.to_string();
        existing.index_url = clean_url.to_string();
        existing.enabled = true;
    } else {
        list.push(PluginSourceConfig {
            id: format!("src-{}", &Uuid::new_v4().simple().to_string()[..8]),
            name: clean_name.to_string(),
            index_url: clean_url.to_string(),
            official: false,
            enabled: true,
        });
    }
    save_custom_sources(&list)?;
    Ok(list)
}

pub fn delete_plugin_source(source_id: &str) -> anyhow::Result<Vec<PluginSourceConfig>> {
    if source_id == "official" {
        bail!("官方默认插件仓库源不可删除");
    }
    let mut list = load_plugin_sources();
    let before = list.len();
    list.retain(|s| s.official || s.id != source_id);
    if list.len() == before {
        bail!("未找到插件仓库源: {source_id}");
    }
    save_custom_sources(&list)?;
    Ok(list)
}

fn load_persisted_catalog_cache() -> Option<PersistedCatalogCache> {
    let cache_path = crate::paths::default_plugin_catalog_cache_path();
    if !cache_path.is_file() {
        return None;
    }
    let cache: PersistedCatalogCache =
        crate::settings::load_json_state_or_quarantine(&cache_path);
    (!cache.entries.is_empty()).then_some(cache)
}

fn is_catalog_cache_fresh(
    cache: &PersistedCatalogCache,
    now_secs: i64,
    require_official_completeness: bool,
) -> bool {
    if cache.entries.is_empty() || cache.updated_at <= 0 {
        return false;
    }
    if now_secs.saturating_sub(cache.updated_at) >= CATALOG_CACHE_TTL_SECS {
        return false;
    }
    if require_official_completeness {
        for official_id in crate::plugin_registry::KNOWN_OFFICIAL_PLUGIN_IDS {
            if !cache.entries.iter().any(|e| e.entry.id == official_id) {
                return false;
            }
        }
    }
    true
}

pub fn load_cached_remote_catalog() -> Vec<CachedRemoteCatalogEntry> {
    if let Some(cache) = load_persisted_catalog_cache() {
        return cache.entries;
    }
    // 若本地开发构建目录存在 dist/plugins/index.json 或仓库 plugins/index.json，直接提供只读目录预览（零内置插件包）
    if let Some(dev_idx) = discover_local_dev_index_path()
        && let Ok(raw) = std::fs::read_to_string(&dev_idx)
        && let Ok(parsed) = serde_json::from_str::<RemoteCatalogIndex>(&raw)
    {
        let base_dir = dev_idx.parent().map(Path::to_path_buf);
        return parsed
            .plugins
            .into_iter()
            .map(|mut entry| {
                resolve_relative_package_urls(&mut entry, base_dir.as_deref());
                CachedRemoteCatalogEntry {
                    source_id: "official".to_string(),
                    source_name: "Swivox Official (Local Dist)".to_string(),
                    official_source: true,
                    entry,
                }
            })
            .collect();
    }
    Vec::new()
}

fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']');
    h.eq_ignore_ascii_case("localhost") || h == "127.0.0.1" || h == "::1"
}

/// 校验远程 HTTP(S) 插件源或插件包下载链接安全性：远程主机强制要求 `https://`，仅本机回环允许 `http://`。
pub fn validate_remote_http_url_security(raw_url: &str) -> anyhow::Result<()> {
    let parsed = Url::parse(raw_url.trim())
        .with_context(|| format!("无效的插件 URL: {}", raw_url.trim()))?;
    match parsed.scheme() {
        "https" => Ok(()),
        "http" => {
            let host = parsed.host_str().unwrap_or("");
            if is_loopback_host(host) {
                Ok(())
            } else {
                bail!(
                    "安全拦截：远程插件源与安装包必须使用 https:// 加密传输（仅本机回环 127.0.0.1 / localhost 允许使用 http://）"
                )
            }
        }
        other => bail!("不支持的插件 URL 协议: {other}"),
    }
}

/// 流式分块读取 HTTP 响应体并严格限制最大字节数，防止恶意超大响应引发宿主 OOM。
async fn download_http_bytes_bounded(
    mut resp: reqwest::Response,
    max_bytes: usize,
    label: &str,
) -> anyhow::Result<Vec<u8>> {
    if let Some(len) = resp.content_length()
        && len > max_bytes as u64
    {
        bail!("{label}体积超过安全上限 ({} MB)", max_bytes / (1024 * 1024));
    }
    let initial_cap = resp
        .content_length()
        .and_then(|l| usize::try_from(l).ok())
        .unwrap_or(64 * 1024)
        .min(8 * 1024 * 1024);
    let mut out = Vec::with_capacity(initial_cap);
    while let Some(chunk) = resp.chunk().await.with_context(|| format!("读取{label}响应流失败"))? {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            bail!("{label}体积超过安全上限 ({} MB)", max_bytes / (1024 * 1024));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

fn discover_local_dev_index_path() -> Option<PathBuf> {
    if let Ok(ov) = std::env::var(PLUGIN_INDEX_ENV_OVERRIDE) {
        let trimmed = ov.trim();
        if !trimmed.is_empty() {
            return file_url_or_local_path(trimmed).filter(|p| p.is_file());
        }
    }
    // 安全收口：Release 生产构建绝不自动扫描工作目录或可执行文件父目录，彻底杜绝本地 dist/plugins/index.json 劫持官方源。
    #[cfg(debug_assertions)]
    {
        if let Ok(exe) = std::env::current_exe() {
            // 若位于 macOS .app 包内则绝不向外遍历父目录
            let inside_app_bundle = exe.components().any(|c| {
                c.as_os_str()
                    .to_str()
                    .is_some_and(|s| s.ends_with(".app"))
            });
            if !inside_app_bundle {
                let mut cur = exe.parent();
                for _ in 0..4 {
                    if let Some(dir) = cur {
                        if dir.join("Cargo.toml").is_file() {
                            for rel in ["dist/plugins/index.json", "plugins/index.json"] {
                                let cand = dir.join(rel);
                                if cand.is_file() {
                                    return Some(cand);
                                }
                            }
                            break;
                        }
                        cur = dir.parent();
                    }
                }
            }
        }
    }
    None
}

fn file_url_or_local_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.starts_with("file://") {
        Url::parse(trimmed).ok()?.to_file_path().ok()
    } else if Path::new(trimmed).is_absolute() {
        Some(PathBuf::from(trimmed))
    } else {
        None
    }
}

fn resolve_relative_asset_map(
    packages: &mut BTreeMap<String, RemotePackageAsset>,
    base: &Path,
) {
    for pkg in packages.values_mut() {
        let u = pkg.url.trim();
        if !u.starts_with("http://")
            && !u.starts_with("https://")
            && !u.starts_with("file://")
            && !Path::new(u).is_absolute()
        {
            let joined = base.join(u);
            if let Ok(furl) = Url::from_file_path(&joined) {
                pkg.url = furl.to_string();
            } else {
                pkg.url = joined.display().to_string();
            }
        }
    }
}

fn resolve_relative_package_urls(entry: &mut RemotePluginEntry, base_dir: Option<&Path>) {
    let Some(base) = base_dir else {
        return;
    };
    resolve_relative_asset_map(&mut entry.packages, base);
    for hist in &mut entry.previous_releases {
        resolve_relative_asset_map(&mut hist.packages, base);
    }
}

fn build_plugin_http_client_with_proxy(
    timeout_secs: u64,
    proxy_spec: Option<&str>,
) -> anyhow::Result<reqwest::Client> {
    let dur = Duration::from_secs(timeout_secs);
    let connect_dur = Duration::from_secs(timeout_secs.min(10));
    let builder = reqwest::Client::builder()
        .user_agent(concat!("Swivox-PluginInstaller/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(connect_dur)
        .timeout(dur);
    let builder = match proxy_spec {
        Some(spec) if spec.eq_ignore_ascii_case("direct") => builder.no_proxy(),
        Some(spec) => {
            let safe_spec = crate::network_proxies::redact_proxy_url_for_display(spec);
            let px = reqwest::Proxy::all(spec)
                .with_context(|| format!("Swivox 自身代理配置无效: {safe_spec}"))?
                .no_proxy(reqwest::NoProxy::from_string("localhost,127.0.0.1,::1"));
            builder.proxy(px)
        }
        None => builder,
    };
    crate::http_client::apply_configured_ca_certificate(builder)?
        .build()
        .context("初始化插件下载 HTTP 客户端失败")
}

fn build_plugin_http_client(timeout_secs: u64) -> anyhow::Result<reqwest::Client> {
    let proxy = crate::network_proxies::resolve_app_self_proxy_spec();
    build_plugin_http_client_with_proxy(timeout_secs, proxy.as_deref())
}

fn should_retry_direct_when_system_proxy_fails() -> Option<String> {
    let cfg = crate::network_proxies::load_network_proxy_config();
    let mode = cfg.app_self_proxy.trim();
    if mode.eq_ignore_ascii_case("direct") || mode.starts_with("node:") {
        return None;
    }
    crate::network_proxies::resolve_app_self_proxy_spec_from(&cfg)
        .filter(|s| !s.trim().is_empty() && !s.eq_ignore_ascii_case("direct"))
}

fn has_all_known_official_plugins(plugins: &[RemotePluginEntry]) -> bool {
    crate::plugin_registry::KNOWN_OFFICIAL_PLUGIN_IDS
        .iter()
        .all(|id| plugins.iter().any(|p| p.id == *id))
}

fn merge_missing_official_plugins(
    primary: &mut Vec<RemotePluginEntry>,
    supplement: Vec<RemotePluginEntry>,
) {
    for item in supplement {
        if !primary.iter().any(|p| p.id == item.id) {
            primary.push(item);
        }
    }
}

fn summarize_reqwest_err_for_catalog(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "连接或读取超时".to_string()
    } else if err.is_connect() {
        format!("无法建立连接 ({err})")
    } else {
        err.to_string()
    }
}

async fn try_fetch_catalog_index_url(
    client: &reqwest::Client,
    url: &str,
) -> Result<Vec<RemotePluginEntry>, String> {
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| summarize_reqwest_err_for_catalog(&e))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    let text = resp
        .text()
        .await
        .map_err(|e| format!("读取响应失败 ({e})"))?;
    let parsed: RemoteCatalogIndex =
        serde_json::from_str(&text).map_err(|e| format!("JSON 解析失败 ({e})"))?;
    if parsed.plugins.is_empty() {
        return Err("索引 plugins 列表为空".to_string());
    }
    Ok(parsed.plugins)
}

async fn try_fetch_github_contents_catalog(
    client: &reqwest::Client,
    url: &str,
) -> Result<Vec<RemotePluginEntry>, String> {
    let resp = client
        .get(url)
        .header("Accept", "application/vnd.github.v3+json")
        .send()
        .await
        .map_err(|e| summarize_reqwest_err_for_catalog(&e))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    let val: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("API JSON 解析失败 ({e})"))?;
    let Some(b64) = val.get("content").and_then(serde_json::Value::as_str) else {
        return Err("GitHub API 响应缺少 content 字段".to_string());
    };
    let compact: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(compact)
        .map_err(|e| format!("Base64 解码失败 ({e})"))?;
    let parsed: RemoteCatalogIndex =
        serde_json::from_slice(&decoded).map_err(|e| format!("索引 JSON 解析失败 ({e})"))?;
    if parsed.plugins.is_empty() {
        return Err("索引 plugins 列表为空".to_string());
    }
    Ok(parsed.plugins)
}

async fn fetch_official_or_custom_over_http(
    client: &reqwest::Client,
    src: &PluginSourceConfig,
) -> Result<Vec<RemotePluginEntry>, Vec<String>> {
    let mut errors = Vec::new();
    let env_overridden = std::env::var(PLUGIN_INDEX_ENV_OVERRIDE)
        .ok()
        .is_some_and(|v| !v.trim().is_empty());

    if src.official && !env_overridden {
        let mut combined: Vec<RemotePluginEntry> = Vec::new();
        match try_fetch_catalog_index_url(client, OFFICIAL_PLUGIN_RELEASE_INDEX_URL).await {
            Ok(list) => {
                combined = list;
                if has_all_known_official_plugins(&combined) {
                    return Ok(combined);
                }
            }
            Err(err) => errors.push(format!("plugins-catalog: {err}")),
        }

        // 若滚动目录拉取失败或缺失任意官方插件（如 gemini），自动回退/补全仓库 main 分支 plugins/index.json
        match try_fetch_catalog_index_url(client, &src.index_url).await {
            Ok(list) => {
                merge_missing_official_plugins(&mut combined, list);
                if has_all_known_official_plugins(&combined) {
                    return Ok(combined);
                }
            }
            Err(err) => errors.push(format!("raw-index: {err}")),
        }

        match try_fetch_github_contents_catalog(client, OFFICIAL_PLUGIN_INDEX_API_URL).await {
            Ok(list) => {
                merge_missing_official_plugins(&mut combined, list);
            }
            Err(err) => errors.push(format!("github-api: {err}")),
        }

        if !combined.is_empty() {
            return Ok(combined);
        }
        return Err(errors);
    }

    match try_fetch_catalog_index_url(client, &src.index_url).await {
        Ok(list) => Ok(list),
        Err(err) => {
            errors.push(err);
            Err(errors)
        }
    }
}

async fn fetch_single_catalog_source(src: &PluginSourceConfig) -> anyhow::Result<Vec<RemotePluginEntry>> {
    // 1. 本地开发 dist/plugins/index.json 优先提供含本地已编译 .zip 的索引（若该包文件确实在本地存在）
    if src.official
        && std::env::var(PLUGIN_INDEX_ENV_OVERRIDE).is_err()
        && let Some(dev_idx) = discover_local_dev_index_path()
        && dev_idx.ends_with(Path::new("dist/plugins/index.json"))
        && let Ok(raw) = std::fs::read_to_string(&dev_idx)
        && let Ok(parsed) = serde_json::from_str::<RemoteCatalogIndex>(&raw)
    {
        let base_dir = dev_idx.parent().map(Path::to_path_buf);
        let mut list = parsed.plugins;
        for item in &mut list {
            resolve_relative_package_urls(item, base_dir.as_deref());
        }
        if !list.is_empty() {
            return Ok(list);
        }
    }

    if let Some(local_file) = file_url_or_local_path(&src.index_url) {
        let raw = std::fs::read_to_string(&local_file)
            .with_context(|| format!("读取本地插件索引失败: {}", local_file.display()))?;
        let parsed: RemoteCatalogIndex = serde_json::from_str(&raw)
            .with_context(|| format!("解析本地插件索引 JSON 失败: {}", local_file.display()))?;
        let base = local_file.parent().map(Path::to_path_buf);
        let mut list = parsed.plugins;
        for item in &mut list {
            resolve_relative_package_urls(item, base.as_deref());
        }
        return Ok(list);
    }

    validate_remote_http_url_security(&src.index_url)?;
    let client = build_plugin_http_client(15)?;
    let primary_err = match fetch_official_or_custom_over_http(&client, src).await {
        Ok(list) => return Ok(list),
        Err(errs) => errs,
    };

    // 若用户未手动固定代理节点（处于默认 system 模式）但系统代理端口已失效/暂停，自动尝试直连回退一次
    if let Some(sys_proxy) = should_retry_direct_when_system_proxy_fails()
        && let Ok(direct_client) = build_plugin_http_client_with_proxy(15, Some("direct"))
        && let Ok(list) = fetch_official_or_custom_over_http(&direct_client, src).await
    {
        let _ = sys_proxy;
        return Ok(list);
    }

    // 仅开发构建支持回退读取本地仓库 plugins/index.json
    if src.official
        && let Some(local_idx) = discover_local_dev_index_path()
        && let Ok(raw) = std::fs::read_to_string(&local_idx)
        && let Ok(parsed) = serde_json::from_str::<RemoteCatalogIndex>(&raw)
    {
        let base = local_idx.parent().map(Path::to_path_buf);
        let mut list = parsed.plugins;
        for item in &mut list {
            resolve_relative_package_urls(item, base.as_deref());
        }
        return Ok(list);
    }

    let proxy_hint = crate::network_proxies::resolve_app_self_proxy_spec()
        .map(|p| {
            format!(
                "（当前自身代理: {}）",
                crate::network_proxies::redact_proxy_url_for_display(&p)
            )
        })
        .unwrap_or_default();
    bail!(
        "拉取插件仓库目录失败{proxy_hint}: {}",
        primary_err.join("；")
    )
}

/// 刷新并合并所有已启用插件仓库源的插件清单，落盘至 `catalog-cache.json`。
pub async fn refresh_remote_plugin_catalog(
    force_network: bool,
) -> anyhow::Result<Vec<CachedRemoteCatalogEntry>> {
    let require_official_completeness = std::env::var(PLUGIN_INDEX_ENV_OVERRIDE)
        .ok()
        .is_none_or(|v| v.trim().is_empty());

    if !force_network
        && let Some(cache) = load_persisted_catalog_cache()
        && is_catalog_cache_fresh(
            &cache,
            chrono::Utc::now().timestamp(),
            require_official_completeness,
        )
    {
        return Ok(cache.entries);
    }

    let prior_cache = load_cached_remote_catalog();
    let sources = load_plugin_sources();
    let mut merged: Vec<CachedRemoteCatalogEntry> = Vec::new();
    let mut succeeded_source_ids: Vec<String> = Vec::new();
    let mut official_err: Option<anyhow::Error> = None;
    let mut last_err: Option<anyhow::Error> = None;

    for src in sources.into_iter().filter(|s| s.enabled) {
        match fetch_single_catalog_source(&src).await {
            Ok(entries) => {
                succeeded_source_ids.push(src.id.clone());
                for entry in entries {
                    if !is_valid_plugin_id(&entry.id) {
                        continue;
                    }
                    // 官方源条目不可被后序第三方源覆盖同 ID
                    if let Some(existing) = merged.iter_mut().find(|e| e.entry.id == entry.id) {
                        if !existing.official_source && src.official {
                            *existing = CachedRemoteCatalogEntry {
                                source_id: src.id.clone(),
                                source_name: src.name.clone(),
                                official_source: src.official,
                                entry,
                            };
                        }
                    } else {
                        merged.push(CachedRemoteCatalogEntry {
                            source_id: src.id.clone(),
                            source_name: src.name.clone(),
                            official_source: src.official,
                            entry,
                        });
                    }
                }
            }
            Err(e) => {
                if src.official {
                    official_err = Some(anyhow::anyhow!("{e:#}"));
                }
                last_err = Some(e);
            }
        }
    }

    if succeeded_source_ids.is_empty() {
        if !force_network && !prior_cache.is_empty() {
            return Ok(prior_cache);
        }
        if let Some(err) = official_err.or(last_err) {
            return Err(err);
        }
        return Ok(prior_cache);
    }

    // 若部分源拉取失败，保留该失败源原有的本地缓存条目，防止单个源偶发失败抹除官方/其它源目录
    for old in &prior_cache {
        if !succeeded_source_ids.iter().any(|sid| sid == &old.source_id)
            && !merged.iter().any(|e| e.entry.id == old.entry.id)
        {
            merged.push(old.clone());
        }
    }

    if !merged.is_empty() {
        let cache = PersistedCatalogCache {
            updated_at: chrono::Utc::now().timestamp(),
            entries: merged.clone(),
        };
        if let Ok(raw) = serde_json::to_string_pretty(&cache) {
            let _ = crate::settings::atomic_write(
                &crate::paths::default_plugin_catalog_cache_path(),
                raw.as_bytes(),
            );
        }
    }

    // 显式强制刷新时，若官方仓库拉取失败必须把真实错误暴露给用户，避免静默误报「已是最新」
    if force_network && let Some(err) = official_err {
        return Err(err);
    }

    Ok(merged)
}

pub fn compare_semver_newer(installed: &str, candidate: &str) -> bool {
    is_semver_newer(installed, candidate)
}

/// 针对当前宿主版本解析远程条目可安装/可升级的最佳兼容版本（最新版不兼容时自动从 `previous_releases` 回退挑选最高兼容版）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRemotePluginRelease {
    pub version: String,
    pub api_version: u32,
    pub min_host_version: Option<String>,
    pub max_host_version: Option<String>,
    pub release_tag: Option<String>,
    pub changelog_zh: Option<String>,
    pub changelog_en: Option<String>,
    pub packages: BTreeMap<String, RemotePackageAsset>,
    pub is_fallback_from_latest: bool,
}

impl ResolvedRemotePluginRelease {
    pub fn resolve_package(&self, platform_target: &str) -> Option<&RemotePackageAsset> {
        self.packages
            .get(platform_target)
            .or_else(|| self.packages.get("any"))
    }
}

pub fn resolve_compatible_remote_release_for_host(
    entry: &RemotePluginEntry,
    host_version: &str,
    platform_target: &str,
) -> (PluginHostCompatibility, Option<ResolvedRemotePluginRelease>) {
    let latest_compat = evaluate_host_compatibility(
        host_version,
        PLUGIN_API_VERSION,
        entry.api_version,
        entry.min_host_version.as_deref(),
        entry.max_host_version.as_deref(),
    );
    if latest_compat.is_compatible() {
        return (
            PluginHostCompatibility::Compatible,
            Some(ResolvedRemotePluginRelease {
                version: entry.version.clone(),
                api_version: entry.api_version,
                min_host_version: entry.min_host_version.clone(),
                max_host_version: entry.max_host_version.clone(),
                release_tag: entry.release_tag.clone(),
                changelog_zh: entry.changelog_zh.clone(),
                changelog_en: entry.changelog_en.clone(),
                packages: entry.packages.clone(),
                is_fallback_from_latest: false,
            }),
        );
    }

    let mut best_fallback: Option<(SemVer, ResolvedRemotePluginRelease)> = None;
    for hist in &entry.previous_releases {
        let hist_compat = evaluate_host_compatibility(
            host_version,
            PLUGIN_API_VERSION,
            hist.api_version,
            hist.min_host_version.as_deref(),
            hist.max_host_version.as_deref(),
        );
        if !hist_compat.is_compatible() {
            continue;
        }
        if hist.resolve_package(platform_target).is_none() {
            continue;
        }
        let Some(sem) = SemVer::parse_lenient(&hist.version) else {
            continue;
        };
        let should_take = best_fallback
            .as_ref()
            .is_none_or(|(best_sem, _)| &sem > best_sem);
        if should_take {
            best_fallback = Some((
                sem,
                ResolvedRemotePluginRelease {
                    version: hist.version.clone(),
                    api_version: hist.api_version,
                    min_host_version: hist.min_host_version.clone(),
                    max_host_version: hist.max_host_version.clone(),
                    release_tag: hist.release_tag.clone(),
                    changelog_zh: hist.changelog_zh.clone(),
                    changelog_en: hist.changelog_en.clone(),
                    packages: hist.packages.clone(),
                    is_fallback_from_latest: true,
                },
            ));
        }
    }

    (latest_compat, best_fallback.map(|(_, rel)| rel))
}

/// 严格在受管父目录内部逐文件清理单个子目录（遵循 AGENTS.md 安全规则，绝不越界删除）。
pub(crate) fn remove_managed_subdir_safely(
    managed_root: &Path,
    expected_child_dir: &Path,
) -> anyhow::Result<()> {
    if !expected_child_dir.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(managed_root)?;
    let canon_root = managed_root
        .canonicalize()
        .with_context(|| format!("规范化受管根目录失败: {}", managed_root.display()))?;
    let canon_child = expected_child_dir
        .canonicalize()
        .with_context(|| format!("规范化目标插件目录失败: {}", expected_child_dir.display()))?;
    if !canon_child.starts_with(&canon_root) || canon_child == canon_root {
        bail!(
            "安全拦截：目标目录 {} 不在受管目录 {} 内",
            canon_child.display(),
            canon_root.display()
        );
    }

    fn clear_dir_entries(dir: &Path, canon_root: &Path) -> anyhow::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() || meta.is_file() {
                std::fs::remove_file(&path)?;
            } else if meta.is_dir() {
                let canon_sub = path.canonicalize()?;
                if !canon_sub.starts_with(canon_root) {
                    bail!("安全拦截：子目录越界 {}", canon_sub.display());
                }
                clear_dir_entries(&path, canon_root)?;
                std::fs::remove_dir(&path)?;
            }
        }
        Ok(())
    }

    clear_dir_entries(&canon_child, &canon_root)?;
    std::fs::remove_dir(&canon_child)?;
    Ok(())
}

fn validate_relative_archive_path(raw_name: &str) -> anyhow::Result<PathBuf> {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.contains('\\') {
        bail!("压缩包内含非法路径: `{raw_name}`");
    }
    let path = Path::new(trimmed);
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("安全拦截：拒绝包含路径穿越的插件包条目 `{raw_name}`");
            }
        }
    }
    if clean.as_os_str().is_empty() {
        bail!("压缩包内含空路径条目");
    }
    Ok(clean)
}

fn locate_package_root(stage_dir: &Path) -> anyhow::Result<PathBuf> {
    if stage_dir.join("plugin.json").is_file() {
        return Ok(stage_dir.to_path_buf());
    }
    let mut subdirs = Vec::new();
    for entry in std::fs::read_dir(stage_dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            subdirs.push(entry.path());
        }
    }
    if subdirs.len() == 1 && subdirs[0].join("plugin.json").is_file() {
        return Ok(subdirs[0].clone());
    }
    bail!("插件包内未找到有效的 `plugin.json` 清单文件")
}

pub const HOST_VERSION: &str = env!("CARGO_PKG_VERSION");
const ROLLBACK_META_FILE: &str = ".swivox-rollback-meta.json";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RollbackSlotMeta {
    pub source: Option<String>,
    pub state: PluginLifecycleState,
}

fn format_host_incompatibility_error(
    plugin_name: &str,
    plugin_version: &str,
    compat: &PluginHostCompatibility,
) -> anyhow::Error {
    match compat {
        PluginHostCompatibility::Compatible => anyhow::anyhow!("插件兼容"),
        PluginHostCompatibility::RequiresHostUpgrade {
            required_min,
            current_host,
        } => anyhow::anyhow!(
            "插件 `{plugin_name}` (v{plugin_version}) 要求宿主 Swivox 版本 >= v{required_min}（当前版本 v{current_host}），请先升级 Swivox"
        ),
        PluginHostCompatibility::ExceedsMaxHost {
            supported_max,
            current_host,
        } => anyhow::anyhow!(
            "插件 `{plugin_name}` (v{plugin_version}) 仅支持宿主 Swivox 版本 <= v{supported_max}（当前版本 v{current_host}），请升级该插件"
        ),
        PluginHostCompatibility::UnsupportedApiVersion {
            plugin_api,
            host_api,
        } => anyhow::anyhow!(
            "插件 `{plugin_name}` (v{plugin_version}) 协议 apiVersion={plugin_api} 与当前宿主 v{host_api} 不兼容"
        ),
    }
}

fn validate_manifest_host_compatibility(manifest: &PluginPackageManifest) -> anyhow::Result<()> {
    let compat = evaluate_host_compatibility(
        HOST_VERSION,
        PLUGIN_API_VERSION,
        manifest.api_version,
        manifest.min_host_version.as_deref(),
        manifest.max_host_version.as_deref(),
    );
    if !compat.is_compatible() {
        return Err(format_host_incompatibility_error(
            &manifest.name,
            &manifest.version,
            &compat,
        ));
    }
    Ok(())
}

fn validate_staged_plugin_dir(package_root: &Path) -> anyhow::Result<PluginPackageManifest> {
    let manifest_raw = std::fs::read_to_string(package_root.join("plugin.json"))
        .context("读取插件包内 `plugin.json` 失败")?;
    let manifest: PluginPackageManifest =
        serde_json::from_str(&manifest_raw).context("解析插件包内 `plugin.json` 失败")?;
    manifest.validate()?;
    validate_manifest_host_compatibility(&manifest)?;

    let target = current_platform_target();
    let entry_rel = manifest.resolve_entrypoint(target).with_context(|| {
        format!(
            "插件 `{}` (v{}) 不支持当前平台架构 `{target}`",
            manifest.name, manifest.version
        )
    })?;
    let entry_path = package_root.join(entry_rel);
    if !entry_path.is_file() {
        bail!("插件包内缺失声明的入口可执行文件: `{entry_rel}`");
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = std::fs::metadata(&entry_path)?.permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&entry_path, perms)?;
    }

    #[cfg(target_os = "macos")]
    {
        // 若用户通过浏览器离线下载插件包再本地导入，清理受控暂存目录的 quarantine 属性以避免 Gatekeeper 误拦
        let _ = std::process::Command::new("/usr/bin/xattr")
            .args(["-dr", "com.apple.quarantine"])
            .arg(package_root)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }

    Ok(manifest)
}

fn commit_staged_plugin_dir(
    package_root: &Path,
    manifest: &PluginPackageManifest,
    source_label: &str,
    lifecycle_state: PluginLifecycleState,
) -> anyhow::Result<()> {
    let installed_root = crate::paths::default_plugins_installed_dir();
    std::fs::create_dir_all(&installed_root)?;
    let dest_dir = crate::paths::default_plugin_installed_dir(&manifest.id);
    if dest_dir.exists() {
        remove_managed_subdir_safely(&installed_root, &dest_dir)?;
    }
    std::fs::rename(package_root, &dest_dir)
        .or_else(|_| copy_dir_recursive_no_symlinks(package_root, &dest_dir))?;
    let stray_meta = dest_dir.join(ROLLBACK_META_FILE);
    if stray_meta.is_file() {
        let _ = std::fs::remove_file(stray_meta);
    }

    let data_dir = crate::paths::default_plugin_data_dir(&manifest.id);
    std::fs::create_dir_all(&data_dir)?;

    crate::plugin_registry::record_plugin_installed(
        &manifest.id,
        &manifest.version,
        source_label,
        lifecycle_state,
    )?;
    Ok(())
}

fn stop_plugin_worker_sync(plugin_id: &str) {
    let id = plugin_id.to_string();
    let _ = std::thread::spawn(move || {
        if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            rt.block_on(crate::plugin_runner::stop_plugin_worker(&id));
        }
    })
    .join();
}

fn smoke_ping_plugin_worker_sync(plugin_id: &str) -> anyhow::Result<()> {
    let id = plugin_id.to_string();
    let joined = std::thread::spawn(move || -> anyhow::Result<()> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("创建插件冒烟自检运行时失败")?;
        rt.block_on(async move {
            let ping_res: anyhow::Result<serde_json::Value> =
                crate::plugin_runner::call_plugin_rpc(
                    &id,
                    "plugin.ping",
                    json!({}),
                    Duration::from_secs(SMOKE_PING_TIMEOUT_SECS),
                )
                .await;
            // 必须在当前临时 Runtime 销毁前优雅关闭并从全局 WORKER_POOL 移除冒烟探测进程，
            // 绝不将绑定在临时 Runtime I/O 驱动上的句柄残留到全局进程池。
            crate::plugin_runner::stop_plugin_worker(&id).await;
            ping_res?;
            Ok(())
        })
    })
    .join();

    match joined {
        Ok(res) => res,
        Err(_) => bail!("插件冒烟自检线程异常终止"),
    }
}

/// 读取指定插件在 `~/.swivox/plugins/rollback/<id>/plugin.json` 中的可回退版本清单。
pub fn rollback_plugin_manifest(plugin_id: &str) -> Option<PluginPackageManifest> {
    let id = crate::plugin_registry::sanitize_plugin_id(plugin_id);
    if !is_valid_plugin_id(&id) {
        return None;
    }
    let rb_path = crate::paths::default_plugin_rollback_dir(&id).join("plugin.json");
    let raw = std::fs::read_to_string(rb_path).ok()?;
    let manifest: PluginPackageManifest = serde_json::from_str(&raw).ok()?;
    manifest.validate().ok()?;
    if manifest.id != id {
        return None;
    }
    Some(manifest)
}

/// 手动回退指定插件至 `~/.swivox/plugins/rollback/<id>/` 中保存的上一可用版本。
pub async fn rollback_installed_plugin(plugin_id: &str) -> anyhow::Result<PluginPackageManifest> {
    let id = crate::plugin_registry::sanitize_plugin_id(plugin_id);
    if !is_valid_plugin_id(&id) {
        bail!("非法插件 ID: {plugin_id}");
    }
    let rb_manifest = rollback_plugin_manifest(&id)
        .with_context(|| format!("插件 `{id}` 当前没有可回退的本地备份版本"))?;
    validate_manifest_host_compatibility(&rb_manifest)?;

    let rollback_root = crate::paths::default_plugins_rollback_dir();
    let rb_dir = crate::paths::default_plugin_rollback_dir(&id);
    let meta: RollbackSlotMeta = std::fs::read_to_string(rb_dir.join(ROLLBACK_META_FILE))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    let reg = crate::plugin_registry::load_plugin_registry();
    let current_rec = reg.plugins.get(&id);
    let target_state = match current_rec.map(|r| r.state) {
        Some(PluginLifecycleState::Disabled) => PluginLifecycleState::Disabled,
        _ => PluginLifecycleState::Enabled,
    };
    let target_source = meta
        .source
        .or_else(|| current_rec.and_then(|r| r.source.clone()))
        .unwrap_or_else(|| "official".to_string());

    crate::plugin_runner::stop_plugin_worker(&id).await;
    crate::plugin_runner::clear_plugin_sync_caches(&id);

    let tmp_root = crate::paths::default_plugins_dir().join("tmp");
    std::fs::create_dir_all(&tmp_root)?;
    let stage_rb = tmp_root.join(format!("rb-stage-{}", Uuid::new_v4()));
    copy_dir_recursive_no_symlinks(&rb_dir, &stage_rb)?;
    let _ = validate_staged_plugin_dir(&stage_rb)?;

    commit_staged_plugin_dir(&stage_rb, &rb_manifest, &target_source, target_state)?;
    if stage_rb.exists() {
        let _ = remove_managed_subdir_safely(&tmp_root, &stage_rb);
    }
    if rb_dir.exists() {
        let _ = remove_managed_subdir_safely(&rollback_root, &rb_dir);
    }

    if target_state == PluginLifecycleState::Enabled {
        let _: serde_json::Value = crate::plugin_runner::call_plugin_rpc(
            &id,
            "plugin.ping",
            json!({}),
            Duration::from_secs(5),
        )
        .await
        .with_context(|| format!("回退后的插件 `{}` (v{}) 启动握手失败", rb_manifest.name, rb_manifest.version))?;
        crate::plugin_runner::sync_single_plugin_caches(&id).await;
    }

    Ok(rb_manifest)
}

fn finalize_staged_plugin_dir(
    package_root: &Path,
    source_label: &str,
) -> anyhow::Result<PluginPackageManifest> {
    let manifest = validate_staged_plugin_dir(package_root)?;
    let prev_manifest = crate::plugin_registry::installed_plugin_manifest(&manifest.id);
    let reg = crate::plugin_registry::load_plugin_registry();
    let prev_record = reg.plugins.get(&manifest.id).cloned();

    // 已安装且处于 Disabled 的插件升级时保留其 Disabled 状态；首次安装或原本 Enabled 则设为 Enabled
    let effective_state = if prev_manifest.is_some()
        && prev_record.as_ref().map(|r| r.state) == Some(PluginLifecycleState::Disabled)
    {
        PluginLifecycleState::Disabled
    } else {
        PluginLifecycleState::Enabled
    };

    let is_version_change = prev_manifest.as_ref().is_some_and(|pm| {
        SemVer::parse_lenient(&pm.version) != SemVer::parse_lenient(&manifest.version)
    });

    // 覆盖目标目录前先停止旧常驻子进程，避免旧 PID 继续驻留或 Windows 文件句柄占用报错
    stop_plugin_worker_sync(&manifest.id);

    let tmp_root = crate::paths::default_plugins_dir().join("tmp");
    std::fs::create_dir_all(&tmp_root)?;
    let rollback_root = crate::paths::default_plugins_rollback_dir();
    std::fs::create_dir_all(&rollback_root)?;
    let rb_dir = crate::paths::default_plugin_rollback_dir(&manifest.id);
    let inst_dir = crate::paths::default_plugin_installed_dir(&manifest.id);

    let saved_prior_rb = tmp_root.join(format!("prior-rb-{}", Uuid::new_v4()));
    let mut had_prior_rb = false;

    if is_version_change && inst_dir.exists() {
        if rb_dir.exists() {
            copy_dir_recursive_no_symlinks(&rb_dir, &saved_prior_rb)?;
            had_prior_rb = true;
            remove_managed_subdir_safely(&rollback_root, &rb_dir)?;
        }
        copy_dir_recursive_no_symlinks(&inst_dir, &rb_dir)?;
        let meta = RollbackSlotMeta {
            source: prev_record.as_ref().and_then(|r| r.source.clone()),
            state: effective_state,
        };
        if let Ok(meta_json) = serde_json::to_string_pretty(&meta) {
            let _ = std::fs::write(rb_dir.join(ROLLBACK_META_FILE), meta_json);
        }
    }

    commit_staged_plugin_dir(package_root, &manifest, source_label, effective_state)?;

    // 异版本升级且插件处于开启态时立即执行 5 秒 plugin.ping 冒烟自检，失败自动回滚恢复上一版本
    if is_version_change
        && effective_state == PluginLifecycleState::Enabled
        && let Some(ref prev_m) = prev_manifest
        && let Err(ping_err) = smoke_ping_plugin_worker_sync(&manifest.id)
    {
        stop_plugin_worker_sync(&manifest.id);
        let prev_source = prev_record
            .as_ref()
            .and_then(|r| r.source.clone())
            .unwrap_or_else(|| source_label.to_string());
        let restore_stage = tmp_root.join(format!("auto-rb-{}", Uuid::new_v4()));
        if rb_dir.exists() && copy_dir_recursive_no_symlinks(&rb_dir, &restore_stage).is_ok() {
            let _ = commit_staged_plugin_dir(
                &restore_stage,
                prev_m,
                &prev_source,
                effective_state,
            );
        }
        if restore_stage.exists() {
            let _ = remove_managed_subdir_safely(&tmp_root, &restore_stage);
        }
        if rb_dir.exists() {
            let _ = remove_managed_subdir_safely(&rollback_root, &rb_dir);
        }
        if had_prior_rb && saved_prior_rb.exists() {
            let _ = copy_dir_recursive_no_symlinks(&saved_prior_rb, &rb_dir);
        }
        if saved_prior_rb.exists() {
            let _ = remove_managed_subdir_safely(&tmp_root, &saved_prior_rb);
        }
        bail!(
            "插件 `{}` 升级至 v{} 后启动冒烟自检 (plugin.ping) 失败，已自动回滚恢复至 v{}：{ping_err:#}",
            manifest.name,
            manifest.version,
            prev_m.version
        );
    }

    if saved_prior_rb.exists() {
        let _ = remove_managed_subdir_safely(&tmp_root, &saved_prior_rb);
    }
    Ok(manifest)
}

fn copy_dir_recursive_no_symlinks(src: &Path, dst: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let sp = entry.path();
        let meta = std::fs::symlink_metadata(&sp)?;
        if meta.file_type().is_symlink() {
            bail!("安全拦截：拒绝复制插件目录中的符号链接 {}", sp.display());
        }
        let dp = dst.join(entry.file_name());
        if meta.is_dir() {
            copy_dir_recursive_no_symlinks(&sp, &dp)?;
        } else if meta.is_file() {
            std::fs::copy(&sp, &dp)?;
        }
    }
    Ok(())
}

/// 校验并解压 `.zip` 字节流安装插件包（原子替换至 `~/.swivox/plugins/installed/<id>/` 并自动启用）。
pub fn install_plugin_from_zip_bytes(
    zip_bytes: &[u8],
    expected_sha256: Option<&str>,
    source_label: &str,
) -> anyhow::Result<PluginPackageManifest> {
    if zip_bytes.is_empty() {
        bail!("插件压缩包为空");
    }
    if zip_bytes.len() > MAX_COMPRESSED_ZIP_BYTES {
        bail!("插件压缩包体积超过安全上限 (200 MB)");
    }

    if let Some(exp) = expected_sha256.map(str::trim).filter(|s| !s.is_empty()) {
        let actual = format!("{:x}", Sha256::digest(zip_bytes));
        if !actual.eq_ignore_ascii_case(exp) {
            bail!("插件包 SHA-256 校验失败（期望 {exp}，实际 {actual}），已拒绝安装");
        }
    }

    let tmp_root = crate::paths::default_plugins_dir().join("tmp");
    std::fs::create_dir_all(&tmp_root)?;
    let stage_dir = tmp_root.join(format!("stage-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&stage_dir)?;

    let extract_res = (|| -> anyhow::Result<PluginPackageManifest> {
        let reader = Cursor::new(zip_bytes);
        let mut archive = zip::ZipArchive::new(reader).context("解析插件 .zip 压缩包失败")?;
        if archive.len() > MAX_ZIP_ENTRIES {
            bail!("插件包文件数量超过安全上限 ({MAX_ZIP_ENTRIES})");
        }

        let mut total_uncompressed = 0u64;
        for idx in 0..archive.len() {
            let mut file = archive.by_index(idx)?;
            if file.is_symlink() {
                bail!("安全拦截：插件包内不允许包含符号链接 (`{}`)", file.name());
            }
            let rel = validate_relative_archive_path(file.name())?;
            let out_path = stage_dir.join(&rel);

            if file.is_dir() || file.name().ends_with('/') {
                std::fs::create_dir_all(&out_path)?;
                continue;
            }

            let remaining = MAX_UNCOMPRESSED_ZIP_BYTES.saturating_sub(total_uncompressed);
            if file.size() > remaining {
                bail!("插件包解压后总大小超过安全上限 (512 MB)");
            }

            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut out_file = std::fs::File::create(&out_path)?;
            let mut limited = (&mut file).take(remaining + 1);
            let copied = std::io::copy(&mut limited, &mut out_file)?;
            if copied > remaining {
                bail!("插件包解压后总大小超过安全上限 (512 MB)");
            }
            // 必须按实际解压写盘字节数累加，防止伪造 ZIP Header size=0 绕过总大小限额（Zip Bomb）。
            total_uncompressed = total_uncompressed.saturating_add(copied);

            #[cfg(unix)]
            if let Some(mode) = file.unix_mode() {
                use std::os::unix::fs::PermissionsExt as _;
                let safe_mode = mode & 0o777;
                if safe_mode != 0 {
                    let _ = std::fs::set_permissions(
                        &out_path,
                        std::fs::Permissions::from_mode(safe_mode),
                    );
                }
            }
        }

        let pkg_root = locate_package_root(&stage_dir)?;
        finalize_staged_plugin_dir(&pkg_root, source_label)
    })();

    if stage_dir.exists() {
        let _ = remove_managed_subdir_safely(&tmp_root, &stage_dir);
    }
    extract_res
}

/// 从本地 `.zip` 插件包或包含 `plugin.json` 的本地解压目录安装第三方/本地插件。
pub fn install_plugin_from_local_path(path: &Path) -> anyhow::Result<PluginPackageManifest> {
    if !path.exists() {
        bail!("未找到本地插件路径: {}", path.display());
    }
    if path.is_file() {
        let bytes = std::fs::read(path)
            .with_context(|| format!("读取本地插件压缩包失败: {}", path.display()))?;
        return install_plugin_from_zip_bytes(
            &bytes,
            None,
            &format!("local:{}", path.display()),
        );
    }
    if path.is_dir() {
        if !path.join("plugin.json").is_file() {
            bail!("所选目录 `{}` 下未找到 `plugin.json` 清单文件", path.display());
        }
        let tmp_root = crate::paths::default_plugins_dir().join("tmp");
        std::fs::create_dir_all(&tmp_root)?;
        let stage_dir = tmp_root.join(format!("stage-{}", Uuid::new_v4()));
        let res = (|| -> anyhow::Result<PluginPackageManifest> {
            copy_dir_recursive_no_symlinks(path, &stage_dir)?;
            finalize_staged_plugin_dir(&stage_dir, &format!("local:{}", path.display()))
        })();
        if stage_dir.exists() {
            let _ = remove_managed_subdir_safely(&tmp_root, &stage_dir);
        }
        return res;
    }
    bail!("不支持的插件文件类型: {}", path.display())
}

/// 从远程 HTTPS / `file://` URL 下载 `.zip` 插件包（可选校验 SHA-256）并安装。
pub async fn install_plugin_from_url(
    zip_url: &str,
    expected_sha256: Option<&str>,
    source_label: &str,
) -> anyhow::Result<PluginPackageManifest> {
    let trimmed = zip_url.trim();
    if trimmed.is_empty() {
        bail!("插件包下载地址不能为空");
    }

    if let Some(local_path) = file_url_or_local_path(trimmed) {
        let bytes = std::fs::read(&local_path)
            .with_context(|| format!("读取本地插件包失败: {}", local_path.display()))?;
        let exp_sha = expected_sha256.map(str::to_string);
        let src_lbl = source_label.to_string();
        let manifest = tokio::task::spawn_blocking(move || {
            install_plugin_from_zip_bytes(&bytes, exp_sha.as_deref(), &src_lbl)
        })
        .await
        .context("插件安装后台任务异常中断")??;
        crate::plugin_runner::stop_plugin_worker(&manifest.id).await;
        crate::plugin_runner::sync_single_plugin_caches(&manifest.id).await;
        return Ok(manifest);
    }

    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        bail!("插件包下载直链必须以 https://（或本机回环 http://）开头");
    }
    validate_remote_http_url_security(trimmed)?;

    let client = build_plugin_http_client(180)?;
    let resp = match client.get(trimmed).send().await {
        Ok(r) => r,
        Err(first_err) => {
            if should_retry_direct_when_system_proxy_fails().is_some()
                && let Ok(direct_client) = build_plugin_http_client_with_proxy(180, Some("direct"))
                && let Ok(direct_resp) = direct_client.get(trimmed).send().await
            {
                direct_resp
            } else {
                return Err(first_err)
                    .with_context(|| format!("请求插件包下载地址失败: {trimmed}"));
            }
        }
    };
    let status = resp.status();
    if !status.is_success() {
        bail!("下载插件包失败 (HTTP {status}): {trimmed}");
    }
    let bytes = download_http_bytes_bounded(resp, MAX_COMPRESSED_ZIP_BYTES, "插件压缩包").await?;
    let exp_sha = expected_sha256.map(str::to_string);
    let src_lbl = source_label.to_string();
    let manifest = tokio::task::spawn_blocking(move || {
        install_plugin_from_zip_bytes(&bytes, exp_sha.as_deref(), &src_lbl)
    })
    .await
    .context("插件解压与安装后台任务异常中断")??;
    crate::plugin_runner::stop_plugin_worker(&manifest.id).await;
    crate::plugin_runner::sync_single_plugin_caches(&manifest.id).await;
    Ok(manifest)
}

/// 从已合并的远程仓库目录按 `plugin_id` 下载对应当前平台架构的插件包并安装。
pub async fn install_plugin_from_catalog(
    plugin_id: &str,
    preferred_source_id: Option<&str>,
) -> anyhow::Result<PluginPackageManifest> {
    let pick_record = |list: &[CachedRemoteCatalogEntry]| -> Option<CachedRemoteCatalogEntry> {
        list.iter()
            .find(|c| {
                c.entry.id == plugin_id
                    && preferred_source_id
                        .map(|sid| sid == c.source_id)
                        .unwrap_or(true)
            })
            .or_else(|| list.iter().find(|c| c.entry.id == plugin_id))
            .cloned()
    };

    // 安装或升级操作优先实时拉取最新线上目录，避免陈旧缓存（如旧版缺少当前平台包或版本号过期）阻断安装
    let target = current_platform_target();
    let record = match refresh_remote_plugin_catalog(true).await {
        Ok(fresh) => match pick_record(&fresh) {
            Some(r) => r,
            None => bail!(
                "在最新插件仓库目录中未找到插件 `{plugin_id}`，请检查插件源配置"
            ),
        },
        Err(net_err) => {
            let cached = load_cached_remote_catalog();
            match pick_record(&cached) {
                Some(r)
                    if resolve_compatible_remote_release_for_host(&r.entry, HOST_VERSION, target)
                        .1
                        .as_ref()
                        .and_then(|rel| rel.resolve_package(target))
                        .is_some() =>
                {
                    r
                }
                _ => {
                    return Err(net_err).with_context(|| {
                        format!("拉取线上插件目录失败，无法下载插件 `{plugin_id}`")
                    });
                }
            }
        }
    };

    let (latest_compat, resolved_opt) =
        resolve_compatible_remote_release_for_host(&record.entry, HOST_VERSION, target);
    let Some(resolved) = resolved_opt else {
        return Err(format_host_incompatibility_error(
            &record.entry.name,
            &record.entry.version,
            &latest_compat,
        ));
    };

    if let Some(installed) = crate::plugin_registry::installed_plugin_manifest(plugin_id)
        && !latest_compat.is_compatible()
        && !compare_semver_newer(&installed.version, &resolved.version)
    {
        return Err(format_host_incompatibility_error(
            &record.entry.name,
            &record.entry.version,
            &latest_compat,
        ));
    }

    let pkg = resolved.resolve_package(target).with_context(|| {
        format!(
            "插件 `{}` (v{}) 暂未提供当前平台 `{target}` 的安装包",
            record.entry.name, resolved.version
        )
    })?;
    let label = if record.official_source {
        "official".to_string()
    } else {
        format!("source:{}", record.source_name)
    };
    install_plugin_from_url(&pkg.url, pkg.sha256.as_deref(), &label).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(id: &str, version: &str, sha256: Option<&str>) -> RemotePluginEntry {
        let mut packages = BTreeMap::new();
        packages.insert(
            "macos-arm64".to_string(),
            RemotePackageAsset {
                url: format!("https://example.com/{id}-{version}.zip"),
                sha256: sha256.map(str::to_string),
                size_bytes: sha256.map(|_| 1024),
            },
        );
        RemotePluginEntry {
            id: id.to_string(),
            name: id.to_string(),
            vendor: "Test".to_string(),
            version: version.to_string(),
            api_version: PLUGIN_API_VERSION,
            official: true,
            min_host_version: Some("0.3.0".to_string()),
            max_host_version: None,
            release_tag: None,
            released_at: None,
            changelog_zh: None,
            changelog_en: None,
            summary_zh: String::new(),
            summary_en: String::new(),
            capabilities_zh: Vec::new(),
            capabilities_en: Vec::new(),
            supported_platforms: vec![
                "macOS".to_string(),
                "Windows".to_string(),
                "Linux".to_string(),
            ],
            packages,
            previous_releases: Vec::new(),
        }
    }

    #[test]
    fn catalog_cache_freshness_enforces_ttl_and_official_completeness() {
        let now = 1_800_000_000i64;
        let make_cached = |ids: &[&str], updated_at: i64| PersistedCatalogCache {
            updated_at,
            entries: ids
                .iter()
                .map(|id| CachedRemoteCatalogEntry {
                    source_id: "official".to_string(),
                    source_name: "Official".to_string(),
                    official_source: true,
                    entry: sample_entry(id, "0.3.11", None),
                })
                .collect(),
        };

        // 完整且在 15 分钟 TTL 内 -> 有效
        let full_fresh = make_cached(&["codex", "antigravity", "gemini"], now - 60);
        assert!(is_catalog_cache_fresh(&full_fresh, now, true));

        // 缺少 gemini -> 即使在 TTL 内也必须判为过期以触发重新拉取
        let missing_gemini = make_cached(&["codex", "antigravity"], now - 60);
        assert!(!is_catalog_cache_fresh(&missing_gemini, now, true));
        // 自定义测试源覆写时不强制要求全部官方插件
        assert!(is_catalog_cache_fresh(&missing_gemini, now, false));

        // 超过 15 分钟 TTL -> 过期
        let expired = make_cached(
            &["codex", "antigravity", "gemini"],
            now - CATALOG_CACHE_TTL_SECS - 1,
        );
        assert!(!is_catalog_cache_fresh(&expired, now, true));
    }

    #[test]
    fn merge_missing_official_plugins_supplements_gemini_without_clobbering_primary_sha256() {
        let mut primary = vec![
            sample_entry("codex", "0.3.2", Some("deadbeef")),
            sample_entry("antigravity", "0.3.1", Some("cafebabe")),
        ];
        assert!(!has_all_known_official_plugins(&primary));

        let supplement = vec![
            sample_entry("codex", "0.3.2", None),
            sample_entry("gemini", "0.3.11", None),
        ];
        merge_missing_official_plugins(&mut primary, supplement);

        assert!(has_all_known_official_plugins(&primary));
        let codex = primary.iter().find(|p| p.id == "codex").unwrap();
        assert_eq!(
            codex.packages["macos-arm64"].sha256.as_deref(),
            Some("deadbeef"),
            "primary entry with sha256 must not be overwritten by fallback"
        );
        assert!(primary.iter().any(|p| p.id == "gemini" && p.version == "0.3.11"));
    }
}
