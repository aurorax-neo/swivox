use std::sync::Arc;

use swivox_core::mcp_config::McpKeyValue;
use swivox_plugin_api::{PluginRuntimeContext, run_stdio_rpc_main};
use swivox_plugin_gemini::{GeminiStdioRpcHandler, bind_gemini_runtime_context};

fn parse_bridge_cli_url(args: &[String]) -> Option<String> {
    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        if arg == "--url" {
            if let Some(val) = iter.next() {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        } else if let Some(val) = arg.strip_prefix("--url=") {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn parse_bridge_headers_from_env() -> Vec<McpKeyValue> {
    let Ok(raw) = std::env::var("SWIVOX_MCP_BRIDGE_HEADERS_JSON") else {
        return Vec::new();
    };
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Vec::new();
    };
    map.into_iter()
        .filter_map(|(k, v)| {
            let key = k.trim().to_string();
            let val = v.as_str()?.trim().to_string();
            (!key.is_empty()).then_some(McpKeyValue { key, value: val })
        })
        .collect()
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--mcp-http-stdio-bridge") {
        let target_url = parse_bridge_cli_url(&args).ok_or_else(|| {
            anyhow::anyhow!("--mcp-http-stdio-bridge requires --url <http(s)://...>")
        })?;
        let headers = parse_bridge_headers_from_env();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        return rt.block_on(swivox_plugin_gemini::mcp::run_mcp_http_stdio_bridge(
            &target_url,
            &headers,
        ));
    }

    let ctx = PluginRuntimeContext::from_args(args);
    if !ctx.swivox_dir.as_os_str().is_empty() && std::env::var_os("SWIVOX_STATE_DIR").is_none() {
        // SAFETY: called at process startup before spawning any worker threads.
        unsafe {
            std::env::set_var("SWIVOX_STATE_DIR", &ctx.swivox_dir);
        }
    }
    bind_gemini_runtime_context(&ctx);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(run_stdio_rpc_main(Arc::new(GeminiStdioRpcHandler)))
}
