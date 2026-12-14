//! 跨语言行分隔 JSON-RPC 2.0（`--stdio-rpc`）插件子进程服务端循环。
//!
//! 同时支持异步流（单测 `tokio::io::duplex`）与操作系统标准输入输出（`std::io::stdin` / `stdout`），
//! 请求按行解析后并发派发，避免长耗时请求（如 `accounts.oauth_wait`）阻塞状态探测或取消指令。

use std::io::{BufRead as _, Write as _};
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, mpsc};

use crate::{JsonRpcError, JsonRpcRequest, JsonRpcResponse, PLUGIN_API_VERSION};

#[derive(Debug, Clone, Default)]
pub struct PluginRuntimeContext {
    pub plugin_dir: PathBuf,
    pub data_dir: PathBuf,
    pub swivox_dir: PathBuf,
}

impl PluginRuntimeContext {
    pub fn from_args<I: IntoIterator<Item = String>>(args: I) -> Self {
        let vec: Vec<String> = args.into_iter().collect();
        let mut ctx = Self::default();
        let mut i = 0;
        while i < vec.len() {
            match vec[i].as_str() {
                "--plugin-dir" if i + 1 < vec.len() => {
                    ctx.plugin_dir = PathBuf::from(&vec[i + 1]);
                    i += 2;
                }
                "--data-dir" if i + 1 < vec.len() => {
                    ctx.data_dir = PathBuf::from(&vec[i + 1]);
                    i += 2;
                }
                "--swivox-dir" if i + 1 < vec.len() => {
                    ctx.swivox_dir = PathBuf::from(&vec[i + 1]);
                    i += 2;
                }
                _ => {
                    i += 1;
                }
            }
        }
        if !ctx.data_dir.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(&ctx.data_dir);
        }
        ctx
    }
}

#[async_trait]
pub trait StdioPluginHandler: Send + Sync + 'static {
    async fn handle(
        &self,
        method: &str,
        params: Value,
        ctx: &PluginRuntimeContext,
    ) -> anyhow::Result<Value>;

    async fn on_shutdown(&self, _ctx: &PluginRuntimeContext) {}
}

async fn dispatch_single_request<H: StdioPluginHandler>(
    handler: &H,
    ctx: &PluginRuntimeContext,
    req: JsonRpcRequest,
) -> (JsonRpcResponse, bool) {
    if req.method == "plugin.ping" {
        return (
            JsonRpcResponse::ok(
                req.id,
                json!({
                    "pong": true,
                    "apiVersion": PLUGIN_API_VERSION,
                }),
            ),
            false,
        );
    }
    if req.method == "lifecycle.shutdown" {
        handler.on_shutdown(ctx).await;
        return (JsonRpcResponse::ok(req.id, json!({ "shutdown": true })), true);
    }

    match handler.handle(&req.method, req.params, ctx).await {
        Ok(val) => (JsonRpcResponse::ok(req.id, val), false),
        Err(err) => (
            JsonRpcResponse::err(req.id, -32000, format!("{err:#}")),
            false,
        ),
    }
}

