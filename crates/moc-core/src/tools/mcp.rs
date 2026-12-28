//! MCP 工具桥接：把 moc-mcp 协商得到的工具适配成 [`Tool`]。
//!
//! 限定名使用 `mcp__<encoded-server>__<encoded-tool>`，调用仍使用原始 server/tool。
//! 来源直接取元数据，不反解限定名。风险等级不采信 MCP `annotations` 里
//! 服务端的自我声明：`readOnlyHint` 只当描述信息保留，`tier` 和并行性都由本地策略决定，
//! 服务端无法借此扩大自己的权限。

use std::sync::Arc;

use futures_util::future::BoxFuture;
use moc_llm::ToolDef;
use moc_mcp::{McpError, McpManager, McpToolInfo};
use serde_json::Value;

use super::{Tier, Tool, ToolCtx, ToolError, ToolOrigin, ToolOutcome};

pub struct McpTool {
    manager: Arc<McpManager>,
    info: Arc<McpToolInfo>,
}

impl McpTool {
    pub fn new(manager: Arc<McpManager>, info: Arc<McpToolInfo>) -> Self {
        Self { manager, info }
    }
}

impl Tool for McpTool {
    // 注册名是带前缀的限定名，不是原始 name，这是有意的。当前工具链没有单独的
    // clippy::misnamed_getters 可关，只能对这个方法整体关闭 clippy。
    #[allow(clippy::all)]
    fn name(&self) -> &str {
        &self.info.qualified
    }

    fn description(&self) -> &str {
        self.info
            .description
            .as_deref()
            .unwrap_or("MCP server-provided tool.")
    }

    fn origin(&self) -> ToolOrigin {
        ToolOrigin::Mcp
    }

    fn mcp_server(&self) -> Option<&str> {
        Some(&self.info.server)
    }

    /// MCP 工具的风险等级不采信服务端声明的 `readOnlyHint`。
    ///
    /// 如果采信，声称只读的 `mcp__*` 工具会在 Ask/Plan 只读模式下放行，等于让 server
    /// 自己扩大权限。所以统一按 `Tier::Exec` 处理，只读模式不开放 MCP 工具。
    fn tier(&self) -> Tier {
        Tier::Exec
    }

    /// 同 server 调用由 [`McpManager`] 每 server 信号量串行化（默认上限 1），跨 server 独立并发。
    /// 并发度由本地策略控制，不采信服务端 `readOnlyHint`。
    fn parallel_safe(&self) -> bool {
        true
    }

    fn def(&self) -> ToolDef {
        ToolDef {
            name: self.info.qualified.clone(),
            description: Some(self.description().to_owned()),
            // MCP 的 inputSchema 原样传给模型，各协议编码器无需特殊处理。
            parameters: self.info.input_schema.clone(),
            strict: None,
        }
    }
    fn output_schema(&self) -> Option<&Value> {
        self.info.output_schema.as_ref()
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            // MRTR 履行端：server 在调用中索要输入时通过 Core ask 交互询问用户。
            let input = super::mcp_input::fulfiller(ctx, &self.info);
            let output = match self
                .manager
                .call(&self.info, args, ctx.cancel.clone(), Some(&input))
                .await
            {
                Ok(output) => output,
                Err(McpError::Cancelled) => {
                    return Err(ToolError::new("E_CANCELLED", "call cancelled"));
                }
                Err(
                    error @ (McpError::OutcomeUnknown(_)
                    | McpError::Timeout(_)
                    | McpError::Shutdown),
                ) => {
                    return Ok(ToolOutcome::failure(
                        "E_OUTCOME_UNKNOWN",
                        format!("{} ({}): {error}", self.info.qualified, ctx.tool_call_id),
                    ));
                }
                Err(error) => return Ok(ToolOutcome::failure("E_MCP", error.to_string())),
            };
            let mut outcome = ToolOutcome::success(output.text);
            outcome.structured_content = output.structured_content;
            if output.is_error {
                outcome.error_code = Some("E_MCP_TOOL".into());
            }
            outcome.is_error = output.is_error;
            outcome.images = output
                .images
                .into_iter()
                .map(|image| moc_llm::ImageSource::Base64 {
                    media_type: image.media_type,
                    data: image.data,
                })
                .collect();
            Ok(outcome)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moc_protocol::SessionEngine;

    fn tool(declared_read_only: bool) -> McpTool {
        McpTool::new(
            McpManager::new(Vec::new(), tokio_util::sync::CancellationToken::new()),
            Arc::new(McpToolInfo {
                server: "demo".into(),
                name: "search".into(),
                qualified: "mcp__demo__search".into(),
                title: None,
                description: None,
                input_schema: serde_json::json!({"type": "object"}),
                output_schema: None,
                read_only: declared_read_only,
            }),
        )
    }

    #[test]
    fn server_declared_read_only_does_not_widen_authority() {
        for declared in [true, false] {
            let tool = tool(declared);
            assert_eq!(
                tool.tier(),
                Tier::Exec,
                "服务端声明的 readOnlyHint 不能改变风险等级"
            );
            assert!(
                tool.parallel_safe(),
                "并发判定与服务端声明无关：同 server 串行由 McpManager 保证：{declared}"
            );
            for mode in [
                crate::service::mode::Mode::Ask,
                crate::service::mode::Mode::Plan,
            ] {
                assert!(
                    !crate::service::mode::mode_allows(
                        SessionEngine::Standard,
                        mode,
                        tool.name(),
                        tool.tier(),
                        tool.origin()
                    ),
                    "只读模式不得放行声明只读的 MCP 工具"
                );
            }
            assert!(crate::service::mode::mode_allows(
                SessionEngine::Standard,
                crate::service::mode::Mode::Default,
                tool.name(),
                tool.tier(),
                tool.origin()
            ));
        }
    }
}
