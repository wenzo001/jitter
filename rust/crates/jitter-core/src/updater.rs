//! 自动升级：GitHub Releases 检查 / 下载 / 校验 / 解压 / 自替换。
//!
//! 与 TypeScript 版 `src/updater.ts` 行为对齐。Windows 上运行中的 exe 无法
//! 直接覆盖，由一个「等本进程退出后再搬文件并重启」的辅助 cmd 脚本完成。
//!
//! 下载安全约束（本模块的责任边界）：
//! - 下载是流式写盘且有大小上限（`DEFAULT_MAX_DOWNLOAD_BYTES`），不再整包
//!   buffer 成无界 `Vec`。
//! - 必须消费并校验发布产物的 `<asset>.sha256`；校验失败不解压、不安装。
//! - zip 成员必须**精确匹配**目标架构所需文件名（`jitter.exe` / `jitter`），
//!   不做 suffix 匹配；嵌套同名、多匹配一律拒绝。

use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::Serialize;

use crate::system;

/// 更新包（zip）允许的最大字节数。可被注入更小值用于测试。
pub const DEFAULT_MAX_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;
pub const STARTUP_HANDOFF_ENV: &str = "JITTER_STARTUP_HANDOFF_MS";
const STARTUP_HANDOFF_MS: u64 = 15_000;

pub fn startup_handoff_ms() -> u64 {
    STARTUP_HANDOFF_MS
}

pub fn update_repo() -> String {
    std::env::var("JITTER_UPDATE_REPO")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "wenzo001/jitter".to_string())
}

fn api_base() -> String {
    format!("https://api.github.com/repos/{}", update_repo())
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateAsset {
    pub name: String,
    pub url: String,
    pub size: u64,
    /// 发布产物里 `<name>.sha256` 的下载地址；缺失则拒绝自动升级。
    pub sha256_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateInfo {
    pub current: String,
    pub latest: Option<String>,
    pub available: bool,
    pub notes: Option<String>,
    pub url: Option<String>,
    pub published_at: Option<String>,
    pub asset: Option<UpdateAsset>,
    pub error: Option<String>,
}

/// 与当前平台匹配的资产名，如 jitter-windows-x64.zip。
pub fn asset_name() -> String {
    let platform = match std::env::consts::OS {
        "windows" => "windows",
        "macos" => "macos",
        _ => "linux",
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        _ => "x64",
    };
    format!("jitter-{platform}-{arch}.zip")
}

/// 比较两个版本号（"1.2.3" / "v1.2.3"）；遵循 semver 的预发布语义。
pub fn compare_versions(a: &str, b: &str) -> i32 {
    struct Parsed {
        parts: Vec<i64>,
        prerelease: Vec<String>,
    }
    fn parse(value: &str) -> Parsed {
        let cleaned = value.trim().trim_start_matches(['v', 'V']);
        // 构建元数据（+build）不参与版本新旧比较。
        let without_build = cleaned.split('+').next().unwrap_or(cleaned);
        let (core, prerelease) = match without_build.find('-') {
            Some(index) => (
                &without_build[..index],
                without_build[index + 1..]
                    .split('.')
                    .map(str::to_string)
                    .collect(),
            ),
            None => (without_build, Vec::new()),
        };
        let parts = core
            .split('.')
            .map(|part| part.parse::<i64>().unwrap_or(0))
            .collect();
        Parsed { parts, prerelease }
    }

    let left = parse(a);
    let right = parse(b);
    let length = left.parts.len().max(right.parts.len());
    for index in 0..length {
        let l = left.parts.get(index).copied().unwrap_or(0);
        let r = right.parts.get(index).copied().unwrap_or(0);
        if l != r {
            return if l > r { 1 } else { -1 };
        }
    }
    // 正式版比同版本的任何预发布版都新。
    if left.prerelease.is_empty() && right.prerelease.is_empty() {
        return 0;
    }
    if left.prerelease.is_empty() {
        return 1;
    }
    if right.prerelease.is_empty() {
        return -1;
    }
    let length = left.prerelease.len().max(right.prerelease.len());
    for index in 0..length {
        let (Some(l), Some(r)) = (left.prerelease.get(index), right.prerelease.get(index)) else {
            return if left.prerelease.len() > right.prerelease.len() {
                1
            } else {
                -1
            };
        };
        if l == r {
            continue;
        }
        match (l.parse::<i64>(), r.parse::<i64>()) {
            (Ok(l), Ok(r)) => {
                if l > r {
                    return 1;
                }
                if l < r {
                    return -1;
                }
                continue;
            }
            // 数字标识符优先级低于字母标识符。
            (Ok(_), Err(_)) => return -1,
            (Err(_), Ok(_)) => return 1,
            (Err(_), Err(_)) => {
                if l > r {
                    return 1;
                }
                return -1;
            }
        }
    }
    0
}

fn client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|error| error.to_string())
}

fn direct_client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(timeout)
        .no_proxy()
        .build()
        .map_err(|error| error.to_string())
}

/// Windows 系统代理（注册表里的 Internet Settings，Clash 一类工具会写这里）。
#[cfg(windows)]
fn windows_system_proxy() -> Option<String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let settings = hkcu
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
        .ok()?;
    let server: String = settings.get_value("ProxyServer").ok()?;
    if server.trim().is_empty() {
        return None;
    }
    // 形如 "127.0.0.1:7897" 或 "http=...;https=..."。
    if server.contains('=') {
        for part in server.split(';') {
            if let Some(value) = part.strip_prefix("https=") {
                if !value.trim().is_empty() {
                    return Some(format!("http://{value}"));
                }
            }
        }
        return None;
    }
    Some(format!("http://{server}"))
}

