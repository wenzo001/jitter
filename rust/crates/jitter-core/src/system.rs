//! 系统信息与开机自启：与 TypeScript 版 `src/system.ts` 行为对齐。
//!
//! 自启是三平台的纯文件写（Startup 目录 .cmd / LaunchAgents plist /
//! autostart .desktop），不碰注册表、不调 shell。

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

pub const APP_NAME: &str = "Jitter";

pub fn app_version() -> &'static str {
    crate::VERSION
}

fn windows_boot_event_id(xml: &str) -> Option<String> {
    let element = |name: &str| {
        let start = xml.find(&format!("<{name}>"))? + name.len() + 2;
        let end = start + xml.get(start..)?.find(&format!("</{name}>"))?;
        Some(xml.get(start..end)?.trim())
    };
    let record_id = element("EventRecordID")?;
    let timestamp = xml
        .split("SystemTime=\"")
        .nth(1)
        .or_else(|| xml.split("SystemTime='").nth(1))?
        .split(['\'', '"'])
        .next()?;
    if record_id.parse::<u64>().ok()? == 0 || timestamp.is_empty() {
        return None;
    }
    Some(format!("windows-{timestamp}-{record_id}"))
}

#[cfg(windows)]
struct EventHandle(isize);

#[cfg(windows)]
impl Drop for EventHandle {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::EventLog::EvtClose(self.0);
        }
    }
}

#[cfg(windows)]
fn windows_boot_id_from_event_log() -> Option<String> {
    use windows_sys::Win32::System::EventLog::*;
    let path: Vec<u16> = "System\0".encode_utf16().collect();
    let query: Vec<u16> = "*[System[EventID=6005]]\0".encode_utf16().collect();
    unsafe {
        let events = EvtQuery(0, path.as_ptr(), query.as_ptr(), EvtQueryReverseDirection);
        if events == 0 {
            return None;
        }
        let events = EventHandle(events);
        let mut event = 0;
        let mut returned = 0;
        if EvtNext(events.0, 1, &mut event, 1000, 0, &mut returned) == 0 {
            return None;
        }
        let event = EventHandle(event);
        let mut used = 0;
        EvtRender(
            0,
            event.0,
            EvtRenderEventXml,
            0,
            std::ptr::null_mut(),
            &mut used,
            std::ptr::null_mut(),
        );
        if used == 0 {
            return None;
        }
        let mut buffer = vec![0u16; used as usize / 2 + 1];
        if EvtRender(
            0,
            event.0,
            EvtRenderEventXml,
            (buffer.len() * 2) as u32,
            buffer.as_mut_ptr().cast(),
            &mut used,
            std::ptr::null_mut(),
        ) == 0
        {
            return None;
        }
        let xml = String::from_utf16_lossy(&buffer[..(used as usize / 2).saturating_sub(1)]);
        windows_boot_event_id(&xml)
    }
}

pub fn os_boot_id() -> Option<String> {
    #[cfg(windows)]
    {
        // 6005 是 EventLog 服务本次启动写入的系统事件；记录 ID 与时间均不随墙钟修正变化。
        windows_boot_id_from_event_log()
    }
    #[cfg(target_os = "macos")]
    {
        use std::ffi::c_void;
        let mut name: [u8; 14] = *b"kern.boottime\0";
        let mut value: libc::timeval = unsafe { std::mem::zeroed() };
        let mut size = std::mem::size_of::<libc::timeval>();
        let result = unsafe {
            libc::sysctlbyname(
                name.as_mut_ptr().cast(),
                (&mut value as *mut libc::timeval).cast::<c_void>(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if result == 0 {
            return Some(format!("macos-{}-{}", value.tv_sec, value.tv_usec));
        }
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        let text = fs::read_to_string("/proc/stat").ok()?;
        return text.lines().find_map(|line| {
            let value = line.strip_prefix("btime ")?;
            let seconds = value.trim().parse::<i64>().ok()?;
            Some(format!("linux-{seconds}"))
        });
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

/// 平台名（与 TS 版 `process.platform` 一致：win32 / darwin / 其它）。
pub fn platform() -> &'static str {
    match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        _ => "linux",
    }
}

/// 架构名（x64 / arm64，与 TS 版 `process.arch` 一致）。
pub fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        _ => "x64",
    }
}

fn home_dir() -> PathBuf {
    if std::env::consts::OS == "windows" {
        if let Ok(profile) = std::env::var("USERPROFILE") {
            if !profile.trim().is_empty() {
                return PathBuf::from(profile);
            }
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home);
        }
    }
    PathBuf::from(".")
}

