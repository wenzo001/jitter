//! 访问密码与会话的数据库级测试。
//!
//! 这里不碰 HTTP（Cookie / 中间件在 `jitter-app` 的测试里），
//! 只验证「密码存进去是什么样、会话什么时候该失效」。

use std::fs;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use jitter_core::auth::{self, AuthMode, SessionCheck};
use jitter_core::db::{self, AuthSession};
use jitter_core::executor::now_ms;

static SEQ: AtomicU32 = AtomicU32::new(0);

/// 数据库是进程级单例，涉及它的测试必须串行。
static DB_LOCK: Mutex<()> = Mutex::new(());

fn temp_dir() -> String {
    let dir = std::env::temp_dir().join(format!(
        "jitter-auth-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir.to_string_lossy().to_string()
}

fn cleanup(path: &str) {
    let _ = fs::remove_file(path);
    let _ = fs::remove_file(format!("{path}-wal"));
    let _ = fs::remove_file(format!("{path}-shm"));
    let _ = fs::remove_dir(std::path::Path::new(path).parent().unwrap());
}

/// 起一个干净的库，跑完关掉并删目录。
fn with_db(test: impl FnOnce()) {
    let _serial = DB_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = temp_dir();
    let path = format!("{dir}/app.db");
    db::init_db(Some(&path)).expect("init db");
    auth::invalidate_mode_cache();
    test();
    db::close_db();
    cleanup(&path);
}

fn session_hash(token: &str) -> String {
    auth::token_hash(token)
}

/// 老库兼容：用旧版本建出来的库（没有这两张表、也没有 `authMode`）必须能原地升级。
///
/// 这是「之前的备份数据也完全能用」的核心保证：旧备份恢复回来等于旧库，
/// 打开时要补表、且必须按「未开启密码」处理。
#[test]
fn a_database_created_before_this_feature_is_migrated_in_place() {
    let _serial = DB_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = temp_dir();
    let path = format!("{dir}/app.db");
    db::init_db(Some(&path)).expect("init db");
    // 先制造一个「有密码」的库，确保后面确实是靠迁移回到「没有密码」的。
    auth::set_password("abcd1234").expect("set password");
    // 再拆成旧库的样子：没有鉴权表，也没有 authMode。
    db::with_connection(|conn| {
        conn.execute_batch(
            "DROP TABLE auth_credential;
             DROP TABLE auth_sessions;
             DELETE FROM settings WHERE key = 'authMode';",
        )?;
        Ok(())
    })
    .expect("drop auth objects");
    db::close_db();

    // 用新版重新打开：应当补表，并回到「未开启密码」。
    db::init_db(Some(&path)).expect("reopen old db");
    auth::invalidate_mode_cache();
    assert_eq!(auth::mode().expect("mode"), AuthMode::Disabled);
    assert_eq!(db::auth_credential_hash().expect("hash"), None);
    assert!(auth::list_sessions().expect("sessions").is_empty());
    // 补上的表要能直接写入（否则「开启密码」会在旧库上报错）。
    auth::set_password("efgh5678").expect("set password on migrated db");
    assert_eq!(auth::mode().expect("mode"), AuthMode::Enabled);
    assert!(auth::verify_password("efgh5678").expect("verify"));

    db::close_db();
    cleanup(&path);
}

#[test]
fn fresh_database_has_no_password_and_is_open() {
    with_db(|| {
        assert_eq!(auth::mode().expect("mode"), AuthMode::Disabled);
        assert_eq!(db::auth_credential_hash().expect("hash"), None);
        // 未开启密码时验证一定失败，而不是「验证通过」。
        assert!(!auth::verify_password("anything").expect("verify"));
    });
}

#[test]
fn setting_a_password_stores_only_a_hash_and_enables_the_gate() {
    with_db(|| {
        auth::set_password("abcd1234").expect("set password");
        assert_eq!(auth::mode().expect("mode"), AuthMode::Enabled);

        let stored = db::auth_credential_hash().expect("hash").expect("已设置");
        // 关键断言：库里是 Argon2id PHC 串，不是明文。
        assert!(stored.starts_with("$argon2id$v=19$"), "{stored}");
        assert!(!stored.contains("abcd1234"), "库里不得出现明文密码");
        // 明文只存在于内存参数里，任何地方都不该回传。
        assert!(auth::password_updated_at().expect("updated").is_some());

        assert!(auth::verify_password("abcd1234").expect("verify"));
        assert!(!auth::verify_password("abcd12345").expect("verify"));
    });
}

#[test]
fn enabling_without_credential_falls_back_to_open() {
    with_db(|| {
        // 模拟「库被手工改过 / 写坏」：模式设为 enabled，但没有密码行。
        db::set_setting(db::AUTH_MODE_SETTING, Some("enabled")).expect("set mode");
        assert_eq!(
            auth::mode().expect("mode"),
            AuthMode::Disabled,
            "没有密码行时不能把所有人锁在门外"
        );
        // 而且要把设置顺手修正，避免每次启动都报同一件事。
        let repaired = db::get_setting(db::AUTH_MODE_SETTING).expect("read mode");
        assert_eq!(repaired.as_deref(), Some("disabled"));
    });
}

#[test]
fn disabling_clears_the_password_and_every_session() {
    with_db(|| {
        auth::set_password("abcd1234").expect("set password");
        auth::start_session(Some("10.0.0.1"), Some("test-agent")).expect("session");
        assert_eq!(auth::list_sessions().expect("list").len(), 1);

        auth::disable().expect("disable");
        assert_eq!(auth::mode().expect("mode"), AuthMode::Disabled);
        assert_eq!(db::auth_credential_hash().expect("hash"), None);
        assert!(auth::list_sessions().expect("list").is_empty());
    });
}

#[test]
fn session_is_valid_then_rejected_for_a_different_ip() {
    with_db(|| {
        auth::set_password("abcd1234").expect("set password");
        let token = auth::start_session(Some("10.0.0.1"), Some("ua")).expect("session");

        let same = auth::check_session(&token, Some("10.0.0.1"), true).expect("check");
        assert!(matches!(same, SessionCheck::Valid { .. }), "{same:?}");

        let other = auth::check_session(&token, Some("10.0.0.2"), true).expect("check");
        assert_eq!(other, SessionCheck::WrongIp);

        // 关掉绑定就只看 token：换机器也能用（给 NAT 场景留的口子）。
        let relaxed = auth::check_session(&token, Some("10.0.0.2"), false).expect("check");
        assert!(matches!(relaxed, SessionCheck::Valid { .. }), "{relaxed:?}");

        // 拿不到对端 IP 时跳过 IP 校验，不能因此把所有人挡住。
        let unknown_ip = auth::check_session(&token, None, true).expect("check");
        assert!(matches!(unknown_ip, SessionCheck::Valid { .. }), "{unknown_ip:?}");
    });
}

#[test]
fn expired_session_is_reported_and_removed() {
    with_db(|| {
        auth::set_password("abcd1234").expect("set password");
        let now = now_ms();
        let token = "expired-token-value";
        let row = AuthSession {
            token_hash: session_hash(token),
            created_at: now - 40 * 24 * 3600 * 1000,
            last_seen_at: now - 40 * 24 * 3600 * 1000,
            expires_at: now - 1000,
            ip: Some("10.0.0.1".to_string()),
            user_agent: None,
        };
        db::save_auth_session(&row, auth::MAX_SESSIONS_PER_IP).expect("save");

        let check = auth::check_session(token, Some("10.0.0.1"), true).expect("check");
        assert_eq!(check, SessionCheck::Expired);
        assert_eq!(db::auth_session(&session_hash(token)).expect("read"), None, "过期会话必须被清掉");
    });
}

#[test]
fn session_slides_after_the_refresh_threshold() {
    with_db(|| {
        auth::set_password("abcd1234").expect("set password");
        let now = now_ms();
        let token = "sliding-token-value";
        let stale = now - 25 * 3600 * 1000; // 超过 24 小时节流
        let row = AuthSession {
            token_hash: session_hash(token),
            created_at: stale,
            last_seen_at: stale,
            expires_at: now + 5 * 24 * 3600 * 1000,
            ip: Some("10.0.0.1".to_string()),
            user_agent: None,
        };
        db::save_auth_session(&row, auth::MAX_SESSIONS_PER_IP).expect("save");

        let check = auth::check_session(token, Some("10.0.0.1"), true).expect("check");
        match check {
            SessionCheck::Valid { renew, .. } => assert!(renew, "超过 24 小时必须续期"),
            other => panic!("{other:?}"),
        }
        let stored = db::auth_session(&session_hash(token)).expect("read").expect("存在");
        assert!(
            stored.expires_at > now + 29 * 24 * 3600 * 1000,
            "续期后到期时间应该是「从现在起 30 天」：{}",
            stored.expires_at
        );
        assert!(stored.last_seen_at > stale);

        // 刚续过期的会话不该再续（避免每个请求都写库）。
        let again = auth::check_session(token, Some("10.0.0.1"), true).expect("check");
        match again {
            SessionCheck::Valid { renew, .. } => assert!(!renew, "24 小时内不该重复续期"),
            other => panic!("{other:?}"),
        }
    });
}

#[test]
fn sessions_are_capped_per_ip_by_last_seen() {
    with_db(|| {
        auth::set_password("abcd1234").expect("set password");
        for _ in 0..(auth::MAX_SESSIONS_PER_IP as usize + 5) {
            auth::start_session(Some("10.0.0.9"), None).expect("session");
        }
        let sessions = auth::list_sessions().expect("list");
        assert_eq!(
            sessions.len() as i64,
            auth::MAX_SESSIONS_PER_IP,
            "同一 IP 的会话条数必须封顶"
        );
        // 另一个 IP 不受影响。
        auth::start_session(Some("10.0.0.10"), None).expect("session");
        assert_eq!(auth::list_sessions().expect("list").len() as i64, auth::MAX_SESSIONS_PER_IP + 1);
    });
}

#[test]
fn ending_other_sessions_keeps_the_current_one() {
    with_db(|| {
        auth::set_password("abcd1234").expect("set password");
        let keep = auth::start_session(Some("10.0.0.1"), None).expect("session");
        let _drop = auth::start_session(Some("10.0.0.2"), None).expect("session");

        auth::end_other_sessions(&keep);
        let sessions = auth::list_sessions().expect("list");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].token_hash, session_hash(&keep));
    });
}

#[test]
fn expired_sessions_are_purged() {
    with_db(|| {
        auth::set_password("abcd1234").expect("set password");
        let now = now_ms();
        for (index, offset) in [(-2000i64), (-1000), 60_000].into_iter().enumerate() {
            let row = AuthSession {
                token_hash: format!("token-{index}"),
                created_at: now,
                last_seen_at: now,
                expires_at: now + offset,
                ip: Some("10.0.0.3".to_string()),
                user_agent: None,
            };
            db::save_auth_session(&row, 100).expect("save");
        }
        let purged = auth::purge_expired();
        assert_eq!(purged, 2, "只清已经过期的");
        assert_eq!(auth::list_sessions().expect("list").len(), 1);
    });
}

#[test]
fn mode_cache_does_not_hide_a_password_change() {
    with_db(|| {
        assert_eq!(auth::cached_mode(), AuthMode::Disabled);
        auth::set_password("abcd1234").expect("set password");
        // 不 invalidate 时缓存仍是旧值——这正是「改完必须失效缓存」的原因。
        assert_eq!(auth::cached_mode(), AuthMode::Disabled);
        auth::invalidate_mode_cache();
        assert_eq!(auth::cached_mode(), AuthMode::Enabled);
    });
}
