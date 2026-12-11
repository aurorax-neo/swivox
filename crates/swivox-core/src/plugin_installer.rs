//! 插件仓库目录拉取（`aurorax-neo/swivox` + 自定义第三方源）、SHA-256 校验与安全 `.zip` / 本地目录安装器。

use std::io::{Cursor, Read as _};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use swivox_plugin_api::{
    PluginLifecycleState, PluginPackageManifest, RemoteCatalogIndex, RemotePluginEntry,
    current_platform_target, is_valid_plugin_id,
};
use url::Url;
use uuid::Uuid;

pub const OFFICIAL_PLUGIN_REPO: &str = "aurorax-neo/swivox";
pub const OFFICIAL_PLUGIN_RELEASE_INDEX_URL: &str =
    "https://github.com/aurorax-neo/swivox/releases/latest/download/plugins-index.json";
pub const OFFICIAL_PLUGIN_INDEX_RAW_URL: &str =
    "https://raw.githubusercontent.com/aurorax-neo/swivox/main/plugins/index.json";
pub const OFFICIAL_PLUGIN_INDEX_API_URL: &str =
    "https://api.github.com/repos/aurorax-neo/swivox/contents/plugins/index.json?ref=main";
pub const PLUGIN_INDEX_ENV_OVERRIDE: &str = "SWIVOX_PLUGIN_INDEX_URL";

