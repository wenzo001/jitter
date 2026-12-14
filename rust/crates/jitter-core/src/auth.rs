//! 访问密码与会话（领域逻辑）。
//!
//! ## 为什么是「哈希」而不是「加密」
//!
//! 用户要的是「数据库里扫不出来」。加密一定存在一把密钥，而密钥只能和数据库放在
//! 同一台机器上——等于把钥匙和锁放一起，拷走库的人顺手就把钥匙也拷走了。
//! 所以这里存的是 **Argon2id 哈希**：单向、每次带新的随机盐、同一密码每次算出来都
//! 不一样。库被拿走也只能逐个猜，猜的成本由 Argon2 的内存硬参数决定（比纯迭代的
//! PBKDF2 更抗 GPU/ASIC）。
//!
//! 存的是标准 PHC 串（`$argon2id$v=19$m=19456,t=2,p=1$<盐>$<哈希>`）：
//! 参数随串走，将来调高参数或换算法可以按前缀识别、登录成功后重算并覆盖，
//! 不需要让老密码失效。
//!
//! ## 会话为什么不存明文 token
//!
//! 会话表如果直接存 token，那么「拿到库」就等于「拿到所有人的登录状态」。
//! 这里存的是 `SHA-256(token)`：只有浏览器里那个 Cookie 才能反查回会话，
//! 库里的哈希不能当 Cookie 用。token 本身是 256 位随机数，不需要慢哈希。
//!
//! ## 这一层不碰 HTTP
//!
//! Cookie 的读写、限速、401 响应都在 `jitter-app/src/auth.rs`。这样本模块
//! 可以只用数据库做单元测试（见文件末尾）。

use std::sync::LazyLock;

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use base64::Engine as _;
use ring::digest::{digest, SHA256};
use ring::rand::{SecureRandom, SystemRandom};

use crate::db::{self, AuthSession, DbError};
use crate::executor::now_ms;

/// 盐长度：16 字节（128 位），由 `SaltString` 用系统随机数生成。
const SALT_LEN: usize = 16;

/// 访问密码模式。只有两态——没有「待定」：默认就是关闭，
/// 想开的人自己去设置页里开，不动任何人的既有习惯。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMode {
    Disabled,
    Enabled,
}

impl AuthMode {
    pub fn as_str(self) -> &'static str {
        match self {
            AuthMode::Disabled => "disabled",
            AuthMode::Enabled => "enabled",
        }
    }

    fn parse(raw: &str) -> AuthMode {
        // 只有明确的 `enabled` 才算开启；其它任何值（含空、拼错、老库没有这个键）
        // 都按关闭处理，宁可少拦也不要无故把人锁在门外。
        if raw.trim() == "enabled" {
            AuthMode::Enabled
        } else {
            AuthMode::Disabled
        }
    }
}

/// 会话有效期：30 天。与 Cookie 的 `Max-Age` 保持一致。
pub const SESSION_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// 续期节流：距上次活跃超过 24 小时才写库续一次。
///
/// 用户要的是「同一个浏览器同一个 IP 一直在用就不用再输」——那是滑动有效期；
/// 但如果每个请求都更新一次 `expires_at`，一个开着页面的标签页就会每秒写一次库。
pub const SESSION_REFRESH_MS: i64 = 24 * 60 * 60 * 1000;

/// 同一 IP 最多保留多少条会话（超出按活跃时间淘汰最旧的）。
pub const MAX_SESSIONS_PER_IP: i64 = 20;

pub const MIN_PASSWORD_BYTES: usize = 8;
pub const MAX_PASSWORD_BYTES: usize = 128;

/// 明确拒掉的弱口令。不做复杂度硬性要求（那只会逼出 `Passw0rd!2024`），
/// 只挡住真正的空转：这些是自动化脚本第一个会试的。
const WEAK_PASSWORDS: &[&str] = &[
    "12345678",
    "123456789",
    "1234567890",
    "password",
    "password1",
    "passw0rd",
    "qwertyui",
    "qwerty123",
    "abc12345",
    "admin123",
    "iloveyou",
    "11111111",
    "88888888",
    "jitter123",
];

fn base64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn random_bytes(len: usize) -> Result<Vec<u8>, DbError> {
    let mut bytes = vec![0u8; len];
    // 系统熵源（ring 内部走 Windows CNG / Linux getrandom）；失败说明环境已经坏了，
    // 宁可报错也不要退化成一个可预测的序列。
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| DbError("系统随机数不可用，无法安全地生成密码盐或会话 token".into()))?;
    Ok(bytes)
}

