//! Jitter 可执行程序：HTTP 服务 + 调度器 + 托盘。
//!
//! 前端静态文件直接嵌入二进制，产物是单文件应用。
//! 发布版隐藏控制台窗口：托盘是唯一入口（开发版保留控制台看日志）。
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod api;
mod auth;
mod content_migration;
mod probe_cli;
mod runtime;
mod scheduler;
mod service;
mod tray;

use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use tracing_subscriber::prelude::*;
use tracing_subscriber::EnvFilter;

pub static ACTUAL_PORT: AtomicU16 = AtomicU16::new(0);
/// 实际监听地址（绑定具体非回环 IP 时，本机控制请求的来源地址会等于它）。
pub static ACTUAL_BOUND_IP: OnceLock<std::net::IpAddr> = OnceLock::new();

/// 退出信号：网页「退出应用」按钮与托盘菜单共用一条关停路径。
static QUIT: OnceLock<CancellationToken> = OnceLock::new();

pub fn quit_token() -> &'static CancellationToken {
    QUIT.get_or_init(CancellationToken::new)
}

/// 命令行参数（服务器部署用）。
///
/// 优先级：命令行 > 环境变量 > 配置文件 > 内置默认值。
/// 为什么服务器上要命令行：systemd 的 `ExecStart` 里一眼能看见端口，
/// 比「去翻某个配置文件里的 port 字段」少一个会出错的环节。
#[derive(Debug, Default, Clone)]
struct CliOptions {
    port: Option<u16>,
    host: Option<String>,
}

/// 取参数值：支持 `--port 8080` 与 `--port=8080` 两种写法。
fn take_cli_value(
    args: &[String],
    index: &mut usize,
    inline: Option<&str>,
    name: &str,
) -> Result<String, String> {
    if let Some(value) = inline {
        return Ok(value.to_string());
    }
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| format!("{name} 后面缺少数值"))
}

/// 解析 `--port <u16>` / `--host <addr>`；两种写法都认（`--port 8080`、`--port=8080`）。
///
/// 非法值直接报错退出，不静默回落：服务器上「我明明写了 --port 8080」比
/// 「悄悄跑在 3000」重要得多。
fn parse_cli_options(args: &[String]) -> Result<CliOptions, String> {
    let mut options = CliOptions::default();
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg, None),
        };
        match name {
            "--port" | "-p" => {
                let raw = take_cli_value(args, &mut index, inline, "--port")?;
                let port = raw
                    .trim()
                    .parse::<u16>()
                    .map_err(|_| format!("端口必须是 1–65535 之间的整数，收到：{raw}"))?;
                if port == 0 {
                    return Err("端口不能是 0".to_string());
                }
                options.port = Some(port);
            }
            "--host" | "-H" => {
                let raw = take_cli_value(args, &mut index, inline, "--host")?;
                let host = raw.trim().to_string();
                if host.is_empty() {
                    return Err("--host 不能为空".to_string());
                }
                options.host = Some(host);
            }
            // 开机自启模板（Windows / macOS / Linux）会带上这个兼容参数。
            "--background" if inline.is_none() => {}
            other => return Err(format!("未知参数：{other}")),
        }
        index += 1;
    }
    Ok(options)
}

/// 环境变量覆盖配置（PORT / HOST / JITTER_DB_PATH），优先级高于配置文件。
fn apply_env_overrides(config: &mut jitter_core::config::AppConfig) {
    if let Ok(value) = std::env::var("PORT") {
        if let Ok(port) = value.trim().parse::<u16>() {
            config.port = port;
        }
    }
    if let Ok(value) = std::env::var("HOST") {
        let host = value.trim().to_string();
        if !host.is_empty() {
            config.host = host;
        }
    }
    if let Ok(value) = std::env::var(jitter_core::config::DB_PATH_ENV) {
        let db_path = value.trim().to_string();
        if !db_path.is_empty() {
            config.db_path = db_path;
        }
    }
}

/// 修复启动环境里被 `.cmd` 代码页写坏的路径（`JITTER_DB_PATH` / `JITTER_CONFIG`）。
///
/// 旧版自启脚本把 UTF-8 中文路径写在 `chcp 65001` 之前，cmd 按 OEM 代码页
/// 读成乱码后传给进程。这里把乱码还原，并**同步改回进程环境变量**：
/// 后续启动流程会把环境里的值重新写进 `Jitter.cmd` / `jitter.lastdb.json`，
/// 不改回去的话下一次启动又会被写坏。说明文字留给日志初始化后输出。
fn repair_env_path_encoding(key: &str, notes: &mut Vec<String>) {
    let Ok(value) = std::env::var(key) else {
        return;
    };
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.is_ascii() {
        return;
    }
    let Some(details) = jitter_core::windows_path::repair_mojibake_path_with_details(trimmed) else {
        return;
    };
    let repaired = details.path.to_string_lossy().to_string();
    let mut retained: Vec<String> = Vec::new();
    if key == jitter_core::config::DB_PATH_ENV {
        // 原始值（gen-1 时）和还原链上被跳过的旧库（gen-2 时是中间的 gen-1）
        // 都仍然留在磁盘上；提示用户它们没有被删掉。
        if std::path::Path::new(trimmed).is_file() {
            retained.push(trimmed.to_string());
        }
        for candidate in &details.existing {
            if candidate != &details.path {
                let text = candidate.to_string_lossy().to_string();
                if !retained.contains(&text) {
                    retained.push(text);
                }
            }
        }
    }
    std::env::set_var(key, &repaired);
    notes.push(format!(
        "检测到 {key} 是开机自启批处理代码页错位产生的乱码路径（{trimmed}），已还原为 {repaired}{}",
        if retained.is_empty() {
            String::new()
        } else {
            format!(
                "；原数据库文件仍保留在 {}（未删除），如果里面有你后来改过的任务，请先备份再核对",
                retained.join("、")
            )
        }
    ));
}

/// 还原乱码路径；不适用（ASCII / 相对路径 / 没有存在的候选）时原样返回。
fn repaired_or_raw_path(raw: &str) -> std::path::PathBuf {
    jitter_core::windows_path::repair_mojibake_path(raw)
        .unwrap_or_else(|| std::path::PathBuf::from(raw))
}

