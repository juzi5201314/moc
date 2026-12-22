use super::entries::Entry;
use super::state::SessionState;
use super::stored::StoredEntry;
use moc_llm::Message;

/// 冷加载后的驻留堆容量估算；非消息日志仍按序列化大小加倍计入。
/// 哈希权重用于缓存驱逐，不是分配器或 RSS 的精确统计。
pub(super) fn state_cache_bytes(state: &SessionState) -> usize {
    state.entries.iter().fold(0usize, |total, entry| {
        let bytes = match entry {
            StoredEntry::Message {
                entry,
                parent_id,
                user_input,
                context_anchor,
            } => message_storage_bytes(&entry.message).saturating_add(serialized_bytes(&(
                &entry.id,
                parent_id,
                &entry.tool,
                &entry.bash,
                &entry.agent,
                &entry.goal_round,
                &entry.reminder,
                &entry.swarm_wake,
                user_input,
                context_anchor,
                &entry.failure,
                &entry.error,
            ))),
            StoredEntry::Other(entry) => {
                let bytes = serialized_bytes(entry).saturating_mul(2);
                match entry.as_ref() {
                    Entry::Compaction { native, .. } => {
                        bytes.saturating_add(serialized_bytes(native))
                    }
                    _ => bytes,
                }
            }
        };
        total.saturating_add(bytes).saturating_add(1024)
    })
}

pub(super) fn message_storage_bytes(message: &Message) -> usize {
    message.content.heap_capacity_bytes()
}

/// 单条搜索语料文本项的堆字节估算（原始文本 + 预折叠小写文本 + 条目 ID + 结构体开销）。
pub(super) fn search_text_item_bytes(
    entry_id: &str,
    text: &str,
    lowered: &str,
    struct_bytes: usize,
) -> usize {
    entry_id
        .len()
        .saturating_add(text.len())
        .saturating_add(lowered.len())
        .saturating_add(struct_bytes)
}

/// 缓存键与元数据开销估算，避免大量空 transcript 绕过字节预算。
pub(super) fn search_entry_overhead_bytes(path: &std::path::Path, struct_bytes: usize) -> usize {
    path.as_os_str()
        .len()
        .saturating_mul(2)
        .saturating_add(struct_bytes)
        .saturating_add(64)
}

pub(super) fn serialized_bytes(value: &impl serde::Serialize) -> usize {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len());
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    let mut writer: &mut dyn std::io::Write = &mut counter;
    serde_json::to_writer(&mut writer, value).expect("会话记录可序列化且计数写者不会失败");
    counter.0
}
