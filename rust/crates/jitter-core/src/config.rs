//! 运行配置：默认值、配置文件合并、运行时单例。
//!
//! 与 TypeScript 版（`src/config.ts`）字段一致（camelCase 的 JSON 键）。

use std::path::{Path, PathBuf};
use serde_json::Value as Json;
use std::sync::{OnceLock, RwLock};

use serde::{Deserialize, Serialize};

/// 环境变量：显式覆盖数据库路径（优先级高于配置文件）。
/// 升级交接时也会用它把当前库路径传给新进程。
pub const DB_PATH_ENV: &str = "JITTER_DB_PATH";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppConfig {
    pub port: u16,
    pub host: String,
    pub auto_increment_port: bool,
    pub port_max_attempts: u32,
    pub db_path: String,
    pub log_body_limit_bytes: usize,
    /// 接口调试草稿试跑（`/api/test/run` 的 draft 模式）响应体留存上限。
    /// 独立于正式任务日志的 `logBodyLimitBytes`，默认 4 MiB。
    pub debug_body_limit_bytes: usize,
    pub logs_page_size: i64,
    pub logs_max_page_size: i64,
    /// 0 表示不设超时（界面会提示）。
    pub request_timeout_ms: i64,
    pub log_retention_days: i64,
    pub log_max_rows_per_task: i64,
    pub shutdown_grace_ms: i64,
    pub default_window_minutes: i64,
    pub poll_interval_ms: i64,
    /// 允许的 Host 白名单（内网域名 / 反向代理用）。
    ///
    /// 空 = 不限制：绑定 `0.0.0.0` 时放行任意 IP 与任意合法主机名；
    /// 绑定回环地址时只放行 `localhost` / `127.0.0.1` / `::1`（与旧版一致）。
    /// 想收紧就写具体域名，例如 `["jitter.corp.example.com"]`。
    pub allowed_hosts: Vec<String>,
    /// 会话是否绑定来源 IP。默认 true（用户要求「同一浏览器同一 IP 免输」）。
    ///
    /// 关掉它的典型场景：内网走 NAT、或者前面有反向代理但没开 `trustProxy`，
    /// 所有请求看起来都来自同一个 IP，绑定反而没有意义。
    pub bind_session_to_ip: bool,
    /// 会话 Cookie 是否带 `Secure`。只有走 HTTPS（通常是反代终止 TLS）时才该开。
    pub cookie_secure: bool,
    /// 是否信任 `X-Forwarded-For` 拿客户端 IP。只有在内网、且只有反代能连到本服务时才能开，
    /// 否则任何人都能伪造这个头，IP 绑定就形同虚设。
    pub trust_proxy: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        AppConfig {
            port: 3000,
            host: "127.0.0.1".to_string(),
            auto_increment_port: true,
            port_max_attempts: 100,
            db_path: "data/app.db".to_string(),
            log_body_limit_bytes: 100 * 1024,
            debug_body_limit_bytes: DEFAULT_DEBUG_BODY_LIMIT_BYTES,
            logs_page_size: 50,
            logs_max_page_size: 200,
            request_timeout_ms: 30_000,
            log_retention_days: 30,
            log_max_rows_per_task: 0,
            shutdown_grace_ms: 150,
            default_window_minutes: 5,
            poll_interval_ms: 4000,
            allowed_hosts: Vec::new(),
            bind_session_to_ip: true,
            cookie_secure: false,
            trust_proxy: false,
        }
    }
}

/// 草稿试跑默认响应体留存上限：4 MiB。
pub const DEFAULT_DEBUG_BODY_LIMIT_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(pub String);

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

/// 运行中的配置（宿主进程启动时设置）。
static ACTIVE_CONFIG: OnceLock<RwLock<AppConfig>> = OnceLock::new();

fn slot() -> &'static RwLock<AppConfig> {
    ACTIVE_CONFIG.get_or_init(|| RwLock::new(AppConfig::default()))
}

pub fn get_active_config() -> AppConfig {
    slot().read().expect("config lock").clone()
}

pub fn set_active_config(config: AppConfig) {
    *slot().write().expect("config lock") = config;
}

