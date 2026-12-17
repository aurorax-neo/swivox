//! Lamplighter（点灯人）配置模型、三档提醒阈值单调规整、点火时段与各服务监控参数。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const DEFAULT_LAMPLIGHTER_MCP_LISTEN: &str = "127.0.0.1:58318";
pub const ISOLATED_CLIENT_IDS: [&str; 3] = ["codex", "antigravity", "gemini"];

/// 返回当前处于「已下载安装且开启」状态的隔离客户端 ID 列表（支持官方插件与任意第三方插件）。
pub fn active_isolated_client_ids() -> Vec<String> {
    let mut out = Vec::new();
    for m in crate::plugin_registry::enabled_plugin_manifests() {
        let cid = m
            .features
            .lamplighter
            .as_ref()
            .map(|l| normalize_client_id(&l.client_id))
            .unwrap_or_else(|| normalize_client_id(&m.id));
        if (m.features.lamplighter.is_some()
            || matches!(cid.as_str(), "codex" | "antigravity" | "gemini"))
            && !out.contains(&cid)
        {
            out.push(cid);
        }
    }
    out
}

/// 将任意客户端标识归一化为物理隔离客户端域（保留任意合法的第三方插件客户端 ID）。
pub fn normalize_client_id(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "" | "codex" | "swivox_codex" | "chatgpt" | "openai" | "gpt" => "codex".to_string(),
        "gemini" | "swivox_gemini" | "gemini_app" | "gemini-app" => "gemini".to_string(),
        "antigravity"
        | "agy"
        | "swivox_ag"
        | "antigravity_desktop"
        | "antigravity_ide"
        | "google" => "antigravity".to_string(),
        other => crate::plugin_registry::sanitize_plugin_id(other),
    }
}

/// 根据凭据来源与服务类型返回其归属的物理隔离客户端 ID。
pub fn client_id_for_credential_source(source_kind: &str, provider: &str) -> String {
    let sk = source_kind.trim();
    if let Some(rest) = sk.strip_prefix("plugin:") {
        return normalize_client_id(rest);
    }
    match sk {
        "swivox_gemini" => "gemini".to_string(),
        "swivox_ag" => "antigravity".to_string(),
        "swivox_codex" => "codex".to_string(),
        _ => canonical_provider_id(provider),
    }
}