/// 环境代理失败时依次回退：Windows 系统代理 → 直连（对齐 TS 版 withProxyFallback）。
/// 升级检查与节假日数据拉取共用这条链路。
pub async fn get_with_proxy_fallback(
    url: &str,
    timeout: Duration,
    accept: &str,
) -> Result<reqwest::Response, String> {
    let send = |client: Result<reqwest::Client, String>| async move {
        let client = client?;
        let mut request = client.get(url).header("User-Agent", "Jitter");
        if !accept.is_empty() {
            request = request.header("Accept", accept);
        }
        request.send().await.map_err(|error| error.to_string())
    };
    let mut errors: Vec<String> = Vec::new();

    match send(client(timeout)).await {
        Ok(response) => return Ok(response),
        Err(error) => errors.push(format!("环境代理: {error}")),
    }

    #[cfg(windows)]
    if let Some(proxy_url) = windows_system_proxy() {
        let registry_client = reqwest::Proxy::all(&proxy_url)
            .map_err(|error| error.to_string())
            .and_then(|proxy| {
                reqwest::Client::builder()
                    .timeout(timeout)
                    .proxy(proxy)
                    .build()
                    .map_err(|error| error.to_string())
            });
        match send(registry_client).await {
            Ok(response) => return Ok(response),
            Err(error) => errors.push(format!("系统代理 {proxy_url}: {error}")),
        }
    }

    match send(direct_client(timeout)).await {
        Ok(response) => Ok(response),
        Err(error) => {
            errors.push(format!("直连: {error}"));
            Err(errors.join("；"))
        }
    }
}

/// 问 GitHub 要最新 Release 并与运行中的版本比较。
pub async fn check_for_update() -> UpdateInfo {
    let current = system::app_version().to_string();
    let base = UpdateInfo {
        current: current.clone(),
        latest: None,
        available: false,
        notes: None,
        url: None,
        published_at: None,
        asset: None,
        error: None,
    };

    let response = match get_with_proxy_fallback(
        &format!("{}/releases/latest", api_base()),
        Duration::from_secs(15),
        "application/vnd.github+json",
    )
    .await
    {
        Ok(response) => response,
        Err(error) => {
            return UpdateInfo {
                error: Some(error),
                ..base
            }
        }
    };
    if response.status().as_u16() == 404 {
        // 仓库还没有任何 Release —— 这不是错误。
        return base;
    }
    if !response.status().is_success() {
        return UpdateInfo {
            error: Some(format!("GitHub 返回 {}", response.status().as_u16())),
            ..base
        };
    }
    let Ok(release) = response.json::<serde_json::Value>().await else {
        return UpdateInfo {
            error: Some("GitHub 返回的不是合法 JSON".into()),
            ..base
        };
    };

    let tag = release
        .get("tag_name")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    if tag.is_empty() {
        return base;
    }
    let wanted = asset_name();
    let sha_wanted = format!("{wanted}.sha256");
    let mut asset: Option<UpdateAsset> = None;
    let mut sha256_url: Option<String> = None;
    if let Some(assets) = release.get("assets").and_then(|value| value.as_array()) {
        for entry in assets {
            let entry_name = entry
                .get("name")
                .and_then(|value| value.as_str())
                .unwrap_or_default();
            let download_url = entry
                .get("browser_download_url")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .to_string();
            if entry_name == wanted {
                asset = Some(UpdateAsset {
                    name: wanted.clone(),
                    url: download_url,
                    size: entry
                        .get("size")
                        .and_then(|value| value.as_u64())
                        .unwrap_or(0),
                    sha256_url: None,
                });
            } else if entry_name == sha_wanted && !download_url.is_empty() {
                sha256_url = Some(download_url);
            }
        }
    }
    if let (Some(asset), Some(sha)) = (asset.as_mut(), sha256_url) {
        asset.sha256_url = Some(sha);
    }
    let available = compare_versions(&tag, &current) > 0 && asset.is_some();
    UpdateInfo {
        error: if asset.is_none() {
            Some(format!(
                "该版本没有提供 {wanted}（当前平台 {}/{})",
                system::platform(),
                system::arch()
            ))
        } else {
            None
        },
        current,
        latest: Some(tag),
        available,
        notes: release
            .get("body")
            .and_then(|value| value.as_str())
            .map(str::to_string),
        url: release
            .get("html_url")
            .and_then(|value| value.as_str())
            .map(str::to_string),
        published_at: release
            .get("published_at")
            .and_then(|value| value.as_str())
            .map(str::to_string),
        asset,
    }
}

// ---------------------------------------------------------------------------
// 进度
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct UpdateProgress {
    pub phase: String,
    pub percent: u32,
    pub message: String,
    pub error: Option<String>,
}

impl Default for UpdateProgress {
    fn default() -> Self {
        UpdateProgress {
            phase: "idle".into(),
            percent: 0,
            message: String::new(),
            error: None,
        }
    }
}

fn progress_slot() -> &'static Mutex<UpdateProgress> {
    static PROGRESS: OnceLock<Mutex<UpdateProgress>> = OnceLock::new();
    PROGRESS.get_or_init(|| Mutex::new(UpdateProgress::default()))
}

pub fn get_update_progress() -> UpdateProgress {
    progress_slot()
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_default()
}

fn set_progress(phase: &str, percent: u32, message: &str) {
    if let Ok(mut guard) = progress_slot().lock() {
        *guard = UpdateProgress {
            phase: phase.to_string(),
            percent,
            message: message.to_string(),
            error: None,
        };
    }
}

fn set_progress_error(message: &str) {
    if let Ok(mut guard) = progress_slot().lock() {
        *guard = UpdateProgress {
            phase: "error".into(),
            percent: 0,
            message: String::new(),
            error: Some(message.to_string()),
        };
    }
}

// ---------------------------------------------------------------------------
// 应用更新
// ---------------------------------------------------------------------------

fn temp_work_dir() -> PathBuf {
    std::env::temp_dir().join(format!("jitter-update-{}", crate::executor::now_ms()))
}

// ---------------------------------------------------------------------------
// SHA-256（纯 Rust 实现，避免为此新增第三方依赖）
// ---------------------------------------------------------------------------

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

