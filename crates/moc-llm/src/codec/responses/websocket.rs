//! Codex Responses v2：在同一条连接上，仅当参数和已完成的上下文前缀都相同时才续接。
use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::value::{RawValue, to_raw_value};
use sha2::{Digest, Sha256};

use super::{Message, ReasoningEchoPlan, encode_assistant_items};

/// 不让会话的空闲连接长期持有图片、工具结果或整份历史。
pub(crate) struct Previous {
    id: String,
    items: usize,
    digest: [u8; 32],
}

pub(crate) struct Prefix {
    items: usize,
    hash: Sha256,
}

impl Prefix {
    fn append(&mut self, item: &str) {
        // 原始 JSON 里没有未转义的 NUL，能区分相邻条目的边界。
        self.hash.update(item.as_bytes());
        self.hash.update([0]);
        self.items += 1;
    }

    pub(crate) fn complete(mut self, id: String, message: &Message) -> Option<Previous> {
        // 按 moc 回灌历史的形状比较，不把服务端独有的 id、status、annotations 等当作差异。
        let mut output = Vec::new();
        encode_assistant_items(
            ReasoningEchoPlan::ItemsOnly,
            true,
            message,
            false,
            &mut output,
        )
        .ok()?;
        if output.is_empty() {
            return None;
        }
        for item in output {
            self.append(&item.to_string());
        }
        Some(Previous {
            id,
            items: self.items,
            digest: self.hash.finalize().into(),
        })
    }
}

#[derive(Serialize)]
struct Create<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(flatten)]
    fields: BTreeMap<String, &'a RawValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_response_id: Option<&'a str>,
    input: &'a [&'a RawValue],
    client_metadata: BTreeMap<String, String>,
}

/// 直接借用已压图、已校验的 JSON 片段，增量请求不再复制公共前缀。
pub(crate) fn create(
    body: &[u8],
    instructions: Option<&str>,
    auto_tool_choice: bool,
    metadata: BTreeMap<String, String>,
    previous: Option<&Previous>,
) -> serde_json::Result<(String, Prefix)> {
    let mut fields: BTreeMap<String, &RawValue> = serde_json::from_slice(body)?;
    let items: Vec<&RawValue> =
        serde_json::from_str(fields.remove("input").expect("Responses input").get())?;
    let mut input = items.as_slice();
    // Codex 将首条系统指令单独放在 instructions，不发送 max_output_tokens。
    let system;
    if let Some(text) = instructions
        && !fields.contains_key("instructions")
    {
        system = to_raw_value(text)?;
        fields.insert("instructions".into(), &system);
        debug_assert!(!input.is_empty(), "首条系统消息已编码为一个 input 条目");
        input = &input[1..];
    }
    for key in [
        "type",
        "previous_response_id",
        "generate",
        "max_output_tokens",
    ] {
        fields.remove(key);
    }
    fields
        .entry("store".into())
        .or_insert(serde_json::from_str("false")?);
    if auto_tool_choice && fields.contains_key("tools") {
        fields
            .entry("tool_choice".into())
            .or_insert(serde_json::from_str(r#""auto""#)?);
    }
    let mut client_metadata: BTreeMap<String, String> = match fields.remove("client_metadata") {
        Some(raw) => serde_json::from_str(raw.get())?,
        None => BTreeMap::new(),
    };
    client_metadata.extend(metadata);

    let mut prefix = Prefix {
        items: 0,
        hash: Sha256::new(),
    };
    for (key, value) in &fields {
        // 流的交付选项和本次请求的元信息不改变模型上下文。
        if key != "stream_options" {
            prefix.hash.update((key.len() as u64).to_le_bytes());
            prefix.hash.update(key.as_bytes());
            prefix.hash.update(value.get().as_bytes());
            prefix.hash.update([0]);
        }
    }
    let mut previous_response_id = None;
    for item in input {
        prefix.append(item.get());
        if let Some(last) = previous
            && prefix.items == last.items
            && <[u8; 32]>::from(prefix.hash.clone().finalize()) == last.digest
        {
            previous_response_id = Some(last.id.as_str());
            input = &input[last.items..];
        }
    }
    let text = serde_json::to_string(&Create {
        kind: "response.create",
        fields,
        previous_response_id,
        input,
        client_metadata,
    })?;
    Ok((text, prefix))
}