/// 命令行覆盖（最高优先级）。
fn apply_cli_overrides(config: &mut jitter_core::config::AppConfig, options: &CliOptions) {
    if let Some(port) = options.port {
        config.port = port;
        // 显式指定端口时不再自动顺延：服务器上「端口被占就换一个」是最难排查的故障。
        config.auto_increment_port = false;
    }
    if let Some(host) = options.host.as_ref() {
        config.host = host.clone();
    }
}

/// 初始化日志：控制台 + 按天轮转的文件。
///
/// 发布版没有控制台窗口，日志文件是唯一能查问题的线索，必须写。
fn init_tracing(log_dir: &std::path::Path) {
    let file_writer = jitter_core::logging::DailyLogWriter::new(
        log_dir.to_path_buf(),
        jitter_core::logging::retention_days_from_env(),
    );
    // RUST_LOG 由标准 EnvFilter 解析（支持级别、目标前缀、span 过滤）。
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    // 控制台与文件各一份；文件写入失败不能影响服务启动。
    let console = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stdout)
        .with_target(false)
        .with_ansi(false);
    let file = tracing_subscriber::fmt::layer()
        .with_writer(file_writer)
        .with_target(false)
        .with_ansi(false);
    // 过滤器放在最外层，两层共用；注册失败时忽略（已经初始化过的情况）。
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(console)
        .with(file)
        .try_init();
}

/// panic 兜底：记录到日志文件 + 控制台，绝不让 panic 静默消失。
///
/// 配合 release 的 `panic = "unwind"`，panic 只结束当前连接/任务，
/// 进程继续服务其它功能。
fn install_panic_hook(log_dir: &std::path::Path) {
    let dir = log_dir.to_path_buf();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|value| format!("{}:{}", value.file(), value.line()))
            .unwrap_or_else(|| "未知位置".to_string());
        let message = match info.payload().downcast_ref::<&str>() {
            Some(text) => (*text).to_string(),
            None => match info.payload().downcast_ref::<String>() {
                Some(text) => text.clone(),
                None => "未知 panic".to_string(),
            },
        };
        let line = format!(
            "[{}] PANIC {message}（{location}）",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
        );
        eprintln!("{line}");
        jitter_core::logging::append_line(&dir, &line);
    }));
}

/// 启动失败：写日志 + 弹窗告诉用户怎么办（发布版没有控制台，弹窗是唯一出口）。
fn fatal_exit(log_dir: &std::path::Path, message: &str) -> ! {
    let line = format!(
        "[{}] 启动失败：{message}",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
    );
    eprintln!("{line}");
    jitter_core::logging::append_line(log_dir, &line);
    show_fatal_dialog(log_dir, message);
    std::process::exit(1);
}

/// 致命错误的用户提示：Windows 用系统弹窗，其它平台写 stderr。
fn show_fatal_dialog(log_dir: &std::path::Path, message: &str) {
    let hint = format!(
        "Jitter 启动失败：\n\n{message}\n\n请检查：\n\
         1) 数据库文件是否被占用或无写入权限（路径：{}）\n\
         2) 配置文件是否合法（jitter.config.json）\n\
         3) 端口是否被其它程序占用\n\n\
         完整日志见：{}",
        jitter_core::config::get_active_config().db_path,
        log_dir
            .join(jitter_core::logging::file_name_for(
                &jitter_core::logging::today_stamp(now_ms()),
            ))
            .display()
    );
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            MessageBoxW, MB_ICONERROR, MB_OK, MB_TOPMOST,
        };
        let wide: Vec<u16> = hint.encode_utf16().chain(std::iter::once(0)).collect();
        let title: Vec<u16> = "Jitter 启动失败"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                wide.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR | MB_TOPMOST,
            );
        }
    }
    #[cfg(not(windows))]
    {
        eprintln!("{hint}");
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_millis() as i64)
        .unwrap_or(0)
}

/// 删除一天前的 `jitter-update-*` 临时目录（尽力而为，失败忽略）。
fn cleanup_stale_update_dirs() {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    let one_day = std::time::Duration::from_secs(24 * 60 * 60);
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("jitter-update-") {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .map(|age| age > one_day)
            .unwrap_or(false);
        if stale {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

// ---------------------------------------------------------------------------
// 单实例：重复启动只会唤醒已有实例的页面，绝不再起第二个调度器。
// ---------------------------------------------------------------------------

/// 启动时写 runtime v2 身份文件（原子替换）并发布进程内身份，
/// 供第二实例 / 托盘 / 页面激活协议核对。
fn write_runtime_file(port: u16, db_path: &str, host: &str) {
    runtime::publish_runtime_file(port, db_path, host);
}

/// 退出时删除 runtime 文件；身份（nonce/pid/startTime）不符就不动它。
fn remove_runtime_file() {
    match runtime::remove_published_runtime_file() {
        runtime::RemoveOutcome::Removed | runtime::RemoveOutcome::Missing => {}
        other => tracing::warn!("runtime 文件未删除（身份校验）: {other:?}"),
    }
}

/// 唤醒已运行实例：读 runtime → 健康 + 完整身份核对 → activate，
/// 只有没有任何页面 ack 时才回退 OS opener。绝不按默认端口猜测。
fn open_existing_instance() -> bool {
    runtime::handoff_to_existing_instance(open_url)
}

/// OS 层打开 URL（唯一的 opener 出口）。
fn open_url(url: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("cmd")
            .args(["/c", "start", "", url])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let opener = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let _ = std::process::Command::new(opener).arg(url).spawn();
    }
}

/// 第二实例的交接：handoff 走阻塞 HTTP，挪到 blocking 线程并给总预算。
async fn handoff_to_existing_instance() -> bool {
    match tokio::time::timeout(
        Duration::from_millis(ACK_HANDOFF_BUDGET_MS),
        tokio::task::spawn_blocking(open_existing_instance),
    )
    .await
    {
        Ok(Ok(handled)) => handled,
        Ok(Err(error)) => {
            tracing::warn!("已有实例交接任务异常：{error}");
            false
        }
        Err(_) => {
            tracing::warn!("已有实例交接超时（{ACK_HANDOFF_BUDGET_MS} ms）");
            false
        }
    }
}

const ACK_HANDOFF_BUDGET_MS: u64 = 4_000;

/// 抢一个命名互斥体；返回 false 表示已有实例在运行。
///
/// 互斥体名**按实例区分**（`Local\JitterSingleInstance-prod` / `-dev`），
/// 所以不同实例各自互斥、实例之间互不干扰。当前实例 mutex 的命名与
/// 创建方式逐字节保持不变；这里额外只读探测旧版（未分实例）二进制的
/// `Local\JitterSingleInstance`：旧句柄命中说明还有一个旧调度器在跑，
/// 必须让位，否则新旧各起一套任务。
#[cfg(windows)]
fn acquire_single_instance() -> std::io::Result<bool> {
    // 旧 mutex 只探测、不创建、不持有（OpenMutexW 命中即关闭）。
    let legacy_hit = runtime::legacy_mutex_held();
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(
            attributes: *const std::ffi::c_void,
            initial_owner: i32,
            name: *const u16,
        ) -> isize;
        fn GetLastError() -> u32;
    }
    let mut name: Vec<u16> = jitter_core::instance::single_instance_mutex_name()
        .encode_utf16()
        .collect();
    name.push(0);
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    let last_error = unsafe { GetLastError() };
    let fresh = mutex_creation_succeeded(handle, last_error)?;
    let current_hit = !fresh;
    if runtime::mutex_indicates_existing(legacy_hit, current_hit) {
        close_existing_mutex_handle(handle);
        return Ok(false);
    }
    // 句柄故意不关闭：互斥体要活到进程结束。
    let _ = handle;
    Ok(true)
}

#[cfg(windows)]
fn mutex_creation_succeeded(handle: isize, last_error: u32) -> std::io::Result<bool> {
    const ERROR_ALREADY_EXISTS: u32 = 183;
    if handle == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(last_error != ERROR_ALREADY_EXISTS)
    }
}

