//! 常驻行分隔 JSON-RPC 2.0（`--stdio-rpc`）插件子进程池与跨线程状态缓存。
//!
//! 保障：
//! 1. 每个处于 `Enabled` 的已安装插件按需惰性拉起独立子进程，崩溃后下一次调用自动透明重拉起；
//! 2. `stderr` 独立收集并落盘至 `~/.swivox/logs/plugin-<id>.log`（2 MB 自动截断），绝不污染 `stdout` JSON-RPC 帧；
//! 3. 插件停用、卸载或宿主退出时优先发送 `lifecycle.shutdown`，超时后强制终止子进程；
//! 4. 维护线程安全的内存只读快照（`HostClientDetection`、`PluginRuntimeSummary`、`PluginLamplighterAccount`、最近配额组），
//!    保证 GPUI 主线程渲染 `inspect_plugin_catalog()` 与点灯人冷启动快照 0 阻塞。

use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;
use std::process::Stdio;
use std::sync::{Arc, OnceLock, RwLock};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, bail};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use swivox_plugin_api::{
    HostClientDetection, JsonRpcRequest, JsonRpcResponse, PluginCacheRootSpec,
    PluginLamplighterAccount, PluginRuntimeSummary, StandardLamplighterIgniteResult,
    StandardLamplighterQuotaGroup, current_platform_target,
    rpc_server::{MAX_STDIO_RPC_LINE_BYTES, read_bounded_rpc_line},
};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex as AsyncMutex, oneshot};

const MAX_PLUGIN_LOG_BYTES: u64 = 2 * 1024 * 1024;

type PendingMap = HashMap<u64, oneshot::Sender<Result<Value, String>>>;

struct ActivePluginWorker {
    pid: Option<u32>,
    stdin: Arc<AsyncMutex<ChildStdin>>,
    child: Arc<AsyncMutex<Child>>,
    pending: Arc<std::sync::Mutex<PendingMap>>,
    alive: Arc<std::sync::atomic::AtomicBool>,
}

static WORKER_POOL: OnceLock<AsyncMutex<HashMap<String, Arc<ActivePluginWorker>>>> = OnceLock::new();
static NEXT_RPC_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
struct SyncPluginCaches {
    detections: BTreeMap<String, HostClientDetection>,
    summaries: BTreeMap<String, PluginRuntimeSummary>,
    lamplighter_accounts: BTreeMap<String, Vec<PluginLamplighterAccount>>,
    lamplighter_quotas: BTreeMap<(String, String), Vec<StandardLamplighterQuotaGroup>>,
    cache_roots: BTreeMap<String, Vec<PluginCacheRootSpec>>,
}

static SYNC_CACHES: OnceLock<RwLock<SyncPluginCaches>> = OnceLock::new();

fn worker_pool() -> &'static AsyncMutex<HashMap<String, Arc<ActivePluginWorker>>> {
    WORKER_POOL.get_or_init(|| AsyncMutex::new(HashMap::new()))
}

fn sync_caches() -> &'static RwLock<SyncPluginCaches> {
    SYNC_CACHES.get_or_init(|| RwLock::new(SyncPluginCaches::default()))
}

fn append_plugin_stderr_log(plugin_id: &str, line: &str) {
    let log_path = crate::paths::default_plugin_log_path(plugin_id);
    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(meta) = std::fs::metadata(&log_path)
        && meta.len() > MAX_PLUGIN_LOG_BYTES
    {
        let _ = std::fs::write(&log_path, b"--- log truncated (2MB limit) ---\n");
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        let _ = writeln!(file, "{line}");
    }
}