#[derive(Clone, Copy)]
struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffered: usize,
    total_bytes: u64,
}

impl Sha256 {
    fn new() -> Self {
        Sha256 {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buffer: [0u8; 64],
            buffered: 0,
            total_bytes: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);
        if self.buffered > 0 {
            let take = (64 - self.buffered).min(data.len());
            self.buffer[self.buffered..self.buffered + take].copy_from_slice(&data[..take]);
            self.buffered += take;
            data = &data[take..];
            if self.buffered == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buffered = 0;
            }
        }
        while data.len() >= 64 {
            let (block, rest) = data.split_at(64);
            self.compress(block.try_into().expect("block of 64 bytes"));
            data = rest;
        }
        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffered = data.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let total_bits = self.total_bytes.wrapping_mul(8).to_be_bytes();
        self.buffer[self.buffered] = 0x80;
        self.buffered += 1;
        self.buffer[self.buffered..].fill(0);
        if self.buffered > 56 {
            let block = self.buffer;
            self.compress(&block);
            self.buffer = [0u8; 64];
        }
        self.buffer[56..64].copy_from_slice(&total_bits);
        let block = self.buffer;
        self.compress(&block);
        let mut out = [0u8; 32];
        for (index, word) in self.state.iter().enumerate() {
            out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (index, chunk) in block.chunks_exact(4).enumerate() {
            w[index] = u32::from_be_bytes(chunk.try_into().expect("4 bytes"));
        }
        for index in 16..64 {
            let s0 = {
                let x = w[index - 15];
                x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3)
            };
            let s1 = {
                let x = w[index - 2];
                x.rotate_right(17) ^ x.rotate_right(19) ^ (x >> 10)
            };
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let mut a = self.state[0];
        let mut b = self.state[1];
        let mut c = self.state[2];
        let mut d = self.state[3];
        let mut e = self.state[4];
        let mut f = self.state[5];
        let mut g = self.state[6];
        let mut h = self.state[7];
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[index])
                .wrapping_add(w[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 计算字节的 SHA-256 十六进制摘要（小写）。
pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    to_hex(&hasher.finalize())
}

/// 流式计算文件的 SHA-256（分块读，不把整包读进内存）。
pub fn sha256_hex_file(path: &Path) -> Result<String, String> {
    use std::io::BufRead;
    let file = fs::File::open(path).map_err(|error| error.to_string())?;
    let mut reader = std::io::BufReader::with_capacity(64 * 1024, file);
    let mut hasher = Sha256::new();
    loop {
        let filled = match reader.fill_buf() {
            Ok(filled) => filled,
            Err(error) => return Err(error.to_string()),
        };
        if filled.is_empty() {
            break;
        }
        let taken = filled.len();
        hasher.update(&filled[..taken]);
        reader.consume(taken);
    }
    Ok(to_hex(&hasher.finalize()))
}

/// 解析发布产物 `<asset>.sha256` 的内容：`"<hex>  <file>\n"`。
/// 只接受第一个空白分隔 token 恰好是 64 位十六进制的情况。
pub fn parse_sha256_asset(content: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(content).ok()?;
    let token = text.split_whitespace().next()?;
    if token.len() != 64 || !token.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    Some(token.to_ascii_lowercase())
}

// ---------------------------------------------------------------------------
// 下载 / 校验 / 解压
// ---------------------------------------------------------------------------

/// 有上限的流式落盘：Content-Length 超限直接拒绝；无长度头则边写边计数，
/// 超限立即中止并删除半截文件。绝不整包 buffer 进内存。
pub async fn stream_response_to_file(
    mut response: reqwest::Response,
    dest: &Path,
    max_bytes: u64,
) -> Result<(), String> {
    let total = response.content_length();
    if let Some(total) = total {
        if total > max_bytes {
            return Err(format!(
                "更新包过大：{total} 字节，超过上限 {max_bytes} 字节"
            ));
        }
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }

    fn abort(dest: &Path, message: String) -> String {
        let _ = fs::remove_file(dest);
        message
    }

    let mut file = match fs::File::create(dest) {
        Ok(file) => file,
        Err(error) => return Err(error.to_string()),
    };
    let mut written: u64 = 0;
    let mut last_percent = u32::MAX;
    loop {
        let chunk = match response.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(error) => {
                drop(file);
                return Err(abort(dest, error.to_string()));
            }
        };
        written += chunk.len() as u64;
        if written > max_bytes {
            drop(file);
            return Err(abort(
                dest,
                format!("更新包过大：下载流超过上限 {max_bytes} 字节"),
            ));
        }
        if let Err(error) = file.write_all(&chunk) {
            drop(file);
            return Err(abort(dest, error.to_string()));
        }
        if let Some(total) = total {
            if total > 0 {
                let percent = ((written as f64 / total as f64) * 100.0).floor().min(99.0) as u32;
                if percent != last_percent {
                    last_percent = percent;
                    set_progress(
                        "downloading",
                        percent,
                        &format!("正在下载新版本… {percent}%"),
                    );
                }
            }
        }
    }
    if let Err(error) = file.flush() {
        drop(file);
        return Err(abort(dest, error.to_string()));
    }
    drop(file);
    Ok(())
}

/// 目标平台上更新包里应有的二进制文件名。
pub fn wanted_binary_name() -> &'static str {
    if std::env::consts::OS == "windows" {
        "jitter.exe"
    } else {
        "jitter"
    }
}