/// 当前模式（读库）。
///
/// 一致性兜底：`enabled` 却没有密码行，说明库被手工改过或写坏了。
/// 这时按 `disabled` 处理并顺手把模式修回去——但不能「静默放行」：
/// 会写一条 warn，让「删掉哈希行来绕过密码」这件事至少留下痕迹。
pub fn mode() -> Result<AuthMode, DbError> {
    let raw = db::get_setting(db::AUTH_MODE_SETTING)?.unwrap_or_default();
    let mode = AuthMode::parse(&raw);
    if mode == AuthMode::Enabled && db::auth_credential_hash()?.is_none() {
        tracing::warn!(
            "authMode=enabled 但数据库里没有密码派生结果，已按未开启访问密码处理并修正设置"
        );
        db::set_setting(db::AUTH_MODE_SETTING, Some("disabled"))?;
        return Ok(AuthMode::Disabled);
    }
    Ok(mode)
}

/// 密码最后一次设置/修改的时间（毫秒）。
pub fn password_updated_at() -> Result<Option<i64>, DbError> {
    db::auth_credential_updated_at()
}

/// 校验新密码是否符合规则。返回 `Err(提示文案)`，文案直接给界面用。
pub fn validate_password(password: &str) -> Result<(), String> {
    if password.trim().is_empty() {
        return Err("密码不能为空".into());
    }
    // 下限按「字符数」算：中文密码一个字符占 3 字节，按字节算会把 3 个汉字当成合格。
    // 上限按「字节数」算：Argon2 的输入是字节，128 字节是我们自己定的安全边界。
    let chars = password.chars().count();
    if chars < MIN_PASSWORD_BYTES {
        return Err(format!("密码至少 {MIN_PASSWORD_BYTES} 个字符"));
    }
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(format!("密码不能超过 {MAX_PASSWORD_BYTES} 个字符"));
    }
    let lowered = password.to_ascii_lowercase();
    if WEAK_PASSWORDS.iter().any(|weak| lowered == *weak) {
        return Err("这个密码太常见了，换一个".into());
    }
    Ok(())
}

/// 生成密码哈希（Argon2id PHC 串）。
///
/// 参数取 `Argon2::default()`：Argon2id v19、m=19456 KiB（19 MiB）、t=2、p=1，
/// 正好是 OWASP 的推荐档。一次约 30–80ms——只在登录 / 设密码时发生，不拖日常请求。
pub fn hash_password(password: &str) -> Result<String, DbError> {
    let salt = SaltString::encode_b64(&random_bytes(SALT_LEN)?)
        .map_err(|error| DbError(format!("生成密码盐失败：{error}")))?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|error| DbError(format!("密码哈希失败：{error}")))
}

/// 校验密码。没设密码时返回 false（调用方本来也不该走到这里）。
pub fn verify_password(password: &str) -> Result<bool, DbError> {
    let Some(stored) = db::auth_credential_hash()? else {
        return Ok(false);
    };
    let Ok(parsed) = PasswordHash::new(&stored) else {
        tracing::error!("数据库里的密码哈希无法解析，请用 `jitter auth reset` 重置");
        return Ok(false);
    };
    // 内部是常数时间比较；参数取自 PHC 串本身，所以将来调高参数后老密码继续有效。
    Ok(Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok())
}

/// 设置（或修改）密码，并把模式切到 `enabled`。
pub fn set_password(password: &str) -> Result<(), DbError> {
    let hash = hash_password(password)?;
    db::save_auth_credential(&hash, now_ms())
}

/// 关闭密码保护（删密码 + 删全部会话）。
pub fn disable() -> Result<(), DbError> {
    db::clear_auth()
}

/// 新会话 token：32 字节系统随机数，base64url 无填充（43 个字符）。
///
/// 必须用系统熵源，不能用项目里那个 xorshift 伪随机——后者可预测，
/// 猜中就等于拿到别人的会话。
pub fn new_session_token() -> String {
    // 熵源不可用属于「环境已经坏了」：返回空串会被上层当成无 Cookie，
    // 等于安全地失败（登不进去，而不是发一个可预测的 token）。
    match random_bytes(32) {
        Ok(bytes) => base64url(&bytes),
        Err(error) => {
            tracing::error!("生成会话 token 失败：{error}");
            String::new()
        }
    }
}

