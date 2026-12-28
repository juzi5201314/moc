//! 工具调用顺序决定份额，完成顺序只影响观测累加，不影响已派发的调用。
use crate::compact::{self, ContextMeasurement, MESSAGE_TOKEN_OVERHEAD, TokenCounter};
use crate::tools::output::CallBudget;
use crate::{ResolvedConfig, ResolvedModel};
use moc_protocol::SessionEngine;

// 留给下一次短决策、提醒与参数，不重复扣除模型的最大输出。每项另留一个消息帧和
// 一份能带路径、版本、续读坐标或失败原因的最小回执；不足时仍要交付可诊断结果。
const NEXT_STEP: u64 = 512;
const RECEIPT: u64 = 128;

#[derive(Clone, Copy)]
pub(in super::super) struct BatchBudget {
    counter: TokenCounter,
    calls: u64,
    room: u64,
    body: u64,
}

impl BatchBudget {
    pub(in super::super) fn new(
        config: &ResolvedConfig,
        engine: SessionEngine,
        model: &ResolvedModel,
        measured: ContextMeasurement,
        calls: usize,
    ) -> Self {
        let window = model.context_window;
        let ceiling = if compact::auto_threshold_enabled(config, engine) {
            window.min(compact::threshold(config, window))
        } else {
            window
        };
        let room = ceiling.saturating_sub(measured.total_tokens);
        Self::allocate(TokenCounter::for_model(model), room, calls as u64)
    }

    fn allocate(counter: TokenCounter, room: u64, calls: u64) -> Self {
        debug_assert!(calls > 0, "只为非空的模型调用批次预分");
        let reserved =
            NEXT_STEP.saturating_add(calls.saturating_mul(MESSAGE_TOKEN_OVERHEAD + RECEIPT));
        Self {
            counter,
            calls,
            room,
            body: room.saturating_sub(reserved),
        }
    }

    pub(super) fn share(self, index: usize) -> CallBudget {
        debug_assert!((index as u64) < self.calls);
        let extra = u64::from((index as u64) < self.body % self.calls);
        CallBudget {
            counter: self.counter,
            tokens: RECEIPT + self.body / self.calls + extra,
        }
    }
}

#[derive(Default)]
pub(super) struct BatchUsage {
    visible: u64,
    reduced: usize,
    paged: usize,
}

impl BatchUsage {
    pub(super) fn record(
        &mut self,
        budget: BatchBudget,
        index: usize,
        name: &str,
        tool: &super::CommittedTool,
    ) {
        let share = budget.share(index);
        let result = &tool.result;
        let images: u64 = result
            .images
            .iter()
            .map(|image| compact::images::image_tokens(image, None, share.counter.protocol))
            .sum();
        let tokens = share.counter.count(&result.content).saturating_add(images);
        self.visible = self
            .visible
            .saturating_add(tokens)
            .saturating_add(MESSAGE_TOKEN_OVERHEAD);
        self.reduced += usize::from(tool.reduced);
        self.paged += usize::from(tool.reduced && matches!(name, "read" | "grep"));
        if tokens > share.tokens {
            let reason = if images > 0 {
                "图片"
            } else if result.is_error {
                "失败诊断"
            } else if tool.reduced {
                "最小片段与定位信息"
            } else {
                "不可拆分的回执"
            };
            tracing::debug!(
                tool = name,
                tokens,
                allowance = share.tokens,
                reason,
                "工具结果超出单项软预算"
            );
        }
    }

    pub(super) fn report(self, budget: BatchBudget, session: &str) {
        tracing::debug!(
            session,
            calls = budget.calls,
            room = budget.room,
            body = budget.body,
            visible = self.visible,
            reduced = self.reduced,
            paged = self.paged,
            overrun = self
                .visible
                .saturating_sub(budget.room.saturating_sub(NEXT_STEP)),
            "工具批次交付量（含消息帧，按当前模型本地估算；余量不足仍保留最小回执）"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_output_budget_obeys_the_active_threshold_and_window() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("config.toml"),
            "[models.roles]\ndefault='p/gpt-4o'\n[providers.p]\napi='openai_chat'\nbase_url='https://example.invalid'\n[providers.p.models.gpt-4o]\ncontext_window=10000").unwrap();
        let mut config = ResolvedConfig::load(&crate::CoreConfig {
            home: root.path().into(),
            cwd: root.path().into(),
            user_home: Some(root.path().into()),
            ..Default::default()
        })
        .unwrap();
        let model = config.resolve_model("p/gpt-4o").unwrap();
        let measured = ContextMeasurement {
            total_tokens: 7000,
            local_total_tokens: 9000,
            anchored: true,
        };
        let room = |config: &ResolvedConfig, engine| {
            BatchBudget::new(config, engine, &model, measured, 1).room
        };
        config.compaction.threshold = crate::config::CompactionThreshold::Percent(80);
        assert_eq!(room(&config, SessionEngine::Standard), 1000);
        assert_eq!(room(&config, SessionEngine::ClmExperimental), 3000);
        config.compaction.auto = false;
        assert_eq!(room(&config, SessionEngine::Standard), 3000);
        config.compaction.auto = true;
        config.compaction.threshold = crate::config::CompactionThreshold::Tokens(20_000);
        assert_eq!(room(&config, SessionEngine::Standard), 3000);
        config.compaction.threshold = crate::config::CompactionThreshold::Tokens(6000);
        assert_eq!(room(&config, SessionEngine::Standard), 0);
    }

    #[tokio::test]
    async fn tool_output_budget_allocates_by_index_even_when_completion_reverses() {
        use crate::resources::ArtifactStore;
        use crate::session::store::SessionPaths;
        use crate::tools::{
            ToolOutcome, ToolOutput,
            output::{Delivery, prepare_outcome_with_meta},
        };
        let root = tempfile::tempdir().unwrap();
        let paths = SessionPaths::new(
            root.path().join("session.jsonl"),
            root.path().join("session"),
        );
        std::fs::create_dir_all(paths.jobs()).unwrap();
        let path = paths.jobs().join("job.log");
        std::fs::write(&path, "多字节字符和正文\n".repeat(500)).unwrap();
        let outcome = ToolOutcome::success(ToolOutput::File {
            path,
            suffix: String::new(),
        });
        let artifacts = ArtifactStore::new(paths);
        let counter = TokenCounter::default();
        for (n, body) in [(1, 900), (3, 900), (16, 903), (16, 0)] {
            let room = NEXT_STEP + n * (MESSAGE_TOKEN_OVERHEAD + RECEIPT) + body;
            let budget = BatchBudget::allocate(counter, room, n);
            let run = async |order: Vec<usize>| {
                let mut pages = vec![String::new(); n as usize];
                for i in order {
                    let share = budget.share(i);
                    assert_eq!(
                        share.tokens,
                        RECEIPT + body / n + u64::from((i as u64) < body % n)
                    );
                    let mut page =
                        prepare_outcome_with_meta(&outcome, &Default::default(), &artifacts)
                            .await
                            .unwrap();
                    assert!(
                        page.project(&Delivery::new(share), "bash", &outcome, &artifacts)
                            .await
                            .0
                    );
                    pages[i] = page.content;
                }
                pages
            };
            assert_eq!(
                run((0..n as usize).collect()).await,
                run((0..n as usize).rev().collect()).await
            );
        }
        assert_eq!(
            BatchBudget::allocate(counter, 0, 16).share(15).tokens,
            RECEIPT
        );
    }
}
