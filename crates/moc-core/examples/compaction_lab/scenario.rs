//! 声明式场景只含数据。压缩点是历史分组的末尾，原文、问题与检查器分开保存。

use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::path::{Component, Path};

use anyhow::{Result, ensure};
use moc_llm::{ContentPart, Message, Role, ToolCall};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Suite {
    pub policy: Policy,
    pub cases: Vec<Case>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub mode: String,
    pub tools: Vec<String>,
    pub sandbox: String,
    pub max_turns: u32,
    pub max_output_tokens: u32,
    pub timeout_secs: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub id: String,
    pub history: Vec<Vec<Event>>,
    pub request: String,
    pub question: String,
    pub initial: BTreeMap<String, String>,
    /// 每个目标必须恰好成功写入一次。空表表示暂停，工具仍然可见。
    pub expect: BTreeMap<String, Value>,
    #[serde(default)]
    pub anchors: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    User(String),
    Assistant(String),
    Tool {
        name: String,
        args: serde_json::Map<String, Value>,
        result: String,
        #[serde(default)]
        error: bool,
    },
}

pub fn relative(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(['\\', ':', '\0'])
        && name.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && !part.eq_ignore_ascii_case(".moc")
                && !part.eq_ignore_ascii_case(".git")
        })
        && Path::new(name)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

impl Suite {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let suite: Self = serde_json::from_slice(bytes)?;
        let p = &suite.policy;
        ensure!(
            p.mode == "normal" && p.sandbox == "workspace_only" && p.tools == ["write"],
            "交付仅支持 normal、workspace_only 和 write 白名单"
        );
        ensure!(
            p.max_turns > 0 && p.max_output_tokens > 0 && p.timeout_secs > 0,
            "请求轮数、输出上限和超时必须为正"
        );
        ensure!(!suite.cases.is_empty(), "场景不能为空");
        let mut ids = HashSet::new();
        for case in &suite.cases {
            ensure!(
                !case.id.is_empty()
                    && case
                        .id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    && ids.insert(&case.id),
                "场景标识非法或重复：{}",
                case.id
            );
            ensure!(
                case.history.len() >= 2 && case.history.iter().all(|round| !round.is_empty()),
                "{}：需要至少两个非空历史分组",
                case.id
            );
            ensure!(
                !case.request.trim().is_empty() && !case.question.trim().is_empty(),
                "{}：请求或探针为空",
                case.id
            );
            for path in case.initial.keys().chain(case.expect.keys()) {
                ensure!(relative(path), "{}：非法工作区路径 {path}", case.id);
            }
        }
        Ok(suite)
    }
}

impl Case {
    pub fn corpus(&self, mut out: impl Write) -> Result<()> {
        for (round, events) in self.history.iter().enumerate() {
            let mut messages = Vec::new();
            for (index, event) in events.iter().enumerate() {
                match event {
                    Event::User(text) => messages.push(Message::user_text(text)),
                    Event::Assistant(text) => messages.push(Message::assistant_text(text)),
                    Event::Tool {
                        name,
                        args,
                        result,
                        error,
                    } => {
                        let id = format!("history_{round}_{index}");
                        let call = ToolCall::new(&id, name, serde_json::to_string(args)?);
                        messages.push(Message {
                            role: Role::Assistant,
                            content: moc_llm::message_content![ContentPart::ToolCall(call)],
                        });
                        messages.push(Message::tool_result(id, result, *error));
                    }
                }
            }
            serde_json::to_writer(
                &mut out,
                &json!({
                    "source": {"case":self.id, "round":round + 1}, "messages":messages,
                }),
            )?;
            out.write_all(b"\n")?;
        }
        Ok(())
    }
}
