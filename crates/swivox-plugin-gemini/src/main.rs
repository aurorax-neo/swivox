use std::sync::Arc;

use swivox_plugin_api::{PluginRuntimeContext, run_stdio_rpc_main};
use swivox_plugin_gemini::{GeminiStdioRpcHandler, bind_gemini_runtime_context};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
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