fn env_or(env_key: &str, fallback: PathBuf) -> PathBuf {
    match std::env::var(env_key) {
        Ok(value) if !value.trim().is_empty() => PathBuf::from(value),
        _ => fallback,
    }
}

/// 安装后的可执行文件位置（本机运行的原生二进制总是能拿到）。
pub fn get_binary_path() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

/// 配置文件 / 数据库所在目录。
///
/// **按实例隔离**：生产实例是 `%APPDATA%\Jitter`（与旧版一致），
/// 开发实例是 `%APPDATA%\Jitter\Jitter-dev`。见 [`crate::instance`]。
pub fn get_config_dir() -> PathBuf {
    crate::instance::instance_config_dir()
}

/// 用户数据目录（与配置目录同构，仅为对齐 TS 版 SystemInfo 的语义）。
pub fn get_user_data_dir() -> PathBuf {
    match std::env::consts::OS {
        "windows" => {
            env_or("LOCALAPPDATA", home_dir().join("AppData").join("Local")).join(APP_NAME)
        }
        "macos" => home_dir()
            .join("Library")
            .join("Application Support")
            .join(APP_NAME),
        _ => env_or("XDG_DATA_HOME", home_dir().join(".local").join("share")).join("jitter"),
    }
}

// ---------------------------------------------------------------------------
// 开机自启
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartEntry {
    pub path: PathBuf,
    pub content: String,
}

/// 自启注册项是输入的纯函数（三平台都可单测，不碰真实系统）。
///
/// 默认实例（生产）的注册项与旧版逐字节相同。
pub fn build_autostart_entry(
    platform: &str,
    binary_path: &str,
    home: &str,
    app_data: Option<&str>,
    xdg_config_home: Option<&str>,
) -> AutostartEntry {
    build_autostart_entry_for(
        platform,
        binary_path,
        home,
        app_data,
        xdg_config_home,
        crate::instance::DEFAULT_INSTANCE,
    )
}

/// 自启注册项（按实例区分）。
///
/// 不同实例注册**不同的文件**，所以开发实例点「开机自启」不会覆盖生产实例的注册项。
/// - Windows：`Jitter.cmd` / `Jitter-dev.cmd`
/// - macOS：`com.jitter.app.plist` / `com.jitter-dev.app.plist`
/// - Linux：`jitter.desktop` / `jitter-dev.desktop`
pub fn build_autostart_entry_for(
    platform: &str,
    binary_path: &str,
    home: &str,
    app_data: Option<&str>,
    xdg_config_home: Option<&str>,
    instance: &str,
) -> AutostartEntry {
    build_autostart_entry_for_with_env(
        platform,
        binary_path,
        home,
        app_data,
        xdg_config_home,
        instance,
        &[(crate::instance::INSTANCE_ENV, instance)],
    )
}

