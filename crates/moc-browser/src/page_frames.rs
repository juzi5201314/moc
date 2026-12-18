//! frameLocator 路由与跨进程 iframe 上下文。只按 CDP frameId 关联，绝不按 URL 猜测。
use super::*;

/// 导航过程中可重新定位的 CDP 生命周期错误；脚本异常和严格匹配错误仍立即返回。
pub(super) fn is_frame_transition(error: &BrowserError) -> bool {
    match error {
        BrowserError::Page { code, .. } => code == "E_FRAME_NOT_FOUND",
        BrowserError::Cdp {
            code: -32000,
            message,
        } => [
            "Execution context was destroyed",
            "Cannot find context with specified id",
            "No frame with given id",
            "Frame with the given id was not found",
            "Could not find node with given id",
            "Could not find object with given id",
        ]
        .iter()
        .any(|fragment| message.contains(fragment)),
        _ => false,
    }
}
pub(super) struct FrameContext {
    pub sid: String,
    pub context_id: i64,
    pub prefix: String,
    pub x: f64,
    pub y: f64,
}

impl BrowserSession {
    pub(super) async fn root_frame(&self, target_id: &str) -> Result<FrameContext, BrowserError> {
        let (sid, context_id) = self.ensure_isolated_world(target_id).await?;
        Ok(FrameContext {
            sid,
            context_id,
            prefix: String::new(),
            x: 0.0,
            y: 0.0,
        })
    }

    pub(super) async fn enter_frame(
        &self,
        parent: &FrameContext,
        selector: Value,
        scroll: bool,
    ) -> Result<FrameContext, BrowserError> {
        let expression = format!(
            "globalThis.__mocPageAgent.iframeElement({}, {})",
            selector, scroll
        );
        let remote = self.cdp.call_session(&parent.sid, "Runtime.evaluate", json!({
            "expression": expression, "contextId": parent.context_id, "returnByValue": false,
        })).await?;
        if let Some(exception) = remote.get("exceptionDetails") {
            let message = exception
                .pointer("/exception/description")
                .and_then(Value::as_str)
                .unwrap_or("iframe is not available");
            return Err(BrowserError::Page {
                code: if message.contains("E_STRICT_MODE") {
                    "E_STRICT_MODE"
                } else if message.contains("E_FRAME_NOT_FOUND") {
                    "E_FRAME_NOT_FOUND"
                } else {
                    "E_PAGE_EVAL"
                }
                .into(),
                message: message.into(),
            });
        }
        let object_id = remote
            .pointer("/result/objectId")
            .and_then(Value::as_str)
            .ok_or_else(|| BrowserError::Page {
                code: "E_FRAME_NOT_FOUND".into(),
                message: "iframe is detached".into(),
            })?;
        let result = async {
            let node = self.cdp.call_session(&parent.sid, "DOM.describeNode", json!({"objectId": object_id})).await?;
            let frame_id = node.pointer("/node/frameId").and_then(Value::as_str)
                .ok_or_else(|| BrowserError::Page { code: "E_FRAME_NOT_FOUND".into(), message: "iframe has no document".into() })?;
            let geometry = self.cdp.call_session(&parent.sid, "Runtime.callFunctionOn", json!({
                "objectId": object_id,
                "functionDeclaration": "function() { return globalThis.__mocPageAgent.iframeGeometry(this); }",
                "returnByValue": true,
            })).await?;
            let geometry = geometry.pointer("/result/value").ok_or_else(|| BrowserError::Page {
                code: "E_FRAME_NOT_FOUND".into(), message: "iframe geometry is unavailable".into(),
            })?;
            let sub_sid = self.sub_targets.lock().values().find(|sub|
                sub.target_type == "iframe" && (sub.target_id == frame_id || sub.main_frame_id.as_deref() == Some(frame_id))
            ).map(|sub| sub.cdp_session_id.clone());
            let (sid, context_id) = if let Some(sid) = sub_sid {
                let context = self.ensure_oopif_isolated_world(&sid).await?;
                (sid, context)
            } else {
                // 同进程 iframe 仍使用独立 Isolated World，与 OOPIF 共用后续定位逻辑。
                let (_, context) = self.ensure_isolated_world_for_cdp(&parent.sid, Some(frame_id.into()), None).await?;
                (parent.sid.clone(), context)
            };
            Ok(FrameContext {
                sid, context_id,
                prefix: format!("{}{}.", parent.prefix, geometry["ref"].as_str().unwrap_or_default()),
                x: parent.x + geometry["x"].as_f64().unwrap_or(0.0),
                y: parent.y + geometry["y"].as_f64().unwrap_or(0.0),
            })
        }.await;
        let _ = self
            .cdp
            .call_session(
                &parent.sid,
                "Runtime.releaseObject",
                json!({"objectId": object_id}),
            )
            .await;
        result
    }

