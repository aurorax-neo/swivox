//! Antigravity 启动期一次性旧版 CDP 注入 DOM 清理（界面汉化与上下文监控圆环均已移除）。

use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use url::Url;

const LEGACY_CDP_CLEANUP_SCRIPT: &str = r#"(() => {
  if (window !== window.top) return;
  window.__easyagI18n?.dispose?.();
  window.__easyagContext?.dispose?.();
})();"#;

#[derive(Debug, Deserialize)]
struct CdpPageTarget {
    #[serde(default, rename = "type")]
    target_type: String,
    #[serde(default)]
    url: String,
    #[serde(default, rename = "webSocketDebuggerUrl")]
    ws_url: String,
}

static CLEANUP_DISPATCHED: OnceLock<Mutex<bool>> = OnceLock::new();

fn is_safe_loopback_ws(ws: &str) -> bool {
    let Ok(u) = Url::parse(ws) else { return false };
    u.scheme() == "ws"
        && matches!(
            u.host_str(),
            Some("127.0.0.1") | Some("localhost") | Some("[::1]")
        )
}

/// 只向 Electron 内部协议或本地回环加载的应用页执行清理：调试端口若被其他浏览器占用，
/// 外部网页（http/https）、data/blob 闪屏页、chrome:// 与 devtools:// 页面一律跳过。
fn is_antigravity_renderer_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    if lower.is_empty()
        || lower.starts_with("chrome")
        || lower.starts_with("devtools://")
        || lower.starts_with("about:")
        || lower.starts_with("data:")
        || lower.starts_with("blob:")
    {
        return false;
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Url::parse(&lower)
            .ok()
            .and_then(|parsed| parsed.host_str().map(str::to_string))
            .is_some_and(|host| matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]"));
    }
    true
}

async fn is_non_codex_cdp_endpoint(client: &reqwest::Client, port: u16) -> bool {
    let ver_url = format!("http://127.0.0.1:{port}/json/version");
    let Ok(resp) = client.get(&ver_url).send().await else {
        return true;
    };
    let Ok(val) = resp.json::<Value>().await else {
        return true;
    };
    let ua = val
        .get("User-Agent")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    !ua.contains("codex") && !ua.contains("chatgpt")
}

/// 探测运行中 Antigravity 的 CDP 页面并执行一次旧版增强 DOM 卸载清理。
pub async fn cleanup_legacy_cdp_enhancements_once(cdp_port: u16) {
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(1200))
        .build()
    else {
        return;
    };

    let mut candidate_ports = super::process::discover_active_cdp_ports(cdp_port);
    if candidate_ports.is_empty() && cdp_port > 0 {
        candidate_ports.push(cdp_port);
    }

    for port in candidate_ports {
        if !is_non_codex_cdp_endpoint(&client, port).await {
            continue;
        }
        let list_url = format!("http://127.0.0.1:{port}/json/list");
        let Ok(resp) = client.get(&list_url).send().await else {
            continue;
        };
        let Ok(targets) = resp.json::<Vec<CdpPageTarget>>().await else {
            continue;
        };

        for target in targets {
            if target.target_type != "page"
                || !is_safe_loopback_ws(&target.ws_url)
                || !is_antigravity_renderer_url(&target.url)
            {
                continue;
            }
            let _ = eval_cleanup_on_cdp_page(&target.ws_url).await;
        }
    }
}

async fn eval_cleanup_on_cdp_page(ws_url: &str) -> anyhow::Result<()> {
    let (mut ws, _) = tokio::time::timeout(
        Duration::from_millis(1500),
        tokio_tungstenite::connect_async(ws_url),
    )
    .await??;

    let commands = [
        json!({ "id": 1, "method": "Runtime.enable", "params": {} }),
        json!({
            "id": 2,
            "method": "Runtime.evaluate",
            "params": { "expression": LEGACY_CDP_CLEANUP_SCRIPT, "returnByValue": true }
        }),
    ];

    for cmd in &commands {
        ws.send(Message::Text(cmd.to_string().into())).await?;
    }

    let deadline = tokio::time::Instant::now() + Duration::from_millis(1200);
    while tokio::time::Instant::now() < deadline {
        let Ok(Some(Ok(Message::Text(txt)))) =
            tokio::time::timeout_at(deadline, ws.next()).await
        else {
            break;
        };
        if let Ok(msg) = serde_json::from_str::<Value>(&txt)
            && msg.get("id").and_then(Value::as_i64) == Some(2)
        {
            break;
        }
    }

    let _ = ws.close(None).await;
    Ok(())
}

/// 启动期一次性清理任务：上下文监控圆环与界面汉化均已移除，仅在发现运行中 Antigravity CDP 端口时执行一次清理以卸载历史注入 DOM，随后立即退出。
pub fn ensure_background_enhance_supervisor(handle: tokio::runtime::Handle) {
    let slot = CLEANUP_DISPATCHED.get_or_init(|| Mutex::new(false));
    if let Ok(mut guard) = slot.lock() {
        if *guard {
            return;
        }
        *guard = true;
    }

    handle.spawn(async move {
        tokio::time::sleep(Duration::from_millis(800)).await;
        let state = super::load_antigravity_state();
        let port = if state.cdp_port == 0 {
            super::process::DEFAULT_ANTIGRAVITY_CDP_PORT
        } else {
            state.cdp_port
        };
        if !super::process::discover_active_cdp_ports(port).is_empty() {
            cleanup_legacy_cdp_enhancements_once(port).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renderer_url_filter_skips_splash_and_external_pages() {
        assert!(!is_antigravity_renderer_url("data:text/html,<h1>splash</h1>"));
        assert!(!is_antigravity_renderer_url("blob:https://127.0.0.1:50602/abc"));
        assert!(!is_antigravity_renderer_url("about:srcdoc"));
        assert!(!is_antigravity_renderer_url("https://example.com/c/123"));
        assert!(is_antigravity_renderer_url(
            "https://127.0.0.1:50602/c/0f76994e-012a-4a47-9334-91eeecdb0da2"
        ));
        assert!(is_antigravity_renderer_url(
            "vscode-file://vscode-app/Applications/Antigravity%20IDE.app/workbench.html"
        ));
    }

    #[test]
    fn loopback_ws_filter_rejects_remote_hosts() {
        assert!(is_safe_loopback_ws("ws://127.0.0.1:9333/devtools/page/1"));
        assert!(is_safe_loopback_ws("ws://localhost:9333/devtools/page/1"));
        assert!(!is_safe_loopback_ws("ws://example.com:9333/devtools/page/1"));
        assert!(!is_safe_loopback_ws("wss://127.0.0.1:9333/devtools/page/1"));
    }
}