async fn spawn_plugin_worker(plugin_id: &str) -> anyhow::Result<Arc<ActivePluginWorker>> {
    let manifest = crate::plugin_registry::installed_plugin_manifest(plugin_id)
        .with_context(|| format!("插件 `{plugin_id}` 尚未安装"))?;
    let target = current_platform_target();
    let entry_rel = manifest
        .resolve_entrypoint(target)
        .with_context(|| format!("插件 `{plugin_id}` 不支持当前平台 `{target}`"))?;

    let plugin_dir = crate::paths::default_plugin_installed_dir(&manifest.id);
    let data_dir = crate::paths::default_plugin_data_dir(&manifest.id);
    let swivox_dir = crate::paths::default_app_state_dir();
    std::fs::create_dir_all(&data_dir)?;

    let exe_path = plugin_dir.join(entry_rel);
    if !exe_path.is_file() {
        bail!(
            "插件 `{plugin_id}` 可执行文件不存在: {}",
            exe_path.display()
        );
    }

    let mut cmd = Command::new(&exe_path);
    cmd.arg("--stdio-rpc")
        .arg("--plugin-dir")
        .arg(&plugin_dir)
        .arg("--data-dir")
        .arg(&data_dir)
        .arg("--swivox-dir")
        .arg(&swivox_dir)
        .current_dir(&plugin_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    #[cfg(windows)]
    {
        #[allow(unused_imports)]
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(crate::windows_create_no_window());
    }

    let mut child = cmd
        .spawn()
        .with_context(|| format!("拉起插件子进程失败: {}", exe_path.display()))?;
    let pid = child.id();
    let stdin = child.stdin.take().context("无法获取插件子进程 stdin")?;
    let stdout = child.stdout.take().context("无法获取插件子进程 stdout")?;
    let stderr = child.stderr.take().context("无法获取插件子进程 stderr")?;

    let pending: Arc<std::sync::Mutex<PendingMap>> =
        Arc::new(std::sync::Mutex::new(HashMap::new()));
    let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));

    let pending_reader = Arc::clone(&pending);
    let alive_reader = Arc::clone(&alive);
    let pid_for_log = plugin_id.to_string();
    tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        loop {
            let line = match read_bounded_rpc_line(&mut reader, MAX_STDIO_RPC_LINE_BYTES).await {
                Ok(Some(l)) => l,
                Ok(None) => break,
                Err(err) => {
                    append_plugin_stderr_log(
                        &pid_for_log,
                        &format!("[host-rpc-warn] dropped oversized/invalid stdout line: {err}"),
                    );
                    if err.kind() == std::io::ErrorKind::InvalidData {
                        continue;
                    }
                    break;
                }
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<JsonRpcResponse>(trimmed) {
                Ok(resp) => {
                    let Some(id_num) = resp.id.as_u64() else {
                        continue;
                    };
                    let tx_opt = pending_reader
                        .lock()
                        .ok()
                        .and_then(|mut map| map.remove(&id_num));
                    if let Some(tx) = tx_opt {
                        if let Some(err) = resp.error {
                            let _ = tx.send(Err(err.message));
                        } else {
                            let _ = tx.send(Ok(resp.result.unwrap_or(Value::Null)));
                        }
                    }
                }
                Err(err) => {
                    append_plugin_stderr_log(
                        &pid_for_log,
                        &format!("[host-rpc-warn] ignored malformed stdout line ({err}): {trimmed}"),
                    );
                }
            }
        }

        alive_reader.store(false, Ordering::SeqCst);
        if let Ok(mut map) = pending_reader.lock() {
            for (_, tx) in map.drain() {
                let _ = tx.send(Err("插件子进程已退出 (EOF)".to_string()));
            }
        }
    });

    let stderr_id = plugin_id.to_string();
    tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        while let Ok(Some(line)) = read_bounded_rpc_line(&mut reader, 64 * 1024).await {
            append_plugin_stderr_log(&stderr_id, &line);
        }
    });

    Ok(Arc::new(ActivePluginWorker {
        pid,
        stdin: Arc::new(AsyncMutex::new(stdin)),
        child: Arc::new(AsyncMutex::new(child)),
        pending,
        alive,
    }))
}

async fn get_or_spawn_worker(
    plugin_id: &str,
    allow_disabled: bool,
) -> anyhow::Result<Arc<ActivePluginWorker>> {
    if !allow_disabled && !crate::plugin_registry::is_plugin_enabled(plugin_id) {
        bail!("插件 `{plugin_id}` 当前未安装或未开启");
    }

    let mut guard = worker_pool().lock().await;
    if let Some(existing) = guard.get(plugin_id).cloned() {
        let mut child_guard = existing.child.lock().await;
        let still_running = existing.alive.load(Ordering::SeqCst)
            && matches!(child_guard.try_wait(), Ok(None));
        if still_running {
            drop(child_guard);
            return Ok(existing);
        }
        let _ = child_guard.kill().await;
        drop(child_guard);
        guard.remove(plugin_id);
    }

    let fresh = spawn_plugin_worker(plugin_id).await?;
    guard.insert(plugin_id.to_string(), Arc::clone(&fresh));
    Ok(fresh)
}