/// 从 JSON 合并配置；非法值直接报错（与 TS 的 validateFileConfig 等价的最小实现）。
pub fn merge_config(base: &AppConfig, file: &Json) -> Result<AppConfig, ConfigError> {
    let mut merged = base.clone();
    let Some(fields) = file.as_object() else {
        return Err(ConfigError("配置文件根节点必须是 JSON 对象".into()));
    };
    for (key, value) in fields {
        match key.as_str() {
            "port" => {
                let port = value
                    .as_u64()
                    .and_then(|raw| u16::try_from(raw).ok())
                    .filter(|port| *port > 0);
                match port {
                    Some(port) => merged.port = port,
                    None => tracing::warn!(
                        "配置项 \"port\" 无效（必须是 1–65535 的整数），已沿用 {}",
                        merged.port
                    ),
                }
            }
            "host" => {
                if let Some(text) = value.as_str() {
                    merged.host = text.to_string();
                }
            }
            "autoIncrementPort" => merged.auto_increment_port = value.as_bool().unwrap_or(true),
            "portMaxAttempts" => {
                merged.port_max_attempts = value.as_u64().unwrap_or(100) as u32;
            }
            "dbPath" => {
                if let Some(text) = value.as_str() {
                    merged.db_path = text.to_string();
                }
            }
            "logBodyLimitBytes" => {
                merged.log_body_limit_bytes = value.as_u64().unwrap_or(102400) as usize;
            }
            "debugBodyLimitBytes" => match value.as_u64() {
                Some(bytes) => merged.debug_body_limit_bytes = bytes as usize,
                None => tracing::warn!(
                    "配置项 \"debugBodyLimitBytes\" 无效（必须是非负整数），已沿用 {}",
                    merged.debug_body_limit_bytes
                ),
            },
            "logsPageSize" => merged.logs_page_size = value.as_i64().unwrap_or(50),
            "logsMaxPageSize" => merged.logs_max_page_size = value.as_i64().unwrap_or(200),
            "requestTimeoutMs" => merged.request_timeout_ms = value.as_i64().unwrap_or(30_000),
            "logRetentionDays" => merged.log_retention_days = value.as_i64().unwrap_or(30),
            "logMaxRowsPerTask" => merged.log_max_rows_per_task = value.as_i64().unwrap_or(0),
            "shutdownGraceMs" => merged.shutdown_grace_ms = value.as_i64().unwrap_or(150),
            "defaultWindowMinutes" => merged.default_window_minutes = value.as_i64().unwrap_or(5),
            "pollIntervalMs" => merged.poll_interval_ms = value.as_i64().unwrap_or(4000),
            "allowedHosts" => {
                // 非法元素（非字符串）直接忽略，不因为一个手写错误就让服务起不来。
                if let Some(items) = value.as_array() {
                    merged.allowed_hosts = items
                        .iter()
                        .filter_map(|item| item.as_str())
                        .map(|item| item.trim().to_string())
                        .filter(|item| !item.is_empty())
                        .collect();
                }
            }
            "bindSessionToIp" => {
                merged.bind_session_to_ip = value.as_bool().unwrap_or(true);
            }
            "cookieSecure" => merged.cookie_secure = value.as_bool().unwrap_or(false),
            "trustProxy" => merged.trust_proxy = value.as_bool().unwrap_or(false),
            _ => {}
        }
    }
    if merged.logs_max_page_size < merged.logs_page_size {
        return Err(ConfigError("配置项 \"logsMaxPageSize\" 不能小于 \"logsPageSize\"".into()));
    }
    Ok(merged)
}

/// 从磁盘读配置文件（不存在返回默认值）。
pub fn load_config_from(path: &Path) -> Result<Option<AppConfig>, ConfigError> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Ok(None);
    };
    let value: Json = serde_json::from_str(&text)
        .map_err(|error| ConfigError(format!("配置文件不是合法 JSON: {error}")))?;
    Ok(Some(merge_config(&AppConfig::default(), &value)?))
}

/// 配置文件查找顺序：显式 > 环境变量 > 启动目录 > 可执行文件旁。
pub fn find_config_path(explicit: Option<&str>) -> Option<PathBuf> {
    if let Some(value) = explicit.map(str::trim).filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(value));
    }
    if let Ok(value) = std::env::var("JITTER_CONFIG") {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    let mut candidates: Vec<PathBuf> = vec![
        PathBuf::from("jitter.config.json"),
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.join("jitter.config.json")))
            .unwrap_or_default(),
    ];
    candidates.retain(|candidate| candidate.as_os_str().len() > 0 && candidate.exists());
    candidates.into_iter().next()
}

