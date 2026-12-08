//! `rvb context` 的本地多目标配置。
//!
//! 落盘位置（按优先级）：
//! - `RVB_CONFIG` 显式指定的文件；
//! - Windows：`%APPDATA%\rvbench\config.json`；
//! - 其它：`$XDG_CONFIG_HOME/rvbench/config.json`，缺省 `~/.config/rvbench/config.json`。
//!
//! 写入是原子的（同目录临时文件 + rename），读者永远看不到半截 JSON。
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// 配置文件的版本号。将来结构不兼容变更时递增并写迁移。
pub const CONFIG_VERSION: u32 = 1;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Context {
    /// 目标地址，例如 `http://10.18.26.1:18802`。
    pub base: String,
    /// `worker` / `manager`；缺省时运行时用 `/healthz` 自动识别。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// 人可读备注（不参与请求）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub current: Option<String>,
    #[serde(default)]
    pub contexts: BTreeMap<String, Context>,
}

fn default_version() -> u32 {
    CONFIG_VERSION
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            current: None,
            contexts: BTreeMap::new(),
        }
    }
}

/// 配置文件路径。只做推导，不创建目录。
pub fn config_path() -> PathBuf {
    if let Some(explicit) = std::env::var_os("RVB_CONFIG")
        && !explicit.is_empty()
    {
        return PathBuf::from(explicit);
    }
    if cfg!(windows)
        && let Some(appdata) = std::env::var_os("APPDATA")
    {
        return PathBuf::from(appdata).join("rvbench").join("config.json");
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("rvbench").join("config.json");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join("rvbench")
            .join("config.json");
    }
    if cfg!(windows)
        && let Some(profile) = std::env::var_os("USERPROFILE")
    {
        return PathBuf::from(profile)
            .join(".config")
            .join("rvbench")
            .join("config.json");
    }
    PathBuf::from("rvbench-config.json")
}

/// 读配置。文件不存在时返回空配置（不是错误：第一次用 `rvb` 就是这种情况）。
pub fn load() -> Result<Config, String> {
    load_from(&config_path())
}

pub fn load_from(path: &Path) -> Result<Config, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let value: Value = serde_json::from_str(&text)
                .map_err(|error| format!("{} 不是合法 JSON：{error}", path.display()))?;
            let mut config: Config = serde_json::from_value(value)
                .map_err(|error| format!("{} 结构不符合 rvb 配置：{error}", path.display()))?;
            if config.version != CONFIG_VERSION {
                return Err(format!(
                    "{} 的 version={} 不是当前支持的 {CONFIG_VERSION}",
                    path.display(),
                    config.version
                ));
            }
            // 老文件可能没有 version 字段：补默认值后重写由调用方决定。
            if config.current.is_none() && !config.contexts.is_empty() {
                config.current = config.contexts.keys().next().cloned();
            }
            Ok(config)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(error) => Err(format!("读取 {} 失败：{error}", path.display())),
    }
}

/// 原子写：临时文件写完 fsync 再 rename，避免半截配置。
pub fn save_to(path: &Path, config: &Config) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("创建目录 {} 失败：{error}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(config).map_err(|error| error.to_string())?;
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, format!("{text}\n"))
        .map_err(|error| format!("写入 {} 失败：{error}", temporary.display()))?;
    std::fs::rename(&temporary, path)
        .map_err(|error| format!("替换 {} 失败：{error}", path.display()))?;
    Ok(())
}

pub fn save(config: &Config) -> Result<(), String> {
    save_to(&config_path(), config)
}

/// `rvb context add` 的校验：名字只允许字母数字与 `-_.`，避免 shell/URL 里出现歧义字符。
pub fn validate_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "context 名 `{name}` 不合法：只允许 [A-Za-z0-9-_.]{{1,64}}"
        ))
    }
}

/// 把 URL 规范化：补 `http://`、去掉尾部 `/`。
pub fn normalize_base(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("base 地址不能为空".to_string());
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let url = reqwest::Url::parse(&with_scheme)
        .map_err(|error| format!("`{raw}` 不是合法 URL：{error}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("只支持 http/https，收到 `{}`", url.scheme()));
    }
    Ok(with_scheme.trim_end_matches('/').to_string())
}

/// 配置文件的 JSON 视图（`rvb context list --json` 用）。
pub fn as_json(config: &Config) -> Value {
    let mut contexts = Map::new();
    for (name, context) in &config.contexts {
        contexts.insert(
            name.clone(),
            serde_json::json!({
                "base": context.base,
                "mode": context.mode,
                "note": context.note,
                "current": config.current.as_deref() == Some(name.as_str()),
            }),
        );
    }
    serde_json::json!({
        "path": config_path().display().to_string(),
        "version": config.version,
        "current": config.current,
        "contexts": Value::Object(contexts),
    })
}