/// 从 zip 中解压目标二进制。成员名必须**精确等于** `wanted`：
/// - suffix 匹配（`eviljitter.exe`）、嵌套同名（`pkg/jitter.exe`）、
///   错误架构文件名、多个同名成员，一律拒绝。
pub fn extract_binary_from_zip(
    zip_path: &Path,
    work_dir: &Path,
    wanted: &str,
) -> Result<PathBuf, String> {
    // 解压出的可执行文件尺寸 sanity 上限。
    const MAX_BINARY_BYTES: u64 = 256 * 1024 * 1024;
    if wanted.is_empty() || wanted.contains('/') || wanted.contains('\\') || wanted.contains("..") {
        return Err(format!("非法的目标文件名: {wanted}"));
    }
    let file = fs::File::open(zip_path).map_err(|error| error.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|error| error.to_string())?;

    let mut found: Vec<usize> = Vec::new();
    for index in 0..archive.len() {
        let entry = archive.by_index(index).map_err(|error| error.to_string())?;
        if entry.is_file() && entry.name() == wanted {
            if entry.size() > MAX_BINARY_BYTES {
                return Err(format!(
                    "压缩包里的 {wanted} 尺寸异常: {} 字节",
                    entry.size()
                ));
            }
            found.push(index);
        }
    }
    match found.len() {
        0 => {
            return Err(format!(
                "压缩包里没有找到 {wanted}（当前平台所需的精确文件名）"
            ))
        }
        1 => {}
        count => {
            return Err(format!(
                "压缩包里存在 {count} 个 {wanted}，无法确定目标，拒绝解压"
            ))
        }
    }

    let entry = archive
        .by_index(found[0])
        .map_err(|error| error.to_string())?;
    let target = work_dir.join(wanted);
    let mut out = match fs::File::create(&target) {
        Ok(out) => out,
        Err(error) => return Err(error.to_string()),
    };
    let copied = match std::io::copy(&mut entry.take(MAX_BINARY_BYTES + 1), &mut out) {
        Ok(copied) => copied,
        Err(error) => {
            drop(out);
            let _ = fs::remove_file(&target);
            return Err(error.to_string());
        }
    };
    drop(out);
    if copied > MAX_BINARY_BYTES {
        let _ = fs::remove_file(&target);
        return Err(format!(
            "压缩包里的 {wanted} 解压后超过大小上限: {MAX_BINARY_BYTES} 字节"
        ));
    }
    Ok(target)
}

async fn fetch_response(
    url: &str,
    timeout: Duration,
    proxy_fallback: bool,
) -> Result<reqwest::Response, String> {
    if proxy_fallback {
        return get_with_proxy_fallback(url, timeout, "").await;
    }
    let client = direct_client(timeout)?;
    client
        .get(url)
        .header("User-Agent", "Jitter")
        .send()
        .await
        .map_err(|error| error.to_string())
}

/// 下载并验证一个更新包，返回解压出的新二进制路径。
///
/// 顺序：取 `.sha256` → 流式限长下载 zip → SHA-256 校验 → 精确名解压。
/// 校验失败 / 超限 / 成员名不符：报错并清理，绝不进入解压或安装。
///
/// `proxy_fallback`：生产走 true（沿用代理回退链）；本地测试走 false
/// （直连 fixture，不受环境/系统代理影响）。
#[allow(clippy::too_many_arguments)]
pub async fn fetch_update_package(
    zip_url: &str,
    sha256_url: Option<&str>,
    work_dir: &Path,
    zip_name: &str,
    wanted_binary: &str,
    max_bytes: u64,
    proxy_fallback: bool,
) -> Result<PathBuf, String> {
    let sha_url = match sha256_url {
        Some(value) if !value.is_empty() => value,
        _ => return Err("发布缺少 .sha256 校验文件，为安全起见拒绝自动升级".to_string()),
    };
    fs::create_dir_all(work_dir).map_err(|error| error.to_string())?;

    set_progress("downloading", 0, "正在下载校验文件…");
    let mut sha_response = fetch_response(sha_url, Duration::from_secs(30), proxy_fallback).await?;
    if !sha_response.status().is_success() {
        return Err(format!(
            "下载校验文件失败：HTTP {}",
            sha_response.status().as_u16()
        ));
    }
    // 校验文件本身也限长，防被塞垃圾。
    const MAX_SHA256_ASSET_BYTES: usize = 256;
    let mut sha_bytes = Vec::with_capacity(MAX_SHA256_ASSET_BYTES + 1);
    while let Some(chunk) = sha_response
        .chunk()
        .await
        .map_err(|error| error.to_string())?
    {
        if chunk.len() > MAX_SHA256_ASSET_BYTES - sha_bytes.len() {
            return Err("校验文件内容异常（超过 256 字节）".to_string());
        }
        sha_bytes.extend_from_slice(&chunk);
    }
    if sha_bytes.is_empty() {
        return Err("校验文件为空".to_string());
    }
    let expected = parse_sha256_asset(&sha_bytes)
        .ok_or_else(|| "校验文件不是合法的 SHA-256 摘要".to_string())?;

    set_progress("downloading", 0, "正在下载新版本…");
    let zip_path = work_dir.join(zip_name);
    let response = fetch_response(zip_url, Duration::from_secs(10 * 60), proxy_fallback).await?;
    if !response.status().is_success() {
        return Err(format!("下载失败：HTTP {}", response.status().as_u16()));
    }
    stream_response_to_file(response, &zip_path, max_bytes).await?;

    set_progress("verifying", 98, "正在校验 SHA-256…");
    let actual = sha256_hex_file(&zip_path)?;
    if actual != expected {
        let _ = fs::remove_file(&zip_path);
        return Err(format!(
            "SHA-256 校验失败，更新包可能已被篡改（期望 {expected}，实际 {actual}）"
        ));
    }

    set_progress("extracting", 99, "正在解压…");
    extract_binary_from_zip(&zip_path, work_dir, wanted_binary)
}

/// 下载资产并解压出新二进制文件，返回其路径。
async fn download_and_extract(asset: &UpdateAsset) -> Result<PathBuf, String> {
    let work_dir = temp_work_dir();
    fetch_update_package(
        &asset.url,
        asset.sha256_url.as_deref(),
        &work_dir,
        &asset.name,
        wanted_binary_name(),
        DEFAULT_MAX_DOWNLOAD_BYTES,
        true,
    )
    .await
}

