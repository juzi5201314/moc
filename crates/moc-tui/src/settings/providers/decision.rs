//! 决策模型设置只向内核提交模型标识与样例类型。

use super::*;
use crate::settings::{controls::Pick, editors::SelectEditor};
use moc_protocol::{DecisionAnswer, DecisionSample, DecisionTestResult};

pub struct DecisionTest {
    generation: u64,
    target: (String, String),
    pending: Option<tokio::task::AbortHandle>,
    pub result: Option<Result<String, String>>,
}

impl Drop for DecisionTest {
    fn drop(&mut self) {
        if let Some(task) = self.pending.take() {
            task.abort();
        }
    }
}

impl SettingsPanel {
    pub fn is_decision_model(&self, id: &str, model: &str) -> bool {
        let provider = &self.effective["providers"][id];
        provider["api"] == "decisions" || provider["models"][model]["decision"] == true
    }

    pub(super) fn current_model_kind(&self) -> &'static str {
        if let (Some(pid), Some(mid)) = (&self.providers.selected, &self.providers.editing_model) {
            if self.is_decision_model(pid, mid) {
                return "Decision";
            }
            if self.effective["providers"][pid]["models"][mid]["image_gen"] == true {
                return "Image";
            }
        }
        "Chat"
    }

    pub(super) fn choose_model_kind(&mut self) {
        let (Some(pid), Some(mid)) = (&self.providers.selected, &self.providers.editing_model)
        else {
            return;
        };
        let picks = ["Chat", "Image", "Decision"]
            .into_iter()
            .map(|name| Pick::set(json!(name), name))
            .collect();
        self.edit = Some(EditState {
            target: EditTarget::Field(vec![
                "providers".into(),
                pid.clone(),
                "models".into(),
                mid.clone(),
                "model_kind".into(),
            ]),
            editor: Editor::Select(SelectEditor::new(picks, &json!(self.current_model_kind()))),
            title: t!("tui.decision.kind").into_owned(),
            note: String::new(),
            popup: true,
        });
    }

    /// 一个选择提交一次写入，避免过渡状态同时开启互斥类型。
    pub(crate) fn put_model_kind(&mut self, base: &[String], kind: Option<&str>) {
        for (key, name) in [("image_gen", "Image"), ("decision", "Decision")] {
            let mut path = base.to_vec();
            path.push(key.into());
            match kind {
                None => self.remove_value(&path),
                Some(kind)
                    if self.value(&path).and_then(Value::as_bool).unwrap_or(false)
                        != (name == kind) =>
                {
                    self.set_value(&path, json!(name == kind));
                }
                _ => (),
            }
        }
    }

    pub(super) fn test_decision(
        &mut self,
        sample: DecisionSample,
        app: &App,
        connection: &EmbeddedConnection,
    ) {
        let (Some(pid), Some(mid)) = (&self.providers.selected, &self.providers.editing_model)
        else {
            return;
        };
        let provider = &self.effective["providers"][pid];
        if app.config_flight.is_some()
            || app.config_queue.is_some()
            || self.busy
            || self.providers.unsaved
            || provider["enabled"] == false
            || provider["models"][mid]["enabled"] == false
        {
            self.error = Some(t!("tui.decision.wait").into_owned());
            return;
        }
        if self
            .providers
            .decision_test
            .as_ref()
            .is_some_and(|s| s.pending.is_some())
        {
            return;
        }
        self.providers.generation += 1;
        let generation = self.providers.generation;
        let panel = self.id;
        let events = app.events.clone();
        let client = connection.client.clone();
        let action = ConfigAction::TestDecision {
            cwd: self.cwd.clone(),
            provider_id: pid.clone(),
            model_id: mid.clone(),
            sample,
        };
        let task = moc_shared::task::spawn(async move {
            let result = client
                .call::<ConfigManage>(action)
                .await
                .map_err(anyhow::Error::from);
            let _ = events.send(AppEvent::SettingsResponse {
                panel,
                job: Job::TestDecision(generation),
                result,
            });
        });
        self.providers.decision_test = Some(DecisionTest {
            generation,
            target: (pid.clone(), mid.clone()),
            pending: Some(task.abort_handle()),
            result: None,
        });
        self.error = None;
    }

    pub fn test_decision_response(&mut self, generation: u64, result: anyhow::Result<ConfigReply>) {
        let Some(test) = &mut self.providers.decision_test else {
            return;
        };
        if test.generation != generation
            || Some(&test.target.0) != self.providers.selected.as_ref()
            || Some(&test.target.1) != self.providers.editing_model.as_ref()
        {
            return;
        }
        test.pending = None;
        test.result = Some(match result {
            Ok(ConfigReply::DecisionTest(report)) => Ok(summary(&report)),
            Err(e) => Err(e.to_string()),
            _ => Err(t!("tui.decision.failed").into_owned()),
        });
    }
}

fn summary(report: &DecisionTestResult) -> String {
    let mut parts = vec![format!("{} ms", report.latency_ms)];
    for (name, answer) in &report.response.answers {
        let value = match answer {
            DecisionAnswer::Choice { choice, .. } => choice.clone(),
            DecisionAnswer::Predicate { probability, .. } => format!("{probability:.2}"),
            DecisionAnswer::Score { score, .. } => format!("{score:.2}"),
            DecisionAnswer::Refusal => t!("tui.decision.refusal").into_owned(),
        };
        parts.push(format!("{name}: {value}"));
    }
    if let Some(usage) = &report.response.usage {
        parts.push(format!("{} in", usage.input_tokens));
    }
    parts.join(" · ")
}
