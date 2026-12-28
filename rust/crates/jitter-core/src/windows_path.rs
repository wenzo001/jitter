//! Windows 开机自启路径乱码的修复。
//!
//! Windows 的 `cmd.exe` 按控制台 OEM 代码页读取批处理文件（简体中文系统是
//! CP936/GBK），而我们的 `.cmd` 是 UTF-8 无 BOM。中文路径如果出现在
//! `chcp 65001` 之前，就会被当成 GBK 解码成乱码后传进进程环境：
//! 例如 `D:\下载\jitter\data/app.db` 变成 `D:\涓嬭浇\jitter\data/app.db`，
//! 程序于是打开另一份旧数据库，看起来就像「重启后任务少了」。
//!
//! 新版生成 `.cmd` 时会先切代码页；本模块负责把**已经写坏**的路径还原回来：
//! 把字符串按 OEM 代码页编码回原始字节，再严格按 UTF-8 解码。只有还原结果
//! 确实是合法 UTF-8、与原文不同、且指向真实存在的文件时才采用，避免误改正常路径。
//!
//! 注意：旧版每次启动都会把当前环境里的 `JITTER_DB_PATH` 写回 `.cmd`。如果
//! `.cmd` 里已经是第一层乱码，下一次开机它还会**再被解码一层**（乱码套乱码）。
//! 所以这里必须反复还原到不动点，不能只解一层——否则第一层乱码路径恰好也是
//! 一个存在的旧库时，会把用户继续留在错误的数据库上。

use std::path::PathBuf;

/// 最多还原几层。真实事故里见过两层乱码；旧版每开机一次会再叠一层，
/// 留 64 层余量（每步只是几次 Win32 调用 + 文件存在检查），同时避免病态输入死循环。
const MAX_REPAIR_STEPS: usize = 64;

/// 乱码路径的还原结果。
///
/// `existing` 是还原链上真实存在的文件（按浅到深），`path` 取最深的那个。
/// 启动时用 `existing` 说明「哪些旧库被留在了旁边」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairedPath {
    pub path: PathBuf,
    pub existing: Vec<PathBuf>,
}

/// 尝试还原「UTF-8 被系统 OEM 代码页误解码」的路径。
///
/// 会沿「按 OEM 代码页编码回字节 → 严格按 UTF-8 解码」的链条反复还原到不动点，
/// 返回**链条上最深的、真实存在的文件**。
///
/// 纯 ASCII、相对路径、正常中文路径、以及链条上没有任何候选存在时返回 `None`。
/// 只处理绝对路径：`is_file()` 对相对路径看的是 CWD，而配置路径的解析基准是
/// 配置文件 / exe 目录，两者不一致时宁可不动。
pub fn repair_mojibake_path(raw: &str) -> Option<PathBuf> {
    repair_mojibake_path_with_details(raw).map(|repaired| repaired.path)
}

/// 与 [`repair_mojibake_path`] 相同的还原，但保留链上真实存在的候选文件，
/// 供启动日志提示「旧库文件仍保留在哪」。
pub fn repair_mojibake_path_with_details(raw: &str) -> Option<RepairedPath> {
    if raw.is_ascii() || !std::path::Path::new(raw).is_absolute() {
        return None;
    }
    let mut current = raw.to_string();
    let mut existing: Vec<PathBuf> = Vec::new();
    for _ in 0..MAX_REPAIR_STEPS {
        let Some(next) = mojibake_candidate(&current) else {
            break;
        };
        if next == current {
            break;
        }
        current = next;
        let candidate = PathBuf::from(&current);
        if candidate.is_file() {
            existing.push(candidate.clone());
        }
    }
    let path = existing.last()?.clone();
    Some(RepairedPath { path, existing })
}

