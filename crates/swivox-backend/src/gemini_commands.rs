//! `/Applications/Gemini.app` 服务商插件后端命令层（账号、OAuth、配额、进程启停、MCP 与 Skills）。

use std::path::Path;

use serde::Serialize;
use swivox_core::antigravity::AntigravityOAuthStartResponse;
use swivox_core::skills::SkillRepo;
use swivox_plugin_gemini::{
    accounts::{
        self, GeminiAccountEditInput, GeminiPluginState, effective_dot_gemini_dir,
        effective_proxy_for_gemini_account, load_gemini_state,
    },
    mcp::{self, GeminiMcpServerEntry, GeminiMcpSnapshot},
    process::{self, GeminiAppInstallation, GeminiLaunchOutcome, discover_gemini_installation},
    skills::{self, GeminiSkillsSnapshot},
};

use crate::commands::CommandResult;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiSnapshot {
    pub state: GeminiPluginState,
    pub installation: GeminiAppInstallation,
    pub dot_gemini_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_launch_proxy: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiSnapshotPayload {
    pub snapshot: GeminiSnapshot,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiOAuthStartPayload {
    pub session: Option<AntigravityOAuthStartResponse>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiExportPayload {
    pub json: String,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiLaunchPayload {
    pub outcome: Option<GeminiLaunchOutcome>,
    pub snapshot: GeminiSnapshot,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiMcpPayload {
    pub mcp: Option<GeminiMcpSnapshot>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiSkillsPayload {
    pub skills: GeminiSkillsSnapshot,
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

pub fn build_gemini_snapshot() -> GeminiSnapshot {
    crate::ensure_builtin_plugins_registered();
    let state = load_gemini_state();
    let installation = discover_gemini_installation(Some(&state.custom_app_path));
    let active_acc = state
        .active_account_id
        .as_deref()
        .and_then(|id| state.accounts.iter().find(|a| a.id == id));
    let effective_launch_proxy = effective_proxy_for_gemini_account(active_acc, &state)
        .ok()
        .flatten();
    GeminiSnapshot {
        state,
        installation,
        dot_gemini_dir: effective_dot_gemini_dir().display().to_string(),
        effective_launch_proxy,
    }
}

pub fn load_gemini_snapshot() -> CommandResult<GeminiSnapshotPayload> {
    ok(
        "已加载 Gemini 状态。",
        GeminiSnapshotPayload {
            snapshot: build_gemini_snapshot(),
        },
    )
}

pub async fn start_gemini_oauth(
    client_key: Option<String>,
    reauth_account_id: Option<String>,
) -> CommandResult<GeminiOAuthStartPayload> {
    match accounts::start_gemini_oauth(client_key.as_deref(), reauth_account_id.as_deref()).await {
        Ok(session) => ok(
            "已生成 Google OAuth 授权地址，请在浏览器中完成登录。",
            GeminiOAuthStartPayload {
                session: Some(session),
            },
        ),
        Err(err) => failed(err.to_string(), GeminiOAuthStartPayload { session: None }),
    }
}

pub async fn complete_gemini_oauth(
    login_id: String,
    target_account_id: Option<String>,
) -> CommandResult<GeminiSnapshotPayload> {
    let target_email = target_account_id.as_deref().and_then(|id| {
        load_gemini_state()
            .accounts
            .into_iter()
            .find(|a| a.id == id)
            .map(|a| a.email)
    });
    match accounts::complete_gemini_oauth_wait(&login_id, target_account_id.as_deref()).await {
        Ok(acc) => {
            let msg = match target_email {
                Some(exp) if acc.email.eq_ignore_ascii_case(&exp) => {
                    format!("已重新授权 Gemini 账号：{}，令牌与配额已更新。", acc.email)
                }
                Some(exp) => format!(
                    "已完成授权「{}」（与原目标账号「{}」不同，已按实际授权邮箱保存/更新）。",
                    acc.email, exp
                ),
                None => format!("已成功添加 Gemini 账号：{}", acc.email),
            };
            ok(
                msg,
                GeminiSnapshotPayload {
                    snapshot: build_gemini_snapshot(),
                },
            )
        }
        Err(err) => failed(
            err.to_string(),
            GeminiSnapshotPayload {
                snapshot: build_gemini_snapshot(),
            },
        ),
    }
}

pub async fn submit_gemini_manual_callback(
    raw_input: String,
    target_account_id: Option<String>,
) -> CommandResult<GeminiSnapshotPayload> {
    let target_email = target_account_id.as_deref().and_then(|id| {
        load_gemini_state()
            .accounts
            .into_iter()
            .find(|a| a.id == id)
            .map(|a| a.email)
    });
    match accounts::complete_gemini_oauth_manual(&raw_input, target_account_id.as_deref()).await {
        Ok(acc) => {
            let msg = match target_email {
                Some(exp) if acc.email.eq_ignore_ascii_case(&exp) => {
                    format!("已重新授权 Gemini 账号：{}，令牌与配额已更新。", acc.email)
                }
                Some(exp) => format!(
                    "已完成授权「{}」（与原目标账号「{}」不同，已按实际授权邮箱保存/更新）。",
                    acc.email, exp
                ),
                None => format!("已验证回调并添加 Gemini 账号：{}", acc.email),
            };
            ok(
                msg,
                GeminiSnapshotPayload {
                    snapshot: build_gemini_snapshot(),
                },
            )
        }
        Err(err) => failed(
            err.to_string(),
            GeminiSnapshotPayload {
                snapshot: build_gemini_snapshot(),
            },
        ),
    }
}

pub fn cancel_gemini_oauth() {
    accounts::cancel_gemini_oauth();
}

pub async fn import_local_dot_gemini_account() -> CommandResult<GeminiSnapshotPayload> {
    match accounts::import_from_dot_gemini().await {
        Ok(acc) => ok(
            format!("已从 ~/.gemini 导入账号：{}", acc.email),
            GeminiSnapshotPayload {
                snapshot: build_gemini_snapshot(),
            },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiSnapshotPayload {
                snapshot: build_gemini_snapshot(),
            },
        ),
    }
}

pub fn import_antigravity_accounts_to_gemini() -> CommandResult<GeminiSnapshotPayload> {
    match accounts::import_from_antigravity_accounts() {
        Ok(count) => ok(
            format!("已从 Antigravity 账号池同步导入 {count} 个新 Google 账号（已有同邮箱账号已合并更新）。"),
            GeminiSnapshotPayload {
                snapshot: build_gemini_snapshot(),
            },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiSnapshotPayload {
                snapshot: build_gemini_snapshot(),
            },
        ),
    }
}

pub async fn import_gemini_accounts_text(raw_text: String) -> CommandResult<GeminiSnapshotPayload> {
    match accounts::import_gemini_tokens_payload(&raw_text).await {
        Ok(list) => ok(
            format!("已成功导入 {} 个 Gemini 账号。", list.len()),
            GeminiSnapshotPayload {
                snapshot: build_gemini_snapshot(),
            },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiSnapshotPayload {
                snapshot: build_gemini_snapshot(),
            },
        ),
    }
}

pub fn export_gemini_accounts(account_ids: Option<Vec<String>>) -> CommandResult<GeminiExportPayload> {
    match accounts::export_gemini_accounts_json(account_ids.as_deref()) {
        Ok((json, count)) => ok(
            format!("已导出 {count} 个 Gemini 账号 JSON。"),
            GeminiExportPayload { json, count },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiExportPayload {
                json: String::new(),
                count: 0,
            },
        ),
    }
}

pub fn export_gemini_accounts_file(
    account_ids: Option<Vec<String>>,
    target_path: &Path,
) -> CommandResult<GeminiExportPayload> {
    match accounts::export_gemini_accounts_to_file(account_ids.as_deref(), target_path) {
        Ok(count) => ok(
            format!("已导出 {count} 个 Gemini 账号至 {}。", target_path.display()),
            GeminiExportPayload {
                json: String::new(),
                count,
            },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiExportPayload {
                json: String::new(),
                count: 0,
            },
        ),
    }
}

pub async fn switch_gemini_account(
    account_id: String,
    restart_app: bool,
) -> CommandResult<GeminiSnapshotPayload> {
    match accounts::switch_gemini_account(&account_id, restart_app).await {
        Ok(outcome) => {
            let msg = if outcome.restarted_app {
                format!(
                    "已切换 Gemini 账号至「{}」并按隔离代理重启 Gemini.app（Code Mode ~/.gemini 凭据已同步）。",
                    outcome.account.email
                )
            } else {
                format!(
                    "已切换 Gemini 账号至「{}」（~/.gemini Code Mode 凭据已即时更新）。",
                    outcome.account.email
                )
            };
            ok(
                msg,
                GeminiSnapshotPayload {
                    snapshot: build_gemini_snapshot(),
                },
            )
        }
        Err(err) => failed(
            err.to_string(),
            GeminiSnapshotPayload {
                snapshot: build_gemini_snapshot(),
            },
        ),
    }
}

pub async fn refresh_gemini_account_quota(
    account_id: String,
) -> CommandResult<GeminiSnapshotPayload> {
    match accounts::refresh_gemini_account_quota(&account_id).await {
        Ok(_) => ok(
            "已刷新 Gemini 账号实时配额。",
            GeminiSnapshotPayload {
                snapshot: build_gemini_snapshot(),
            },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiSnapshotPayload {
                snapshot: build_gemini_snapshot(),
            },
        ),
    }
}

pub async fn refresh_all_gemini_quotas() -> CommandResult<GeminiSnapshotPayload> {
    let results = accounts::refresh_all_gemini_quotas().await;
    let ok_cnt = results.iter().filter(|(_, r)| r.is_ok()).count();
    let fail_cnt = results.len().saturating_sub(ok_cnt);
    let msg = if fail_cnt == 0 {
        format!("已刷新全部 {ok_cnt} 个 Gemini 账号配额。")
    } else {
        format!("Gemini 配额刷新完成：成功 {ok_cnt} 个，失败 {fail_cnt} 个。")
    };
    ok(
        msg,
        GeminiSnapshotPayload {
            snapshot: build_gemini_snapshot(),
        },
    )
}

pub fn update_gemini_account_meta(
    input: GeminiAccountEditInput,
) -> CommandResult<GeminiSnapshotPayload> {
    match accounts::update_gemini_account(input) {
        Ok(_) => ok(
            "已保存 Gemini 账号设置。",
            GeminiSnapshotPayload {
                snapshot: build_gemini_snapshot(),
            },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiSnapshotPayload {
                snapshot: build_gemini_snapshot(),
            },
        ),
    }
}

pub fn delete_gemini_account(account_id: String) -> CommandResult<GeminiSnapshotPayload> {
    match accounts::delete_gemini_account(&account_id) {
        Ok(()) => ok(
            "已删除 Gemini 账号。",
            GeminiSnapshotPayload {
                snapshot: build_gemini_snapshot(),
            },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiSnapshotPayload {
                snapshot: build_gemini_snapshot(),
            },
        ),
    }
}

pub fn save_gemini_enhance_settings(
    custom_app_path: String,
    launch_proxy_mode: String,
    launch_proxy_url: String,
) -> CommandResult<GeminiSnapshotPayload> {
    match accounts::update_gemini_launch_settings(
        custom_app_path,
        launch_proxy_mode,
        launch_proxy_url,
    ) {
        Ok(_) => ok(
            "已保存 Gemini.app 启动路径与免 TUN 隔离代理设置。",
            GeminiSnapshotPayload {
                snapshot: build_gemini_snapshot(),
            },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiSnapshotPayload {
                snapshot: build_gemini_snapshot(),
            },
        ),
    }
}

pub async fn launch_gemini_client(restart_if_running: bool) -> CommandResult<GeminiLaunchPayload> {
    let state = load_gemini_state();
    let active_acc = state
        .active_account_id
        .as_deref()
        .and_then(|id| state.accounts.iter().find(|a| a.id == id));
    if let Some(acc) = active_acc {
        let _ = accounts::sync_account_to_dot_gemini_files(acc);
    }
    let proxy = match effective_proxy_for_gemini_account(active_acc, &state) {
        Ok(p) => p,
        Err(err) => {
            return failed(
                err.to_string(),
                GeminiLaunchPayload {
                    outcome: None,
                    snapshot: build_gemini_snapshot(),
                },
            );
        }
    };
    let custom_path = state.custom_app_path.clone();
    let res = tokio::task::spawn_blocking(move || {
        process::launch_gemini_app(Some(&custom_path), proxy.as_deref(), restart_if_running)
    })
    .await;

    match res {
        Ok(Ok(outcome)) => {
            let proxy_desc = outcome.proxy_applied.as_deref().unwrap_or("system (direct)");
            let msg = if outcome.restarted {
                format!("已重启 Gemini.app（代理：{proxy_desc}）。")
            } else {
                format!("已启动 Gemini.app（代理：{proxy_desc}）。")
            };
            ok(
                msg,
                GeminiLaunchPayload {
                    outcome: Some(outcome),
                    snapshot: build_gemini_snapshot(),
                },
            )
        }
        Ok(Err(err)) => failed(
            err.to_string(),
            GeminiLaunchPayload {
                outcome: None,
                snapshot: build_gemini_snapshot(),
            },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiLaunchPayload {
                outcome: None,
                snapshot: build_gemini_snapshot(),
            },
        ),
    }
}

pub async fn stop_gemini_client() -> CommandResult<GeminiSnapshotPayload> {
    let custom_path = load_gemini_state().custom_app_path;
    let res =
        tokio::task::spawn_blocking(move || process::stop_gemini_app(Some(&custom_path))).await;
    match res {
        Ok(Ok(cnt)) => {
            let msg = if cnt > 0 {
                "已停止 Gemini.app 及内置 Code Mode 进程。".to_string()
            } else {
                "Gemini.app 当前未运行。".to_string()
            };
            ok(
                msg,
                GeminiSnapshotPayload {
                    snapshot: build_gemini_snapshot(),
                },
            )
        }
        Ok(Err(err)) => failed(
            err.to_string(),
            GeminiSnapshotPayload {
                snapshot: build_gemini_snapshot(),
            },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiSnapshotPayload {
                snapshot: build_gemini_snapshot(),
            },
        ),
    }
}

// ==================== Gemini MCP 命令 ====================

pub fn load_gemini_mcp() -> CommandResult<GeminiMcpPayload> {
    let custom = load_gemini_state().custom_app_path;
    match mcp::load_gemini_mcp_snapshot(Some(&custom)) {
        Ok(snap) => ok("已加载 Gemini MCP 配置。", GeminiMcpPayload { mcp: Some(snap) }),
        Err(err) => failed(err.to_string(), GeminiMcpPayload { mcp: None }),
    }
}

pub fn upsert_gemini_mcp(entry: GeminiMcpServerEntry) -> CommandResult<GeminiMcpPayload> {
    let custom = load_gemini_state().custom_app_path;
    let id = entry.id.clone();
    match mcp::upsert_gemini_mcp_server(entry, Some(&custom)) {
        Ok(snap) => ok(
            format!("已保存 Gemini MCP Server：{id}"),
            GeminiMcpPayload { mcp: Some(snap) },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiMcpPayload {
                mcp: mcp::load_gemini_mcp_snapshot(Some(&custom)).ok(),
            },
        ),
    }
}

pub fn toggle_gemini_mcp(server_id: String, enabled: bool) -> CommandResult<GeminiMcpPayload> {
    let custom = load_gemini_state().custom_app_path;
    match mcp::set_gemini_mcp_server_enabled(&server_id, enabled, Some(&custom)) {
        Ok(snap) => ok(
            if enabled {
                format!("已启用 MCP Server：{server_id}")
            } else {
                format!("已停用 MCP Server：{server_id}")
            },
            GeminiMcpPayload { mcp: Some(snap) },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiMcpPayload {
                mcp: mcp::load_gemini_mcp_snapshot(Some(&custom)).ok(),
            },
        ),
    }
}

pub fn delete_gemini_mcp(server_id: String) -> CommandResult<GeminiMcpPayload> {
    let custom = load_gemini_state().custom_app_path;
    match mcp::delete_gemini_mcp_server(&server_id, Some(&custom)) {
        Ok(snap) => ok(
            format!("已删除 MCP Server：{server_id}"),
            GeminiMcpPayload { mcp: Some(snap) },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiMcpPayload {
                mcp: mcp::load_gemini_mcp_snapshot(Some(&custom)).ok(),
            },
        ),
    }
}

pub fn install_gemini_bundled_mcp(preset_id: String) -> CommandResult<GeminiMcpPayload> {
    let custom = load_gemini_state().custom_app_path;
    match mcp::install_bundled_mcp_preset(&preset_id, Some(&custom)) {
        Ok(snap) => ok(
            format!("已一键挂载 Gemini.app 内置 MCP Server：{preset_id}"),
            GeminiMcpPayload { mcp: Some(snap) },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiMcpPayload {
                mcp: mcp::load_gemini_mcp_snapshot(Some(&custom)).ok(),
            },
        ),
    }
}

pub fn import_gemini_mcp(raw_json: String) -> CommandResult<GeminiMcpPayload> {
    let custom = load_gemini_state().custom_app_path;
    match mcp::import_gemini_mcp_json(&raw_json, Some(&custom)) {
        Ok(snap) => ok(
            "已批量导入 Gemini MCP Server JSON 配置。",
            GeminiMcpPayload { mcp: Some(snap) },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiMcpPayload {
                mcp: mcp::load_gemini_mcp_snapshot(Some(&custom)).ok(),
            },
        ),
    }
}

// ==================== Gemini Skills 命令 ====================

pub async fn load_gemini_skills(force_remote: bool) -> CommandResult<GeminiSkillsPayload> {
    let snap = skills::refresh_gemini_skills_snapshot(force_remote).await;
    ok("已加载 Gemini Skills 清单。", GeminiSkillsPayload { skills: snap })
}

pub async fn install_gemini_skill(
    id: String,
    repo_key: String,
    repo_path: String,
) -> CommandResult<GeminiSkillsPayload> {
    match skills::install_gemini_skill(&id, &repo_key, &repo_path).await {
        Ok(snap) => ok(
            format!("已安装并启用 Gemini Skill：{id}"),
            GeminiSkillsPayload { skills: snap },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiSkillsPayload {
                skills: skills::load_local_gemini_skills_snapshot(),
            },
        ),
    }
}

pub fn toggle_gemini_skill(id: String, enabled: bool) -> CommandResult<GeminiSkillsPayload> {
    match skills::set_gemini_skill_enabled(&id, enabled) {
        Ok(snap) => ok(
            if enabled {
                format!("已在 ~/.gemini/config/skills 中启用：{id}")
            } else {
                format!("已在 ~/.gemini/config/skills 中停用：{id}")
            },
            GeminiSkillsPayload { skills: snap },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiSkillsPayload {
                skills: skills::load_local_gemini_skills_snapshot(),
            },
        ),
    }
}

pub fn uninstall_gemini_skill(id: String) -> CommandResult<GeminiSkillsPayload> {
    match skills::uninstall_gemini_skill(&id) {
        Ok(snap) => ok(
            format!("已卸载 Gemini Skill 并归档至备份目录：{id}"),
            GeminiSkillsPayload { skills: snap },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiSkillsPayload {
                skills: skills::load_local_gemini_skills_snapshot(),
            },
        ),
    }
}

pub fn restore_gemini_skill_backup(backup_id: String) -> CommandResult<GeminiSkillsPayload> {
    match skills::restore_gemini_skill_backup(&backup_id) {
        Ok(snap) => ok(
            "已从备份恢复 Gemini Skill。",
            GeminiSkillsPayload { skills: snap },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiSkillsPayload {
                skills: skills::load_local_gemini_skills_snapshot(),
            },
        ),
    }
}

pub fn delete_gemini_skill_backup(backup_id: String) -> CommandResult<GeminiSkillsPayload> {
    match skills::delete_gemini_skill_backup(&backup_id) {
        Ok(snap) => ok(
            "已删除 Gemini Skill 备份。",
            GeminiSkillsPayload { skills: snap },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiSkillsPayload {
                skills: skills::load_local_gemini_skills_snapshot(),
            },
        ),
    }
}

pub fn upsert_gemini_skill_repo(repo: SkillRepo) -> CommandResult<GeminiSkillsPayload> {
    match skills::upsert_gemini_skill_repo(repo) {
        Ok(snap) => ok(
            "已保存 Gemini Skill 仓库源。",
            GeminiSkillsPayload { skills: snap },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiSkillsPayload {
                skills: skills::load_local_gemini_skills_snapshot(),
            },
        ),
    }
}

pub fn delete_gemini_skill_repo(repo_key: String) -> CommandResult<GeminiSkillsPayload> {
    match skills::delete_gemini_skill_repo(&repo_key) {
        Ok(snap) => ok(
            "已移除 Gemini Skill 仓库源。",
            GeminiSkillsPayload { skills: snap },
        ),
        Err(err) => failed(
            err.to_string(),
            GeminiSkillsPayload {
                skills: skills::load_local_gemini_skills_snapshot(),
            },
        ),
    }
}