const MAX_COMPRESSED_ZIP_BYTES: usize = 200 * 1024 * 1024;
const MAX_UNCOMPRESSED_ZIP_BYTES: u64 = 512 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 4096;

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
    if !(clean_url.starts_with("https://")
        || clean_url.starts_with("http://")
        || clean_url.starts_with("file://")
        || Path::new(clean_url).is_absolute())
    {
        bail!("插件源索引地址须为 https://、http://、file:// 或本地绝对路径");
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

pub fn load_cached_remote_catalog() -> Vec<CachedRemoteCatalogEntry> {
    let cache_path = crate::paths::default_plugin_catalog_cache_path();
    if cache_path.is_file() {
        let cache: PersistedCatalogCache =
            crate::settings::load_json_state_or_quarantine(&cache_path);
        if !cache.entries.is_empty() {
            return cache.entries;
        }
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

fn discover_local_dev_index_path() -> Option<PathBuf> {
    if let Ok(ov) = std::env::var(PLUGIN_INDEX_ENV_OVERRIDE) {
        let trimmed = ov.trim();
        if let Some(local) = file_url_or_local_path(trimmed)
            && local.is_file()
        {
            return Some(local);
        }
    }
    let mut candidates = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("dist/plugins/index.json"));
        candidates.push(cwd.join("plugins/index.json"));
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent();
        for _ in 0..6 {
            if let Some(dir) = cur {
                candidates.push(dir.join("dist/plugins/index.json"));
                candidates.push(dir.join("plugins/index.json"));
                cur = dir.parent();
            }
        }
    }
    candidates.into_iter().find(|p| p.is_file())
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

fn resolve_relative_package_urls(entry: &mut RemotePluginEntry, base_dir: Option<&Path>) {
    let Some(base) = base_dir else {
        return;
    };
    for pkg in entry.packages.values_mut() {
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

fn build_plugin_http_client(timeout_secs: u64) -> anyhow::Result<reqwest::Client> {
    let dur = Duration::from_secs(timeout_secs);
    let builder = reqwest::Client::builder()
        .user_agent("Swivox-PluginInstaller/0.2.5")
        .timeout(dur);
    let builder = match crate::network_proxies::resolve_app_self_proxy_spec().as_deref() {
        Some(spec) if spec.eq_ignore_ascii_case("direct") => builder.no_proxy(),
        Some(spec) => {
            let px = reqwest::Proxy::all(spec)
                .with_context(|| format!("Swivox 自身代理配置无效: {spec}"))?
                .no_proxy(reqwest::NoProxy::from_string("localhost,127.0.0.1,::1"));
            builder.proxy(px)
        }
        None => builder,
    };
    builder.build().context("初始化插件下载 HTTP 客户端失败")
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

    let client = build_plugin_http_client(20)?;
    if src.official
        && std::env::var(PLUGIN_INDEX_ENV_OVERRIDE).is_err()
        && let Ok(rel_resp) = client.get(OFFICIAL_PLUGIN_RELEASE_INDEX_URL).send().await
        && rel_resp.status().is_success()
        && let Ok(text) = rel_resp.text().await
        && let Ok(parsed) = serde_json::from_str::<RemoteCatalogIndex>(&text)
        && !parsed.plugins.is_empty()
    {
        return Ok(parsed.plugins);
    }
    let resp = client.get(&src.index_url).send().await;
    if let Ok(r) = resp
        && r.status().is_success()
        && let Ok(text) = r.text().await
        && let Ok(parsed) = serde_json::from_str::<RemoteCatalogIndex>(&text)
    {
        return Ok(parsed.plugins);
    }

    // 官方源自动回退至 GitHub Contents API，以及本地仓库 plugins/index.json 目录元数据
    if src.official {
        if let Ok(api_resp) = client
            .get(OFFICIAL_PLUGIN_INDEX_API_URL)
            .header("Accept", "application/vnd.github.v3+json")
            .send()
            .await
            && api_resp.status().is_success()
            && let Ok(val) = api_resp.json::<serde_json::Value>().await
            && let Some(b64) = val.get("content").and_then(serde_json::Value::as_str)
        {
            let compact: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
            if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(compact)
                && let Ok(parsed) = serde_json::from_slice::<RemoteCatalogIndex>(&decoded)
            {
                return Ok(parsed.plugins);
            }
        }

        if let Some(local_idx) = discover_local_dev_index_path()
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
    }

    bail!("拉取插件仓库目录失败: {}", src.index_url)
}

/// 刷新并合并所有已启用插件仓库源的插件清单，落盘至 `catalog-cache.json`。
pub async fn refresh_remote_plugin_catalog(
    force_network: bool,
) -> anyhow::Result<Vec<CachedRemoteCatalogEntry>> {
    if !force_network {
        let cached = load_cached_remote_catalog();
        if !cached.is_empty() {
            return Ok(cached);
        }
    }

    let sources = load_plugin_sources();
    let mut merged: Vec<CachedRemoteCatalogEntry> = Vec::new();
    let mut last_err = None;

    for src in sources.into_iter().filter(|s| s.enabled) {
        match fetch_single_catalog_source(&src).await {
            Ok(entries) => {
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
                last_err = Some(e);
            }
        }
    }

    if merged.is_empty() {
        let fallback = load_cached_remote_catalog();
        if !fallback.is_empty() {
            return Ok(fallback);
        }
        if let Some(err) = last_err {
            return Err(err);
        }
    } else {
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

    Ok(merged)
}

pub fn compare_semver_newer(installed: &str, candidate: &str) -> bool {
    fn parse_parts(v: &str) -> Vec<u64> {
        v.trim()
            .trim_start_matches(['v', 'V'])
            .split(['.', '-', '+'])
            .filter_map(|seg| seg.parse::<u64>().ok())
            .collect()
    }
    let a = parse_parts(installed);
    let b = parse_parts(candidate);
    let len = a.len().max(b.len());
    for i in 0..len {
        let av = a.get(i).copied().unwrap_or(0);
        let bv = b.get(i).copied().unwrap_or(0);
        if bv > av {
            return true;
        }
        if bv < av {
            return false;
        }
    }
    false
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

const HOST_VERSION: &str = env!("CARGO_PKG_VERSION");

fn validate_min_host_version(
    plugin_name: &str,
    min_host_version: Option<&str>,
) -> anyhow::Result<()> {
    if let Some(min_ver) = min_host_version.map(str::trim).filter(|s| !s.is_empty())
        && compare_semver_newer(HOST_VERSION, min_ver)
    {
        bail!(
            "插件 `{plugin_name}` 要求宿主 Swivox 版本 >= v{min_ver}（当前版本 v{HOST_VERSION}），请先升级 Swivox"
        );
    }
    Ok(())
}

fn validate_staged_plugin_dir(package_root: &Path) -> anyhow::Result<PluginPackageManifest> {
    let manifest_raw = std::fs::read_to_string(package_root.join("plugin.json"))
        .context("读取插件包内 `plugin.json` 失败")?;
    let manifest: PluginPackageManifest =
        serde_json::from_str(&manifest_raw).context("解析插件包内 `plugin.json` 失败")?;
    manifest.validate()?;
    validate_min_host_version(&manifest.name, manifest.min_host_version.as_deref())?;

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

    Ok(manifest)
}

fn commit_staged_plugin_dir(
    package_root: &Path,
    manifest: &PluginPackageManifest,
    source_label: &str,
) -> anyhow::Result<()> {
    let installed_root = crate::paths::default_plugins_installed_dir();
    std::fs::create_dir_all(&installed_root)?;
    let dest_dir = crate::paths::default_plugin_installed_dir(&manifest.id);
    if dest_dir.exists() {
        remove_managed_subdir_safely(&installed_root, &dest_dir)?;
    }
    std::fs::rename(package_root, &dest_dir)
        .or_else(|_| copy_dir_recursive_no_symlinks(package_root, &dest_dir))?;

    let data_dir = crate::paths::default_plugin_data_dir(&manifest.id);
    std::fs::create_dir_all(&data_dir)?;

    crate::plugin_registry::record_plugin_installed(
        &manifest.id,
        &manifest.version,
        source_label,
        PluginLifecycleState::Enabled,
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

fn finalize_staged_plugin_dir(
    package_root: &Path,
    source_label: &str,
) -> anyhow::Result<PluginPackageManifest> {
    let manifest = validate_staged_plugin_dir(package_root)?;
    // 覆盖目标目录前先停止旧常驻子进程，避免旧 PID 继续驻留或 Windows 文件句柄占用报错
    stop_plugin_worker_sync(&manifest.id);
    commit_staged_plugin_dir(package_root, &manifest, source_label)?;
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

            total_uncompressed = total_uncompressed.saturating_add(file.size());
            if total_uncompressed > MAX_UNCOMPRESSED_ZIP_BYTES {
                bail!("插件包解压后总大小超过安全上限 (512 MB)");
            }

            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut out_file = std::fs::File::create(&out_path)?;
            let mut limited = (&mut file).take(MAX_UNCOMPRESSED_ZIP_BYTES + 1);
            let copied = std::io::copy(&mut limited, &mut out_file)?;
            if copied > MAX_UNCOMPRESSED_ZIP_BYTES {
                bail!("单文件解压大小超过安全上限");
            }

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
        let manifest = install_plugin_from_zip_bytes(&bytes, expected_sha256, source_label)?;
        crate::plugin_runner::stop_plugin_worker(&manifest.id).await;
        crate::plugin_runner::sync_single_plugin_caches(&manifest.id).await;
        return Ok(manifest);
    }

    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        bail!("插件包下载直链必须以 https:// 或 http:// 开头");
    }

    let client = build_plugin_http_client(180)?;
    let resp = client
        .get(trimmed)
        .send()
        .await
        .with_context(|| format!("请求插件包下载地址失败: {trimmed}"))?;
    let status = resp.status();
    if !status.is_success() {
        bail!("下载插件包失败 (HTTP {status}): {trimmed}");
    }
    let bytes = resp.bytes().await.context("读取插件包响应流失败")?;
    let manifest = install_plugin_from_zip_bytes(&bytes, expected_sha256, source_label)?;
    crate::plugin_runner::stop_plugin_worker(&manifest.id).await;
    crate::plugin_runner::sync_single_plugin_caches(&manifest.id).await;
    Ok(manifest)
}

/// 从已合并的远程仓库目录按 `plugin_id` 下载对应当前平台架构的插件包并安装。
pub async fn install_plugin_from_catalog(
    plugin_id: &str,
    preferred_source_id: Option<&str>,
) -> anyhow::Result<PluginPackageManifest> {
    let catalog = refresh_remote_plugin_catalog(false).await?;
    let found = catalog
        .iter()
        .find(|c| {
            c.entry.id == plugin_id
                && preferred_source_id
                    .map(|sid| sid == c.source_id)
                    .unwrap_or(true)
        })
        .or_else(|| catalog.iter().find(|c| c.entry.id == plugin_id));

    let record = match found {
        Some(r) => r.clone(),
        None => {
            let fresh = refresh_remote_plugin_catalog(true).await?;
            fresh
                .into_iter()
                .find(|c| c.entry.id == plugin_id)
                .with_context(|| {
                    format!("在插件仓库目录中未找到插件 `{plugin_id}`，请先刷新目录或构建本地插件包")
                })?
        }
    };

    validate_min_host_version(&record.entry.name, record.entry.min_host_version.as_deref())?;
    let target = current_platform_target();
    let pkg = record.entry.resolve_package(target).with_context(|| {
        format!(
            "插件 `{}` (v{}) 暂未提供当前平台 `{target}` 的安装包",
            record.entry.name, record.entry.version
        )
    })?;
    let label = if record.official_source {
        "official".to_string()
    } else {
        format!("source:{}", record.source_name)
    };
    install_plugin_from_url(&pkg.url, pkg.sha256.as_deref(), &label).await
}