#[cfg(windows)]
fn mojibake_candidate(raw: &str) -> Option<String> {
    use windows_sys::Win32::Globalization::{GetACP, GetOEMCP};

    // 先试 OEM（cmd 默认按它读 .cmd），再试 ANSI，最后固定试 zh-CN 常见的 936。
    // 去重避免同一代码页重复计算。
    let mut code_pages: Vec<u32> = Vec::new();
    for code_page in [unsafe { GetOEMCP() }, unsafe { GetACP() }, 936] {
        if code_page != 0 && !code_pages.contains(&code_page) {
            code_pages.push(code_page);
        }
    }
    for code_page in code_pages {
        if let Some(candidate) = decode_utf8_after_reencode(raw, code_page) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(not(windows))]
fn mojibake_candidate(_raw: &str) -> Option<String> {
    None
}

/// 把 `raw` 按指定代码页编码回字节，再严格按 UTF-8 解码。
///
/// 关键点：
/// - `WC_NO_BEST_FIT_CHARS` + `used_default`：只要有一个字符无法按该代码页
///   表示就放弃，绝不接受被替换成 `?` 的猜测结果；
/// - 严格 UTF-8：解不出来就说明不是「UTF-8 字节被错误解码」的产物。
#[cfg(windows)]
fn decode_utf8_after_reencode(raw: &str, code_page: u32) -> Option<String> {
    use windows_sys::Win32::Globalization::{WideCharToMultiByte, WC_NO_BEST_FIT_CHARS};

    let wide: Vec<u16> = raw.encode_utf16().collect();
    let needed = unsafe {
        WideCharToMultiByte(
            code_page,
            WC_NO_BEST_FIT_CHARS,
            wide.as_ptr(),
            wide.len() as i32,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
            std::ptr::null_mut(),
        )
    };
    if needed <= 0 {
        return None;
    }
    let mut bytes = vec![0u8; needed as usize];
    let mut used_default: i32 = 0;
    let written = unsafe {
        WideCharToMultiByte(
            code_page,
            WC_NO_BEST_FIT_CHARS,
            wide.as_ptr(),
            wide.len() as i32,
            bytes.as_mut_ptr(),
            needed,
            std::ptr::null(),
            &mut used_default,
        )
    };
    if written <= 0 || used_default != 0 {
        return None;
    }
    bytes.truncate(written as usize);
    let candidate = std::str::from_utf8(&bytes).ok()?;
    if candidate == raw {
        return None;
    }
    Some(candidate.to_string())
}

/// 模拟简体中文 Windows 的 cmd.exe 按 CP936 读 UTF-8 `.cmd` 后的结果。
/// 测试固定用 936，避免依赖运行器区域设置（程序在真机上先试 GetOEMCP，936 是兜底）。
#[cfg(all(test, windows))]
pub(crate) fn mojibake_as_gbk_cmd_reads_it(original: &str) -> Option<String> {
    use windows_sys::Win32::Globalization::MultiByteToWideChar;

    let code_page = 936u32;
    let bytes = original.as_bytes();
    let needed = unsafe {
        MultiByteToWideChar(
            code_page,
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
            code_page,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_paths_are_never_touched() {
        assert_eq!(repair_mojibake_path(r"C:\Apps\Jitter\data\app.db"), None);
        assert_eq!(repair_mojibake_path("app.db"), None);
    }

    #[cfg(windows)]
    mod windows {
        use super::*;

        fn temp_dir_with_chinese_name(tag: &str) -> std::path::PathBuf {
            // 用「下载」是因为它的 UTF-8 字节恰好能按 CP936 完整解码再还原
            // （真实事故路径也是这个目录名）；它后面必须紧跟反斜杠（真实路径是
            // `D:\下载\jitter\...`），否则 gen-2 的最后一个字节会和 `-` 组成非法
            // GBK 序列而被 Windows 解成 `?`，丢失信息，无法测试还原。
            let dir = std::env::temp_dir().join("下载").join(format!(
                "jitter-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            cleanup_temp_dir(&dir);
            std::fs::create_dir_all(&dir).expect("create chinese temp dir");
            dir
        }

        fn cleanup_temp_dir(dir: &std::path::Path) {
            let _ = std::fs::remove_dir_all(dir);
            if let Some(name) = dir.file_name() {
                // gen-1 的对应目录在 `%TEMP%\涓嬭浇\<同名>`；不清理会在跑测试的机器上留垃圾。
                let _ = std::fs::remove_dir_all(std::env::temp_dir().join("涓嬭浇").join(name));
            }
        }

        #[test]
        fn repairs_utf8_path_that_cmd_decoded_with_oem_code_page() {
            let dir = temp_dir_with_chinese_name("repair");
            let db = dir.join("data").join("app.db");
            std::fs::create_dir_all(db.parent().unwrap()).expect("create data dir");
            std::fs::write(&db, b"fake db").expect("create db");

            let original = db.to_string_lossy().to_string();
            let Some(mojibake) = mojibake_as_gbk_cmd_reads_it(&original) else {
                cleanup_temp_dir(&dir);
                return;
            };
            assert_ne!(mojibake, original, "测试环境应能复现乱码");
            assert_eq!(repair_mojibake_path(&mojibake), Some(db));

            // 正常中文路径（不是乱码）不能被反解成别的东西。
            assert_eq!(repair_mojibake_path(&original), None);
            cleanup_temp_dir(&dir);
        }

        /// 旧版把乱码路径又写回 `.cmd`，下一次开机会被再误解码一层：
        /// `下载` → `涓嬭浇` → `娑撳...`。必须一路还原到原始路径，不能停在
        /// 第一层（它可能也对应一份存在的旧库）。
        #[test]
        fn repairs_path_corrupted_more_than_once() {
            let dir = temp_dir_with_chinese_name("repair-twice");
            let db = dir.join("data").join("app.db");
            std::fs::create_dir_all(db.parent().unwrap()).expect("create data dir");
            std::fs::write(&db, b"fake db").expect("create db");

            let original = db.to_string_lossy().to_string();
            let Some(first) = mojibake_as_gbk_cmd_reads_it(&original) else {
                cleanup_temp_dir(&dir);
                return;
            };
            let Some(second) = mojibake_as_gbk_cmd_reads_it(&first) else {
                cleanup_temp_dir(&dir);
                return;
            };
            if second == first {
                cleanup_temp_dir(&dir);
                return;
            }
            assert_ne!(second, original);
            assert_eq!(
                repair_mojibake_path(&second),
                Some(db.clone()),
                "多层乱码必须一路还原到原始路径"
            );
            assert_eq!(
                repair_mojibake_path(&first),
                Some(db),
                "单层乱码同样要还原到原始路径"
            );
            cleanup_temp_dir(&dir);
        }

        /// 固定向量，不依赖运行器区域设置：锁住「严格 UTF-8」和
        /// `WC_NO_BEST_FIT_CHARS`/`used_default`（不可编码字符必须放弃）。
        #[test]
        fn cp936_vectors_are_strict_utf8_and_reject_best_fit() {
            assert_eq!(
                decode_utf8_after_reencode(r"D:\涓嬭浇", 936),
                Some(r"D:\下载".to_string())
            );
            assert_eq!(
                decode_utf8_after_reencode(r"D:\测试", 936),
                None,
                "正常中文路径不是 UTF-8 被误解码的产物"
            );
            assert_eq!(
                decode_utf8_after_reencode("D:\\😀", 936),
                None,
                "不可编码字符不能被 best-fit 成 ? 后接受"
            );
            assert_eq!(
                decode_utf8_after_reencode("D:\\\u{FFFD}", 936),
                None,
                "替换字符不能被接受"
            );
        }

        #[test]
        fn relative_paths_are_never_touched() {
            let Some(mojibake) = mojibake_as_gbk_cmd_reads_it(r"下载\data\app.db") else {
                return;
            };
            assert_eq!(repair_mojibake_path(&mojibake), None);
        }

        /// 「图片」「目录」的 GBK 字节恰好也是合法 UTF-8（会反解成 ͼƬ / Ŀ¼）。
        /// 正常路径不能被误改：反解候选不存在时必须原样不动。
        #[test]
        fn legitimate_names_that_round_trip_as_utf8_are_left_alone() {
            for name in ["图片", "目录"] {
                let dir = std::env::temp_dir().join(format!(
                    "jitter-legit-{name}-{}-{}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_nanos())
                        .unwrap_or(0)
                ));
                let db = dir.join("data").join("app.db");
                std::fs::create_dir_all(db.parent().expect("data dir")).expect("create data dir");
                std::fs::write(&db, b"real db").expect("create db");
                let original = db.to_string_lossy().to_string();
                assert_eq!(
                    repair_mojibake_path(&original),
                    None,
                    "正常路径「{name}」不能被乱码修复误改"
                );
                cleanup_temp_dir(&dir);
            }
        }

        #[test]
        fn rejects_directory_candidates() {
            let dir = temp_dir_with_chinese_name("dir-candidate");
            let original = dir.to_string_lossy().to_string();
            let Some(mojibake) = mojibake_as_gbk_cmd_reads_it(&original) else {
                cleanup_temp_dir(&dir);
                return;
            };
            assert_ne!(mojibake, original);
            assert_eq!(
                repair_mojibake_path(&mojibake),
                None,
                "目录不能当成数据库 / 配置文件候选"
            );
            cleanup_temp_dir(&dir);
        }

        /// 第一层乱码路径也真实存在（事故现场就是如此）时，仍要选最深的原始路径。
        #[test]
        fn prefers_deepest_existing_candidate_when_intermediate_path_also_exists() {
            let dir = temp_dir_with_chinese_name("repair-deepest");
            let db = dir.join("data").join("app.db");
            std::fs::create_dir_all(db.parent().unwrap()).expect("create data dir");
            std::fs::write(&db, b"original").expect("create db");

            let original = db.to_string_lossy().to_string();
            let Some(first) = mojibake_as_gbk_cmd_reads_it(&original) else {
                cleanup_temp_dir(&dir);
                return;
            };
            // 把第一层乱码路径也造出来（模拟旧库仍在磁盘上）。
            let intermediate = std::path::PathBuf::from(&first);
            let Some(intermediate_parent) = intermediate.parent() else {
                cleanup_temp_dir(&dir);
                return;
            };
            std::fs::create_dir_all(intermediate_parent).expect("create intermediate dir");
            std::fs::write(&intermediate, b"stale old db").expect("create intermediate db");

            let Some(second) = mojibake_as_gbk_cmd_reads_it(&first) else {
                cleanup_temp_dir(&dir);
                return;
            };
            assert_ne!(second, first);
            assert_eq!(repair_mojibake_path(&second), Some(db));
            assert_eq!(repair_mojibake_path(&first), Some(original.into()));
            cleanup_temp_dir(&dir);
        }

        /// 原始路径已不存在、但第一层乱码路径（旧库）还在时，保留旧库而不是丢掉。
        #[test]
        fn falls_back_to_intermediate_existing_file_when_original_is_missing() {
            let dir = temp_dir_with_chinese_name("repair-intermediate");
            let db = dir.join("data").join("app.db");
            let original = db.to_string_lossy().to_string();
            let Some(first) = mojibake_as_gbk_cmd_reads_it(&original) else {
                cleanup_temp_dir(&dir);
                return;
            };
            let intermediate = std::path::PathBuf::from(&first);
            let Some(parent) = intermediate.parent() else {
                cleanup_temp_dir(&dir);
                return;
            };
            std::fs::create_dir_all(parent).expect("create intermediate dir");
            std::fs::write(&intermediate, b"old db").expect("create intermediate db");
            let Some(second) = mojibake_as_gbk_cmd_reads_it(&first) else {
                cleanup_temp_dir(&dir);
                return;
            };
            assert_ne!(second, first);
            assert_eq!(repair_mojibake_path(&second), Some(intermediate));
            cleanup_temp_dir(&dir);
        }

        #[test]
        fn leaves_mojibake_alone_when_repaired_path_does_not_exist() {
            let Some(mojibake) = mojibake_as_gbk_cmd_reads_it(r"C:\jitter-missing-下载\data\app.db")
            else {
                return;
            };
            assert_ne!(mojibake, r"C:\jitter-missing-下载\data\app.db");
            assert_eq!(repair_mojibake_path(&mojibake), None);
        }
    }
}
