//! 标准 SemVer 2.0 解析、优先级排序与宿主三维兼容性评估（零外部依赖）。

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};

use serde::{Deserialize, Serialize};

/// SemVer 2.0 预发布标识符单段（`Numeric` 优先级低于 `AlphaNumeric`）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PreReleaseId {
    Numeric(u64),
    AlphaNumeric(String),
}

impl Ord for PreReleaseId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::AlphaNumeric(a), Self::AlphaNumeric(b)) => a.cmp(b),
            // SemVer 2.0 §11.4.1: 纯数字标识符优先级始终低于含字母/连字符的标识符
            (Self::Numeric(_), Self::AlphaNumeric(_)) => Ordering::Less,
            (Self::AlphaNumeric(_), Self::Numeric(_)) => Ordering::Greater,
        }
    }
}

impl PartialOrd for PreReleaseId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for PreReleaseId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Numeric(n) => write!(f, "{n}"),
            Self::AlphaNumeric(s) => f.write_str(s),
        }
    }
}

/// 标准 SemVer 2.0 版本号（`MAJOR.MINOR.PATCH[-PRERELEASE][+BUILD]`）。
///
/// 根据 SemVer 2.0 §10 / §11，`+build` 元数据不参与版本相等性与大小优先级比较。
#[derive(Debug, Clone)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<PreReleaseId>,
    pub build: Option<String>,
}

impl PartialEq for SemVer {
    fn eq(&self, other: &Self) -> bool {
        self.major == other.major
            && self.minor == other.minor
            && self.patch == other.patch
            && self.pre == other.pre
    }
}

impl Eq for SemVer {}

impl Hash for SemVer {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.major.hash(state);
        self.minor.hash(state);
        self.patch.hash(state);
        self.pre.hash(state);
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch)) {
            Ordering::Equal => {}
            ord => return ord,
        }
        match (self.pre.is_empty(), other.pre.is_empty()) {
            (true, true) => Ordering::Equal,
            // 正式版优先级高于同主次补丁号的预发布版
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => self.pre.cmp(&other.pre),
        }
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            f.write_str("-")?;
            for (idx, seg) in self.pre.iter().enumerate() {
                if idx > 0 {
                    f.write_str(".")?;
                }
                write!(f, "{seg}")?;
            }
        }
        if let Some(ref b) = self.build {
            write!(f, "+{b}")?;
        }
        Ok(())
    }
}

fn parse_strict_numeric_core(seg: &str, field: &str) -> Result<u64, String> {
    if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("SemVer `{field}` 段必须为非负整数: `{seg}`"));
    }
    if seg.len() > 1 && seg.starts_with('0') {
        return Err(format!("SemVer `{field}` 段不允许包含前导零: `{seg}`"));
    }
    seg.parse::<u64>()
        .map_err(|_| format!("SemVer `{field}` 段超出整数上限: `{seg}`"))
}