/// 相对路径的基准目录。
///
/// 为什么不按「当前工作目录」算：程序从不同目录启动时 CWD 会变，
/// 同一个相对 dbPath 就会指向不同的库——最典型的就是在源码仓库根目录运行开发版，
/// 直接把用户安装版的 `data/` 当成开发库写进去。
///
/// 规则：
/// - 有配置文件 → 配置文件所在目录；
/// - 没有配置文件 → 可执行文件所在目录（安装版的 `data/` 永远跟着 exe 走，
///   从任何工作目录启动都指向同一个库）；
/// - 都没有 → 当前工作目录。
pub fn base_dir_for(config_path: Option<&Path>) -> PathBuf {
    if let Some(path) = config_path {
        let dir = path.parent().unwrap_or_else(|| Path::new(""));
        return dir_or_cwd(dir);
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .filter(|dir| !dir.as_os_str().is_empty())
    {
        return dir;
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// 空目录或 "." 一律按当前工作目录处理。
fn dir_or_cwd(dir: &Path) -> PathBuf {
    if dir.as_os_str().is_empty() || dir == Path::new(".") {
        return std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    }
    if dir.is_absolute() {
        return dir.to_path_buf();
    }
    std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf())
}

/// 数据库路径归一化：绝对路径原样保留，相对路径按 `base` 解析成绝对路径。
pub fn resolve_db_path_absolute(base: &Path, db_path: &str) -> PathBuf {
    let trimmed = db_path.trim();
    if trimmed.is_empty() {
        return base.join("data").join("app.db");
    }
    let candidate = Path::new(trimmed);
    if candidate.is_absolute() {
        return candidate.to_path_buf();
    }
    if base.is_absolute() {
        return base.join(candidate);
    }
    dir_or_cwd(base).join(candidate)
}

/// 线程安全地更新配置的辅助（测试用）。
pub struct ConfigGuard {
    previous: AppConfig,
}

impl ConfigGuard {
    pub fn set(config: AppConfig) -> ConfigGuard {
        let previous = get_active_config();
        set_active_config(config);
        ConfigGuard { previous }
    }
}

impl Drop for ConfigGuard {
    fn drop(&mut self) {
        set_active_config(self.previous.clone());
    }
}

// 供测试检查合并逻辑。
#[allow(dead_code)]
fn _assert_json_merge(value: &Json) -> Result<AppConfig, ConfigError> {
    merge_config(&AppConfig::default(), value)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 跨平台的可临时目录（Windows / Linux 上都是绝对路径）。
    fn temp_base(name: &str) -> PathBuf {
        std::env::temp_dir().join(name)
    }

    #[test]
    fn invalid_port_keeps_other_config_fields() {
        for port in [
            serde_json::json!(0),
            serde_json::json!(65536),
            serde_json::json!(70000),
            serde_json::json!(-1),
            serde_json::json!("8080"),
        ] {
            let file = serde_json::json!({
                "port": port,
                "host": "0.0.0.0",
                "dbPath": "/data/custom.db"
            });
            let merged = merge_config(&AppConfig::default(), &file).expect("config remains usable");
            assert_eq!(merged.port, AppConfig::default().port);
            assert_eq!(merged.host, "0.0.0.0");
            assert_eq!(merged.db_path, "/data/custom.db");
        }
        let ok = merge_config(&AppConfig::default(), &serde_json::json!({ "port": 8080 }))
            .expect("valid port");
        assert_eq!(ok.port, 8080);
    }

    #[test]
    fn relative_db_path_is_resolved_against_the_base_dir() {
        // 注意：不要用 "D:/xxx" 这种 Windows 盘符写死路径，
        // 在 Linux 上它不是绝对路径，测试会挂在「基准目录」上。
        let base = temp_base("jitter-base");
        let resolved = resolve_db_path_absolute(&base, "data/app.db");
        assert_eq!(
            resolved,
            base.join("data").join("app.db"),
            "相对路径按基准目录解析，不跟当前工作目录走"
        );
    }

    #[test]
    fn absolute_db_path_is_kept_as_is() {
        let absolute = temp_base("jitter-other-app.db");
        let resolved = resolve_db_path_absolute(
            &temp_base("jitter-base"),
            &absolute.to_string_lossy(),
        );
        assert_eq!(resolved, absolute);
    }

    #[test]
    fn empty_db_path_falls_back_to_data_app_db_under_base() {
        let base = temp_base("jitter-base");
        let resolved = resolve_db_path_absolute(&base, "   ");
        assert_eq!(resolved, base.join("data").join("app.db"));
    }

    #[test]
    fn base_dir_follows_the_config_file_location() {
        let dir = temp_base("jitter-config-dir");
        let base = base_dir_for(Some(&dir.join("jitter.config.json")));
        assert_eq!(base, dir);
    }

    #[test]
    fn base_dir_without_config_uses_the_executable_directory() {
        // 没有配置文件时，基准是可执行文件所在目录：安装版的 data/ 永远跟着 exe 走。
        let base = base_dir_for(None);
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));
        if let Some(exe_dir) = exe_dir {
            assert_eq!(base, exe_dir);
        }
    }

    #[test]
    fn base_dir_of_a_bare_config_name_is_the_current_directory() {
        // 配置写在当前目录时，基准也应当是当前目录，而不是 exe 目录。
        let base = base_dir_for(Some(Path::new("jitter.config.json")));
        let cwd = std::env::current_dir().expect("cwd");
        assert_eq!(base, cwd);
    }
}
