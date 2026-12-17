//! 日志正文的内容寻址分块存储。
//!
//! 执行记录里大量内容是重复的：同一个任务的请求配置几乎不变，响应正文往往
//! 只有时间戳、序号之类的片段在变。这里把正文拆成**内容定义分块**
//! （content-defined chunking），同一段字节在库里只落一份，日志行本身只保留
//! 引用（哈希），重复的部分由分块天然共享。
//!
//! 分块边界由内容决定（gear 哈希），因此插入或删除少量字节不会让后面整段
//! 错位——这是固定长度切分做不到的。

use std::sync::OnceLock;

/// 分块下界：小于该长度的尾部不再继续切分。
pub const CHUNK_MIN: usize = 2 * 1024;
/// 分块上界：达到该长度强制切分。
pub const CHUNK_MAX: usize = 16 * 1024;
/// 边界判定掩码：平均块长 = CHUNK_MAX / 2 ≈ 8 KiB。
const CHUNK_MASK: u32 = 0x1FFF;
/// 内联阈值：小于该长度的正文整体存一份，不拆块。
///
/// 小正文拆块的收益抵不过块序号表的额外行数与一次 JOIN，直接内联更省。
pub const INLINE_LIMIT: usize = 4 * 1024;

/// 「这一部分没有正文」的哨兵字节：用来区分「没有正文」和「正文是空串」。
pub const ABSENT_SENTINEL: &[u8] = b"\x00jitter-content-absent";

/// 正文哈希：对**实际存储的 UTF-8 字节**求 SHA-256（小写十六进制）。
///
/// 写入、分块、重组校验三处必须用同一个函数，否则口径会漂。
pub fn blob_hash(bytes: &[u8]) -> String {
    crate::updater::sha256_hex(bytes)
}

/// 「缺失正文」的标记。
///
/// 真实正文的哈希永远是 64 位小写十六进制，空串不可能与任何真实哈希冲突。
/// 早期版本把 `ABSENT_SENTINEL` 的 SHA-256 当作缺失标记；这里保留旧值的
/// 识别入口，仅用于读取旧数据库（见 [`legacy_absent_hash`]）。
pub fn absent_hash() -> &'static str {
    ""
}

/// 早期版本使用的缺失哨兵哈希，只读兼容旧库。
pub fn legacy_absent_hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| blob_hash(ABSENT_SENTINEL)).as_str()
}

/// gear 表：固定种子生成，跨进程、跨平台、跨版本完全一致。
///
/// 用确定性伪随机代替写死常量表，既保证跨平台一致，又不用背 256 个魔数。
fn gear_table() -> &'static [u32; 256] {
    static TABLE: OnceLock<[u32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut table = [0u32; 256];
        for slot in table.iter_mut() {
            // xorshift64*
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            *slot = (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u32;
        }
        table
    })
}

/// 内容定义分块：把正文切成若干块。
///
/// 块边界只取决于该位置及其之后的字节，所以正文里插入/删除少量字节时，
/// 边界会重新对齐，未变动的块仍然可以直接复用。
pub fn split_chunks(data: &[u8]) -> Vec<&[u8]> {
    let table = gear_table();
    let mut chunks: Vec<&[u8]> = Vec::new();
    let mut start = 0usize;
    while start < data.len() {
        let hard_end = (start + CHUNK_MAX).min(data.len());
        if hard_end - start <= CHUNK_MIN {
            // 剩下的不足一个下界，整块收尾。
            chunks.push(&data[start..]);
            break;
        }
        let mut hash: u32 = 0;
        let mut cut = start + CHUNK_MIN;
        while cut < hard_end {
            hash = (hash << 1).wrapping_add(table[data[cut] as usize]);
            if (hash & CHUNK_MASK) == 0 {
                break;
            }
            cut += 1;
        }
        chunks.push(&data[start..cut]);
        start = cut;
    }
    chunks
}

/// 这个长度的正文是否值得拆块存储。
pub fn should_chunk(byte_len: usize) -> bool {
    byte_len >= INLINE_LIMIT
}