pub fn build_autostart_entry_for_with_env(
    platform: &str,
    binary_path: &str,
    home: &str,
    app_data: Option<&str>,
    xdg_config_home: Option<&str>,
    instance: &str,
    environment: &[(&str, &str)],
) -> AutostartEntry {
    let home_path = Path::new(home);
    // 注册项的 id 与文件名按实例区分：生产沿用旧名，开发用带后缀的名字。
    let autostart_id = crate::instance::autostart_id_for(instance);
    let file_stem = crate::instance::autostart_file_stem_for(instance);

    // 自启条目必须固定工作目录：否则从 Startup 目录启动时，相对的
    // data/app.db 会落到别处，和手动启动的数据分叉。
    // 这里按「目标平台」的路径语义取目录（纯函数要能跨平台模拟）。
    let work_dir = if platform == "win32" {
        binary_path
            .rfind(['\\', '/'])
            .map(|idx| binary_path[..idx].to_string())
            .unwrap_or_default()
    } else {
        binary_path
            .rfind('/')
            .map(|idx| binary_path[..idx].to_string())
            .unwrap_or_default()
    };

    if platform == "win32" {
        let app_data = app_data
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_path.join("AppData").join("Roaming"));
        let path = app_data
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("Startup")
            .join(format!("{file_stem}.cmd"));
        let instance = crate::instance::normalize_instance_name(instance);
        let mut env_lines = String::new();
        let mut valid = true;
        let mut seen_instance = false;
        for (key, value) in environment {
            if !matches!(
                *key,
                "JITTER_INSTANCE" | "JITTER_DB_PATH" | "PORT" | "JITTER_CONFIG"
            ) {
                continue;
            }
            seen_instance |= *key == "JITTER_INSTANCE";
            if value.contains(['"', '\r', '\n', '%', '!', '^', '&', '|', '<', '>']) {
                valid = false;
                break;
            }
            env_lines.push_str(&format!("set \"{key}={value}\"\r\n"));
        }
        if !seen_instance {
            env_lines.push_str(&format!("set \"JITTER_INSTANCE={instance}\"\r\n"));
        }
        if !valid {
            let path = home_path
                .join("Microsoft/Windows/Start Menu/Programs/Startup")
                .join(format!("{file_stem}.cmd"));
            return AutostartEntry {
                path,
                content: "@echo off\r\nexit /b 1\r\n".to_string(),
            };
        }
        // `/D` 把工作目录钉在程序所在目录。
        // 两个坑都在开机阶段才暴露：
        // 1. 文件是 UTF-8，而中文系统控制台默认 GBK(936)，中文路径会解析失败；
        // 2. 目标盘（如 D:）可能还没挂载好，直接 start 会弹「找不到文件」。
        // 所以必须**先切 65001 再写任何非 ASCII 内容**（尤其是 env_lines 里的
        // `JITTER_DB_PATH`——曾经它在 chcp 之前，被 cmd 按 GBK 误解成
        // `D:\涓嬭浇\...`，程序重启后打开另一份旧库，看起来就像任务丢了）。
        // 然后等最多约 30 秒；仍不存在就安静退出。
        let content = format!(
            "@echo off\r\nchcp 65001 >nul\r\n{env_lines}\
rem Wait for the drive/path to become ready at logon (up to ~30s).\r\n\
set \"exe={binary_path}\"\r\n\
for /L %%i in (1,1,15) do (\r\n\
  if exist \"%exe%\" goto run\r\n\
  ping -n 3 127.0.0.1 >nul\r\n\
)\r\n\
exit /b 0\r\n\
:run\r\n\
start \"\" /D \"{work_dir}\" \"%exe%\" --background\r\n"
        );
        return AutostartEntry { path, content };
    }

    if platform == "darwin" {
        let environment = autostart_environment(environment);
        let environment_xml = environment
            .iter()
            .map(|(key, value)| {
                format!(
                    "  <key>{}</key>\n  <string>{}</string>\n",
                    xml_escape(key),
                    xml_escape(value)
                )
            })
            .collect::<String>();
        let path = home_path
            .join("Library")
            .join("LaunchAgents")
            .join(format!("com.{autostart_id}.app.plist"));
        let content = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n\
<dict>\n\
  <key>Label</key>\n\
  <string>com.{autostart_id}.app</string>\n\
  <key>ProgramArguments</key>\n\
  <array>\n\
    <string>{binary_path}</string>\n\
    <string>--background</string>\n\
  </array>\n\
  <key>WorkingDirectory</key>\n\
  <string>{work_dir}</string>\n\
  <key>RunAtLoad</key>\n\
  <true/>\n\
  <key>EnvironmentVariables</key>\n\
  <dict>\n{environment_xml}  </dict>\n\
  <key>KeepAlive</key>\n\
  <false/>\n\
</dict>\n\
</plist>\n"
        );
        return AutostartEntry { path, content };
    }

    let xdg = xdg_config_home
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_path.join(".config"));
    let environment = autostart_environment(environment);
    let env_text = environment
        .iter()
        .map(|(key, value)| format!("{}={} ", key, desktop_quote(value)))
        .collect::<String>();
    let path = xdg
        .join("autostart")
        .join(format!("{autostart_id}.desktop"));
    let content = format!(
        "[Desktop Entry]\n\
Type=Application\n\
Name={APP_NAME}\n\
Exec=env {env_text}\"{binary_path}\" --background\n\
Path={work_dir}\n\
Terminal=false\n\
X-GNOME-Autostart-enabled=true\n"
    );
    AutostartEntry { path, content }
}