#[cfg(windows)]
fn close_existing_mutex_handle(handle: isize) {
    if handle != 0 {
        #[link(name = "kernel32")]
        extern "system" {
            fn CloseHandle(handle: isize) -> i32;
        }
        unsafe {
            CloseHandle(handle);
        }
    }
}

#[cfg(not(windows))]
fn acquire_single_instance(db_path: &std::path::Path) -> std::io::Result<Option<std::fs::File>> {
    jitter_core::instance::acquire_file_lock(
        &db_path.to_path_buf(),
        &jitter_core::instance::instance_name(),
    )
}

async fn acquire_instance_with_retry<F, Fut>(
    handoff_ms: u64,
    mut acquire: F,
) -> std::io::Result<bool>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::io::Result<bool>>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_millis(handoff_ms);
    loop {
        if acquire().await? {
            return Ok(true);
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Ok(false);
        }
        tokio::time::sleep(remaining.min(Duration::from_millis(100))).await;
    }
}

/// 升级/重启拉起的新进程等待旧进程退出并释放锁的上限。
const SUCCESSOR_LOCK_WAIT_MS: u64 = 10 * 60 * 1000;

async fn acquire_instance_with_handoff<F, Fut, H, HF>(
    handoff_ms: u64,
    mut acquire: F,
    mut handoff: H,
) -> std::io::Result<bool>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::io::Result<bool>>,
    H: FnMut() -> HF,
    HF: std::future::Future<Output = bool>,
{
    if handoff_ms > 0 {
        let wait_ms = handoff_ms.max(SUCCESSOR_LOCK_WAIT_MS);
        tracing::info!("升级/重启交接：等待旧实例退出并释放锁（最多 {wait_ms} ms）");
        // 旧实例正在关停时绝不能走「唤醒已有实例」：那会让新进程直接退出，
        // 随后旧进程也退出，最终没有任何进程在跑。
        return acquire_instance_with_retry(wait_ms, &mut acquire).await;
    }
    if acquire().await? {
        return Ok(true);
    }
    if handoff().await {
        return Ok(false);
    }
    Ok(false)
}

/// 清理升级留下的旧程序副本（`<exe>.<pid>.<op>.<nonce>.old` 与旧式 `<exe>.old`）。
/// 必须在拿到单实例锁之后调用，避免删到仍在运行的旧进程镜像。
fn cleanup_old_update_backups(exe: &std::path::Path) {
    let (Some(dir), Some(name)) = (exe.parent(), exe.file_name()) else {
        return;
    };
    let name = name.to_string_lossy();
    let legacy = format!("{name}.old");
    let prefix = format!("{name}.");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let text = file_name.to_string_lossy();
        let is_backup = text == legacy || (text.starts_with(&prefix) && text.ends_with(".old"));
        if !is_backup {
            continue;
        }
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if let Err(error) = std::fs::remove_file(&path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!("清理旧版本程序副本失败（{}）：{error}", path.display());
            }
        }
    }
}

/// 读取指定路径的配置文件。
///
/// 返回 `(配置, 错误信息)`。配置文件读不出来时用默认值继续启动，
/// 但错误信息要交给调用方显示给用户。
fn read_config_file(path: &std::path::Path) -> (jitter_core::config::AppConfig, Option<String>) {
    match jitter_core::config::load_config_from(path) {
        Ok(Some(loaded)) => (loaded, None),
        Ok(None) => (jitter_core::config::AppConfig::default(), None),
        Err(error) => (
            jitter_core::config::AppConfig::default(),
            Some(format!("配置文件 {} 读取失败：{error}", path.display())),
        ),
    }
}

