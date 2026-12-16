//! 通用标准服务商插件（`uiMode == "standard"`，涵盖 `antigravity`、`gemini` 及所有第三方插件）跨进程 `--stdio-rpc` 后端命令层。
//!
//! 宿主本体零内置插件依赖，全部操作通过 `swivox_core::plugin_runner::call_plugin_rpc` 与独立插件子进程通信。

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde::Serialize;
use serde_json::json;
use swivox_core::plugin_registry::installed_plugin_manifest;
use swivox_core::plugin_runner::{call_plugin_rpc, sync_single_plugin_caches};
use swivox_plugin_api::{
    HostClientDetection, StandardAccountsSnapshot, StandardActionResult, StandardExportResult,
    StandardLaunchOutcome, StandardMcpServerEntry, StandardMcpSnapshot, StandardOAuthStartSession,
    StandardSkillRepoEntry, StandardSkillsSnapshot,
};

use crate::commands::CommandResult;
use crate::i18n::{Language, get_language};

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardPluginWorkspaceSnapshot {
    pub plugin_id: String,
    pub accounts: StandardAccountsSnapshot,
    pub detect: HostClientDetection,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardPluginSnapshotPayload {
    pub snapshot: StandardPluginWorkspaceSnapshot,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardOAuthStartPayload {
    pub session: Option<StandardOAuthStartSession>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardExportPayload {
    pub json: String,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardLaunchPayload {
    pub outcome: Option<StandardLaunchOutcome>,
    pub snapshot: StandardPluginWorkspaceSnapshot,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardMcpPayload {
    pub mcp: Option<StandardMcpSnapshot>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardSkillsPayload {
    pub skills: StandardSkillsSnapshot,
}

fn ok<T: Serialize>(message: impl Into<String>, payload: T) -> CommandResult<T> {
    CommandResult {
        status: "ok".to_string(),
        message: message.into(),
        payload,
    }
}

fn failed<T: Serialize>(message: impl Into<String>, payload: T) -> CommandResult<T> {
    CommandResult {
        status: "failed".to_string(),
        message: message.into(),
        payload,
    }
}

fn pick_lang_msg(zh: &str, en: &str) -> String {
    if get_language() == Language::En && !en.trim().is_empty() {
        en.to_string()
    } else {
        zh.to_string()
    }
}

pub async fn fetch_standard_plugin_workspace(
    plugin_id: &str,
) -> anyhow::Result<StandardPluginWorkspaceSnapshot> {
    let manifest = installed_plugin_manifest(plugin_id).ok_or_else(|| {
        anyhow::anyhow!(
            "{}",
            pick_lang_msg(
                &format!("插件 `{plugin_id}` 尚未安装"),
                &format!("Plugin `{plugin_id}` is not installed"),
            )
        )
    })?;
    let detect: HostClientDetection = call_plugin_rpc(
        plugin_id,
        "host.detect",
        json!({}),
        Duration::from_secs(10),
    )
    .await?;
    let accounts: StandardAccountsSnapshot = if manifest.features.accounts.is_some()
        || !manifest.features.launch_targets.is_empty()
        || !manifest.features.proxy_slots.is_empty()
    {
        call_plugin_rpc(
            plugin_id,
            "accounts.snapshot",
            json!({}),
            Duration::from_secs(12),
        )
        .await
        .unwrap_or_default()
    } else {
        StandardAccountsSnapshot::default()
    };
    sync_single_plugin_caches(plugin_id).await;
    Ok(StandardPluginWorkspaceSnapshot {
        plugin_id: plugin_id.to_string(),
        accounts,
        detect,
    })
}

async fn fallback_workspace(plugin_id: &str) -> StandardPluginWorkspaceSnapshot {
    fetch_standard_plugin_workspace(plugin_id)
        .await
        .unwrap_or_else(|_| StandardPluginWorkspaceSnapshot {
            plugin_id: plugin_id.to_string(),
            ..Default::default()
        })
}

async fn apply_action_result(
    plugin_id: &str,
    res: anyhow::Result<StandardActionResult>,
) -> CommandResult<StandardPluginSnapshotPayload> {
    match res {
        Ok(act) => {
            sync_single_plugin_caches(plugin_id).await;
            let detect = match act.detect {
                Some(d) => d,
                None => call_plugin_rpc(
                    plugin_id,
                    "host.detect",
                    json!({}),
                    Duration::from_secs(8),
                )
                .await
                .unwrap_or_default(),
            };
            let accounts = match act.accounts_snapshot {
                Some(a) => a,
                None => call_plugin_rpc(
                    plugin_id,
                    "accounts.snapshot",
                    json!({}),
                    Duration::from_secs(10),
                )
                .await
                .unwrap_or_default(),
            };
            ok(
                pick_lang_msg(&act.message_zh, &act.message_en),
                StandardPluginSnapshotPayload {
                    snapshot: StandardPluginWorkspaceSnapshot {
                        plugin_id: plugin_id.to_string(),
                        accounts,
                        detect,
                    },
                },
            )
        }
        Err(err) => failed(
            format!("{err:#}"),
            StandardPluginSnapshotPayload {
                snapshot: fallback_workspace(plugin_id).await,
            },
        ),
    }
}

pub async fn load_standard_plugin_snapshot(
    plugin_id: String,
) -> CommandResult<StandardPluginSnapshotPayload> {
    match fetch_standard_plugin_workspace(&plugin_id).await {
        Ok(snapshot) => ok(
            pick_lang_msg("已加载插件工作区状态。", "Loaded plugin workspace status."),
            StandardPluginSnapshotPayload { snapshot },
        ),
        Err(err) => failed(
            format!("{err:#}"),
            StandardPluginSnapshotPayload {
                snapshot: StandardPluginWorkspaceSnapshot {
                    plugin_id,
                    ..Default::default()
                },
            },
        ),
    }
}

pub async fn launch_standard_plugin_target(
    plugin_id: String,
    target: String,
    restart_if_running: bool,
    clean_conflict: bool,
) -> CommandResult<StandardLaunchPayload> {
    let rpc_res: anyhow::Result<StandardLaunchOutcome> = call_plugin_rpc(
        &plugin_id,
        "host.launch",
        json!({
            "target": target,
            "restartIfRunning": restart_if_running,
            "cleanConflict": clean_conflict,
        }),
        Duration::from_secs(90),
    )
    .await;

    let snapshot = fallback_workspace(&plugin_id).await;
    match rpc_res {
        Ok(outcome) => {
            let msg = pick_lang_msg(&outcome.message_zh, &outcome.message_en);
            ok(
                msg,
                StandardLaunchPayload {
                    outcome: Some(outcome),
                    snapshot,
                },
            )
        }
        Err(err) => failed(
            format!("{err:#}"),
            StandardLaunchPayload {
                outcome: None,
                snapshot,
            },
        ),
    }
}

pub async fn stop_standard_plugin_target(
    plugin_id: String,
    target: String,
) -> CommandResult<StandardPluginSnapshotPayload> {
    let res = call_plugin_rpc(
        &plugin_id,
        "host.stop",
        json!({ "target": target }),
        Duration::from_secs(25),
    )
    .await;
    apply_action_result(&plugin_id, res).await
}

pub async fn start_standard_plugin_oauth(
    plugin_id: String,
    client_key: Option<String>,
    reauth_account_id: Option<String>,
) -> CommandResult<StandardOAuthStartPayload> {
    let res: anyhow::Result<StandardOAuthStartSession> = call_plugin_rpc(
        &plugin_id,
        "accounts.oauth_start",
        json!({
            "clientKey": client_key,
            "reauthAccountId": reauth_account_id,
        }),
        Duration::from_secs(15),
    )
    .await;
    match res {
        Ok(session) => ok(
            pick_lang_msg(
                "已生成 OAuth 授权地址，请在浏览器中完成登录。",
                "Generated OAuth sign-in URL. Complete authorization in your browser.",
            ),
            StandardOAuthStartPayload {
                session: Some(session),
            },
        ),
        Err(err) => failed(
            format!("{err:#}"),
            StandardOAuthStartPayload { session: None },
        ),
    }
}

pub async fn complete_standard_plugin_oauth(
    plugin_id: String,
    login_id: String,
    target_account_id: Option<String>,
) -> CommandResult<StandardPluginSnapshotPayload> {
    let res = call_plugin_rpc(
        &plugin_id,
        "accounts.oauth_wait",
        json!({
            "loginId": login_id,
            "targetAccountId": target_account_id,
        }),
        Duration::from_secs(310),
    )
    .await;
    apply_action_result(&plugin_id, res).await
}

pub async fn submit_standard_plugin_manual_callback(
    plugin_id: String,
    raw_input: String,
    target_account_id: Option<String>,
) -> CommandResult<StandardPluginSnapshotPayload> {
    let res = call_plugin_rpc(
        &plugin_id,
        "accounts.oauth_manual",
        json!({
            "rawInput": raw_input,
            "targetAccountId": target_account_id,
        }),
        Duration::from_secs(30),
    )
    .await;
    apply_action_result(&plugin_id, res).await
}

pub async fn cancel_standard_plugin_oauth(plugin_id: String) {
    let _: anyhow::Result<serde_json::Value> = call_plugin_rpc(
        &plugin_id,
        "accounts.oauth_cancel",
        json!({}),
        Duration::from_secs(5),
    )
    .await;
}

pub async fn import_standard_plugin_local_accounts(
    plugin_id: String,
) -> CommandResult<StandardPluginSnapshotPayload> {
    let res = call_plugin_rpc(
        &plugin_id,
        "accounts.import_local",
        json!({}),
        Duration::from_secs(30),
    )
    .await;
    apply_action_result(&plugin_id, res).await
}

pub async fn import_standard_plugin_tokens_text(
    plugin_id: String,
    raw_text: String,
) -> CommandResult<StandardPluginSnapshotPayload> {
    let res = call_plugin_rpc(
        &plugin_id,
        "accounts.import_tokens",
        json!({ "rawText": raw_text }),
        Duration::from_secs(45),
    )
    .await;
    apply_action_result(&plugin_id, res).await
}

pub async fn export_standard_plugin_accounts(
    plugin_id: String,
    account_ids: Option<Vec<String>>,
    target_path: Option<&Path>,
) -> CommandResult<StandardExportPayload> {
    let fp = target_path.map(|p| p.display().to_string());
    let res: anyhow::Result<StandardExportResult> = call_plugin_rpc(
        &plugin_id,
        "accounts.export",
        json!({
            "accountIds": account_ids,
            "filePath": fp,
        }),
        Duration::from_secs(15),
    )
    .await;
    match res {
        Ok(out) => {
            let msg = match target_path {
                Some(p) => pick_lang_msg(
                    &format!("已导出 {} 个账号至 {}。", out.count, p.display()),
                    &format!("Exported {} account(s) to {}.", out.count, p.display()),
                ),
                None => pick_lang_msg(
                    &format!("已导出 {} 个账号 JSON。", out.count),
                    &format!("Exported {} account(s) JSON.", out.count),
                ),
            };
            ok(
                msg,
                StandardExportPayload {
                    json: out.json,
                    count: out.count,
                },
            )
        }
        Err(err) => failed(
            format!("{err:#}"),
            StandardExportPayload {
                json: String::new(),
                count: 0,
            },
        ),
    }
}

pub async fn switch_standard_plugin_account(
    plugin_id: String,
    account_id: String,
    mode: String,
) -> CommandResult<StandardPluginSnapshotPayload> {
    let res = call_plugin_rpc(
        &plugin_id,
        "accounts.switch",
        json!({
            "accountId": account_id,
            "mode": mode,
        }),
        Duration::from_secs(90),
    )
    .await;
    apply_action_result(&plugin_id, res).await
}

pub async fn refresh_standard_plugin_account_quota(
    plugin_id: String,
    account_id: String,
) -> CommandResult<StandardPluginSnapshotPayload> {
    let res = call_plugin_rpc(
        &plugin_id,
        "accounts.refresh_quota",
        json!({ "accountId": account_id }),
        Duration::from_secs(30),
    )
    .await;
    apply_action_result(&plugin_id, res).await
}

pub async fn refresh_all_standard_plugin_quotas(
    plugin_id: String,
) -> CommandResult<StandardPluginSnapshotPayload> {
    let res = call_plugin_rpc(
        &plugin_id,
        "accounts.refresh_all_quotas",
        json!({}),
        Duration::from_secs(60),
    )
    .await;
    apply_action_result(&plugin_id, res).await
}

pub async fn update_standard_plugin_account(
    plugin_id: String,
    account_id: String,
    label: String,
    proxy_mode: String,
    egress_proxy_url: String,
    disabled: bool,
) -> CommandResult<StandardPluginSnapshotPayload> {
    let res = call_plugin_rpc(
        &plugin_id,
        "accounts.update",
        json!({
            "accountId": account_id,
            "label": label,
            "proxyMode": proxy_mode,
            "egressProxyUrl": egress_proxy_url,
            "disabled": disabled,
        }),
        Duration::from_secs(15),
    )
    .await;
    apply_action_result(&plugin_id, res).await
}

pub async fn delete_standard_plugin_account(
    plugin_id: String,
    account_id: String,
) -> CommandResult<StandardPluginSnapshotPayload> {
    let res = call_plugin_rpc(
        &plugin_id,
        "accounts.delete",
        json!({ "accountId": account_id }),
        Duration::from_secs(15),
    )
    .await;
    apply_action_result(&plugin_id, res).await
}

pub async fn save_standard_plugin_enhance_settings(
    plugin_id: String,
    launch_proxy_mode: String,
    launch_proxy_url: String,
    custom_paths_by_target: BTreeMap<String, String>,
) -> CommandResult<StandardPluginSnapshotPayload> {
    let res = call_plugin_rpc(
        &plugin_id,
        "enhance.save_settings",
        json!({
            "launchProxyMode": launch_proxy_mode,
            "launchProxyUrl": launch_proxy_url,
            "customPathsByTarget": custom_paths_by_target,
        }),
        Duration::from_secs(15),
    )
    .await;
    apply_action_result(&plugin_id, res).await
}

pub async fn invoke_standard_plugin_custom_action(
    plugin_id: String,
    action_id: String,
    account_id: Option<String>,
) -> CommandResult<StandardPluginSnapshotPayload> {
    let res = call_plugin_rpc(
        &plugin_id,
        "custom.invoke",
        json!({
            "actionId": action_id,
            "accountId": account_id,
        }),
        Duration::from_secs(120),
    )
    .await;
    apply_action_result(&plugin_id, res).await
}

// ==================== 标准插件 MCP 命令 ====================

fn pick_mcp_sync_note(snap: &StandardMcpSnapshot, fallback_zh: String, fallback_en: String) -> String {
    match (
        snap.last_sync_note_zh.as_deref().filter(|s| !s.trim().is_empty()),
        snap.last_sync_note_en.as_deref().filter(|s| !s.trim().is_empty()),
    ) {
        (Some(zh), en_opt) => pick_lang_msg(zh, en_opt.unwrap_or(zh)),
        (None, Some(en)) => en.to_string(),
        (None, None) => pick_lang_msg(&fallback_zh, &fallback_en),
    }
}

pub async fn load_standard_plugin_mcp(plugin_id: String) -> CommandResult<StandardMcpPayload> {
    match call_plugin_rpc::<StandardMcpSnapshot>(
        &plugin_id,
        "mcp.snapshot",
        json!({}),
        Duration::from_secs(25),
    )
    .await
    {
        Ok(snap) => {
            let msg = pick_mcp_sync_note(
                &snap,
                "已加载 MCP 配置。".to_string(),
                "Loaded MCP configuration.".to_string(),
            );
            ok(msg, StandardMcpPayload { mcp: Some(snap) })
        }
        Err(err) => failed(format!("{err:#}"), StandardMcpPayload { mcp: None }),
    }
}

pub async fn upsert_standard_plugin_mcp(
    plugin_id: String,
    entry: StandardMcpServerEntry,
) -> CommandResult<StandardMcpPayload> {
    let id = entry.id.clone();
    match call_plugin_rpc::<StandardMcpSnapshot>(
        &plugin_id,
        "mcp.upsert",
        json!({ "server": entry }),
        Duration::from_secs(25),
    )
    .await
    {
        Ok(snap) => {
            let msg = pick_mcp_sync_note(
                &snap,
                format!("已保存 MCP Server：{id}"),
                format!("Saved MCP Server: {id}"),
            );
            ok(msg, StandardMcpPayload { mcp: Some(snap) })
        }
        Err(err) => failed(format!("{err:#}"), StandardMcpPayload { mcp: None }),
    }
}

pub async fn toggle_standard_plugin_mcp(
    plugin_id: String,
    server_id: String,
    enabled: bool,
) -> CommandResult<StandardMcpPayload> {
    match call_plugin_rpc::<StandardMcpSnapshot>(
        &plugin_id,
        "mcp.toggle",
        json!({ "id": server_id, "enabled": enabled }),
        Duration::from_secs(25),
    )
    .await
    {
        Ok(snap) => {
            let msg = pick_mcp_sync_note(
                &snap,
                if enabled {
                    format!("已启用 MCP Server：{server_id}")
                } else {
                    format!("已停用 MCP Server：{server_id}")
                },
                if enabled {
                    format!("Enabled MCP Server: {server_id}")
                } else {
                    format!("Disabled MCP Server: {server_id}")
                },
            );
            ok(msg, StandardMcpPayload { mcp: Some(snap) })
        }
        Err(err) => failed(format!("{err:#}"), StandardMcpPayload { mcp: None }),
    }
}

pub async fn delete_standard_plugin_mcp(
    plugin_id: String,
    server_id: String,
) -> CommandResult<StandardMcpPayload> {
    match call_plugin_rpc::<StandardMcpSnapshot>(
        &plugin_id,
        "mcp.delete",
        json!({ "id": server_id }),
        Duration::from_secs(15),
    )
    .await
    {
        Ok(snap) => ok(
            pick_lang_msg(
                &format!("已删除 MCP Server：{server_id}"),
                &format!("Deleted MCP Server: {server_id}"),
            ),
            StandardMcpPayload { mcp: Some(snap) },
        ),
        Err(err) => failed(format!("{err:#}"), StandardMcpPayload { mcp: None }),
    }
}

pub async fn install_standard_plugin_mcp_preset(
    plugin_id: String,
    preset_id: String,
) -> CommandResult<StandardMcpPayload> {
    match call_plugin_rpc::<StandardMcpSnapshot>(
        &plugin_id,
        "mcp.install_preset",
        json!({ "presetId": preset_id }),
        Duration::from_secs(25),
    )
    .await
    {
        Ok(snap) => {
            let msg = pick_mcp_sync_note(
                &snap,
                format!("已一键挂载内置 MCP Server：{preset_id}"),
                format!("Mounted bundled MCP Server: {preset_id}"),
            );
            ok(msg, StandardMcpPayload { mcp: Some(snap) })
        }
        Err(err) => failed(format!("{err:#}"), StandardMcpPayload { mcp: None }),
    }
}

pub async fn import_standard_plugin_mcp_json(
    plugin_id: String,
    raw_json: String,
) -> CommandResult<StandardMcpPayload> {
    match call_plugin_rpc::<StandardMcpSnapshot>(
        &plugin_id,
        "mcp.import_json",
        json!({ "rawJson": raw_json }),
        Duration::from_secs(35),
    )
    .await
    {
        Ok(snap) => {
            let msg = pick_mcp_sync_note(
                &snap,
                "已批量导入 MCP Server JSON 配置。".to_string(),
                "Imported MCP Server JSON configuration.".to_string(),
            );
            ok(msg, StandardMcpPayload { mcp: Some(snap) })
        }
        Err(err) => failed(format!("{err:#}"), StandardMcpPayload { mcp: None }),
    }
}

pub async fn sync_standard_plugin_mcp_tools(
    plugin_id: String,
    server_id: Option<String>,
    restart_client: bool,
) -> CommandResult<StandardMcpPayload> {
    let timeout = if restart_client {
        Duration::from_secs(90)
    } else {
        Duration::from_secs(35)
    };
    match call_plugin_rpc::<StandardMcpSnapshot>(
        &plugin_id,
        "mcp.sync_tools",
        json!({
            "id": server_id,
            "restartClient": restart_client,
        }),
        timeout,
    )
    .await
    {
        Ok(snap) => {
            if restart_client {
                sync_single_plugin_caches(&plugin_id).await;
            }
            let msg = pick_mcp_sync_note(
                &snap,
                "已同步 MCP 工具清单。".to_string(),
                "Synced MCP tool metadata.".to_string(),
            );
            ok(msg, StandardMcpPayload { mcp: Some(snap) })
        }
        Err(err) => failed(format!("{err:#}"), StandardMcpPayload { mcp: None }),
    }
}

// ==================== 标准插件 Skills 命令 ====================

pub async fn load_standard_plugin_skills(
    plugin_id: String,
    force_remote: bool,
) -> CommandResult<StandardSkillsPayload> {
    match call_plugin_rpc::<StandardSkillsSnapshot>(
        &plugin_id,
        "skills.snapshot",
        json!({ "forceRemote": force_remote }),
        Duration::from_secs(30),
    )
    .await
    {
        Ok(skills) => ok(
            pick_lang_msg("已加载 Skills 清单。", "Loaded Skills list."),
            StandardSkillsPayload { skills },
        ),
        Err(err) => failed(
            format!("{err:#}"),
            StandardSkillsPayload {
                skills: StandardSkillsSnapshot::default(),
            },
        ),
    }
}

pub async fn install_standard_plugin_skill(
    plugin_id: String,
    id: String,
    repo_key: String,
    repo_path: String,
) -> CommandResult<StandardSkillsPayload> {
    match call_plugin_rpc::<StandardSkillsSnapshot>(
        &plugin_id,
        "skills.install",
        json!({
            "id": id,
            "repoKey": repo_key,
            "repoPath": repo_path,
        }),
        Duration::from_secs(60),
    )
    .await
    {
        Ok(skills) => ok(
            pick_lang_msg(
                &format!("已安装并启用 Skill：{id}"),
                &format!("Installed and enabled Skill: {id}"),
            ),
            StandardSkillsPayload { skills },
        ),
        Err(err) => failed(
            format!("{err:#}"),
            StandardSkillsPayload {
                skills: StandardSkillsSnapshot::default(),
            },
        ),
    }
}

pub async fn toggle_standard_plugin_skill(
    plugin_id: String,
    id: String,
    enabled: bool,
) -> CommandResult<StandardSkillsPayload> {
    match call_plugin_rpc::<StandardSkillsSnapshot>(
        &plugin_id,
        "skills.toggle",
        json!({ "id": id, "enabled": enabled }),
        Duration::from_secs(15),
    )
    .await
    {
        Ok(skills) => ok(
            if enabled {
                pick_lang_msg(
                    &format!("已启用 Skill：{id}"),
                    &format!("Enabled Skill: {id}"),
                )
            } else {
                pick_lang_msg(
                    &format!("已停用 Skill：{id}"),
                    &format!("Disabled Skill: {id}"),
                )
            },
            StandardSkillsPayload { skills },
        ),
        Err(err) => failed(
            format!("{err:#}"),
            StandardSkillsPayload {
                skills: StandardSkillsSnapshot::default(),
            },
        ),
    }
}

pub async fn uninstall_standard_plugin_skill(
    plugin_id: String,
    id: String,
) -> CommandResult<StandardSkillsPayload> {
    match call_plugin_rpc::<StandardSkillsSnapshot>(
        &plugin_id,
        "skills.uninstall",
        json!({ "id": id }),
        Duration::from_secs(15),
    )
    .await
    {
        Ok(skills) => ok(
            pick_lang_msg(
                &format!("已卸载 Skill 并归档至备份目录：{id}"),
                &format!("Uninstalled Skill and archived to backup: {id}"),
            ),
            StandardSkillsPayload { skills },
        ),
        Err(err) => failed(
            format!("{err:#}"),
            StandardSkillsPayload {
                skills: StandardSkillsSnapshot::default(),
            },
        ),
    }
}

pub async fn restore_standard_plugin_skill_backup(
    plugin_id: String,
    backup_id: String,
) -> CommandResult<StandardSkillsPayload> {
    match call_plugin_rpc::<StandardSkillsSnapshot>(
        &plugin_id,
        "skills.restore_backup",
        json!({ "backupId": backup_id }),
        Duration::from_secs(15),
    )
    .await
    {
        Ok(skills) => ok(
            pick_lang_msg("已从备份恢复 Skill。", "Restored Skill from backup."),
            StandardSkillsPayload { skills },
        ),
        Err(err) => failed(
            format!("{err:#}"),
            StandardSkillsPayload {
                skills: StandardSkillsSnapshot::default(),
            },
        ),
    }
}

pub async fn delete_standard_plugin_skill_backup(
    plugin_id: String,
    backup_id: String,
) -> CommandResult<StandardSkillsPayload> {
    match call_plugin_rpc::<StandardSkillsSnapshot>(
        &plugin_id,
        "skills.delete_backup",
        json!({ "backupId": backup_id }),
        Duration::from_secs(15),
    )
    .await
    {
        Ok(skills) => ok(
            pick_lang_msg("已删除 Skill 备份。", "Deleted Skill backup."),
            StandardSkillsPayload { skills },
        ),
        Err(err) => failed(
            format!("{err:#}"),
            StandardSkillsPayload {
                skills: StandardSkillsSnapshot::default(),
            },
        ),
    }
}

pub async fn upsert_standard_plugin_skill_repo(
    plugin_id: String,
    repo: StandardSkillRepoEntry,
) -> CommandResult<StandardSkillsPayload> {
    match call_plugin_rpc::<StandardSkillsSnapshot>(
        &plugin_id,
        "skills.upsert_repo",
        json!({ "repo": repo }),
        Duration::from_secs(15),
    )
    .await
    {
        Ok(skills) => ok(
            pick_lang_msg("已保存 Skill 仓库源。", "Saved Skill repository source."),
            StandardSkillsPayload { skills },
        ),
        Err(err) => failed(
            format!("{err:#}"),
            StandardSkillsPayload {
                skills: StandardSkillsSnapshot::default(),
            },
        ),
    }
}

pub async fn delete_standard_plugin_skill_repo(
    plugin_id: String,
    repo_key: String,
) -> CommandResult<StandardSkillsPayload> {
    match call_plugin_rpc::<StandardSkillsSnapshot>(
        &plugin_id,
        "skills.delete_repo",
        json!({ "repoKey": repo_key }),
        Duration::from_secs(15),
    )
    .await
    {
        Ok(skills) => ok(
            pick_lang_msg("已移除 Skill 仓库源。", "Removed Skill repository source."),
            StandardSkillsPayload { skills },
        ),
        Err(err) => failed(
            format!("{err:#}"),
            StandardSkillsPayload {
                skills: StandardSkillsSnapshot::default(),
            },
        ),
    }
}
