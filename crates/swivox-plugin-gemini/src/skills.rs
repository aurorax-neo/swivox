//! `~/.gemini/config/skills/` 技能目录管理（复用 `swivox_core::skills::SkillsManager` 的 SSOT + 软链模型）。
//!
//! 源目录与备份隔离存放于 `~/.swivox/plugins/gemini/skills-source/` 与 `~/.swivox/plugins/gemini/skills-backups/`，
//! 状态存放于 `~/.swivox/plugins/gemini/skills-state.json`，启用时软链至 `~/.gemini/config/skills/<id>`。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use anyhow::Context;
use serde::Serialize;
use swivox_core::skills::{
    RemoteSkill, SkillBackup, SkillEntry, SkillRepo, SkillsManager, download_repo_zip,
    fetch_repo_skills, parse_repo_key,
};

thread_local! {
    static TEST_GEMINI_SKILLS_ROOTS: std::cell::RefCell<Option<(PathBuf, PathBuf)>> = const { std::cell::RefCell::new(None) };
}

#[doc(hidden)]
pub fn set_gemini_skills_roots_for_tests(
    roots: Option<(PathBuf, PathBuf)>,
) -> Option<(PathBuf, PathBuf)> {
    TEST_GEMINI_SKILLS_ROOTS.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), roots))
}

static REMOTE_CACHE: OnceLock<Mutex<BTreeMap<String, RemoteSkill>>> = OnceLock::new();

fn remote_cache() -> &'static Mutex<BTreeMap<String, RemoteSkill>> {
    REMOTE_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

pub fn gemini_skills_manager() -> SkillsManager {
    if let Some((plugin_ws, dot_gemini_dir)) =
        TEST_GEMINI_SKILLS_ROOTS.with(|slot| slot.borrow().clone())
    {
        return SkillsManager::new(
            plugin_ws.join("skills-source"),
            plugin_ws.join("skills-backups"),
            plugin_ws.join("skills-state.json"),
            dot_gemini_dir.join("config"),
        );
    }

    let plugin_ws = crate::accounts::current_runtime_data_dir().unwrap_or_else(|| {
        let data_dir = swivox_core::paths::default_plugin_data_dir("gemini");
        if data_dir.join("skills-state.json").is_file() {
            data_dir
        } else {
            swivox_core::paths::default_plugin_workspace_dir("gemini")
        }
    });
    let dot_gemini = crate::accounts::effective_dot_gemini_dir();
    SkillsManager::new(
        plugin_ws.join("skills-source"),
        plugin_ws.join("skills-backups"),
        plugin_ws.join("skills-state.json"),
        dot_gemini.join("config"),
    )
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiSkillsSnapshot {
    pub skills_dir: String,
    pub skills: Vec<SkillEntry>,
    pub repos: Vec<SkillRepo>,
    pub backups: Vec<SkillBackup>,
    pub warnings: Vec<String>,
}

pub fn load_local_gemini_skills_snapshot() -> GeminiSkillsSnapshot {
    let mgr = gemini_skills_manager();
    let cached_vec: Vec<RemoteSkill> = remote_cache()
        .lock()
        .map(|g| g.values().cloned().collect())
        .unwrap_or_default();
    let skills = mgr.merge_entries(&cached_vec);
    GeminiSkillsSnapshot {
        skills_dir: mgr.linked_dir().display().to_string(),
        skills,
        repos: mgr.list_repos(),
        backups: mgr.list_backups(),
        warnings: Vec::new(),
    }
}

pub async fn refresh_gemini_skills_snapshot(force_remote: bool) -> GeminiSkillsSnapshot {
    let mgr = gemini_skills_manager();
    let repos = mgr.list_repos();
    let has_cache = remote_cache()
        .lock()
        .map(|g| !g.is_empty())
        .unwrap_or(false);

    let mut warnings = Vec::new();
    if force_remote || !has_cache {
        let prev_cache = remote_cache()
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        let mut next_cache = prev_cache.clone();
        for repo in repos.iter().filter(|r| r.enabled) {
            match fetch_repo_skills(repo, &prev_cache).await {
                Ok(found) => {
                    for s in found {
                        next_cache.insert(s.id.clone(), s);
                    }
                }
                Err(err) => warnings.push(err.to_string()),
            }
        }
        if let Ok(mut guard) = remote_cache().lock() {
            *guard = next_cache;
        }
    }

    let cached_vec: Vec<RemoteSkill> = remote_cache()
        .lock()
        .map(|g| g.values().cloned().collect())
        .unwrap_or_default();
    let skills = mgr.merge_entries(&cached_vec);
    GeminiSkillsSnapshot {
        skills_dir: mgr.linked_dir().display().to_string(),
        skills,
        repos,
        backups: mgr.list_backups(),
        warnings,
    }
}

pub async fn install_gemini_skill(
    id: &str,
    repo_key: &str,
    repo_path: &str,
) -> anyhow::Result<GeminiSkillsSnapshot> {
    let mgr = gemini_skills_manager();
    let repo = mgr
        .list_repos()
        .into_iter()
        .find(|r| r.key() == repo_key)
        .or_else(|| parse_repo_key(repo_key))
        .with_context(|| format!("无效的技能仓库标识: {repo_key}"))?;

    let cached_meta = remote_cache()
        .lock()
        .ok()
        .and_then(|g| g.get(id).cloned());
    let remote = cached_meta.unwrap_or_else(|| RemoteSkill {
        id: id.trim().to_string(),
        name: id.trim().to_string(),
        description: String::new(),
        repo_key: repo.key(),
        repo_path: if repo_path.trim().is_empty() {
            id.trim().to_string()
        } else {
            repo_path.trim().to_string()
        },
        content_hash: String::new(),
    });

    let zip_bytes = download_repo_zip(&repo).await?;
    mgr.install_from_zip(&remote, &zip_bytes)?;
    Ok(load_local_gemini_skills_snapshot())
}

pub fn set_gemini_skill_enabled(id: &str, enabled: bool) -> anyhow::Result<GeminiSkillsSnapshot> {
    let mgr = gemini_skills_manager();
    mgr.set_enabled(id.trim(), enabled)?;
    Ok(load_local_gemini_skills_snapshot())
}

pub fn uninstall_gemini_skill(id: &str) -> anyhow::Result<GeminiSkillsSnapshot> {
    let mgr = gemini_skills_manager();
    mgr.uninstall(id.trim())?;
    Ok(load_local_gemini_skills_snapshot())
}

pub fn restore_gemini_skill_backup(backup_id: &str) -> anyhow::Result<GeminiSkillsSnapshot> {
    let mgr = gemini_skills_manager();
    mgr.restore_backup(backup_id.trim())?;
    Ok(load_local_gemini_skills_snapshot())
}

pub fn delete_gemini_skill_backup(backup_id: &str) -> anyhow::Result<GeminiSkillsSnapshot> {
    let mgr = gemini_skills_manager();
    mgr.delete_backup(backup_id.trim())?;
    Ok(load_local_gemini_skills_snapshot())
}

pub fn upsert_gemini_skill_repo(repo: SkillRepo) -> anyhow::Result<GeminiSkillsSnapshot> {
    let mgr = gemini_skills_manager();
    mgr.upsert_repo(repo)?;
    Ok(load_local_gemini_skills_snapshot())
}

pub fn delete_gemini_skill_repo(repo_key: &str) -> anyhow::Result<GeminiSkillsSnapshot> {
    let mgr = gemini_skills_manager();
    mgr.delete_repo(repo_key.trim())?;
    Ok(load_local_gemini_skills_snapshot())
}