/// `jitter auth reset [--db <路径>]`：清掉访问密码与全部登录会话，回到开放访问。
///
/// 为什么提供这个子命令：忘记密码时删整个数据库等于把任务、日志、看板一起扔掉。
/// 这里只删 `auth_credential` 与 `auth_sessions` 两张表的内容，其它数据原样保留。
///
/// 安全性：能执行它的人已经拿到了服务器 shell（也就是已经能直接改数据库），
/// 所以它不构成新的后门，只是把「正确的做法」变成一条不会误删数据的命令。
fn run_auth_command(args: &[String], config: &jitter_core::config::AppConfig) -> i32 {
    let mut db_path = config.db_path.clone();
    let mut index = 0;
    let mut action: Option<&str> = None;
    let mut password_stdin = false;
    while index < args.len() {
        let arg = args[index].as_str();
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg, None),
        };
        match name {
            "--db" => match take_cli_value(args, &mut index, inline, "--db") {
                Ok(value) if !value.trim().is_empty() => db_path = value.trim().to_string(),
                Ok(_) => {
                    eprintln!("--db 不能为空");
                    return 2;
                }
                Err(error) => {
                    eprintln!("{error}");
                    return 2;
                }
            },
            "--password-stdin" => password_stdin = true,
            "-h" | "--help" => {
                print_auth_usage();
                return 0;
            }
            other if other.starts_with('-') => {
                eprintln!("未知参数：{other}");
                print_auth_usage();
                return 2;
            }
            other => {
                if action.is_some() {
                    eprintln!("多余的参数：{other}");
                    print_auth_usage();
                    return 2;
                }
                action = Some(other);
            }
        }
        index += 1;
    }
    match action {
        Some("reset") => {}
        Some("set") => {
            if !password_stdin {
                eprintln!("auth set 需要从标准输入读取密码：加上 --password-stdin");
                print_auth_usage();
                return 2;
            }
        }
        Some(action) => {
            eprintln!("未知子命令：auth {action}");
            print_auth_usage();
            return 2;
        }
        None => {
            eprintln!("缺少子命令");
            print_auth_usage();
            return 2;
        }
    }

    if action == Some("set") {
        let mut line = String::new();
        if let Err(error) = std::io::stdin().read_line(&mut line) {
            eprintln!("读取标准输入失败：{error}");
            return 1;
        }
        let password = line.trim_end_matches(['\r', '\n']);
        if let Err(message) = jitter_core::auth::validate_password(password) {
            eprintln!("密码不符合要求：{message}");
            return 2;
        }
        if let Err(error) = jitter_core::db::init_db(Some(&db_path)) {
            eprintln!("打开数据库失败（{db_path}）：{error}");
            return 1;
        }
        if let Err(error) = jitter_core::auth::set_password(password) {
            eprintln!("设置访问密码失败：{error}");
            return 1;
        }
        jitter_core::auth::invalidate_mode_cache();
        println!("已设置访问密码：{db_path}");
        println!("如果服务正在运行，请重启它（systemctl restart jitter）让密码模式生效。");
        return 0;
    }

    if let Err(error) = jitter_core::db::init_db(Some(&db_path)) {
        eprintln!("打开数据库失败（{db_path}）：{error}");
        return 1;
    }
    if let Err(error) = jitter_core::db::clear_auth() {
        eprintln!("重置访问密码失败：{error}");
        return 1;
    }
    jitter_core::auth::invalidate_mode_cache();
    println!("已重置访问密码：{db_path}");
    println!("现在网页不需要密码即可访问；任务、日志、看板数据都没有改动。");
    println!("如果服务正在运行，请重启它（systemctl restart jitter）——运行中的进程会缓存密码模式。");
    println!("以后想重新开启：在网页「设置 → 访问密码」里设置一个。");
    0
}

fn print_auth_usage() {
    eprintln!("用法：");
    eprintln!("  jitter auth reset [--db <数据库路径>]");
    eprintln!("    清掉访问密码与全部登录会话，其它数据不动。");
    eprintln!("  jitter auth set --password-stdin [--db <数据库路径>]");
    eprintln!("    从标准输入读取一行密码并设置，适合服务器 / 容器首次配置。");
    eprintln!("  不写 --db 时使用当前配置解析出来的数据库路径。");
}

/// 等「该退出」的信号。
///
/// 三条路收敛到同一条优雅关停：SIGINT（Ctrl+C）、SIGTERM（`systemctl stop`、
/// `docker stop`、`kill`）、以及页面 / 托盘 / 本地控制发起的退出令牌。
///
/// 为什么必须处理 SIGTERM：systemd 停止服务默认就是发 SIGTERM，
/// 不接的话进程会被直接干掉——数据库有 WAL 不会坏，但调度收尾、
/// 运行时文件清理、在途请求的落库都不会跑。
async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => tracing::info!("收到 Ctrl+C，正在停止 Jitter..."),
                    _ = terminate.recv() => tracing::info!("收到 SIGTERM，正在停止 Jitter..."),
                    _ = quit_token().cancelled() => tracing::info!("正在停止 Jitter..."),
                }
            }
            Err(error) => {
                tracing::warn!("无法监听 SIGTERM（{error}），systemd 停止时可能不会优雅退出");
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = quit_token().cancelled() => tracing::info!("正在停止 Jitter..."),
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = quit_token().cancelled() => tracing::info!("正在停止 Jitter..."),
        }
    }
}

/// 每天清理一次过期登录会话。
///
/// 会话只在登录时创建、30 天后过期；进程常驻时如果不清理，这张表会一直涨。
/// 用 `quit_token` 收尾，避免关停时留下悬空任务。
fn spawn_session_cleanup(cancel: CancellationToken) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(24 * 60 * 60));
        // 第一次 tick 立刻完成，这里跳过（启动时已经清过一次）。
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = ticker.tick() => {
                    // 同步 SQLite 调用放进阻塞池，别堵住 worker。
                    let purged = jitter_core::db::blocking(|| Ok(jitter_core::auth::purge_expired()))
                        .await
                        .unwrap_or(0);
                    if purged > 0 {
                        tracing::info!("已清理 {purged} 条过期登录会话");
                    }
                }
            }
        }
    });
}