async fn send_rpc_on_worker(
    worker: &ActivePluginWorker,
    method: &str,
    params: Value,
    timeout: Duration,
) -> anyhow::Result<Value> {
    let req_id = NEXT_RPC_ID.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = oneshot::channel::<Result<Value, String>>();
    {
        let mut map = worker
            .pending
            .lock()
            .map_err(|_| anyhow::anyhow!("插件请求锁异常"))?;
        map.insert(req_id, tx);
    }

    let req = JsonRpcRequest {
        jsonrpc: "2.0".to_string(),
        id: Value::from(req_id),
        method: method.to_string(),
        params,
    };
    let mut payload = serde_json::to_vec(&req)?;
    payload.push(b'\n');

    {
        let mut stdin = worker.stdin.lock().await;
        if let Err(err) = stdin.write_all(&payload).await {
            if let Ok(mut map) = worker.pending.lock() {
                map.remove(&req_id);
            }
            worker.alive.store(false, Ordering::SeqCst);
            bail!("向插件子进程发送指令失败: {err}");
        }
        let _ = stdin.flush().await;
    }

    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(Ok(val))) => Ok(val),
        Ok(Ok(Err(rpc_err))) => bail!("{rpc_err}"),
        Ok(Err(_)) => bail!("插件子进程连接中断"),
        Err(_) => {
            if let Ok(mut map) = worker.pending.lock() {
                map.remove(&req_id);
            }
            bail!("插件指令 `{method}` 响应超时 ({}s)", timeout.as_secs())
        }
    }
}

/// 向已开启插件发送一条 JSON-RPC 2.0 请求并反序列化结果（若子进程此前意外退出则自动重拉起重试一次）。
pub async fn call_plugin_rpc<T: DeserializeOwned>(
    plugin_id: &str,
    method: &str,
    params: Value,
    timeout: Duration,
) -> anyhow::Result<T> {
    call_plugin_rpc_internal(plugin_id, method, params, timeout, false).await
}

pub(crate) async fn call_plugin_rpc_allow_disabled<T: DeserializeOwned>(
    plugin_id: &str,
    method: &str,
    params: Value,
    timeout: Duration,
) -> anyhow::Result<T> {
    call_plugin_rpc_internal(plugin_id, method, params, timeout, true).await
}

fn is_idempotent_rpc_method(method: &str) -> bool {
    matches!(
        method,
        "plugin.ping"
            | "host.detect"
            | "host.runtime_summary"
            | "host.cache_roots"
            | "accounts.snapshot"
            | "accounts.export"
            | "mcp.snapshot"
            | "skills.snapshot"
            | "lamplighter.accounts"
            | "lamplighter.refresh_token"
            | "lamplighter.fetch_quota"
    )
}

async fn call_plugin_rpc_internal<T: DeserializeOwned>(
    plugin_id: &str,
    method: &str,
    params: Value,
    timeout: Duration,
    allow_disabled: bool,
) -> anyhow::Result<T> {
    let worker = get_or_spawn_worker(plugin_id, allow_disabled).await?;
    let first = send_rpc_on_worker(&worker, method, params.clone(), timeout).await;
    let val = match first {
        Ok(v) => v,
        Err(err) if !worker.alive.load(Ordering::SeqCst) => {
            // 子进程在本次调用瞬间崩溃退出：显式终止并从池中驱逐；仅对只读/幂等方法自动重拉起重试一次
            {
                let mut child_guard = worker.child.lock().await;
                let _ = child_guard.kill().await;
            }
            {
                let mut guard = worker_pool().lock().await;
                guard.remove(plugin_id);
            }
            if !is_idempotent_rpc_method(method) {
                return Err(err);
            }
            let respawned = get_or_spawn_worker(plugin_id, allow_disabled).await?;
            send_rpc_on_worker(&respawned, method, params, timeout)
                .await
                .map_err(|e| anyhow::anyhow!("{e} (auto-retry after {err})"))?
        }
        Err(err) => return Err(err),
    };
    serde_json::from_value::<T>(val)
        .with_context(|| format!("解析插件 `{plugin_id}` 方法 `{method}` 返回数据失败"))
}

/// 查询当前正在运行的插件子进程 PID（已退出则返回 `None`）。
pub async fn running_plugin_worker_pid(plugin_id: &str) -> Option<u32> {
    let mut guard = worker_pool().lock().await;
    let worker = guard.get(plugin_id)?.clone();
    let mut child = worker.child.lock().await;
    match child.try_wait() {
        Ok(None) if worker.alive.load(Ordering::SeqCst) => worker.pid,
        _ => {
            drop(child);
            guard.remove(plugin_id);
            None
        }
    }
}