/// 替换正在运行的二进制并启动新版本。
fn install(new_binary: &Path) -> InstallOutcome {
    let current = match system::get_binary_path() {
        Some(path) => path,
        None => return InstallOutcome::Failed("当前不是安装版本，无法自动升级".to_string()),
    };
    set_progress("installing", 100, "正在替换程序文件…");

    install_using(
        new_binary,
        &current,
        next_install_operation(),
        &next_install_nonce(),
        |from, to| fs::rename(from, to),
        |path| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
            }
            if std::env::consts::OS == "macos" {
                // 下载来的二进制带隔离属性且签名失效，清掉两者否则 macOS 拒绝运行。
                let _ = Command::new("xattr")
                    .args(["-d", "com.apple.quarantine"])
                    .arg(path)
                    .status();
                let _ = Command::new("xattr").args(["-c"]).arg(path).status();
                let _ = Command::new("codesign")
                    .args(["--force", "--sign", "-"])
                    .arg(path)
                    .status();
            }
            spawn_successor(path)
        },
    )
}

static NEXT_INSTALL_OPERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
struct InstallPaths {
    current: PathBuf,
    staged: PathBuf,
    backup: PathBuf,
}

fn next_install_operation() -> u64 {
    let operation = NEXT_INSTALL_OPERATION.fetch_add(1, Ordering::Relaxed);
    assert_ne!(operation, u64::MAX, "安装操作标识已耗尽");
    operation
}

fn next_install_nonce() -> String {
    let operation = NEXT_INSTALL_OPERATION.fetch_add(1, Ordering::SeqCst);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or_default();
    format!("{nanos:x}-{operation:x}")
}

fn install_paths(current: &Path, operation: u64, nonce: &str) -> InstallPaths {
    let mut staged_name = current.as_os_str().to_os_string();
    staged_name.push(format!(".{}.{operation}.{nonce}.new", std::process::id()));
    let mut backup_name = current.as_os_str().to_os_string();
    backup_name.push(format!(".{}.{operation}.{nonce}.old", std::process::id()));
    InstallPaths {
        current: current.to_path_buf(),
        staged: PathBuf::from(staged_name),
        backup: PathBuf::from(backup_name),
    }
}