fn main() {
    // `jitter probe` 是只读诊断工具：必须在任何实例初始化之前分流出去。
    // 它不起服务、不占端口、不抢互斥体、不碰本机自己的数据库。
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("probe") {
        std::process::exit(probe_cli::run(&args[2..]));
    }
    // `jitter auth reset`：忘记访问密码时唯一的体面出路。
    // 它要读到配置才知道库在哪，所以先记下「是不是这个子命令」，配置解析完再执行。
    let auth_command = args.get(1).map(String::as_str) == Some("auth");
    // `jitter start|stop|restart|status`：把程序当服务管理的入口（Linux 部署常用）。
    // 和 `auth` 一样，后续参数原样交给它自己处理。
    let service_command = args
        .get(1)
        .and_then(|value| service::ServiceCommand::parse(value));

    // 配置：内置默认值 < 配置文件 < 环境变量（与旧 TS 版一致）。
    // 先读配置是为了知道日志目录（与数据库同级），读失败也要继续用默认值启动。
    let mut config = jitter_core::config::AppConfig::default();
    let mut config_error: Option<String> = None;
    let mut config_path: Option<std::path::PathBuf> = None;
    let mut startup_notes: Vec<String> = Vec::new();
    // 必须在查配置 / 取日志目录之前修：路径被旧自启脚本写坏时，日志目录也会跟着错。
    repair_env_path_encoding(jitter_core::config::DB_PATH_ENV, &mut startup_notes);
    repair_env_path_encoding("JITTER_CONFIG", &mut startup_notes);
    if let Some(path) = jitter_core::config::find_config_path(None) {
        let (loaded, error) = read_config_file(&path);
        config = loaded;
        config_error = error;
        // 无论配置内容读没读成功，**数据目录基准都按这个配置文件所在目录算**：
        // 否则配置一坏就退回 exe 目录，用默认 dbPath 指向另一个库，用户以为数据丢了。
        config_path = Some(path);
    }
    apply_env_overrides(&mut config);
    // 命令行优先于环境变量；`auth` 子命令有自己的参数，交给它自己解析。
    if !auth_command && service_command.is_none() {
        let cli = match parse_cli_options(&args[1..]) {
            Ok(options) => options,
            Err(error) => {
                eprintln!("参数错误：{error}");
                eprintln!("用法：jitter [--port <1-65535>] [--host <地址>]");
                std::process::exit(2);
            }
        };
        apply_cli_overrides(&mut config, &cli);
    }
    // 数据库路径归一化成绝对路径。
    //
    // 相对路径按「配置文件所在目录 → 可执行文件所在目录」解析，不跟当前工作目录走：
    // 否则在源码仓库根目录运行开发版时，相对的 "data/app.db" 会直接命中用户安装版
    // 的真实数据库，开发和正式环境就混在一起了。
    let base_dir = jitter_core::config::base_dir_for(config_path.as_deref());
    config.db_path = jitter_core::config::resolve_db_path_absolute(&base_dir, &config.db_path)
        .to_string_lossy()
        .to_string();
    // 服务管理命令 / 第二实例交接也需要读取兜底的运行时文件路径。
    jitter_core::config::set_active_config(config.clone());

    // 数据目录切换保护：`data/app.db` 是相对 exe 目录解析的。升级时如果把新版本
    // 解压到了另一个目录，新目录下会新建一个空库，用户看起来就是「任务数据没了」。
    // 这里在上次成功启动的记录里找旧库：**当前库还不存在、旧库还在** 时沿用旧库。
    // 显式指定了 `JITTER_DB_PATH`（运维/开发覆盖）时不干预。
    let mut db_recovered_from: Option<String> = None;
    let db_path_explicit = std::env::var(jitter_core::config::DB_PATH_ENV)
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false);
    if !db_path_explicit {
        let last = jitter_core::instance::read_last_db_path().or_else(|| {
            match crate::runtime::read_runtime_file() {
                crate::runtime::ParsedRuntime::V2(record) if !record.db_path.trim().is_empty() => {
                    Some(repaired_or_raw_path(record.db_path.trim()))
                }
                _ => None,
            }
        });
        if let Some(recovered) = jitter_core::instance::recover_db_path(
            std::path::Path::new(&config.db_path),
            last.as_deref(),
        ) {
            db_recovered_from = Some(config.db_path.clone());
            config.db_path = recovered.to_string_lossy().to_string();
        }
    }

    if let Some(command) = service_command {
        // 服务管理命令只碰运行时文件与进程：不起 HTTP 服务、不抢单实例锁。
        std::process::exit(service::run(command, &args[2..], &config));
    }

    let log_dir = jitter_core::logging::log_dir(&config.db_path);
    if auth_command {
        std::process::exit(run_auth_command(&args[2..], &config));
    }
    init_tracing(&log_dir);
    install_panic_hook(&log_dir);
    jitter_core::config::set_active_config(config.clone());
    if let Some(path) = config_path {
        tracing::info!("配置: {}", path.display());
    }
    tracing::info!("数据目录基准: {}", base_dir.display());
    for note in &startup_notes {
        tracing::warn!("{note}");
    }
    if let Some(note) = startup_notes
        .iter()
        .find(|note| note.contains(jitter_core::config::DB_PATH_ENV))
    {
        // 与「数据目录自动沿用」一致：自动恢复也要让用户看见（健康检查的 lastError
        // 会显示在诊断横幅里），否则原乱码库里的改动会无声无息地被留在一边。
        crate::api::set_startup_error(note);
    }
    if let Some(previous) = db_recovered_from {
        let message = format!(
            "检测到历史数据库 {}；当前安装目录下还没有数据库，已自动沿用上次的库，避免升级后任务列表变空。原解析路径：{}",
            config.db_path, previous
        );
        tracing::warn!("{message}");
        crate::api::set_startup_error(&message);
    }

    if let Some(error) = config_error {
        // 配置坏了不能让程序起不来，但必须让用户看见：健康检查会把它回报给界面，
        // 顶部会弹出「后台降级」横幅告诉他去修配置文件。
        tracing::error!("{error}（已用默认配置继续启动）");
        crate::api::set_startup_error(&format!("{error}（已用默认配置继续启动，请检查配置文件）"));
    }

    // 本地小工具：2 个工作线程足够（HTTP 轮询 + 定时器），
    // 又能保证 DB 操作阻塞时健康检查仍可响应。默认按 CPU 核数开线程太浪费。
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => fatal_exit(&log_dir, &format!("无法创建异步运行时：{error}")),
    };
    if let Err(error) = runtime.block_on(run(config)) {
        fatal_exit(&log_dir, &error.to_string());
    }
}

