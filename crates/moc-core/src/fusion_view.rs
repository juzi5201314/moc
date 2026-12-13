//! Fusion 的用户视图：保留真实操作，不把内部通信当成另一段用户对话。
//! 只在展示边界投影；推理、费用、调试协议和持久化始终使用原始消息。

use moc_llm::{ContentPart, ToolCall};
use moc_protocol::methods::{AgentInfo, TranscriptEntry};
use serde_json::Value;
use std::collections::HashSet;

pub(crate) mod jobs;
mod live;
pub(crate) use live::Display;

/// 交互前端共用一条展示流；程序化协议（包括 --print 的事件流）保留独立会话语义。
pub(crate) fn unified(frontend: &str) -> bool {
    matches!(frontend, "tui" | "webui" | "acp")
}

pub(crate) fn visible_agent(agent: &AgentInfo) -> bool {
    !crate::agents::roles::is_sidekick(agent.preset.as_deref())
}

pub(crate) use moc_shared::model::projected_id as scoped;

/// 仅凭流式预览的工具名还不能判定是否属于内部交接。
pub(crate) fn needs_arguments(name: &str) -> bool {
    matches!(
        name,
        "" | "sidekick"
            | "wait_agent"
            | "message_agent"
            | "stop_agent"
            | "retry_agent"
            | "list_agents"
            | "execute"
    )
}

/// 依据 preset 识别内部会话，不根据标题、用户文本或模型名称猜测身份。
#[derive(Default)]
pub(crate) struct Roster {
    pub(crate) partners: HashSet<String>,
    pub(crate) ordinary: bool,
}

impl Roster {
    pub(crate) fn register(&mut self, agent: &AgentInfo) {
        if visible_agent(agent) {
            self.ordinary = true;
        } else {
            self.partners.insert(agent.id.clone());
        }
    }

    pub(crate) fn display_call(&self, call: &mut ToolCall) -> bool {
        if self.internal(&call.name, &call.arguments)
            || orchestration(&call.name, &call.arguments, false)
        {
            return false;
        }
        self.filter_json(&call.name, &mut call.arguments);
        true
    }
    pub(crate) fn internal(&self, name: &str, args: &str) -> bool {
        match name {
            "sidekick" => true,
            "list_agents" => !self.partners.is_empty() && !self.ordinary,
            "wait_agent" | "stop_agent" | "retry_agent" | "message_agent" => {
                if self.partners.is_empty() {
                    return false;
                }
                let Ok(args) = serde_json::from_str::<Value>(args) else {
                    return false;
                };
                if name == "wait_agent" {
                    return match args.get("agent_ids").and_then(Value::as_array) {
                        Some(ids) if !ids.is_empty() => ids.iter().all(|id| self.partner(id)),
                        _ => !self.ordinary,
                    };
                }
                args.get("agent_id")
                    .or_else(|| args.get("target"))
                    .is_some_and(|id| self.partner(id))
            }
            _ => false,
        }
    }

    fn partner(&self, id: &Value) -> bool {
        id.as_str().is_some_and(|id| self.partners.contains(id))
    }

    /// 等待和名册可同时涉及普通代理，只移除搭档这一行。结果中的原始报告不能经 display 再出现。
    pub(crate) fn filter_json(&self, name: &str, text: &mut String) -> bool {
        if self.partners.is_empty() || !matches!(name, "wait_agent" | "list_agents") {
            return false;
        }
        let Ok(mut json) = serde_json::from_str::<Value>(text) else {
            return false;
        };
        let rows = if name == "list_agents" {
            json.as_array_mut()
        } else if json.get("agent_ids").is_some() {
            json.get_mut("agent_ids").and_then(Value::as_array_mut)
        } else {
            json.get_mut("agents").and_then(Value::as_array_mut)
        };
        let Some(rows) = rows else { return false };
        let before = rows.len();
        rows.retain(|row| !self.partner(row.get("id").unwrap_or(row)));
        if rows.len() == before {
            return false;
        }
        *text = json.to_string();
        true
    }
}

/// 搭档的正文、思考与交付协议只发给主模型。普通子代理的工具仍走原来的链路。
pub(crate) fn partner_tool(name: &str) -> bool {
    !matches!(name, "yield" | "message_agent" | "list_agents" | "sidekick")
}

/// PTC 的内部交接脚本不能作为代码或返回值展开。保留混合脚本执行的真实子调用。
pub(crate) fn orchestration(name: &str, args: &str, partner: bool) -> bool {
    if name != "execute" {
        return false;
    }
    let Ok(args) = serde_json::from_str::<Value>(args) else {
        return false;
    };
    let Some(code) = args.get("code").and_then(Value::as_str) else {
        return false;
    };
    crate::service::prompt::script_calls(code, |method| {
        if partner {
            !partner_tool(method)
        } else {
            matches!(
                method,
                "sidekick"
                    | "wait_agent"
                    | "list_agents"
                    | "retry_agent"
                    | "stop_agent"
                    | "message_agent"
            )
        }
    })
}

/// 同一份响应可能还带正文、思考和其他工具。只摘掉内部调用，保持 block_ids 与 part 一一对应。
pub(crate) fn project_response(
    entry: &mut TranscriptEntry,
    mut keep: impl FnMut(&mut ToolCall) -> bool,
) {
    let mut ids = entry
        .response
        .as_mut()
        .map(|meta| std::mem::take(&mut meta.block_ids))
        .unwrap_or_default();
    let mut index = 0;
    let mut kept_ids = Vec::with_capacity(ids.len());
    entry.message.content.retain_mut(|part| {
        let keep_part = match part {
            ContentPart::ToolCall(call) => keep(call),
            _ => true,
        };
        if keep_part && let Some(id) = ids.get_mut(index) {
            kept_ids.push(id.take());
        }
        index += 1;
        keep_part
    });
    if let Some(meta) = &mut entry.response {
        meta.block_ids = kept_ids;
    }
}