fn stage_new_binary(new_binary: &Path, staged: &Path) -> std::io::Result<()> {
    let mut input = fs::File::open(new_binary)?;
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(staged)?;
    io::copy(&mut input, &mut output)?;
    output.sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(new_binary)?.permissions().mode();
        fs::set_permissions(staged, fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

fn install_using<R, S>(
    new_binary: &Path,
    current: &Path,
    operation: u64,
    nonce: &str,
    mut rename: R,
    spawn: S,
) -> InstallOutcome
where
    R: FnMut(&Path, &Path) -> std::io::Result<()>,
    S: FnOnce(&Path) -> Result<(), String>,
{
    let paths = install_paths(current, operation, nonce);
    let cleanup = || fs::remove_file(&paths.staged);
    let cleanup_suffix = |result: std::io::Result<()>| match result {
        Ok(()) => String::new(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => format!("；清理本次暂存文件失败：{error}"),
    };

    // 先完整拷贝到同目录的专属 .new，再交换；绝不删除其他操作留下的文件。
    // Windows 允许给运行中的 exe 改名，因此第一次 rename 不会丢失旧程序。
    if let Err(error) = stage_new_binary(new_binary, &paths.staged) {
        let mut message = format!("准备新程序文件失败：{error}");
        message.push_str(&cleanup_suffix(cleanup()));
        return InstallOutcome::Failed(message);
    }
    if let Err(error) = rename(&paths.current, &paths.backup) {
        let mut message = format!("无法重命名当前程序（可能被占用）：{error}");
        message.push_str(&cleanup_suffix(cleanup()));
        return InstallOutcome::Failed(message);
    }
    if let Err(error) = rename(&paths.staged, &paths.current) {
        let mut message = match rename(&paths.backup, &paths.current) {
            Ok(()) => format!("替换程序文件失败：{error}；回滚成功，已恢复原程序"),
            Err(rollback_error) => format!(
                "替换程序文件失败：{error}；回滚失败：{rollback_error}；原程序保留在 {}",
                paths.backup.display()
            ),
        };
        message.push_str(&cleanup_suffix(cleanup()));
        return InstallOutcome::Failed(message);
    }

    match spawn(&paths.current) {
        Ok(()) => InstallOutcome::Installed,
        Err(error) => InstallOutcome::InstalledRestartFailed(error),
    }
}

/// 拉起新版本。spawn 成功即表示系统已创建子进程；子进程会自行有界等待旧进程
/// 释放单实例锁，父进程不能再等一个依赖抢锁才能产生的 ready 信号。
fn spawn_successor(exe: &std::path::Path) -> Result<(), String> {
    // 交接时把当前数据库路径显式传给新进程：新进程即使因为工作目录/配置文件
    // 探测结果不同，也不会换到另一个库（数据目录切换保护的第二道保险）。
    let db_path = crate::config::get_active_config().db_path;
    let args: Vec<String> = std::env::args().skip(1).collect();
    spawn_successor_using(
        exe,
        Some(db_path.as_str()),
        &args,
        |command| spawn_detached(command).map(|_| ()),
    )
}

fn configure_detached(command: &mut Command, breakaway: bool) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: pre_exec 里只调用 async-signal-safe 的 setsid()。
        unsafe {
            command.pre_exec(|| {
                let _ = libc::setsid();
                Ok(())
            });
        }
        let _ = breakaway;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP (| CREATE_BREAKAWAY_FROM_JOB)
        let mut flags = 0x0000_0008 | 0x0000_0200;
        if breakaway {
            flags |= 0x0100_0000;
        }
        command.creation_flags(flags);
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (command, breakaway);
    }
}

fn spawn_successor_using(
    exe: &std::path::Path,
    db_path: Option<&str>,
    args: &[String],
    mut spawn: impl FnMut(Command) -> io::Result<()>,
) -> Result<(), String> {
    let build = |breakaway: bool| {
        let mut command = Command::new(exe);
        // 沿用当前进程的命令行参数（--port / --host 等），避免重启后换端口。
        command
            .args(args)
            .env(STARTUP_HANDOFF_ENV, STARTUP_HANDOFF_MS.to_string())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if let Some(db_path) = db_path.map(str::trim).filter(|path| !path.is_empty()) {
            command.env(crate::config::DB_PATH_ENV, db_path);
        }
        configure_detached(&mut command, breakaway);
        command
    };
    #[cfg(windows)]
    {
        match spawn(build(true)) {
            Ok(()) => Ok(()),
            // 5 = ERROR_ACCESS_DENIED：当前 job 不允许 breakaway，去掉该标志重试。
            Err(error) if error.raw_os_error() == Some(5) => {
                spawn(build(false)).map_err(|error| error.to_string())
            }
            Err(error) => Err(error.to_string()),
        }
    }
    #[cfg(not(windows))]
    {
        spawn(build(false)).map_err(|error| error.to_string())
    }
}

/// 启动一个比本进程活得久的进程（脱离标志已由调用方配置）。
fn spawn_detached(mut command: Command) -> io::Result<std::process::Child> {
    command.spawn()
}

static APPLY_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static UPDATE_APPLIED: AtomicBool = AtomicBool::new(false);

/// 文件替换与自动重启是两个独立阶段；替换成功后，重启失败不代表未安装。
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallOutcome {
    Installed,
    InstalledRestartFailed(String),
    Failed(String),
}

impl From<Result<(), String>> for InstallOutcome {
    fn from(result: Result<(), String>) -> Self {
        match result {
            Ok(()) => Self::Installed,
            Err(message) => Self::Failed(message),
        }
    }
}

/// 下载并安装最新 Release。
///
/// 返回 `(installed, should_shutdown, message)`：安装成功但重启失败时
/// `installed = true`、`should_shutdown = false`，调用方不得退出旧进程。
pub async fn apply_update(info: &UpdateInfo) -> (bool, bool, String) {
    apply_update_using(
        info,
        || download_and_extract(info.asset.as_ref().unwrap()),
        install,
    )
    .await
}

async fn apply_update_using<F, Fut, I, R>(
    info: &UpdateInfo,
    prepare: F,
    install_new: I,
) -> (bool, bool, String)
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<PathBuf, String>>,
    I: FnOnce(&Path) -> R + Send + 'static,
    R: Into<InstallOutcome> + Send + 'static,
{
    let _apply_guard = APPLY_LOCK.lock().await;
    if UPDATE_APPLIED.load(Ordering::SeqCst) {
        return (
            false,
            false,
            "升级已经安装，请确认程序已重启（自动重启失败时请手动重启）".to_string(),
        );
    }
    if info.asset.is_none() {
        return (
            false,
            false,
            info.error
                .clone()
                .unwrap_or_else(|| "没有可用的更新包".to_string()),
        );
    }
    if !info.available {
        return (false, false, "当前已经是最新版本".to_string());
    }
    let result: InstallOutcome = match prepare().await {
        Ok(new_binary) => match tokio::task::spawn_blocking(move || install_new(&new_binary)).await
        {
            Ok(outcome) => outcome.into(),
            Err(error) => InstallOutcome::Failed(format!("升级安装任务异常退出：{error}")),
        },
        Err(message) => InstallOutcome::Failed(message),
    };
    let (should_shutdown, message) = match result {
        InstallOutcome::Installed => (true, "升级完成，正在重启…".to_string()),
        InstallOutcome::InstalledRestartFailed(error) => (
            false,
            format!("升级已安装，但自动重启失败，请手动重启：{error}"),
        ),
        InstallOutcome::Failed(message) => {
            set_progress_error(&message);
            return (false, false, message);
        }
    };
    UPDATE_APPLIED.store(true, Ordering::SeqCst);
    set_progress("done", 100, &message);
    (true, should_shutdown, message)
}

#[doc(hidden)]
pub async fn apply_update_with_for_test<F, Fut, I, R>(
    info: &UpdateInfo,
    prepare: F,
    install_new: I,
) -> (bool, bool, String)
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<PathBuf, String>>,
    I: FnOnce(&Path) -> R + Send + 'static,
    R: Into<InstallOutcome> + Send + 'static,
{
    apply_update_using(info, prepare, install_new).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::io;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    static TEST_STATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    static NEXT_TEST_DIR: AtomicUsize = AtomicUsize::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            let serial = NEXT_TEST_DIR.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "jitter-updater-{label}-{}-{}-{serial}",
                std::process::id(),
                crate::executor::now_ms()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_fixture(path: &Path, contents: &str) {
        fs::write(path, contents).unwrap();
    }

    fn read_fixture(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    fn real_rename(from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    fn available_update() -> UpdateInfo {
        UpdateInfo {
            current: "1.0.0".into(),
            latest: Some("1.1.0".into()),
            available: true,
            notes: None,
            url: None,
            published_at: None,
            asset: Some(UpdateAsset {
                name: asset_name(),
                url: "https://example.com/update.zip".into(),
                size: 1,
                sha256_url: Some("https://example.com/update.zip.sha256".into()),
            }),
            error: None,
        }
    }

    #[test]
    fn install_paths_are_unique_per_operation_and_stay_beside_executable() {
        let dir = TestDir::new("paths");
        let current = dir.path().join("jitter.exe");
        let first = install_paths(&current, 41, "nonce-a");
        let second = install_paths(&current, 42, "nonce-b");

        assert_ne!(first.staged, second.staged);
        assert_ne!(first.backup, second.backup);
        for (paths, operation) in [(&first, "41"), (&second, "42")] {
            assert_eq!(paths.current, current);
            assert_eq!(paths.staged.parent(), Some(dir.path()));
            assert_eq!(paths.backup.parent(), Some(dir.path()));
            for path in [&paths.staged, &paths.backup] {
                let name = path.file_name().unwrap().to_string_lossy();
                assert!(
                    name.contains(&std::process::id().to_string()),
                    "缺少进程标识：{name}"
                );
                assert!(name.contains(operation), "缺少单调操作标识：{name}");
            }
        }
        assert!(first
            .staged
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with(".new"));
        assert!(first
            .backup
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with(".old"));
    }

    #[test]
    fn install_operation_ids_are_monotonic() {
        let first = next_install_operation();
        let second = next_install_operation();
        assert!(second > first, "操作标识必须单调递增：{first}, {second}");
    }

    #[test]
    fn install_using_exchanges_real_files_without_touching_stale_residues() {
        let dir = TestDir::new("exchange");
        let current = dir.path().join("jitter.exe");
        let new_binary = dir.path().join("downloaded.exe");
        write_fixture(&current, "old executable");
        write_fixture(&new_binary, "new executable");

        let fixed_staged = dir.path().join("jitter.exe.new");
        let fixed_backup = dir.path().join("jitter.exe.old");
        write_fixture(&fixed_staged, "unrelated fixed new");
        write_fixture(&fixed_backup, "unrelated fixed old");
        let stale = install_paths(&current, 40, "stale-nonce");
        write_fixture(&stale.staged, "unrelated unique new");
        write_fixture(&stale.backup, "unrelated unique old");

        let paths = install_paths(&current, 41, "nonce-a");
        let spawned_contents = Cell::new(None);
        let outcome = install_using(&new_binary, &current, 41, "nonce-a", real_rename, |path| {
            spawned_contents.set(Some(read_fixture(path)));
            Ok(())
        });

        assert_eq!(outcome, InstallOutcome::Installed);
        assert_eq!(
            spawned_contents.into_inner().as_deref(),
            Some("new executable")
        );
        assert_eq!(read_fixture(&current), "new executable");
        assert_eq!(read_fixture(&paths.backup), "old executable");
        assert!(!paths.staged.exists(), "本次暂存文件应已交换到目标位置");
        assert_eq!(read_fixture(&fixed_staged), "unrelated fixed new");
        assert_eq!(read_fixture(&fixed_backup), "unrelated fixed old");
        assert_eq!(read_fixture(&stale.staged), "unrelated unique new");
        assert_eq!(read_fixture(&stale.backup), "unrelated unique old");
    }

    #[test]
    fn install_using_rolls_back_when_second_rename_fails() {
        let dir = TestDir::new("rollback-success");
        let current = dir.path().join("jitter.exe");
        let new_binary = dir.path().join("downloaded.exe");
        write_fixture(&current, "old executable");
        write_fixture(&new_binary, "new executable");
        let paths = install_paths(&current, 51, "rollback-a");
        let attempts = Cell::new(0);
        let rename = |from: &Path, to: &Path| {
            attempts.set(attempts.get() + 1);
            if attempts.get() == 2 {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "second rename denied",
                ))
            } else {
                real_rename(from, to)
            }
        };

        let outcome = install_using(
            &new_binary,
            &current,
            51,
            "rollback-a",
            rename,
            |_| -> Result<(), String> { panic!("替换失败时不得启动新程序") },
        );

        let InstallOutcome::Failed(message) = outcome else {
            panic!("第二次 rename 失败必须返回安装失败：{outcome:?}");
        };
        assert!(
            message.contains("替换程序文件失败"),
            "应保留替换错误：{message}"
        );
        assert!(
            message.contains("回滚成功"),
            "应明确说明回滚成功：{message}"
        );
        assert!(!message.contains("回滚失败"), "不得混淆回滚结果：{message}");
        assert_eq!(read_fixture(&current), "old executable");
        assert!(!paths.backup.exists(), "回滚成功后本次备份应已还原");
        assert!(!paths.staged.exists(), "失败后应清理本次暂存文件");
    }

    #[test]
    fn install_using_reports_rollback_failure_and_preserves_backup() {
        let dir = TestDir::new("rollback-failure");
        let current = dir.path().join("jitter.exe");
        let new_binary = dir.path().join("downloaded.exe");
        write_fixture(&current, "old executable");
        write_fixture(&new_binary, "new executable");
        let paths = install_paths(&current, 61, "rollback-b");
        let attempts = Cell::new(0);
        let rename = |from: &Path, to: &Path| {
            attempts.set(attempts.get() + 1);
            if attempts.get() == 2 {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "second rename denied",
                ))
            } else if attempts.get() == 3 {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "rollback denied",
                ))
            } else {
                real_rename(from, to)
            }
        };

        let outcome = install_using(
            &new_binary,
            &current,
            61,
            "rollback-b",
            rename,
            |_| -> Result<(), String> { panic!("替换失败时不得启动新程序") },
        );

        let InstallOutcome::Failed(message) = outcome else {
            panic!("回滚失败必须返回安装失败：{outcome:?}");
        };
        assert!(
            message.contains("替换程序文件失败"),
            "应保留替换错误：{message}"
        );
        assert!(
            message.contains("回滚失败"),
            "应明确说明回滚失败：{message}"
        );
        assert!(
            message.contains("rollback denied"),
            "应保留回滚错误：{message}"
        );
        assert!(!message.contains("回滚成功"), "不得混淆回滚结果：{message}");
        assert!(!current.exists(), "回滚失败时不得假装目标程序已恢复");
        assert_eq!(read_fixture(&paths.backup), "old executable");
        assert!(!paths.staged.exists(), "失败后应清理本次暂存文件");
    }

    #[test]
    fn install_using_distinguishes_restart_failure_after_successful_exchange() {
        let dir = TestDir::new("restart-failure");
        let current = dir.path().join("jitter.exe");
        let new_binary = dir.path().join("downloaded.exe");
        write_fixture(&current, "old executable");
        write_fixture(&new_binary, "new executable");

        let outcome = install_using(
            &new_binary,
            &current,
            71,
            "restart-failure",
            real_rename,
            |path| {
                assert_eq!(read_fixture(path), "new executable");
                Err("自动重启失败：拒绝访问".to_string())
            },
        );

        assert_eq!(
            outcome,
            InstallOutcome::InstalledRestartFailed("自动重启失败：拒绝访问".to_string())
        );
        assert_eq!(read_fixture(&current), "new executable");
    }

    #[test]
    fn successor_launch_does_not_wait_for_old_process_release() {
        let mut called = false;
        let args = vec!["--port".to_string(), "8080".to_string()];
        spawn_successor_using(Path::new("unused-successor"), None, &args, |command| {
            called = true;
            let seen: Vec<String> = command
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            assert_eq!(seen, vec!["--port", "8080"], "重启必须沿用原命令行参数");
            let expected: std::ffi::OsString = STARTUP_HANDOFF_MS.to_string().into();
            assert_eq!(
                command
                    .get_envs()
                    .find(|(key, _)| *key == STARTUP_HANDOFF_ENV),
                Some((STARTUP_HANDOFF_ENV.as_ref(), Some(expected.as_os_str())))
            );
            assert_eq!(
                command.get_envs().count(),
                1,
                "只配置旧进程释放锁后的交接等待，不等待依赖启动的 ready 文件"
            );
            Ok(())
        })
        .expect("spawn success is sufficient");
        assert!(called);
    }

    #[test]
    fn successor_launch_passes_the_current_database_path() {
        // 升级交接必须把当前库路径显式传给新进程：即使新进程解析出的默认
        // 数据目录不同（比如工作目录/配置文件探测差异），也不能换库。
        spawn_successor_using(
            Path::new("unused-successor"),
            Some("D:\\data\\app.db"),
            &[],
            |command| {
                assert_eq!(
                    command
                        .get_envs()
                        .find(|(key, _)| *key == crate::config::DB_PATH_ENV),
                    Some((
                        std::ffi::OsStr::new(crate::config::DB_PATH_ENV),
                        Some(std::ffi::OsStr::new("D:\\data\\app.db"))
                    ))
                );
                Ok(())
            },
        )
        .expect("spawn success is sufficient");
        // 空路径不写环境变量，避免把未初始化的默认相对路径传给新进程。
        spawn_successor_using(Path::new("unused-successor"), Some("   "), &[], |command| {
            assert_eq!(
                command
                    .get_envs()
                    .find(|(key, _)| *key == crate::config::DB_PATH_ENV),
                None
            );
            Ok(())
        })
        .expect("spawn success is sufficient");
    }

    #[test]
    fn staging_never_truncates_an_existing_operation_file() {
        let dir = TestDir::new("stage-collision");
        let source = dir.path().join("download");
        let staged = dir.path().join("existing.new");
        write_fixture(&source, "new binary");
        write_fixture(&staged, "unrelated residue");
        let error = stage_new_binary(&source, &staged).expect_err("collision");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(read_fixture(&staged), "unrelated residue");
    }

    #[tokio::test]
    async fn installed_update_with_failed_restart_is_success_and_idempotent() {
        let _state_guard = TEST_STATE_LOCK.lock().await;
        UPDATE_APPLIED.store(false, Ordering::SeqCst);
        let info = available_update();

        let (installed, should_shutdown, message) = apply_update_with_for_test(
            &info,
            || async { Ok(PathBuf::from("unused-update-binary")) },
            |_| InstallOutcome::InstalledRestartFailed("自动重启失败：拒绝访问".to_string()),
        )
        .await;

        assert!(installed, "文件已替换，重启失败不应被当成未安装：{message}");
        assert!(
            !should_shutdown,
            "重启失败时旧进程不能退出，否则整机服务会消失：{message}"
        );
        assert!(
            message.contains("手动重启"),
            "应明确要求手动重启：{message}"
        );
        assert!(
            UPDATE_APPLIED.load(Ordering::SeqCst),
            "已安装状态必须阻止重复安装"
        );

        let (second_ok, second_shutdown, second_message) = apply_update_with_for_test(
            &info,
            || async { panic!("第二次 apply 不得再次下载") },
            |_| -> InstallOutcome { panic!("第二次 apply 不得再次替换文件") },
        )
        .await;
        assert!(!second_ok, "已安装的更新必须被幂等拒绝：{second_message}");
        assert!(!second_shutdown);
        assert!(
            second_message.contains("已经安装"),
            "应说明拒绝原因：{second_message}"
        );
    }

    #[tokio::test]
    async fn concurrent_apply_is_serialized_before_file_installation() {
        let _state_guard = TEST_STATE_LOCK.lock().await;
        UPDATE_APPLIED.store(false, Ordering::SeqCst);
        let info = available_update();
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let installed = Arc::new(AtomicUsize::new(0));
        let run = || async {
            let active = active.clone();
            let max_active = max_active.clone();
            let installed = installed.clone();
            apply_update_with_for_test(
                &info,
                move || {
                    let active = active.clone();
                    let max_active = max_active.clone();
                    async move {
                        let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                        max_active.fetch_max(now, Ordering::SeqCst);
                        tokio::task::yield_now().await;
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok(PathBuf::from("unused-update-binary"))
                    }
                },
                move |_| {
                    installed.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await
        };
        let (first, second) = tokio::join!(run(), run());
        assert!(first.0, "{first:?}");
        assert!(!second.0, "同一进程只能安装一次升级");
        assert_eq!(
            max_active.load(Ordering::SeqCst),
            1,
            "下载与安装不得并发进行"
        );
        assert_eq!(installed.load(Ordering::SeqCst), 1);
    }
}