async fn run(config: jitter_core::config::AppConfig) -> anyhow::Result<()> {
    // 升级/重启交接预算：等旧进程退出，释放端口与单实例锁。
    let handoff_ms = std::env::var(jitter_core::updater::STARTUP_HANDOFF_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(0);

    // 清理超过一天的升级下载临时目录（每次升级约 2MB，不清理会慢慢堆积）。
    cleanup_stale_update_dirs();

    // 单实例：已有一个在跑时，只打开它的页面然后退出（避免两个调度器
    // 同时跑同一套任务）。测试等特殊场景可用 JITTER_ALLOW_MULTI_INSTANCE=1 跳过。
    let allow_multi = std::env::var("JITTER_ALLOW_MULTI_INSTANCE")
        .map(|value| value.trim() == "1")
        .unwrap_or(false);
    let db_path = config.db_path.clone();
    #[cfg(not(windows))]
    let _unix_instance_lock = if !allow_multi {
        let mut locked_file = None;
        let mut acquire = || -> std::io::Result<bool> {
            match acquire_single_instance(std::path::Path::new(&db_path))? {
                Some(lock) => {
                    locked_file = Some(lock);
                    Ok(true)
                }
                None => Ok(false),
            }
        };
        match acquire_instance_with_handoff(
            handoff_ms,
            || std::future::ready(acquire()),
            || handoff_to_existing_instance(),
        )
        .await
        {
            Ok(true) => locked_file,
            Ok(false) => {
                if handoff_ms > 0 {
                    return Err(anyhow::anyhow!("等待旧实例退出超时，升级/重启交接未完成"));
                }
                tracing::info!("检测到已有 Jitter 实例，激活它的界面后退出");
                std::process::exit(0);
            }
            Err(error) => {
                return Err(anyhow::anyhow!("无法创建单实例锁，已停止启动：{error}"));
            }
        }
    } else {
        None
    };
    #[cfg(windows)]
    if !allow_multi {
        match acquire_instance_with_handoff(
            handoff_ms,
            || std::future::ready(acquire_single_instance()),
            || handoff_to_existing_instance(),
        )
        .await
        {
            Ok(true) => {}
            Ok(false) => {
                if handoff_ms > 0 {
                    return Err(anyhow::anyhow!("等待旧实例退出超时，升级/重启交接未完成"));
                }
                tracing::info!("检测到已有 Jitter 实例，激活它的界面后退出");
                std::process::exit(0);
            }
            Err(error) => {
                return Err(anyhow::anyhow!("无法创建单实例锁，已停止启动：{error}"));
            }
        }
    }

    // 清理升级留下的旧程序副本（此时已拿到单实例锁，旧进程已退出）。
    if let Some(exe) = jitter_core::system::get_binary_path() {
        cleanup_old_update_backups(&exe);
    }

    // 上一次恢复如果恰好在换库与 finalize/rollback 之间崩溃，启动时先把
    // 残留证据处置掉，否则后面的恢复会永久 409。此时数据库连接尚未打开。
    match jitter_core::backup::recover_interrupted_restore(
        std::path::Path::new(&db_path),
        jitter_core::db::SCHEMA_VERSION,
    ) {
        Ok(Some(action)) => tracing::warn!("已自动处理上次未完成的恢复证据：{action:?}"),
        Ok(None) => {}
        Err(error) => tracing::warn!("处理上次未完成恢复证据失败（保留现场）：{error}"),
    }

    // 数据库。
    let init_path = db_path.clone();
    jitter_core::db::blocking(move || jitter_core::db::init_db(Some(&init_path))).await?;
    // 预热访问密码模式缓存：中间件每个请求都要读它，缓存命中时是纯内存读。
    // 放在阻塞池里做，别让第一个请求替我们查库。
    let auth_mode = jitter_core::db::blocking(|| {
        jitter_core::auth::invalidate_mode_cache();
        Ok(jitter_core::auth::cached_mode())
    })
    .await
    .unwrap_or(jitter_core::auth::AuthMode::Disabled);
    tracing::info!("访问密码: {}", auth_mode.as_str());
    content_migration::enable_content_storage_writes().await?;
    // 记录本次成功启动使用的库：下次启动如果发现当前目录是全新空库，
    // 而这里记录的旧库还在，就会沿用它（数据目录切换保护）。
    if let Err(error) =
        jitter_core::instance::remember_db_path(std::path::Path::new(&db_path))
    {
        tracing::warn!("写入数据目录记录失败（不影响运行）：{error}");
    }
    tracing::info!("数据库: {db_path}");
    tracing::info!(
        "运行日志: {}",
        jitter_core::logging::log_dir(&db_path).display()
    );
    jitter_core::holiday::warm_cache().await;

    // 全局设置：接通电源时防止系统休眠（默认关闭）。
    let prevent_sleep_on_ac =
        jitter_core::db::blocking(|| Ok(jitter_core::db::get_prevent_sleep_on_ac()))
            .await
            .unwrap_or(false);
    jitter_core::host::set_prevent_sleep(prevent_sleep_on_ac);

    // 开机自启条目按当前程序路径重写一次：旧版本生成的 .cmd 可能在
    // 开机盘符未就绪时弹「找不到文件」，这里顺手升级成新版内容。
    // 调试构建不碰（避免把开发机的自启条目指到 target/debug）。
    if !cfg!(debug_assertions) && jitter_core::system::is_autostart_enabled() {
        if let Err(error) = jitter_core::system::set_autostart(true) {
            tracing::warn!("刷新开机自启条目失败: {error}");
        }
    }

    // 调度器。
    let recovered = scheduler::start().await?;
    tracing::info!("已恢复 {recovered} 个 active 任务");
    scheduler::spawn_startup_runs();

    let content_migration =
        content_migration::ContentStorageMigration::spawn(content_migration::DEFAULT_BATCH_SIZE);

    // 启动时静默刷新节假日数据（去年 / 今年 / 明年；失败不做任何提示）。
    scheduler::spawn_holiday_refresh();

    // 访问密码：启动先清一次过期会话；之后每天再清一次（进程常驻数周也不会积累）。
    let purged = jitter_core::auth::purge_expired();
    if purged > 0 {
        tracing::info!("已清理 {purged} 条过期登录会话");
    }
    spawn_session_cleanup(quit_token().clone());

    // HTTP 服务。
    let app = api::build_router();
    let host = config.host.clone();
    let mut port = config.port;
    let max_port = (config.port as u32 + config.port_max_attempts as u32).min(65535) as u16;
    let listener = loop {
        match tokio::net::TcpListener::bind((host.as_str(), port)).await {
            Ok(listener) => break listener,
            Err(error)
                if config.auto_increment_port && port < max_port && port < u16::MAX =>
            {
                tracing::warn!("端口 {port} 被占用（{error}），尝试 {}", port + 1);
                port += 1;
            }
            Err(error) => return Err(anyhow::anyhow!("无法监听 {host}:{port}: {error}")),
        }
    };
    ACTUAL_PORT.store(port, Ordering::SeqCst);
    if let Ok(address) = listener.local_addr() {
        let _ = ACTUAL_BOUND_IP.set(address.ip());
    }
    write_runtime_file(port, &db_path, &host);
    tracing::info!("Jitter 已启动: http://{host}:{port}");

    // 托盘（Windows；其它平台为空操作）。
    tray::spawn(port, quit_token().clone());

    // Ctrl+C、SIGTERM、托盘退出、网页「停止」与本地控制共用一条关停路径。
    let shutdown = async {
        wait_for_shutdown_signal().await;
        api::drain_task_transitions().await;
        content_migration.stop().await;
        scheduler::stop().await;
        runtime::shutdown_events();
    };
    axum::serve(
        listener,
        // ConnectInfo 让鉴权中间件拿到真实对端 IP（会话与 IP 绑定要用）。
        // 缺了它，`Option<ConnectInfo<_>>` 会退化成 None —— 服务不崩，但 IP 绑定失效。
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await?;

    // 给在途的中断执行留一点写日志的时间。
    tokio::time::sleep(Duration::from_millis(config.shutdown_grace_ms.max(0) as u64)).await;
    remove_runtime_file();
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 清理带中文「下载」的临时目录，以及它对应的 gen-1 乱码目录（`%TEMP%\涓嬭浇\...`）。
    fn cleanup_chinese_temp_dir(dir: &std::path::Path) {
        let _ = std::fs::remove_dir_all(dir);
        if let Some(name) = dir.file_name() {
            let _ = std::fs::remove_dir_all(std::env::temp_dir().join("涓嬭浇").join(name));
        }
    }

    #[test]
    fn cli_accepts_the_autostart_background_flag() {
        let args = vec![
            "--background".to_string(),
            "--port".to_string(),
            "8080".to_string(),
        ];
        let options = parse_cli_options(&args).expect("--background 必须被接受");
        assert_eq!(options.port, Some(8080));
        assert!(parse_cli_options(&["--background=x".to_string()]).is_err());
    }

    #[tokio::test]
    async fn startup_handoff_retries_until_the_instance_lock_is_released() {
        tokio::time::pause();
        let mut attempts = 0;
        let acquired = acquire_instance_with_retry(15_000, || {
            attempts += 1;
            std::future::ready(Ok(attempts >= 3))
        })
        .await
        .expect("acquire instance");
        assert!(acquired);
        assert_eq!(attempts, 3, "必须重试到真实获得单实例锁");
    }

    #[tokio::test]
    async fn ordinary_duplicate_start_does_not_wait_for_the_lock() {
        tokio::time::pause();
        let mut attempts = 0;
        let acquired = acquire_instance_with_retry(0, || {
            attempts += 1;
            std::future::ready(Ok(false))
        })
        .await
        .expect("check instance");
        assert!(!acquired);
        assert_eq!(attempts, 1, "普通重复启动仍应立即让位");
    }

    #[tokio::test]
    async fn startup_handoff_timeout_is_bounded() {
        tokio::time::pause();
        let mut attempts = 0;
        let acquired = acquire_instance_with_retry(250, || {
            attempts += 1;
            std::future::ready(Ok(false))
        })
        .await
        .expect("check instance");
        assert!(!acquired);
        assert_eq!(attempts, 4, "等待预算耗尽后必须停止重试");
    }

    #[test]
    fn startup_cleanup_removes_every_old_update_backup() {
        let dir = std::env::temp_dir().join(format!("jitter-old-backups-{}", std::process::id()));
        cleanup_chinese_temp_dir(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let exe = dir.join("jitter.exe");
        for name in [
            "jitter.exe.old",
            "jitter.exe.123.2.abc.old",
            "jitter.exe.456.3.def.old",
            "jitter.exe.789.4.ghi.new",
            "other.exe.1.2.3.old",
        ] {
            std::fs::write(dir.join(name), b"x").expect("write fixture");
        }
        cleanup_old_update_backups(&exe);
        assert!(!dir.join("jitter.exe.old").exists());
        assert!(!dir.join("jitter.exe.123.2.abc.old").exists());
        assert!(!dir.join("jitter.exe.456.3.def.old").exists());
        assert!(dir.join("jitter.exe.789.4.ghi.new").exists());
        assert!(dir.join("other.exe.1.2.3.old").exists());
        cleanup_chinese_temp_dir(&dir);
    }

    #[tokio::test]
    async fn successor_waits_for_the_lock_and_never_wakes_the_old_instance() {
        tokio::time::pause();
        let mut attempts = 0;
        let mut handoffs = 0;
        let acquired = acquire_instance_with_handoff(
            250,
            || {
                attempts += 1;
                std::future::ready(Ok(attempts >= 5))
            },
            || {
                handoffs += 1;
                std::future::ready(true)
            },
        )
        .await
        .expect("acquire instance after old process exits");
        assert!(acquired, "旧实例退出后必须继续抢锁并启动");
        assert_eq!(handoffs, 0, "升级交接绝不能唤醒正在关停的旧实例后退出");
        assert_eq!(attempts, 5);
    }

    #[tokio::test]
    async fn ordinary_duplicate_start_does_not_retry_after_failed_handoff() {
        tokio::time::pause();
        let mut attempts = 0;
        let mut handoffs = 0;
        let acquired = acquire_instance_with_handoff(
            0,
            || {
                attempts += 1;
                std::future::ready(Ok(false))
            },
            || {
                handoffs += 1;
                std::future::ready(false)
            },
        )
        .await
        .expect("check instance");
        assert!(!acquired);
        assert_eq!(attempts, 1, "普通重复启动不得额外等待重试");
        assert_eq!(handoffs, 1);
    }

    #[cfg(windows)]
    #[test]
    fn mutex_creation_failure_is_an_error_not_an_acquired_lock() {
        let result = mutex_creation_succeeded(0, 5);
        assert!(result.is_err(), "CreateMutexW 失败不能当成抢锁成功");
    }

    #[cfg(windows)]
    #[test]
    fn an_existing_mutex_is_distinguished_from_a_new_mutex() {
        assert!(!mutex_creation_succeeded(1, 183).expect("existing mutex"));
        assert!(mutex_creation_succeeded(1, 0).expect("new mutex"));
    }

    #[cfg(windows)]
    #[test]
    fn an_existing_mutex_handle_is_closed_before_retry() {
        #[link(name = "kernel32")]
        extern "system" {
            fn CreateMutexW(
                attributes: *const std::ffi::c_void,
                initial_owner: i32,
                name: *const u16,
            ) -> isize;
            fn CloseHandle(handle: isize) -> i32;
            fn GetLastError() -> u32;
        }

        let mut name: Vec<u16> = format!("Local\\JitterTestMutex-{}", std::process::id())
            .encode_utf16()
            .collect();
        name.push(0);
        let first = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        assert_ne!(first, 0);
        let second = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        assert_ne!(second, 0);
        assert_eq!(unsafe { GetLastError() }, 183);

        close_existing_mutex_handle(second);
        unsafe {
            CloseHandle(first);
        }

        let third = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        assert_ne!(third, 0);
        let last_error = unsafe { GetLastError() };
        unsafe {
            CloseHandle(third);
        }
        assert_ne!(last_error, 183, "已存在句柄必须关闭，否则 mutex 永远不会释放");
    }

    #[test]
    fn a_broken_config_keeps_its_own_directory_as_the_data_base() {
        // 配置文件损坏时不能让数据目录基准退回 exe 目录：
        // 那样会用默认 dbPath 指向另一个库，用户以为数据丢了。
        let dir = std::env::temp_dir().join(format!("jitter-config-{}", std::process::id()));
        cleanup_chinese_temp_dir(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("jitter.config.json");
        std::fs::write(&path, "{ 这不是合法 JSON").expect("write");

        let (config, error) = read_config_file(&path);
        assert!(error.is_some(), "坏掉的配置必须报错给用户看");
        assert_eq!(config.db_path, "data/app.db", "读不出来时用默认 dbPath");

        // 关键：基准目录仍然是配置文件所在目录。
        let base = jitter_core::config::base_dir_for(Some(&path));
        assert_eq!(base, dir);
        let resolved = jitter_core::config::resolve_db_path_absolute(&base, &config.db_path);
        assert_eq!(resolved, dir.join("data").join("app.db"));

        cleanup_chinese_temp_dir(&dir);
    }

    /// 模拟简体中文 Windows 的 cmd.exe 按 CP936 读 UTF-8 `.cmd` 后的结果。
    #[cfg(windows)]
    fn mojibake_as_gbk_cmd_reads_it(original: &str) -> Option<String> {
        use windows_sys::Win32::Globalization::MultiByteToWideChar;

        let bytes = original.as_bytes();
        let needed = unsafe {
            MultiByteToWideChar(
                936,
                0,
                bytes.as_ptr(),
                bytes.len() as i32,
                std::ptr::null_mut(),
                0,
            )
        };
        if needed <= 0 {
            return None;
        }
        let mut wide = vec![0u16; needed as usize];
        let written = unsafe {
            MultiByteToWideChar(
                936,
                0,
                bytes.as_ptr(),
                bytes.len() as i32,
                wide.as_mut_ptr(),
                needed,
            )
        };
        if written <= 0 {
            return None;
        }
        wide.truncate(written as usize);
        Some(String::from_utf16_lossy(&wide))
    }

    #[cfg(windows)]
    fn chinese_temp_db(tag: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join("下载").join(format!(
            "jitter-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        cleanup_chinese_temp_dir(&dir);
        let db = dir.join("data").join("app.db");
        std::fs::create_dir_all(db.parent().expect("data dir")).expect("create data dir");
        std::fs::write(&db, b"fake db").expect("create db");
        (dir, db)
    }

    /// 启动时修 `JITTER_DB_PATH` 必须同时 `set_var` 回进程环境：否则旧值还会被
    /// `set_autostart` / `remember_db_path` 再写回 `.cmd` / lastdb，下一次重启复发。
    #[cfg(windows)]
    #[test]
    fn repair_env_path_encoding_restores_gen2_and_updates_process_env() {
        let (dir, db) = chinese_temp_db("env");
        let original = db.to_string_lossy().to_string();
        let Some(first) = mojibake_as_gbk_cmd_reads_it(&original) else {
            cleanup_chinese_temp_dir(&dir);
            return;
        };
        let Some(second) = mojibake_as_gbk_cmd_reads_it(&first) else {
            cleanup_chinese_temp_dir(&dir);
            return;
        };
        assert_ne!(second, first);
        // 事故现场：第一层乱码路径（旧库）也真实存在。
        let intermediate = std::path::PathBuf::from(&first);
        if let Some(parent) = intermediate.parent() {
            std::fs::create_dir_all(parent).expect("create intermediate dir");
            std::fs::write(&intermediate, b"old db").expect("create intermediate db");
        }

        // 必须用真实环境变量名：提示「旧库仍保留」只在修 JITTER_DB_PATH 时生成。
        let key = jitter_core::config::DB_PATH_ENV;
        let previous = std::env::var_os(key);
        std::env::set_var(key, &second);
        let mut notes = Vec::new();
        repair_env_path_encoding(key, &mut notes);
        assert_eq!(
            std::env::var(key).expect("env key"),
            original,
            "set_var 必须把环境里的乱码值替换成真实路径"
        );
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains(&second) && notes[0].contains(&original));
        assert!(
            notes[0].contains("仍保留") && notes[0].contains(&first),
            "必须提示链上被跳过的旧库（gen-1）仍然保留，避免用户以为它被删了: {}",
            notes[0]
        );

        // 候选不存在时不能改环境变量，也不能乱报警。
        let missing = dir.join("missing-下载").join("data").join("app.db");
        if let Some(mojibake_missing) = mojibake_as_gbk_cmd_reads_it(&missing.to_string_lossy()) {
            std::env::set_var(key, &mojibake_missing);
            notes.clear();
            repair_env_path_encoding(key, &mut notes);
            assert_eq!(std::env::var(key).expect("env key"), mojibake_missing);
            assert!(notes.is_empty());
        }
        match previous {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
        cleanup_chinese_temp_dir(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn repaired_or_raw_path_prefers_deepest_existing_file() {
        let (dir, db) = chinese_temp_db("runtime-fallback");
        let original = db.to_string_lossy().to_string();
        let Some(first) = mojibake_as_gbk_cmd_reads_it(&original) else {
            cleanup_chinese_temp_dir(&dir);
            return;
        };
        let Some(second) = mojibake_as_gbk_cmd_reads_it(&first) else {
            cleanup_chinese_temp_dir(&dir);
            return;
        };
        assert_eq!(repaired_or_raw_path(&second), db);

        let missing = r"C:\jitter-missing-下载\data\app.db";
        if let Some(mojibake_missing) = mojibake_as_gbk_cmd_reads_it(missing) {
            assert_eq!(
                repaired_or_raw_path(&mojibake_missing),
                std::path::PathBuf::from(&mojibake_missing),
                "没有存在的候选时保持原值，不猜"
            );
        }
        cleanup_chinese_temp_dir(&dir);
    }
}
