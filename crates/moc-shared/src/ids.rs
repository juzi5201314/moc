//! 跨 crate 共用的轻量实体 ID 生成器。

use std::sync::{
    LazyLock,
    atomic::{AtomicU32, Ordering},
};

use uuid::Uuid;

/// 生成 8 位十六进制的 entry ID。
pub fn entry_id() -> String {
    short_uuid()
}

/// 生成进程内单调递增的 8 位十六进制短标识（以 UUIDv7 尾部随机位作为起点）。
pub fn short_uuid() -> String {
    static SEQUENCE: LazyLock<AtomicU32> =
        LazyLock::new(|| AtomicU32::new(Uuid::now_v7().as_u128() as u32));
    format!("{:08x}", SEQUENCE.fetch_add(1, Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_id_has_expected_hex_shape_and_uniqueness() {
        let ids: std::collections::HashSet<_> = (0..1000).map(|_| entry_id()).collect();
        assert_eq!(ids.len(), 1000);
        for id in ids {
            assert_eq!(id.len(), 8);
            assert!(id.bytes().all(|byte| byte.is_ascii_hexdigit()));
        }
    }
}
