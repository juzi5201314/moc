//! Codex Responses v2：在同一条连接上，仅当参数和已完成的上下文前缀都相同时才续接。
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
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
    pub(crate) fn is_empty(&self) -> bool {
        self.items == 0
    }

    fn append(&mut self, item: &str) {
        // 原始 JSON 里没有未转义的 NUL，能区分相邻条目的边界。
        self.hash.update(item.as_bytes());
        self.hash.update([0]);
        self.items += 1;
    }

    pub(crate) fn complete(
        mut self,
        id: String,
        message: &Message,
        warmup: bool,
    ) -> Option<Previous> {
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
        if output.is_empty() && !warmup {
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
    #[serde(skip_serializing_if = "Option::is_none")]
    generate: Option<bool>,
    input: &'a [&'a RawValue],
    client_metadata: BTreeMap<String, String>,
}

/// 直接借用已压图、已校验的 JSON 片段，增量请求不再复制公共前缀。
pub(crate) fn create(
    body: &[u8],
    metadata: BTreeMap<String, String>,
    previous: Option<&Previous>,
    warmup: bool,
) -> serde_json::Result<(String, Prefix)> {
    let mut fields: BTreeMap<String, &RawValue> = serde_json::from_slice(body)?;
    let items: Vec<&RawValue> =
        serde_json::from_str(fields.remove("input").expect("Responses input").get())?;
    let mut input = items.as_slice();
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
    // 预热只上传已有历史，不把本次新用户输入交给 generate=false。
    if warmup {
        #[derive(Deserialize)]
        struct Item<'a> {
            role: Option<&'a str>,
        }
        let history = input.iter().rposition(|item| {
            serde_json::from_str::<Item<'_>>(item.get()).is_ok_and(|item| item.role == Some("user"))
        });
        input = &input[..history.unwrap_or(0)];
    }
    let continuation = previous.filter(|last| {
        if last.items > input.len() {
            return false;
        }
        for item in &input[..last.items] {
            prefix.append(item.get());
        }
        <[u8; 32]>::from(prefix.hash.clone().finalize()) == last.digest
    });
    for item in &input[prefix.items..] {
        prefix.append(item.get());
    }
    let text = serde_json::to_string(&Create {
        kind: "response.create",
        fields,
        previous_response_id: continuation.map(|last| last.id.as_str()),
        generate: warmup.then_some(false),
        input: &input[continuation.map_or(0, |last| last.items)..],
        client_metadata,
    })?;
    Ok((text, prefix))
}