fn is_valid_ident_chars(seg: &str) -> bool {
    !seg.is_empty()
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl SemVer {
    /// 严格遵循 SemVer 2.0 规范解析（拒绝前导 `v`、前导零与非法字符）。
    pub fn parse_strict(raw: &str) -> Result<Self, String> {
        if raw.is_empty() {
            return Err("版本号不能为空".to_string());
        }
        if raw.trim() != raw {
            return Err(format!("版本号包含首尾空白字符: `{raw}`"));
        }

        let (without_build, build) = match raw.split_once('+') {
            Some((lhs, rhs)) => {
                if rhs.is_empty() || !rhs.split('.').all(is_valid_ident_chars) {
                    return Err(format!("SemVer `+build` 元数据格式非法: `{rhs}`"));
                }
                (lhs, Some(rhs.to_string()))
            }
            None => (raw, None),
        };

        let (core_part, pre) = match without_build.split_once('-') {
            Some((lhs, rhs)) => {
                if rhs.is_empty() {
                    return Err("SemVer 预发布标识不能为空".to_string());
                }
                let mut ids = Vec::new();
                for seg in rhs.split('.') {
                    if !is_valid_ident_chars(seg) {
                        return Err(format!("SemVer 预发布段非法: `{seg}`"));
                    }
                    if seg.bytes().all(|b| b.is_ascii_digit()) {
                        if seg.len() > 1 && seg.starts_with('0') {
                            return Err(format!("SemVer 数字预发布段不允许包含前导零: `{seg}`"));
                        }
                        let num = seg
                            .parse::<u64>()
                            .map_err(|_| format!("SemVer 数字预发布段溢出: `{seg}`"))?;
                        ids.push(PreReleaseId::Numeric(num));
                    } else {
                        ids.push(PreReleaseId::AlphaNumeric(seg.to_string()));
                    }
                }
                (lhs, ids)
            }
            None => (without_build, Vec::new()),
        };

        let mut core_iter = core_part.split('.');
        let major_raw = core_iter
            .next()
            .ok_or_else(|| format!("缺少 major 版本段: `{raw}`"))?;
        let minor_raw = core_iter
            .next()
            .ok_or_else(|| format!("缺少 minor 版本段: `{raw}`"))?;
        let patch_raw = core_iter
            .next()
            .ok_or_else(|| format!("缺少 patch 版本段: `{raw}`"))?;
        if core_iter.next().is_some() {
            return Err(format!("SemVer 核心版本段必须严格为 3 段: `{core_part}`"));
        }

        Ok(Self {
            major: parse_strict_numeric_core(major_raw, "major")?,
            minor: parse_strict_numeric_core(minor_raw, "minor")?,
            patch: parse_strict_numeric_core(patch_raw, "patch")?,
            pre,
            build,
        })
    }

    /// 宽容解析外部输入（兼容首尾空白与可选 `v`/`V` 前缀）。
    pub fn parse_lenient(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let stripped = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        Self::parse_strict(stripped).ok()
    }
}

/// 判断候选版本 `candidate` 是否严格新于当前已安装版本 `installed`（按 SemVer 2.0 优先级比较，忽略 `+build`）。
pub fn is_semver_newer(installed: &str, candidate: &str) -> bool {
    match (
        SemVer::parse_lenient(installed),
        SemVer::parse_lenient(candidate),
    ) {
        (Some(inst), Some(cand)) => cand > inst,
        _ => false,
    }
}

/// 插件与当前 Swivox 宿主的三维兼容性评估结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PluginHostCompatibility {
    #[default]
    Compatible,
    #[serde(rename_all = "camelCase")]
    RequiresHostUpgrade {
        required_min: String,
        current_host: String,
    },
    #[serde(rename_all = "camelCase")]
    ExceedsMaxHost {
        supported_max: String,
        current_host: String,
    },
    #[serde(rename_all = "camelCase")]
    UnsupportedApiVersion {
        plugin_api: u32,
        host_api: u32,
    },
}

impl PluginHostCompatibility {
    pub fn is_compatible(&self) -> bool {
        matches!(self, Self::Compatible)
    }
}

/// 综合评估插件协议版本（`apiVersion`）、最低主体版本（`minHostVersion`）与最高主体版本（`maxHostVersion`）。
pub fn evaluate_host_compatibility(
    host_version: &str,
    host_api_version: u32,
    plugin_api_version: u32,
    min_host_version: Option<&str>,
    max_host_version: Option<&str>,
) -> PluginHostCompatibility {
    if plugin_api_version != host_api_version {
        return PluginHostCompatibility::UnsupportedApiVersion {
            plugin_api: plugin_api_version,
            host_api: host_api_version,
        };
    }

    let clean_host = host_version
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    let Some(host_sem) = SemVer::parse_lenient(&clean_host) else {
        return PluginHostCompatibility::Compatible;
    };

    if let Some(min_raw) = min_host_version.map(str::trim).filter(|s| !s.is_empty()) {
        let clean_min = min_raw.trim_start_matches(['v', 'V']);
        match SemVer::parse_lenient(clean_min) {
            Some(min_sem) if host_sem < min_sem => {
                return PluginHostCompatibility::RequiresHostUpgrade {
                    required_min: clean_min.to_string(),
                    current_host: clean_host,
                };
            }
            None => {
                return PluginHostCompatibility::RequiresHostUpgrade {
                    required_min: clean_min.to_string(),
                    current_host: clean_host,
                };
            }
            _ => {}
        }
    }

    if let Some(max_raw) = max_host_version.map(str::trim).filter(|s| !s.is_empty()) {
        let clean_max = max_raw.trim_start_matches(['v', 'V']);
        match SemVer::parse_lenient(clean_max) {
            Some(max_sem) if host_sem > max_sem => {
                return PluginHostCompatibility::ExceedsMaxHost {
                    supported_max: clean_max.to_string(),
                    current_host: clean_host,
                };
            }
            None => {
                return PluginHostCompatibility::ExceedsMaxHost {
                    supported_max: clean_max.to_string(),
                    current_host: clean_host,
                };
            }
            _ => {}
        }
    }

    PluginHostCompatibility::Compatible
}