    /// 消费链中的 frame 步骤，返回目标帧及帧内部剩余定位链。
    pub(super) async fn route_agent_args(
        &self,
        target_id: &str,
        method: &str,
        args: &mut Value,
    ) -> Result<FrameContext, BrowserError> {
        let mut frame = self.root_frame(target_id).await?;
        if !matches!(
            method,
            "queryLocator"
                | "resolveTarget"
                | "resolveActionable"
                | "readText"
                | "readAllText"
                | "readAttr"
                | "readValue"
                | "setValueFallback"
                | "selectOption"
                | "focusElement"
                | "blurElement"
                | "selectElementText"
                | "dispatchDomEvent"
                | "waitForSelector"
        ) {
            return Ok(frame);
        }
        let Some(first) = args.get_mut(0) else {
            return Ok(frame);
        };
        let scroll = matches!(method, "resolveTarget" | "resolveActionable");
        let mut chain = if let Some(reference) = first.as_str() {
            vec![json!({"kind": "ref", "value": reference})]
        } else if let Some(chain) = first.as_array() {
            chain.clone()
        } else {
            return Ok(frame);
        };
        // 快照引用 f1.f2.e3 等价于逐层进入 iframe，再解析局部 e3。
        if let Some(reference) = chain
            .first()
            .filter(|s| s["kind"] == "ref")
            .and_then(|s| s["value"].as_str())
            .map(str::to_owned)
        {
            let parts: Vec<&str> = reference.split('.').collect();
            for part in &parts[..parts.len() - 1] {
                frame = self.enter_frame(&frame, json!(part), scroll).await?;
            }
            chain[0]["value"] = json!(parts.last().unwrap());
        }
        while let Some(index) = chain.iter().position(|s| s["kind"] == "frame") {
            let mut end = index + 1;
            if chain.get(end).is_some_and(|s| s["kind"] == "nth") {
                end += 1;
            }
            let mut selectors: Vec<Value> = chain.drain(..end).collect();
            selectors[index]["kind"] = json!("css");
            frame = self.enter_frame(&frame, json!(selectors), scroll).await?;
        }
        if first.is_string() {
            *first = chain[0]["value"].clone();
        } else {
            *first = json!(chain);
        }
        Ok(frame)
    }
}

/// 只转换定位结果中的坐标和引用，保留页面实际返回的字符串值。
pub(super) fn translate_result(result: &mut Value, frame: &FrameContext) {
    if frame.prefix.is_empty() {
        return;
    }
    fn element(value: &mut Value, frame: &FrameContext) {
        if let Some(reference) = value.get("ref").and_then(Value::as_str) {
            value["ref"] = json!(format!("{}{}", frame.prefix, reference));
        }
        for field in ["rect", "center"] {
            if let Some(rect) = value.get_mut(field).and_then(Value::as_object_mut) {
                if let Some(x) = rect.get("x").and_then(Value::as_f64) {
                    rect.insert("x".into(), json!(x + frame.x));
                }
                if let Some(y) = rect.get("y").and_then(Value::as_f64) {
                    rect.insert("y".into(), json!(y + frame.y));
                }
            }
        }
    }
    if let Some(target) = result.get_mut("target") {
        element(target, frame);
    }
    if let Some(target) = result.get_mut("match") {
        element(target, frame);
    }
    if let Some(matches) = result.get_mut("matches").and_then(Value::as_array_mut) {
        for value in matches {
            element(value, frame);
        }
    }
}
