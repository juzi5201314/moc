//! Responses 仅在激活、续期等边界发送截止时间，工具续跑不重复发送。
use super::*;

pub(super) fn is_timing(item: &Value) -> bool {
    matches!(
        item.get("type").and_then(Value::as_str),
        Some("reasoning_deadline" | "current_time_reminder" | "clock_call" | "clock_call_output")
    )
}

/// 内部工具名保持扁平，仅在 Responses 边界拆装 Codex 命名空间。
pub(super) fn clock_name(name: &str) -> Option<&str> {
    match name {
        "clock__curr_time" => Some("curr_time"),
        "clock__sleep" => Some("sleep"),
        _ => None,
    }
}

pub(super) fn call_name(item: &Value) -> Option<String> {
    let name = optional_string_at(item, "/name")?;
    if item["namespace"] == "clock" {
        return Some(format!("clock__{name}"));
    }
    Some(name)
}

pub(super) enum Confirmation {
    Off,
    Codex,
    Pending,
    Active,
}

impl Confirmation {
    pub(super) fn new(cfg: &LlmConfig, req: &ChatRequest) -> Self {
        if !req
            .reasoning
            .as_ref()
            .is_some_and(ReasoningConfig::persistent)
        {
            return Self::Off;
        }
        if cfg.wire.persistent_protocol == crate::PersistentProtocol::Codex {
            return Self::Codex;
        }
        // 新用户回合、已完成的回答都截断继承，不能拿上轮的时间项确认本轮。
        for message in req.messages.iter().rev() {
            match message.role {
                Role::User => break,
                Role::Assistant => {
                    if message.tool_calls().next().is_none() {
                        break;
                    }
                    if message.content.iter().any(|part| {
                        matches!(part,
                            ContentPart::Reasoning(ReasoningBlock::Item(item))
                                if crate::ReasoningItem::deadline(&item.raw).is_some()
                        )
                    }) {
                        return Self::Active;
                    }
                }
                _ => {}
            }
        }
        Self::Pending
    }

    pub(super) fn observe(&mut self, item: &Value) {
        if matches!(self, Self::Pending) && crate::ReasoningItem::deadline(item).is_some() {
            *self = Self::Active;
        }
    }

    pub(super) fn check_effort(&self, response: &Value) -> Result<(), LlmError> {
        if matches!(self, Self::Codex)
            && let Some(effort) = super::super::reported_effort(response)
            && effort != "disabled"
        {
            return Err(LlmError::Persistent(
                t!("llm.err.persistent_rewritten", effort = effort).into_owned(),
            ));
        }
        Ok(())
    }

    pub(super) fn check(&self, response: &Value) -> Result<(), LlmError> {
        self.check_effort(response)?;
        if response
            .pointer("/incomplete_details/reason")
            .and_then(Value::as_str)
            == Some("reasoning_deadline_exceeded")
        {
            return Err(LlmError::Persistent(
                t!("llm.err.persistent_expired").into_owned(),
            ));
        }
        if matches!(self, Self::Pending) {
            return Err(LlmError::Persistent(
                t!("llm.err.persistent_unconfirmed").into_owned(),
            ));
        }
        Ok(())
    }
}