/// 优雅关闭并终止单个插件子进程。
pub async fn stop_plugin_worker(plugin_id: &str) {
    let removed = {
        let mut guard = worker_pool().lock().await;
        guard.remove(plugin_id)
    };
    if let Some(worker) = removed {
        // 给予充足的优雅停机窗口（例如 Gemini 插件在 on_shutdown 中通过 SIGTERM / taskkill 回收托管 ProxyBridge 释放 Windows 文件锁）
        let _ = send_rpc_on_worker(
            &worker,
            "lifecycle.shutdown",
            json!({}),
            Duration::from_millis(5000),
        )
        .await;
        worker.alive.store(false, Ordering::SeqCst);
        let mut child = worker.child.lock().await;
        if matches!(child.try_wait(), Ok(None)) {
            let _ = tokio::time::timeout(Duration::from_millis(400), child.wait()).await;
        }
        if matches!(child.try_wait(), Ok(None)) {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }
}

/// 宿主退出时停止所有常驻插件子进程。
pub async fn stop_all_plugin_workers() {
    let ids: Vec<String> = {
        let guard = worker_pool().lock().await;
        guard.keys().cloned().collect()
    };
    for id in ids {
        stop_plugin_worker(&id).await;
    }
}

pub fn clear_plugin_sync_caches(plugin_id: &str) {
    if let Ok(mut c) = sync_caches().write() {
        c.detections.remove(plugin_id);
        c.summaries.remove(plugin_id);
        c.lamplighter_accounts.remove(plugin_id);
        c.cache_roots.remove(plugin_id);
        c.lamplighter_quotas.retain(|(pid, _), _| pid != plugin_id);
    }
}

pub fn cached_host_detection(plugin_id: &str) -> Option<HostClientDetection> {
    sync_caches().read().ok()?.detections.get(plugin_id).cloned()
}

pub fn cached_runtime_summary(plugin_id: &str) -> Option<PluginRuntimeSummary> {
    sync_caches().read().ok()?.summaries.get(plugin_id).cloned()
}

pub fn cached_plugin_cache_roots(plugin_id: &str) -> Vec<PluginCacheRootSpec> {
    sync_caches()
        .read()
        .ok()
        .and_then(|c| c.cache_roots.get(plugin_id).cloned())
        .unwrap_or_default()
}

pub fn cached_lamplighter_accounts_for_plugin(plugin_id: &str) -> Vec<PluginLamplighterAccount> {
    sync_caches()
        .read()
        .ok()
        .and_then(|c| c.lamplighter_accounts.get(plugin_id).cloned())
        .unwrap_or_default()
}

pub fn cached_lamplighter_quotas_for_account(
    plugin_id: &str,
    raw_account_id: &str,
) -> Option<Vec<StandardLamplighterQuotaGroup>> {
    sync_caches()
        .read()
        .ok()?
        .lamplighter_quotas
        .get(&(plugin_id.to_string(), raw_account_id.to_string()))
        .cloned()
}

pub fn store_cached_lamplighter_quotas(
    plugin_id: &str,
    raw_account_id: &str,
    groups: Vec<StandardLamplighterQuotaGroup>,
) {
    if let Ok(mut c) = sync_caches().write() {
        c.lamplighter_quotas
            .insert((plugin_id.to_string(), raw_account_id.to_string()), groups);
    }
}

/// 异步刷新单个已安装插件的本机探测、运行摘要、缓存目录与点灯人账号快照至内存缓存。
pub async fn sync_single_plugin_caches(plugin_id: &str) {
    if !crate::plugin_registry::is_plugin_installed(plugin_id) {
        clear_plugin_sync_caches(plugin_id);
        return;
    }
    let enabled = crate::plugin_registry::is_plugin_enabled(plugin_id);
    if !enabled {
        if let Ok(mut c) = sync_caches().write() {
            c.lamplighter_accounts.remove(plugin_id);
        }
        return;
    }

    if let Ok(det) =
        call_plugin_rpc::<HostClientDetection>(plugin_id, "host.detect", json!({}), Duration::from_secs(8))
            .await
        && let Ok(mut c) = sync_caches().write()
    {
        c.detections.insert(plugin_id.to_string(), det);
    }

    if let Ok(sum) = call_plugin_rpc::<PluginRuntimeSummary>(
        plugin_id,
        "host.runtime_summary",
        json!({}),
        Duration::from_secs(8),
    )
    .await
        && let Ok(mut c) = sync_caches().write()
    {
        c.summaries.insert(plugin_id.to_string(), sum);
    }

    if let Ok(roots) = call_plugin_rpc::<Vec<PluginCacheRootSpec>>(
        plugin_id,
        "host.cache_roots",
        json!({}),
        Duration::from_secs(5),
    )
    .await
        && let Ok(mut c) = sync_caches().write()
    {
        c.cache_roots.insert(plugin_id.to_string(), roots);
    }

    if let Ok(accs) = call_plugin_rpc::<Vec<PluginLamplighterAccount>>(
        plugin_id,
        "lamplighter.accounts",
        json!({}),
        Duration::from_secs(8),
    )
    .await
        && let Ok(mut c) = sync_caches().write()
    {
        c.lamplighter_accounts.insert(plugin_id.to_string(), accs);
    }
}

/// 异步刷新所有处于 `Enabled` 状态的插件的点灯人账号列表（在每轮点灯人轮询前自动执行），
/// 并返回本轮成功完成账号同步的客户端 ID 集合（用于避免子进程瞬时超时时误清理持久化告警基线）。
pub async fn sync_enabled_plugins_lamplighter_accounts() -> std::collections::HashSet<String> {
    let mut synced_clients = std::collections::HashSet::new();
    for manifest in crate::plugin_registry::enabled_plugin_manifests() {
        let cid = manifest
            .features
            .lamplighter
            .as_ref()
            .map(|l| crate::lamplighter::normalize_client_id(&l.client_id))
            .unwrap_or_else(|| crate::lamplighter::normalize_client_id(&manifest.id));
        if manifest.id == "codex" {
            synced_clients.insert(cid);
            continue;
        }
        if manifest.features.lamplighter.is_none() {
            continue;
        }
        if let Ok(accs) = call_plugin_rpc::<Vec<PluginLamplighterAccount>>(
            &manifest.id,
            "lamplighter.accounts",
            json!({}),
            Duration::from_secs(10),
        )
        .await
            && let Ok(mut c) = sync_caches().write()
        {
            c.lamplighter_accounts.insert(manifest.id.clone(), accs);
            synced_clients.insert(cid);
        }
    }
    synced_clients
}

/// 异步刷新所有已开启插件的宿主状态卡片摘要。
pub async fn sync_all_enabled_plugins_status() {
    for manifest in crate::plugin_registry::enabled_plugin_manifests() {
        sync_single_plugin_caches(&manifest.id).await;
    }
}

/// 委托插件子进程刷新指定账号的 OAuth Access Token。
pub async fn refresh_plugin_lamplighter_token(
    plugin_id: &str,
    raw_account_id: &str,
    force: bool,
    proxy_override: Option<&str>,
) -> anyhow::Result<Option<String>> {
    let val: Value = call_plugin_rpc(
        plugin_id,
        "lamplighter.refresh_token",
        json!({
            "rawAccountId": raw_account_id,
            "force": force,
            "proxyOverride": proxy_override,
        }),
        Duration::from_secs(25),
    )
    .await?;
    if let Some(s) = val.as_str().filter(|s| !s.trim().is_empty()) {
        return Ok(Some(s.to_string()));
    }
    if let Some(s) = val
        .get("accessToken")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return Ok(Some(s.to_string()));
    }
    Ok(None)
}