/// 会话在库里的键：`SHA-256(token)` 的小写十六进制。
pub fn token_hash(token: &str) -> String {
    let digest = digest(&SHA256, token.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest.as_ref() {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

/// 会话校验结果。区分「没有」「过期」「IP 不符」三个原因，
/// 是为了让运维在日志里能看懂为什么同事被要求重新输密码。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionCheck {
    Valid {
        session: AuthSession,
        /// 是否该顺手续期（距上次活跃超过 `SESSION_REFRESH_MS`）。
        renew: bool,
    },
    /// 库里没有这条会话（Cookie 是伪造的 / 已被踢 / 已被清空）。
    Unknown,
    /// 有这条会话但已过期（清掉它）。
    Expired,
    /// 会话绑定的 IP 与本次请求的来源不一致。
    WrongIp,
}

impl SessionCheck {
    pub fn session(&self) -> Option<&AuthSession> {
        match self {
            SessionCheck::Valid { session, .. } => Some(session),
            _ => None,
        }
    }
}

/// 为该 IP 开一条新会话，返回明文 token（只回给浏览器，不落库）。
pub fn start_session(ip: Option<&str>, user_agent: Option<&str>) -> Result<String, DbError> {
    let now = now_ms();
    // 顺手清理过期会话：开新会话时做一次，成本只有一条 DELETE。
    let _ = db::purge_expired_auth_sessions(now);
    let token = new_session_token();
    if token.is_empty() {
        return Err(DbError("生成会话 token 失败".into()));
    }
    let session = AuthSession {
        token_hash: token_hash(&token),
        created_at: now,
        last_seen_at: now,
        expires_at: now + SESSION_TTL_MS,
        ip: ip
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty()),
        user_agent: user_agent
            .map(|value| truncate(value.trim(), 200))
            .filter(|value| !value.is_empty()),
    };
    db::save_auth_session(&session, MAX_SESSIONS_PER_IP)?;
    Ok(token)
}

/// 校验并（必要时）续期一条会话。
///
/// `bind_ip` = true 时，会话与来源 IP 绑定：换机器/换 IP 就得重新输密码。
/// 拿不到对端 IP（`ip == None`，例如测试里没有 ConnectInfo）时跳过 IP 校验，
/// 否则一个拿不到 IP 的环境会让所有人都登不进去。
pub fn check_session(
    token: &str,
    ip: Option<&str>,
    bind_ip: bool,
) -> Result<SessionCheck, DbError> {
    let token = token.trim();
    if token.is_empty() {
        return Ok(SessionCheck::Unknown);
    }
    let hash = token_hash(token);
    let Some(mut session) = db::auth_session(&hash)? else {
        return Ok(SessionCheck::Unknown);
    };
    let now = now_ms();
    if session.expires_at <= now {
        let _ = db::delete_auth_session(&hash);
        return Ok(SessionCheck::Expired);
    }
    if bind_ip {
        if let (Some(bound), Some(current)) = (session.ip.as_deref(), ip) {
            // 常数时间比较没有意义（IP 不是秘密），这里只求可读。
            if !bound.eq_ignore_ascii_case(current.trim()) {
                return Ok(SessionCheck::WrongIp);
            }
        }
    }
    let renew = now.saturating_sub(session.last_seen_at) >= SESSION_REFRESH_MS;
    if renew {
        let expires_at = now + SESSION_TTL_MS;
        // 续期失败不该让请求失败：会话本身还有效，下次再试。
        if let Err(error) = db::touch_auth_session(&hash, now, expires_at) {
            tracing::warn!("会话续期失败（不影响本次请求）：{error}");
        } else {
            session.last_seen_at = now;
            session.expires_at = expires_at;
        }
    }
    Ok(SessionCheck::Valid { session, renew })
}

pub fn end_session(token: &str) {
    let token = token.trim();
    if token.is_empty() {
        return;
    }
    if let Err(error) = db::delete_auth_session(&token_hash(token)) {
        tracing::warn!("删除会话失败：{error}");
    }
}

/// 改密码后：保留当前会话，踢掉其它所有会话。
pub fn end_other_sessions(token: &str) {
    let token = token.trim();
    if token.is_empty() {
        return;
    }
    if let Err(error) = db::delete_other_auth_sessions(&token_hash(token)) {
        tracing::warn!("清理其它会话失败：{error}");
    }
}

pub fn list_sessions() -> Result<Vec<AuthSession>, DbError> {
    db::list_auth_sessions()
}

/// 启动时清理一次过期会话（每天再清一次，见 app 层的定时任务）。
pub fn purge_expired() -> usize {
    match db::purge_expired_auth_sessions(now_ms()) {
        Ok(count) => count,
        Err(error) => {
            tracing::warn!("清理过期会话失败：{error}");
            0
        }
    }
}

fn truncate(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

/// 全局「模式缓存」：每个请求都去读库没必要，但改密码后必须立刻生效。
static MODE_CACHE: LazyLock<std::sync::RwLock<Option<AuthMode>>> =
    LazyLock::new(|| std::sync::RwLock::new(None));

/// 读模式（带缓存）。读库失败时按 `Disabled` 处理并记日志。
///
/// 为什么失败是「放行」而不是「拦住」：这个功能是给内网工具加的一层额外门，
/// 数据库坏了的时候如果失败成 `enabled`，用户连登录页都验证不了（密码也在同一个库里），
/// 只能去服务器上敲命令；而能弄坏数据库的人早就不需要绕过这层门了。
pub fn cached_mode() -> AuthMode {
    if let Ok(guard) = MODE_CACHE.read() {
        if let Some(mode) = *guard {
            return mode;
        }
    }
    match mode() {
        Ok(mode) => {
            if let Ok(mut guard) = MODE_CACHE.write() {
                *guard = Some(mode);
            }
            mode
        }
        Err(error) => {
            tracing::warn!("读取访问密码模式失败，本次按「未开启」处理：{error}");
            AuthMode::Disabled
        }
    }
}

/// 改密码 / 开关密码后必须调用，否则缓存会让新设置延迟生效。
pub fn invalidate_mode_cache() {
    if let Ok(mut guard) = MODE_CACHE.write() {
        *guard = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_parsing_treats_everything_but_enabled_as_disabled() {
        assert_eq!(AuthMode::parse("enabled"), AuthMode::Enabled);
        assert_eq!(AuthMode::parse(" enabled "), AuthMode::Enabled);
        // 拼错、空值、老库没有这个键 —— 一律关闭，不能把用户锁在门外。
        assert_eq!(AuthMode::parse(""), AuthMode::Disabled);
        assert_eq!(AuthMode::parse("enable"), AuthMode::Disabled);
        assert_eq!(AuthMode::parse("true"), AuthMode::Disabled);
    }

    #[test]
    fn password_validation_rejects_short_blank_and_common_passwords() {
        assert!(validate_password("abcd1234").is_ok());
        assert!(validate_password("").is_err());
        assert!(validate_password("   ").is_err());
        assert!(validate_password("short").is_err());
        assert!(validate_password("12345678").is_err(), "常见弱口令必须拒掉");
        assert!(validate_password(&"x".repeat(MAX_PASSWORD_BYTES + 1)).is_err());
    }

    #[test]
    fn password_hash_is_a_self_describing_phc_string_and_verifies() {
        let stored = hash_password("correct horse").expect("hash");
        // 自描述 PHC 串：算法、版本、参数都在串里，将来调参数不用改库。
        assert!(stored.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"), "{stored}");
        // 明文不能出现在哈希串里。
        assert!(!stored.contains("correct"), "哈希串里不得残留明文");

        let parsed = PasswordHash::new(&stored).expect("解析 PHC 串");
        assert_eq!(parsed.algorithm.as_str(), "argon2id");
        assert!(Argon2::default()
            .verify_password(b"correct horse", &parsed)
            .is_ok());
        assert!(Argon2::default()
            .verify_password(b"wrong password", &parsed)
            .is_err());
    }

    #[test]
    fn same_password_hashes_differently_because_of_the_salt() {
        let first = hash_password("abcd1234").expect("hash");
        let second = hash_password("abcd1234").expect("hash");
        assert_ne!(first, second, "每次都必须用新的随机盐");
    }

    /// 库里被写坏 / 被手工改成别的算法时，验证必须「失败」而不是 panic。
    #[test]
    fn verify_rejects_a_corrupt_stored_hash() {
        for broken in [
            "",
            "not-a-hash",
            "$argon2id$v=19$m=19456,t=2,p=1$",
            "$pbkdf2-sha256$600000$c2FsdA$aGFzaA",
        ] {
            assert!(PasswordHash::new(broken).is_err(), "{broken} 不该被当成合法哈希");
        }
    }

    #[test]
    fn session_tokens_are_random_and_their_hash_is_stable() {
        let first = new_session_token();
        let second = new_session_token();
        assert_ne!(first, second);
        assert_eq!(first.len(), 43, "32 字节 base64url 无填充 = 43 字符");
        assert_eq!(token_hash(&first), token_hash(&first));
        assert_ne!(token_hash(&first), token_hash(&second));
        // 64 位十六进制。
        assert_eq!(token_hash(&first).len(), 64);
        assert!(token_hash(&first).chars().all(|c| c.is_ascii_hexdigit()));
        // 库里永远不出现明文 token。
        assert!(!token_hash(&first).contains(&first));
    }
}
