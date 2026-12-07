use super::WorkflowManager;
use crate::error::CoreError;
use crate::service::interactions::InteractionOutcome;
use crate::service::operation::OperationContext;
use crate::workflow::compile::CompiledWorkflow;
use crate::workflow::compile::Diagnostic;
use crate::workflow::compile::compile;
use moc_protocol::methods::{
    InteractionAnswer, InteractionPayload, SessionUpdate, WorkflowApproval, WorkflowDecision,
    WorkflowEvent,
};

impl WorkflowManager {
    /// 待决审批：挂载到 Core 统一交互协调器并同步广播 `WorkflowEvent::ApprovalRequested`，
    /// 支持 `session/interaction_reply` 与 `session/workflow_approve` 共用原子结算。
    pub async fn request_approval(
        &self,
        op: &OperationContext,
        approval: WorkflowApproval,
    ) -> Result<WorkflowDecision, CoreError> {
        let run_id = approval.run_id.clone();
        let hub = self.inner.session_hub(&self.session_id);
        hub.publish(
            Some(op.operation_id.clone()),
            SessionUpdate::Workflow {
                run_id,
                event: WorkflowEvent::ApprovalRequested {
                    request: Box::new(approval.clone()),
                },
            },
        );
        let outcome = self
            .inner
            .interactions
            .request(
                hub,
                op.session_id.clone(),
                op.operation_id.clone(),
                InteractionPayload::WorkflowApproval {
                    approval: Box::new(approval),
                },
                &op.cancel,
                op.interaction_observer.as_ref(),
            )
            .await;
        match outcome {
            InteractionOutcome::Answered(InteractionAnswer::WorkflowApproval { decision }) => {
                Ok(decision)
            }
            InteractionOutcome::Dismissed | InteractionOutcome::Cancelled => {
                Err(CoreError::Cancelled)
            }
            InteractionOutcome::Unavailable(reason) => {
                Err(CoreError::Session(reason.unwrap_or_else(|| {
                    "workflow approval is unavailable".into()
                })))
            }
            InteractionOutcome::Answered(_) => {
                Err(CoreError::Session("unexpected interaction answer".into()))
            }
        }
    }

    /// `session/workflow_approve` 兼容入口：直接委托 Core 统一交互协调器原子结算。
    pub fn resolve_approval(
        &self,
        request_id: &str,
        decision: WorkflowDecision,
    ) -> Result<String, CoreError> {
        self.inner
            .interactions
            .resolve_workflow(&self.session_id, request_id, decision)
            .map_err(|err| CoreError::Session(err.message))?;
        Ok(String::new())
    }

    /// 编译 + 落草稿；诊断非空时返回它们。
    pub fn compile_script(
        &self,
        run_id: &str,
        source: &str,
    ) -> Result<CompiledWorkflow, Vec<Diagnostic>> {
        let compiled = compile(source, &crate::workflow::compile::CompileOptions::default())?;
        let dir = self.run_dir(run_id).map_err(|e| {
            vec![Diagnostic {
                code: "E_IO",
                message: e.to_string(),
                line: 0,
                col: 0,
            }]
        })?;
        std::fs::create_dir_all(&dir).map_err(|e| {
            vec![Diagnostic {
                code: "E_IO",
                message: format!("failed to create run directory: {e}"),
                line: 0,
                col: 0,
            }]
        })?;
        std::fs::write(dir.join("script.ts"), source).map_err(|e| {
            vec![Diagnostic {
                code: "E_IO",
                message: format!("failed to write script draft: {e}"),
                line: 0,
                col: 0,
            }]
        })?;
        Ok(compiled)
    }
}