/// 委托插件子进程拉取指定账号的标准化点灯人额度组快照。
pub async fn fetch_plugin_lamplighter_quotas(
    plugin_id: &str,
    raw_account_id: &str,
    access_token: &str,
    proxy_override: Option<&str>,
) -> anyhow::Result<Vec<StandardLamplighterQuotaGroup>> {
    let groups: Vec<StandardLamplighterQuotaGroup> = call_plugin_rpc(
        plugin_id,
        "lamplighter.fetch_quota",
        json!({
            "rawAccountId": raw_account_id,
            "accessToken": access_token,
            "proxyOverride": proxy_override,
        }),
        Duration::from_secs(25),
    )
    .await?;
    store_cached_lamplighter_quotas(plugin_id, raw_account_id, groups.clone());
    Ok(groups)
}

/// 委托支持自动点火的插件子进程执行一次最小流式 5h 窗口点火。
pub async fn execute_plugin_lamplighter_ignition(
    plugin_id: &str,
    raw_account_id: &str,
    group_key: &str,
    group_label: &str,
    preferred_model: Option<&str>,
    proxy_override: Option<&str>,
) -> anyhow::Result<StandardLamplighterIgniteResult> {
    let res: StandardLamplighterIgniteResult = call_plugin_rpc(
        plugin_id,
        "lamplighter.ignite",
        json!({
            "rawAccountId": raw_account_id,
            "groupKey": group_key,
            "groupLabel": group_label,
            "preferredModel": preferred_model,
            "proxyOverride": proxy_override,
        }),
        Duration::from_secs(75),
    )
    .await?;
    if !res.refreshed_groups.is_empty() {
        store_cached_lamplighter_quotas(plugin_id, raw_account_id, res.refreshed_groups.clone());
    }
    Ok(res)
}
