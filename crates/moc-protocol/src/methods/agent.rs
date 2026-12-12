//! 子代理协议：创建、查询、消息投递、等待与结果交付。

use crate::method::{ClientRequest, Method};
use crate::{FinishReason, Message};
use serde::{Deserialize, Serialize};

/// 子代理的运行状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Queued,
    Running,
    /// 上游瞬态故障重试耗尽（或等待的子代理全部挂起）后的可恢复挂起态。
    Suspended,
    Completed,
    Stopped,
    Failed,
    Idle,
    /// 仅能查看历史，不能唤醒、重试或重新作答。
    Archived,
}

/// 子代理或会话进入可恢复挂起态的具体原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SuspendReasonKind {
    /// 上游 429 / 并发或速率限制触发限流挂起。
    RateLimited,
    /// 上游 5xx / 网络瞬态故障触发挂起。
    TransientUpstream,
    /// 进程退出时整棵工作树自动休眠保存。
    ProcessHibernate,
    /// 用户主动执行 `/pause` 休眠工作树。
    UserPaused,
    /// 等待的子代理挂起导致父会话连带挂起。
    WaitingOnChildren,
    /// 进程异常崩溃或强制断电导致回合中断。
    CrashInterrupted,
    /// 自动探测恢复窗口超时或触发配额/鉴权错误，升级为人工介入。
    Escalated,
}

/// 子代理信息；`id` 直接使用持久化子会话 ID。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentInfo {
    pub id: String,
    pub parent_id: String,
    pub title: String,
    pub model: String,
    pub cwd: String,
    pub status: AgentStatus,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message: Option<String>,
    /// 创建时固定的角色名。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// 处于 `Suspended` 状态时的结构化原因。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspend_reason: Option<SuspendReasonKind>,
    /// 是否正在由内核 `AgentSupervisor` 自动探测恢复（仅面向人类前端展示，不对父模型暴露）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_recovering: bool,
    /// 自动探测恢复时的预计下次尝试 UNIX 毫秒时间戳。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at_ms: Option<u64>,
}

/// 一次代理间消息投递的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AgentMessageOutcome {
    /// 目标正在运行，消息进入其收件箱，将在下一个轮边界注入。
    Injected,
    /// 目标空闲，已用消息唤醒一个新回合。
    Woken,
    /// 投递失败（收件箱已满、目标正在收尾等），`error` 说明原因。
    Failed,
}

/// 一条代理间消息的来源元信息；随消息条目持久化。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentMessageMeta {
    pub from_id: String,
    pub from_title: String,
    /// 落库条目只可能是 `Injected` 或 `Woken`。
    pub delivery: AgentMessageOutcome,
}

/// 子代理终态结果的来源。进程结束不代表验收通过，搭档的交付结论单独展示。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentResultMeta {
    pub agent_id: String,
    pub title: String,
    pub status: AgentStatus,
    /// 仅 Sidekick 交付结构化报告时存在，取自内置结果 schema 的 status 字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidekick_status: Option<String>,
}

/// 单个目标的投递回执。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentMessageReceipt {
    pub agent_id: String,
    pub title: String,
    pub outcome: AgentMessageOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `agent/message`：向其它代理投递一条消息（运行中注入、空闲唤醒）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentMessage;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentMessageParams {
    /// 调用方会话 ID。
    pub session_id: String,
    /// 代理 ID、`"parent"`（仅子代理可用）或 `"all"`（全部运行中的平级代理）。
    pub target: String,
    pub message: String,
    /// 是否由人类用户从前端直接发送；为 true 时作为普通用户消息写入目标子代理，不包装 `<agent-message>` 来源头。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_user: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentMessageResult {
    /// 每个目标一条，按解析顺序。
    pub receipts: Vec<AgentMessageReceipt>,
}

/// 运行中 `wait_agent` 的进度行（`session/update` 的 `tool_progress` 使用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ToolProgressRow {
    pub agent_id: String,
    pub title: String,
    pub status: AgentStatus,
    /// 自进入当前运行起的毫秒数；非运行状态为 0（渲染时不显示）。
    pub elapsed_ms: u64,
    /// 最近一次工具调用的一行摘要（工具名 + 关键参数首行）；仅在代理运行期间提供。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    /// 处于 `Suspended` 状态时的结构化原因。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspend_reason: Option<SuspendReasonKind>,
    /// 是否正在由内核自动探测恢复。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_recovering: bool,
    /// 自动探测恢复时的预计下次尝试 UNIX 毫秒时间戳。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at_ms: Option<u64>,
}

/// `agent/spawn`：创建并异步启动一个直接子代理。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentSpawn;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentSpawnParams {
    /// 调用方会话 ID。
    pub session_id: String,
    pub task: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// 已注册且启用的固定角色；角色模型、提示词和工具面不接受调用方覆盖。
    pub role: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentSpawnResult {
    pub agent: AgentInfo,
}

