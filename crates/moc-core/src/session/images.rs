//! 用户图片按提交顺序编号。`#N` 索引只保存位置，压缩和归档不持有额外的图片副本。
use moc_llm::{ContentPart, Message, Role};
use moc_shared::attach::{image_number, is_attachment, remap_image_refs, wrap_image_label};

/// 返回各张图片在正文中的位置。正常输入和已编号的冷历史只读，不触发写时复制。
/// 排队、补充消息与旧版日志可能带有不同的草稿编号，标签和对应的正文引用须同时调整。
pub(crate) fn number(message: &mut Message, base: usize) -> Vec<usize> {
    if message.role != Role::User || !message.content.has_images() {
        return Vec::new();
    }
    let mut positions = Vec::new();
    let mut changes = std::collections::HashMap::new();
    let mut missing = 0;
    message.content.with_parts(|parts| {
        for (index, part) in parts.iter().enumerate() {
            if !matches!(part, ContentPart::Image { .. }) {
                continue;
            }
            let number = base + positions.len() + 1;
            match parts[..index].last().and_then(label) {
                Some(old) if old != number => {
                    changes.insert(old, number);
                }
                Some(_) => {}
                None => missing += 1,
            }
            positions.push(index + missing);
        }
    });
    if changes.is_empty() && missing == 0 {
        return positions;
    }
    let mut parts = Vec::with_capacity(message.content.len() + missing);
    let mut number = base;
    for mut part in std::mem::take(&mut message.content) {
        match &mut part {
            ContentPart::Image { .. } => {
                number += 1;
                if parts.last().and_then(label).is_some() {
                    parts.pop();
                }
                parts.push(ContentPart::Text(wrap_image_label(number)));
            }
            ContentPart::Text(text) if !changes.is_empty() && !is_attachment(text) => {
                *text = remap_image_refs(text, |old| changes.get(&old).copied());
            }
            _ => {}
        }
        parts.push(part);
    }
    message.content = parts.into();
    positions
}

fn label(part: &ContentPart) -> Option<usize> {
    match part {
        ContentPart::Text(text) => image_number(text),
        _ => None,
    }
}
