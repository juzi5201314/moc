//! 请求、只读检查和恢复重建共用的模型视图。固定开销由调用方按同一提示骨架预先计量。

use std::borrow::Cow;

use moc_llm::Message;

use super::{ContextMeasurement, TokenCounter, replay};
use crate::{ResolvedModel, session::state::SessionState};

fn browser(state: &SessionState) -> bool {
    state.session.agent_preset.as_deref() == Some(crate::agents::preset::BROWSER_ROLE)
}

/// 不需要正文时先尝试增量计量；浏览器是否折叠要等回放后才知道。
pub(crate) fn try_measure(
    state: &SessionState,
    model: &ResolvedModel,
    fixed_tokens: u64,
) -> Option<(ContextMeasurement, u64)> {
    super::try_fast_anchored_measurement(
        state,
        fixed_tokens,
        Some(model),
        TokenCounter::for_model(model),
        browser(state),
    )
}

pub(crate) struct ModelView<'a> {
    state: &'a SessionState,
    model: &'a ResolvedModel,
    system_len: usize,
    pub messages: Vec<Message>,
    pub folded: bool,
}

impl<'a> ModelView<'a> {
    pub fn project(
        state: &'a SessionState,
        model: &'a ResolvedModel,
        system: &[Message],
        sources: Option<&mut Vec<replay::MessageSource>>,
    ) -> Self {
        let mut messages = replay::model_messages_traced(state, Some(system), Some(model), sources);
        let system_len = system.len();
        let folded = browser(state)
            && crate::tools::browser::compact_browser_messages(&mut messages[system_len..]);
        Self {
            state,
            model,
            system_len,
            messages,
            folded,
        }
    }

    fn history(&self) -> &[Message] {
        &self.messages[self.system_len..]
    }

    pub fn measure(&self, fixed_tokens: u64) -> ContextMeasurement {
        super::context_measurement_inner(
            self.state,
            self.history(),
            fixed_tokens,
            Some(self.model),
            self.folded,
        )
    }

    /// 只有正文检查需要逐条分项。沿用本地分词合计计算校准值，不再扫描一次历史。
    pub fn breakdown(&self, fixed_tokens: u64) -> (Vec<u64>, u64, ContextMeasurement) {
        let counter = TokenCounter::for_model(self.model);
        let counts = super::cached_message_tokens_vec(self.state, self.history(), counter);
        let history = counts.iter().sum();
        let measurement = super::context_measurement_from_local(
            self.state,
            history,
            fixed_tokens,
            Some(self.model),
            counter,
        );
        (counts, history, measurement)
    }
}

/// 容量拒绝时优先借用已发送的正文；流式请求已释放正文时才按同一模型重建。
pub(crate) fn turn_history<'a>(
    state: &SessionState,
    model: &ResolvedModel,
    system: &[Message],
    sent: Option<&'a [Message]>,
) -> Cow<'a, [Message]> {
    if let Some(sent) = sent {
        debug_assert!(sent.starts_with(system));
        Cow::Borrowed(&sent[system.len()..])
    } else {
        Cow::Owned(ModelView::project(state, model, &[], None).messages)
    }
}