/// `agent/list`：列出调用方可见的平级代理。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentList;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentListParams {
    /// 调用方会话 ID。
    pub session_id: String,
}

/// 当前调用方可派发的固定角色；定义归配置所有，不向客户端开放覆盖。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentRole {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentListResult {
    pub agents: Vec<AgentInfo>,
    pub roles: Vec<AgentRole>,
}

/// `agent/stop`：请求取消运行中的子代理。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentStop;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentStopParams {
    /// 调用方会话 ID。
    pub session_id: String,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentStopResult {
    pub stopped: bool,
    pub status: AgentStatus,
}

/// `agent/retry`：原地重试失败、停止或挂起的直接子代理，保留完整历史与已完成工具。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentRetry;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentRetryParams {
    /// 父会话 ID。
    pub session_id: String,
    /// 要重试的直接子代理 ID。
    pub agent_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentRetryResult {
    pub agent: AgentInfo,
}

/// `agent/wait`：等待子代理进入终态或被消息唤醒。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentWait;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentWaitParams {
    /// 调用方会话 ID。
    pub session_id: String,
    /// 省略或空 = 全部运行中的直接子代理。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_ids: Option<Vec<String>>,
    /// 最长等待时间；省略用默认 180 秒。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

/// 子代理工具调用进度事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AgentProgressEvent {
    ToolStarted,
    ToolFinished,
}

/// wait_agent 返回给主代理的当前工具活动。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentActivitySnapshot {
    pub tool: String,
    pub summary: String,
    /// 当前工具调用已运行的毫秒数。
    pub elapsed_ms: u64,
}

/// 子代理最近一次可观测进展及距今时间。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentProgressSnapshot {
    pub event: AgentProgressEvent,
    pub summary: String,
    /// 距最近一次工具开始或完成事件的毫秒数。
    pub age_ms: u64,
}

/// 单个被等待代理的快照。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentWaitEntry {
    pub id: String,
    pub title: String,
    pub status: AgentStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<FinishReason>,
    /// Fusion 契约声明的结构化交付；自由文本角色为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_result: Option<serde_json::Value>,
    /// 当前仍在执行的工具调用，包含并行调用。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub current_activity: Vec<AgentActivitySnapshot>,
    /// 最近一次可观测工具进展；不代表模型当前是否在推理。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_progress: Option<AgentProgressSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentWaitResult {
    /// 本次等待覆盖的全部代理快照（按解析顺序）。
    pub agents: Vec<AgentWaitEntry>,
    /// 至少一个代理已进入终态。
    pub settled: bool,
    /// 有消息待投递（子代理消息或用户补充消息），将在下一轮输入中出现。
    pub messages_pending: bool,
    /// 等待窗口到期时仍无终态或待投递消息。
    pub timed_out: bool,
}

macro_rules! client_method {
    ($ty:ident, $name:literal, $params:ty, $result:ty) => {
        impl Method for $ty {
            const NAME: &'static str = $name;
            type Params = $params;
            type Result = $result;
            crate::method::json_codec!();
        }
        impl ClientRequest for $ty {}
    };
}