/// 将 Lamplighter 客户端域映射为 `network_proxies` 的独立代理键。
pub fn proxy_client_key_for_lamplighter_client(client_id: &str) -> &'static str {
    match normalize_client_id(client_id).as_str() {
        "gemini" => "gemini_ignition",
        "antigravity" => "antigravity_ignition",
        "codex" => "codex_ignition",
        _ => "app",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct WindowModes {
    pub five_hour: String,
    pub seven_day: String,
}

impl Default for WindowModes {
    fn default() -> Self {
        Self {
            five_hour: "after_exhausted".to_string(),
            seven_day: "all".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct WebhookConfig {
    pub url: String,
    pub method: String,
    /// `"feishu"` | `"dingtalk"` | `"telegram"` | `"ntfy"` | `"custom"`
    pub preset: String,
    pub headers: BTreeMap<String, String>,
    pub body_template: String,
}

impl Default for WebhookConfig {
    fn default() -> Self {
        Self {
            url: String::new(),
            method: "POST".to_string(),
            preset: "feishu".to_string(),
            headers: BTreeMap::new(),
            body_template: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct IgnitionConfig {
    pub enabled: bool,
    pub start_hour: u8,
    pub end_hour: u8,
    pub end_grace_minutes: u16,
    pub grace_seconds: u64,
    pub failure_retry_seconds: u64,
    pub failure_backoff_multiplier: u32,
    pub max_transient_failures: u32,
    pub post_success_hold_seconds: u64,
}

impl Default for IgnitionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            start_hour: 7,
            end_hour: 22,
            end_grace_minutes: 30,
            grace_seconds: 3,
            failure_retry_seconds: 300,
            failure_backoff_multiplier: 3,
            max_transient_failures: 3,
            post_success_hold_seconds: 60,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct ProviderRuleConfig {
    pub monitor: bool,
    pub ignite: bool,
    pub model: String,
    pub groups: Vec<String>,
    pub models: BTreeMap<String, String>,
}

impl Default for ProviderRuleConfig {
    fn default() -> Self {
        Self {
            monitor: true,
            ignite: false,
            model: String::new(),
            groups: Vec::new(),
            models: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct CodexResetUpdatesConfig {
    pub enabled: bool,
    pub poll_seconds: u64,
    pub notify_current_pending: bool,
}

impl Default for CodexResetUpdatesConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            poll_seconds: 300,
            notify_current_pending: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct LamplighterConfig {
    pub enabled: bool,
    pub bark_url: String,
    pub bark_group: String,
    pub bark_icon: String,
    pub webhook: WebhookConfig,
    pub notice_threshold: f64,
    pub low_threshold: f64,
    pub critical_threshold: f64,
    pub recovery_notify: WindowModes,
    pub reset_reminder: WindowModes,
    pub timezone: String,
    pub timezone_offset_hours: Option<f64>,
    pub poll_interval_seconds: u64,
    pub request_timeout_seconds: u64,
    pub passive_skip_seconds: u64,
    pub passive_skip_max_minutes: u64,
    pub history_retention_days: u64,
    pub account_weights: BTreeMap<String, f64>,
    pub account_order: Vec<String>,
    pub ignition: IgnitionConfig,
    /// 各已支持客户端独立隔离的自动点火开关与时段参数（`"codex"` / `"antigravity"`）
    #[serde(default)]
    pub client_ignition: BTreeMap<String, IgnitionConfig>,
    pub providers: BTreeMap<String, ProviderRuleConfig>,
    pub codex_reset_updates: CodexResetUpdatesConfig,
    // 可选本地 MCP Streamable HTTP 额度查询接口
    pub mcp_enabled: bool,
    pub mcp_listen: String,
    pub mcp_key: String,
}

pub fn default_providers_map() -> BTreeMap<String, ProviderRuleConfig> {
    let mut m = BTreeMap::new();
    m.insert(
        "codex".to_string(),
        ProviderRuleConfig {
            monitor: true,
            ignite: true,
            model: String::new(),
            groups: Vec::new(),
            models: BTreeMap::new(),
        },
    );
    m.insert(
        "antigravity".to_string(),
        ProviderRuleConfig {
            monitor: true,
            ignite: false,
            model: String::new(),
            groups: vec!["Gemini".to_string()],
            models: BTreeMap::new(),
        },
    );
    m.insert(
        "gemini".to_string(),
        ProviderRuleConfig {
            monitor: true,
            ignite: false,
            model: String::new(),
            groups: vec!["Gemini".to_string()],
            models: BTreeMap::new(),
        },
    );
    m
}

impl Default for LamplighterConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            bark_url: String::new(),
            bark_group: "Swivox".to_string(),
            bark_icon: String::new(),
            webhook: WebhookConfig::default(),
            notice_threshold: 50.0,
            low_threshold: 20.0,
            critical_threshold: 10.0,
            recovery_notify: WindowModes {
                five_hour: "after_exhausted".to_string(),
                seven_day: "all".to_string(),
            },
            reset_reminder: WindowModes {
                five_hour: "off".to_string(),
                seven_day: "has_remaining".to_string(),
            },
            timezone: String::new(),
            timezone_offset_hours: None,
            poll_interval_seconds: 300,
            request_timeout_seconds: 20,
            passive_skip_seconds: 60,
            passive_skip_max_minutes: 30,
            history_retention_days: 40,
            account_weights: BTreeMap::new(),
            account_order: Vec::new(),
            ignition: IgnitionConfig::default(),
            client_ignition: ISOLATED_CLIENT_IDS
                .iter()
                .map(|cid| ((*cid).to_string(), IgnitionConfig::default()))
                .collect(),
            providers: default_providers_map(),
            codex_reset_updates: CodexResetUpdatesConfig::default(),
            mcp_enabled: false,
            mcp_listen: DEFAULT_LAMPLIGHTER_MCP_LISTEN.to_string(),
            mcp_key: String::new(),
        }
    }
}

fn sanitize_recovery_mode(raw: &str, fallback: &str) -> String {
    match raw.trim() {
        "off" | "all" | "after_exhausted" => raw.trim().to_string(),
        _ => fallback.to_string(),
    }
}

fn sanitize_reminder_mode(raw: &str, fallback: &str) -> String {
    match raw.trim() {
        "off" | "all" | "has_remaining" => raw.trim().to_string(),
        _ => fallback.to_string(),
    }
}

pub fn canonical_provider_id(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "" | "codex" | "swivox_codex" | "chatgpt" | "openai" | "gpt" => "codex".to_string(),
        "gemini" | "swivox_gemini" | "gemini_app" | "gemini-app" => "gemini".to_string(),
        "antigravity" | "agy" | "swivox_ag" | "google" => "antigravity".to_string(),
        other => crate::plugin_registry::sanitize_plugin_id(other),
    }
}

pub fn is_google_cloudcode_provider(provider_id: &str) -> bool {
    canonical_provider_id(provider_id) == "antigravity"
}

pub fn provider_display_title(provider_id: &str) -> String {
    let cid = canonical_provider_id(provider_id);
    match cid.as_str() {
        "gemini" => "Gemini".to_string(),
        "antigravity" => "Antigravity".to_string(),
        "codex" => "GPT".to_string(),
        other => crate::plugin_registry::find_installed_manifest_by_lamplighter_id(other)
            .map(|m| m.name)
            .unwrap_or_else(|| other.to_string()),
    }
}

pub fn provider_supports_ignition(provider_id: &str) -> bool {
    let cid = canonical_provider_id(provider_id);
    match cid.as_str() {
        "codex" | "antigravity" => true,
        "gemini" => false,
        other => crate::plugin_registry::find_installed_manifest_by_lamplighter_id(other)
            .and_then(|m| m.features.lamplighter)
            .is_some_and(|l| l.supports_ignition),
    }
}

impl LamplighterConfig {
    /// 规整所有配置项，严格保证 `100 >= notice_threshold >= low_threshold >= critical_threshold >= 0`。
    pub fn normalize(&mut self) {
        self.bark_url = self.bark_url.trim().trim_end_matches('/').to_string();
        if self.bark_group.trim().is_empty() {
            self.bark_group = "Swivox".to_string();
        }
        self.webhook.url = self.webhook.url.trim().to_string();
        let method = self.webhook.method.trim().to_ascii_uppercase();
        self.webhook.method = match method.as_str() {
            "GET" | "POST" | "PUT" => method,
            _ => "POST".to_string(),
        };

        let notice = if self.notice_threshold.is_finite() {
            self.notice_threshold.clamp(0.0, 100.0)
        } else {
            50.0
        };
        let low = if self.low_threshold.is_finite() {
            self.low_threshold.clamp(0.0, notice)
        } else {
            20.0_f64.min(notice)
        };
        let crit = if self.critical_threshold.is_finite() {
            self.critical_threshold.clamp(0.0, low)
        } else {
            10.0_f64.min(low)
        };
        self.notice_threshold = notice;
        self.low_threshold = low;
        self.critical_threshold = crit;

        self.recovery_notify.five_hour =
            sanitize_recovery_mode(&self.recovery_notify.five_hour, "after_exhausted");
        self.recovery_notify.seven_day =
            sanitize_recovery_mode(&self.recovery_notify.seven_day, "all");
        self.reset_reminder.five_hour =
            sanitize_reminder_mode(&self.reset_reminder.five_hour, "off");
        self.reset_reminder.seven_day =
            sanitize_reminder_mode(&self.reset_reminder.seven_day, "has_remaining");

        if let Some(off) = self.timezone_offset_hours
            && (!off.is_finite() || !(-14.0..=14.0).contains(&off))
        {
            self.timezone_offset_hours = None;
        }
        self.poll_interval_seconds = self.poll_interval_seconds.max(60);
        self.request_timeout_seconds = self.request_timeout_seconds.clamp(5, 120);
        self.passive_skip_max_minutes = self.passive_skip_max_minutes.max(1);
        self.history_retention_days = self.history_retention_days.clamp(1, 365);

        self.account_weights
            .retain(|_, v| v.is_finite() && *v > 0.0);

        self.ignition.start_hour = self.ignition.start_hour.min(23);
        self.ignition.end_hour = self.ignition.end_hour.min(23);
        if self.ignition.end_hour < self.ignition.start_hour {
            self.ignition.end_hour = self.ignition.start_hour;
        }
        self.ignition.end_grace_minutes = self.ignition.end_grace_minutes.min(180);
        self.ignition.failure_retry_seconds = self.ignition.failure_retry_seconds.max(60);
        self.ignition.failure_backoff_multiplier =
            self.ignition.failure_backoff_multiplier.clamp(1, 10);
        self.ignition.max_transient_failures = self.ignition.max_transient_failures.clamp(1, 10);
        self.ignition.post_success_hold_seconds = self.ignition.post_success_hold_seconds.max(15);

        let mut normalized_client_ig = BTreeMap::new();
        for (raw_cid, mut icfg) in std::mem::take(&mut self.client_ignition) {
            let cid = normalize_client_id(&raw_cid).to_string();
            icfg.start_hour = icfg.start_hour.min(23);
            icfg.end_hour = icfg.end_hour.min(23);
            if icfg.end_hour < icfg.start_hour {
                icfg.end_hour = icfg.start_hour;
            }
            icfg.end_grace_minutes = icfg.end_grace_minutes.min(180);
            icfg.failure_retry_seconds = icfg.failure_retry_seconds.max(60);
            icfg.failure_backoff_multiplier = icfg.failure_backoff_multiplier.clamp(1, 10);
            icfg.max_transient_failures = icfg.max_transient_failures.clamp(1, 10);
            icfg.post_success_hold_seconds = icfg.post_success_hold_seconds.max(15);
            normalized_client_ig.insert(cid, icfg);
        }
        for cid in ISOLATED_CLIENT_IDS {
            normalized_client_ig
                .entry(cid.to_string())
                .or_insert_with(|| self.ignition.clone());
        }
        self.client_ignition = normalized_client_ig;

        self.codex_reset_updates.poll_seconds = self.codex_reset_updates.poll_seconds.max(300);

        let defaults = default_providers_map();
        let mut normalized_providers = BTreeMap::new();
        for (k, v) in std::mem::take(&mut self.providers) {
            let cid = canonical_provider_id(&k);
            let known_or_installed = matches!(cid.as_str(), "codex" | "antigravity" | "gemini")
                || crate::plugin_registry::find_installed_manifest_by_lamplighter_id(&cid)
                    .is_some();
            if !known_or_installed {
                continue;
            }
            let mut rule = v;
            if !provider_supports_ignition(&cid) {
                rule.ignite = false;
            }
            normalized_providers.insert(cid, rule);
        }
        for (k, def) in defaults {
            normalized_providers.entry(k).or_insert(def);
        }
        self.providers = normalized_providers;

        if self.mcp_listen.trim().is_empty() {
            self.mcp_listen = DEFAULT_LAMPLIGHTER_MCP_LISTEN.to_string();
        }
        if self.mcp_enabled && self.mcp_key.trim().is_empty() {
            self.mcp_key = generate_mcp_bearer_key();
        }
    }

    pub fn notifications_configured(&self) -> bool {
        !self.bark_url.trim().is_empty() || !self.webhook.url.trim().is_empty()
    }

    pub fn provider_rule(&self, provider_id: &str) -> ProviderRuleConfig {
        let cid = canonical_provider_id(provider_id);
        self.providers.get(&cid).cloned().unwrap_or_default()
    }

    pub fn ignition_for_client(&self, client_id: &str) -> &IgnitionConfig {
        let cid = normalize_client_id(client_id);
        self.client_ignition.get(&cid).unwrap_or(&self.ignition)
    }

    pub fn ignition_for_client_mut(&mut self, client_id: &str) -> &mut IgnitionConfig {
        let cid = normalize_client_id(client_id);
        let fallback = self.ignition.clone();
        self.client_ignition.entry(cid).or_insert(fallback)
    }

    /// 判断 Google Cloud Code 多额度组客户端（`"antigravity"`）指定额度组是否已开启自动点火。
    pub fn is_cloudcode_group_ignite_enabled(
        &self,
        provider_id: &str,
        group_display_name: &str,
    ) -> bool {
        let cid = canonical_provider_id(provider_id);
        let rule = self.provider_rule(&cid);
        if !rule.ignite {
            return false;
        }
        if rule.groups.is_empty() {
            return true;
        }
        rule.groups
            .iter()
            .any(|g| g.eq_ignore_ascii_case(group_display_name.trim()))
    }

    pub fn set_cloudcode_group_ignite(
        &mut self,
        provider_id: &str,
        group_display_name: &str,
        enabled: bool,
    ) {
        let target = group_display_name.trim();
        if target.is_empty() {
            return;
        }
        let cid = canonical_provider_id(provider_id);
        let entry = self
            .providers
            .entry(cid)
            .or_insert_with(|| ProviderRuleConfig {
                monitor: true,
                ignite: false,
                model: String::new(),
                groups: Vec::new(),
                models: BTreeMap::new(),
            });
        if !entry.ignite {
            entry.groups.clear();
        } else if entry.groups.is_empty() {
            entry.groups = vec!["Gemini".to_string(), "Claude / GPT".to_string()];
        }
        if enabled {
            if !entry.groups.iter().any(|g| g.eq_ignore_ascii_case(target)) {
                entry.groups.push(target.to_string());
            }
        } else {
            entry.groups.retain(|g| !g.eq_ignore_ascii_case(target));
        }
        entry.ignite = !entry.groups.is_empty();
    }

    /// 判断 Antigravity 指定额度组（如 `"Gemini"` 或 `"Claude / GPT"`）是否已开启自动点火。
    pub fn is_antigravity_group_ignite_enabled(&self, group_display_name: &str) -> bool {
        self.is_cloudcode_group_ignite_enabled("antigravity", group_display_name)
    }

    /// 独立开关 Antigravity 指定额度组（`"Gemini"` / `"Claude / GPT"`）的 5h 窗口自动点火。
    pub fn set_antigravity_group_ignite(&mut self, group_display_name: &str, enabled: bool) {
        self.set_cloudcode_group_ignite("antigravity", group_display_name, enabled);
    }
}

pub fn generate_mcp_bearer_key() -> String {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let mut raw = [0u8; 24];
    raw[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    raw[16..].copy_from_slice(&uuid::Uuid::new_v4().as_bytes()[..8]);
    format!("llmcp_{}", URL_SAFE_NO_PAD.encode(raw))
}

/// 根据识别到的原始套餐标识返回 `(显示套餐名, 默认权重)`。
pub fn plan_display_and_default_weight(provider_id: &str, raw_plan: Option<&str>) -> (String, f64) {
    let cid = canonical_provider_id(provider_id);
    let raw = raw_plan.unwrap_or("").trim();
    if raw.is_empty() {
        return (String::new(), 1.0);
    }
    let lower = raw.to_ascii_lowercase();
    match cid.as_str() {
        "codex" => match lower.as_str() {
            "free" => ("Free".to_string(), 0.1),
            "go" => ("Go".to_string(), 0.1),
            "plus" => ("Plus".to_string(), 1.0),
            "prolite" | "pro $100" => ("Pro $100".to_string(), 5.0),
            "pro" | "pro $200" => ("Pro $200".to_string(), 10.0),
            "promax" | "pro $500" => ("Pro $500".to_string(), 25.0),
            "self_serve_business_prolite" | "business premium" => {
                ("Business Premium".to_string(), 5.0)
            }
            "team" | "self_serve_business_usage_based" => ("Business".to_string(), 1.0),
            "business"
            | "enterprise"
            | "ent26"
            | "enterprise_cbp_automation"
            | "enterprise_cbp_usage_based" => ("Enterprise".to_string(), 1.0),
            "edu" => ("Edu".to_string(), 1.0),
            "edu_plus" | "edu plus" => ("Edu Plus".to_string(), 1.0),
            "edu_pro" | "edu pro" => ("Edu Pro".to_string(), 1.0),
            _ => (raw.to_string(), 1.0),
        },
        "antigravity" => {
            if lower.contains("ultra") || lower.contains("helium") {
                ("Ultra".to_string(), 1.0)
            } else if lower.contains("pro") || lower.contains("premium") {
                ("Pro".to_string(), 1.0)
            } else if lower.contains("enterprise") || lower.contains("standard") {
                ("Enterprise".to_string(), 1.0)
            } else {
                ("Free".to_string(), 1.0)
            }
        }
        "gemini" => {
            if lower.contains("ultra") {
                ("Ultra".to_string(), 1.0)
            } else if lower.contains("pro") {
                ("Pro".to_string(), 1.0)
            } else if lower.contains("lite") {
                ("Lite".to_string(), 1.0)
            } else if lower.contains("expanded") {
                ("Expanded".to_string(), 1.0)
            } else if lower.contains("neon") {
                ("Neon".to_string(), 1.0)
            } else {
                ("Basic".to_string(), 1.0)
            }
        }
        _ => (raw.to_string(), 1.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_monotonic_thresholds_and_weights() {
        let mut cfg = LamplighterConfig {
            notice_threshold: 25.0,
            low_threshold: 60.0,
            critical_threshold: 40.0,
            ..Default::default()
        };
        cfg.account_weights.insert("bad".to_string(), -2.0);
        cfg.account_weights.insert("good".to_string(), 5.0);
        cfg.providers.insert("claude".to_string(), ProviderRuleConfig::default());
        cfg.normalize();

        assert_eq!(cfg.notice_threshold, 25.0);
        assert_eq!(cfg.low_threshold, 25.0);
        assert_eq!(cfg.critical_threshold, 25.0);
        assert!(!cfg.account_weights.contains_key("bad"));
        assert_eq!(cfg.account_weights.get("good"), Some(&5.0));
        assert_eq!(
            cfg.providers.keys().cloned().collect::<Vec<_>>(),
            vec![
                "antigravity".to_string(),
                "codex".to_string(),
                "gemini".to_string()
            ]
        );
    }

    #[test]
    fn maps_codex_and_antigravity_plan_weights() {
        assert_eq!(ISOLATED_CLIENT_IDS, ["codex", "antigravity", "gemini"]);
        assert_eq!(
            plan_display_and_default_weight("codex", Some("pro")),
            ("Pro $200".to_string(), 10.0)
        );
        assert_eq!(
            plan_display_and_default_weight("codex", Some("free")),
            ("Free".to_string(), 0.1)
        );
        assert_eq!(
            plan_display_and_default_weight("antigravity", Some("g1-pro-tier")),
            ("Pro".to_string(), 1.0)
        );
    }

    #[test]
    fn antigravity_gemini_and_claude_gpt_group_ignition_toggle_independently() {
        let mut cfg = LamplighterConfig::default();
        assert!(!cfg.is_antigravity_group_ignite_enabled("Gemini"));
        assert!(!cfg.is_antigravity_group_ignite_enabled("Claude / GPT"));

        cfg.set_antigravity_group_ignite("Claude / GPT", true);
        assert!(!cfg.is_antigravity_group_ignite_enabled("Gemini"));
        assert!(cfg.is_antigravity_group_ignite_enabled("Claude / GPT"));
        assert!(cfg.provider_rule("antigravity").ignite);

        cfg.set_antigravity_group_ignite("Gemini", true);
        assert!(cfg.is_antigravity_group_ignite_enabled("Gemini"));
        assert!(cfg.is_antigravity_group_ignite_enabled("Claude / GPT"));

        cfg.set_antigravity_group_ignite("Claude / GPT", false);
        assert!(cfg.is_antigravity_group_ignite_enabled("Gemini"));
        assert!(!cfg.is_antigravity_group_ignite_enabled("Claude / GPT"));

        cfg.set_antigravity_group_ignite("Gemini", false);
        assert!(!cfg.provider_rule("antigravity").ignite);
    }
}