/// 基于任意 `AsyncRead` / `AsyncWrite` 运行并发 JSON-RPC 2.0 服务端循环。
pub async fn run_stdio_rpc_with_io<H, R, W>(
    handler: Arc<H>,
    ctx: PluginRuntimeContext,
    reader: R,
    writer: W,
) -> anyhow::Result<()>
where
    H: StdioPluginHandler,
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let out = Arc::new(Mutex::new(writer));
    let mut lines = BufReader::new(reader).lines();
    let mut in_flight = Vec::new();
    let mut shutdown_called = false;

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Result<JsonRpcRequest, _> = serde_json::from_str(trimmed);
        let req = match parsed {
            Ok(r) => r,
            Err(e) => {
                let resp = JsonRpcResponse {
                    jsonrpc: "2.0".to_string(),
                    id: Value::Null,
                    result: None,
                    error: Some(JsonRpcError {
                        code: -32700,
                        message: format!("Parse error: {e}"),
                    }),
                };
                let mut raw = serde_json::to_vec(&resp)?;
                raw.push(b'\n');
                let mut g = out.lock().await;
                g.write_all(&raw).await?;
                g.flush().await?;
                continue;
            }
        };

        let is_shutdown = req.method == "lifecycle.shutdown";
        let h_clone = Arc::clone(&handler);
        let ctx_clone = ctx.clone();
        let out_clone = Arc::clone(&out);
        let task = tokio::spawn(async move {
            let (resp, _) = dispatch_single_request(h_clone.as_ref(), &ctx_clone, req).await;
            if let Ok(mut raw) = serde_json::to_vec(&resp) {
                raw.push(b'\n');
                let mut g = out_clone.lock().await;
                let _ = g.write_all(&raw).await;
                let _ = g.flush().await;
            }
        });

        if is_shutdown {
            shutdown_called = true;
            let _ = task.await;
            break;
        }
        in_flight.retain(|t: &tokio::task::JoinHandle<()>| !t.is_finished());
        in_flight.push(task);
    }

    if shutdown_called {
        for t in in_flight {
            t.abort();
            let _ = t.await;
        }
    } else {
        for mut t in in_flight {
            if tokio::time::timeout(std::time::Duration::from_millis(500), &mut t)
                .await
                .is_err()
            {
                t.abort();
                let _ = t.await;
            }
        }
        handler.on_shutdown(&ctx).await;
    }
    Ok(())
}

/// 独立插件二进制入口辅助函数：从 `std::env::args()` 读取上下文并在进程标准 `stdin` / `stdout` 上启动 `--stdio-rpc` 服务。
pub async fn run_stdio_rpc_main<H: StdioPluginHandler>(handler: Arc<H>) -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let ctx = PluginRuntimeContext::from_args(args);
    let (line_tx, mut line_rx) = mpsc::unbounded_channel::<String>();

    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            match line {
                Ok(text) => {
                    if line_tx.send(text).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let stdout_mutex = Arc::new(std::sync::Mutex::new(std::io::stdout()));
    let mut in_flight = Vec::new();
    let mut shutdown_called = false;

    while let Some(line) = line_rx.recv().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: JsonRpcRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                let resp = JsonRpcResponse::err(Value::Null, -32700, format!("Parse error: {e}"));
                if let Ok(mut raw) = serde_json::to_vec(&resp) {
                    raw.push(b'\n');
                    if let Ok(mut out) = stdout_mutex.lock() {
                        let _ = out.write_all(&raw);
                        let _ = out.flush();
                    }
                }
                continue;
            }
        };

        let is_shutdown = req.method == "lifecycle.shutdown";
        let h_clone = Arc::clone(&handler);
        let ctx_clone = ctx.clone();
        let out_clone = Arc::clone(&stdout_mutex);

        let task = tokio::spawn(async move {
            let (resp, _) = dispatch_single_request(h_clone.as_ref(), &ctx_clone, req).await;
            if let Ok(mut raw) = serde_json::to_vec(&resp) {
                raw.push(b'\n');
                if let Ok(mut out) = out_clone.lock() {
                    let _ = out.write_all(&raw);
                    let _ = out.flush();
                }
            }
        });

        if is_shutdown {
            shutdown_called = true;
            let _ = task.await;
            break;
        }
        in_flight.retain(|t: &tokio::task::JoinHandle<()>| !t.is_finished());
        in_flight.push(task);
    }

    // 宿主异常退出或崩溃导致 stdin EOF 时，兜底执行 on_shutdown 清理插件托管的后台隧道子进程，并终止残留长轮询任务。
    if !shutdown_called {
        handler.on_shutdown(&ctx).await;
    }
    for t in in_flight {
        t.abort();
        let _ = t.await;
    }
    Ok(())
}