client_method!(
    AgentSpawn,
    "agent/spawn",
    AgentSpawnParams,
    AgentSpawnResult
);
client_method!(AgentList, "agent/list", AgentListParams, AgentListResult);
client_method!(
    AgentMessage,
    "agent/message",
    AgentMessageParams,
    AgentMessageResult
);
client_method!(AgentStop, "agent/stop", AgentStopParams, AgentStopResult);
client_method!(
    AgentRetry,
    "agent/retry",
    AgentRetryParams,
    AgentRetryResult
);
client_method!(AgentWait, "agent/wait", AgentWaitParams, AgentWaitResult);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_and_model_wire_shapes_are_stable() {
        assert_eq!(
            serde_json::to_value(AgentStatus::Running).unwrap(),
            json!("running")
        );
        let params = AgentSpawnParams {
            session_id: "ses_parent".into(),
            task: "返回 CHILD_OK".into(),
            title: None,
            role: "explorer".into(),
        };
        assert_eq!(serde_json::to_value(params).unwrap()["role"], "explorer");
        for field in ["model", "preset", "system_prompt", "tools", "output_schema"] {
            let mut params = json!({"session_id":"ses_parent", "task":"x", "role":"explorer"});
            params[field] = json!("override");
            assert!(
                serde_json::from_value::<AgentSpawnParams>(params).is_err(),
                "拒绝角色覆盖字段 {field}"
            );
        }
        assert!(
            serde_json::from_value::<AgentSpawnParams>(
                json!({"session_id":"ses_parent", "task":"x"})
            )
            .is_err()
        );
    }

    #[test]
    fn all_statuses_use_snake_case() {
        let values = [
            (AgentStatus::Queued, "queued"),
            (AgentStatus::Running, "running"),
            (AgentStatus::Suspended, "suspended"),
            (AgentStatus::Completed, "completed"),
            (AgentStatus::Stopped, "stopped"),
            (AgentStatus::Failed, "failed"),
            (AgentStatus::Idle, "idle"),
        ];
        for (status, expected) in values {
            assert_eq!(
                serde_json::to_string(&status).unwrap(),
                format!("\"{expected}\"")
            );
        }
    }

    #[test]
    fn message_receipts_and_meta_use_snake_case_outcomes() {
        assert_eq!(
            serde_json::to_value(AgentMessageOutcome::Injected).unwrap(),
            json!("injected")
        );
        assert_eq!(
            serde_json::to_value(AgentMessageOutcome::Woken).unwrap(),
            json!("woken")
        );
        assert_eq!(
            serde_json::to_value(AgentMessageOutcome::Failed).unwrap(),
            json!("failed")
        );
        let meta = AgentMessageMeta {
            from_id: "ses_child".into(),
            from_title: "子代理 A".into(),
            delivery: AgentMessageOutcome::Injected,
        };
        assert_eq!(
            serde_json::to_value(&meta).unwrap(),
            json!({
                "from_id": "ses_child",
                "from_title": "子代理 A",
                "delivery": "injected"
            })
        );
        let receipt = AgentMessageReceipt {
            agent_id: "ses_child".into(),
            title: "子代理 A".into(),
            outcome: AgentMessageOutcome::Failed,
            error: Some("收件箱已满".into()),
        };
        assert_eq!(
            serde_json::to_value(&receipt).unwrap()["outcome"],
            json!("failed")
        );
        assert_eq!(
            serde_json::to_value(&receipt).unwrap()["error"],
            json!("收件箱已满")
        );
        let bare = AgentMessageReceipt {
            agent_id: "ses_child".into(),
            title: "子代理 A".into(),
            outcome: AgentMessageOutcome::Woken,
            error: None,
        };
        assert!(serde_json::to_value(&bare).unwrap().get("error").is_none());
        assert!(
            serde_json::from_value::<AgentMessageMeta>(json!({
                "from_id": "ses_child",
                "delivery": "injected",
                "unexpected": true
            }))
            .is_err()
        );
        let default_params: AgentMessageParams = serde_json::from_value(json!({
            "session_id": "ses_parent",
            "target": "ses_child",
            "message": "hi"
        }))
        .unwrap();
        assert!(!default_params.from_user);
        assert!(
            serde_json::to_value(&default_params)
                .unwrap()
                .get("from_user")
                .is_none()
        );
        let user_params: AgentMessageParams = serde_json::from_value(json!({
            "session_id": "ses_parent",
            "target": "ses_child",
            "message": "hi",
            "from_user": true
        }))
        .unwrap();
        assert!(user_params.from_user);
        assert_eq!(
            serde_json::to_value(&user_params).unwrap()["from_user"],
            json!(true)
        );
        assert!(
            serde_json::from_value::<AgentMessageParams>(json!({
                "session_id": "ses_parent",
                "target": "all",
                "message": "hi",
                "unexpected": true
            }))
            .is_err()
        );
    }

    #[test]
    fn wait_result_omits_empty_fields() {
        let result = AgentWaitResult {
            agents: vec![AgentWaitEntry {
                id: "ses_child".into(),
                title: "子代理 A".into(),
                status: AgentStatus::Running,
                message: None,
                finish_reason: None,
                structured_result: None,
                current_activity: Vec::new(),
                last_progress: None,
            }],
            settled: false,
            messages_pending: false,
            timed_out: true,
        };
        let value = serde_json::to_value(&result).unwrap();
        assert_eq!(
            value,
            json!({
                "agents": [{
                    "id": "ses_child",
                    "title": "子代理 A",
                    "status": "running"
                }],
                "settled": false,
                "messages_pending": false,
                "timed_out": true
            })
        );
        let mut checkpoint = value;
        checkpoint["agents"][0]["current_activity"] =
            json!([{"tool": "bash", "summary": "bash Run tests", "elapsed_ms": 500}]);
        checkpoint["agents"][0]["last_progress"] =
            json!({"event": "tool_started", "summary": "bash Run tests", "age_ms": 500});
        let decoded: AgentWaitResult = serde_json::from_value(checkpoint.clone()).unwrap();
        assert_eq!(serde_json::to_value(&decoded).unwrap(), checkpoint);
        let params = AgentWaitParams {
            session_id: "ses_parent".into(),
            agent_ids: None,
            timeout_secs: None,
        };
        assert_eq!(
            serde_json::to_value(&params).unwrap(),
            json!({"session_id": "ses_parent"})
        );
        assert!(
            serde_json::from_value::<ToolProgressRow>(json!({
                "agent_id": "ses_child",
                "title": "子代理 A",
                "status": "running",
                "elapsed_ms": 1200,
                "unexpected": true
            }))
            .is_err()
        );
    }
}