fn env_value(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn autostart_environment(environment: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut seen_instance = false;
    for (key, value) in environment {
        if !matches!(
            *key,
            "JITTER_INSTANCE" | "JITTER_DB_PATH" | "PORT" | "JITTER_CONFIG"
        ) || value.contains(['\r', '\n'])
        {
            continue;
        }
        seen_instance |= *key == "JITTER_INSTANCE";
        out.push(((*key).to_string(), (*value).to_string()));
    }
    if !seen_instance {
        out.push((crate::instance::INSTANCE_ENV.to_string(), String::new()));
    }
    out
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn desktop_quote(value: &str) -> String {
    let mut out = String::from("\"");
    for ch in value.chars() {
        if matches!(ch, '"' | '\\' | '`' | '$') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

fn current_autostart_entry_owned() -> AutostartEntry {
    let home = home_dir();
    let instance = crate::instance::instance_name();
    let mut environment: Vec<(&str, String)> =
        vec![(crate::instance::INSTANCE_ENV, instance.clone())];
    for key in ["JITTER_DB_PATH", "PORT", "JITTER_CONFIG"] {
        if let Some(value) = env_value(key) {
            environment.push((key, value));
        }
    }
    let environment: Vec<(&str, &str)> = environment
        .iter()
        .map(|(key, value)| (*key, value.as_str()))
        .collect();
    build_autostart_entry_for_with_env(
        platform(),
        &get_binary_path()
            .unwrap_or_else(|| PathBuf::from("jitter"))
            .to_string_lossy(),
        &home.to_string_lossy(),
        env_value("APPDATA").as_deref(),
        env_value("XDG_CONFIG_HOME").as_deref(),
        &instance,
        &environment,
    )
}

/// 自启注册文件的位置（当前机器）。
pub fn get_autostart_path() -> PathBuf {
    current_autostart_entry_owned().path
}

/// 当前是否已注册开机自启。
pub fn is_autostart_enabled() -> bool {
    let entry = current_autostart_entry_owned();
    fs::read_to_string(&entry.path).is_ok_and(|content| !content.trim().is_empty())
}

/// 注册 / 取消注册开机自启（纯文件写）。
pub fn set_autostart(enabled: bool) -> Result<(), String> {
    let entry = current_autostart_entry_owned();
    if !enabled {
        return remove_autostart_file_with(&entry.path, |path| fs::remove_file(path));
    }
    if let Some(parent) = entry.path.parent() {
        if let Err(error) = fs::create_dir_all(parent) {
            return Err(error.to_string());
        }
    }
    fs::write(&entry.path, entry.content).map_err(|error| error.to_string())
}

pub fn remove_autostart_file_with(
    path: &Path,
    remove: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<(), String> {
    match remove(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("关闭开机自启失败 {}: {error}", path.display())),
    }
}

// ---------------------------------------------------------------------------
// 系统信息
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct SystemInfo {
    pub name: &'static str,
    pub version: String,
    /// 当前实例名（`prod` / `dev` / …）。界面用它显示「这是哪个实例」。
    pub instance: String,
    /// 是否是默认（生产）实例。
    pub default_instance: bool,
    pub platform: String,
    pub arch: String,
    pub compiled: bool,
    pub binary_path: String,
    pub install_dir: String,
    pub config_dir: String,
    pub db_path: String,
    pub autostart: bool,
    pub autostart_path: String,
    pub url: String,
    pub port: u16,
}

/// 设置页展示的全部安装信息。
pub fn get_system_info(port: u16, db_path: &str) -> SystemInfo {
    let binary = get_binary_path();
    let install_dir = binary
        .as_ref()
        .and_then(|path| path.parent())
        .map(|dir| dir.to_string_lossy().to_string())
        .unwrap_or_default();
    SystemInfo {
        name: APP_NAME,
        version: app_version().to_string(),
        instance: crate::instance::instance_name(),
        default_instance: crate::instance::is_default_instance(),
        platform: platform().to_string(),
        arch: arch().to_string(),
        compiled: true,
        binary_path: binary
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default(),
        install_dir,
        config_dir: get_config_dir().to_string_lossy().to_string(),
        db_path: db_path.to_string(),
        autostart: is_autostart_enabled(),
        autostart_path: get_autostart_path().to_string_lossy().to_string(),
        url: format!("http://127.0.0.1:{port}"),
        port,
    }
}

#[cfg(test)]
mod boot_id_tests {
    use super::windows_boot_event_id;

    fn event(record: u64, timestamp: &str) -> String {
        format!(
            "<Event><System><EventID>6005</EventID><EventRecordID>{record}</EventRecordID><TimeCreated SystemTime='{timestamp}'/></System></Event>"
        )
    }

    #[test]
    fn windows_boot_id_is_stable_across_process_restarts_and_clock_adjustments() {
        let first = event(42, "2026-11-29T10:00:00.1234567Z");
        let second = event(42, "2026-11-29T10:00:00.1234567Z");
        assert_eq!(
            windows_boot_event_id(&first),
            windows_boot_event_id(&second)
        );
    }

    #[test]
    fn windows_boot_id_changes_after_a_same_minute_reboot() {
        let first = event(42, "2026-11-29T10:00:00.1234567Z");
        let second = event(43, "2026-11-29T10:00:30.1234567Z");
        assert_ne!(
            windows_boot_event_id(&first),
            windows_boot_event_id(&second)
        );
    }

    #[test]
    fn missing_boot_event_fails_closed() {
        assert!(windows_boot_event_id("<Event><System /></Event>").is_none());
        assert!(windows_boot_event_id(&event(0, "2026-11-29T10:00:00Z")).is_none());
    }
}
