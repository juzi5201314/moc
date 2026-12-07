use serde_json::{Value, json};

use crate::codec::{decode_error, decode_response, encode, inspect_request};
use crate::config::{Auth, EndpointStyle, LlmConfig, Protocol};
use crate::error::{ApiErrorKind, LlmError};
use crate::stream::ChatStream;
use crate::types::{
    ChatRequest, ContentPart, Effort, FinishReason, ImageSource, Message, ReasoningBlock,
    ReasoningConfig, ReasoningEcho, ReasoningSummary, RequestOptions, ResponseFormat, Role,
    StreamEvent, ToolCall, ToolChoice, ToolDef, Usage,
};

fn gemini_cfg() -> LlmConfig {
    LlmConfig {
        protocol: Protocol::GeminiGenerateContent,
        base_url: "https://generativelanguage.googleapis.com".into(),
        model: "gemini-3-pro-preview".into(),
        auth: Auth::Header {
            name: "x-goog-api-key".into(),
            value: "test-key".into(),
        },
        ..Default::default()
    }
}

fn vertex_cfg() -> LlmConfig {
    LlmConfig {
        protocol: Protocol::GeminiGenerateContent,
        base_url: "https://aiplatform.googleapis.com".into(),
        model: "gemini-2.5-pro".into(),
        auth: Auth::Bearer("vertex-token".into()),
        endpoint: EndpointStyle::VertexAi {
            project: "demo-proj".into(),
            location: "global".into(),
        },
        ..Default::default()
    }
}

#[test]
fn endpoint_urls_handle_developer_api_escape_and_vertex_ai() {
    let dev = gemini_cfg();
    assert_eq!(
        dev.endpoint_url_for(false),
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-3-pro-preview:generateContent"
    );
    assert_eq!(
        dev.endpoint_url_for(true),
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-3-pro-preview:streamGenerateContent?alt=sse"
    );
    assert_eq!(
        dev.models_endpoint_url(),
        "https://generativelanguage.googleapis.com/v1beta/models"
    );

    let prefixed_model = LlmConfig {
        model: "models/gemini-2.5-flash".into(),
        base_url: "https://proxy.example/gemini#".into(),
        ..dev.clone()
    };
    assert_eq!(
        prefixed_model.endpoint_url_for(false),
        "https://proxy.example/gemini/models/gemini-2.5-flash:generateContent"
    );

    let vertex = vertex_cfg();
    assert_eq!(
        vertex.endpoint_url_for(false),
        "https://aiplatform.googleapis.com/v1/projects/demo-proj/locations/global/publishers/google/models/gemini-2.5-pro:generateContent"
    );
    assert_eq!(
        vertex.endpoint_url_for(true),
        "https://aiplatform.googleapis.com/v1/projects/demo-proj/locations/global/publishers/google/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
    );
    assert_eq!(
        vertex.models_endpoint_url(),
        "https://aiplatform.googleapis.com/v1/projects/demo-proj/locations/global/publishers/google/models"
    );
    assert_eq!(
        dev.images_generations_url(),
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-3-pro-preview:generateContent"
    );
}

#[test]
fn encodes_system_tools_reordered_results_images_and_thought_signatures() {
    let cfg = gemini_cfg();
    let req = ChatRequest {
        messages: vec![
            Message::system("You are helpful."),
            Message::user_text("Read two files"),
            Message {
                role: Role::Assistant,
                content: crate::message_content![
                    ContentPart::Reasoning(ReasoningBlock::Text {
                        text: "check both".into(),
                        signature: Some("sig_thought".into()),
                    }),
                    ContentPart::ToolCall(ToolCall::new("fc_1", "read", r#"{"path":"a.rs"}"#)),
                    ContentPart::Reasoning(ReasoningBlock::ThoughtSignature {
                        signature: "sig_fc1".into(),
                    }),
                    ContentPart::ToolCall(ToolCall::new("fc_2", "read", r#"{"path":"b.rs"}"#)),
                ],
            },
            // 故意乱序：fc_2 在 fc_1 之前，编码器须按 assistant 调用顺序重排。
            Message::tool_result("fc_2", "B", false),
            Message::tool_result_with_images(
                "fc_1",
                "A",
                true,
                vec![ImageSource::Base64 {
                    media_type: "image/png".into(),
                    data: "AAAA".into(),
                }],
            ),
            Message::custom("runtime note"),
        ],
        tools: vec![
            ToolDef::new(
                "read",
                json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "$id": "read.json",
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"}
                    },
                    "required": ["path"]
                }),
            )
            .with_description("Read a file"),
        ],
        tool_choice: Some(ToolChoice::Tool("read".into())),
        max_output_tokens: Some(4096),
        temperature: Some(0.2),
        top_p: Some(0.9),
        top_k: Some(40),
        stop: vec!["END".into()],
        reasoning: Some(ReasoningConfig {
            enabled: true,
            effort: Some(Effort::High),
            summary: Some(ReasoningSummary::Auto),
        }),
        response_format: Some(ResponseFormat::JsonSchema {
            name: "out".into(),
            description: None,
            schema: json!({"$schema": "x", "type": "object", "properties": {"ok": {"type": "boolean"}}}),
            strict: Some(true),
        }),
        ..Default::default()
    };

    let encoded = encode(&cfg, &req, false).expect("编码成功");
    let body: Value = serde_json::from_slice(&encoded.body).expect("JSON");

    assert_eq!(
        body["systemInstruction"],
        json!({"parts": [{"text": "You are helpful."}]})
    );
    assert_eq!(body["contents"].as_array().unwrap().len(), 3);
    assert_eq!(body["contents"][1]["role"], "model");
    assert_eq!(
        body["contents"][1]["parts"][0],
        json!({"thought": true, "text": "check both", "thoughtSignature": "sig_thought"})
    );
    assert_eq!(
        body["contents"][1]["parts"][1],
        json!({
            "functionCall": {"id": "fc_1", "name": "read", "args": {"path": "a.rs"}},
            "thoughtSignature": "sig_fc1"
        })
    );
    assert_eq!(
        body["contents"][1]["parts"][2],
        json!({"functionCall": {"id": "fc_2", "name": "read", "args": {"path": "b.rs"}}})
    );
    // 工具结果与 custom 提醒合并到同一个 user turn；全部 functionResponse 连续按调用顺序排列，工具图片紧跟其后。
    let tool_parts = body["contents"][2]["parts"].as_array().unwrap();
    assert_eq!(body["contents"][2]["role"], "user");
    assert_eq!(
        tool_parts[0],
        json!({"functionResponse": {"id": "fc_1", "name": "read", "response": {"error": "A"}}})
    );
    assert_eq!(
        tool_parts[1],
        json!({"functionResponse": {"id": "fc_2", "name": "read", "response": {"output": "B"}}})
    );
    assert_eq!(
        tool_parts[2],
        json!({"inlineData": {"mimeType": "image/png", "data": "AAAA"}})
    );
    assert_eq!(tool_parts[3], json!({"text": "runtime note"}));

    // $schema / $id 已被清理，使用 parametersJsonSchema。
    let decl = &body["tools"][0]["functionDeclarations"][0];
    assert!(decl["parametersJsonSchema"].get("$schema").is_none());
    assert!(decl["parametersJsonSchema"].get("$id").is_none());
    assert_eq!(
        body["toolConfig"]["functionCallingConfig"],
        json!({"mode": "ANY", "allowedFunctionNames": ["read"]})
    );
    assert_eq!(
        body["generationConfig"]["thinkingConfig"],
        json!({"thinkingLevel": "high", "includeThoughts": true})
    );
    assert_eq!(
        body["generationConfig"]["responseMimeType"],
        "application/json"
    );
    assert!(
        body["generationConfig"]["responseJsonSchema"]
            .get("$schema")
            .is_none()
    );
}

#[test]
fn vertex_ai_omits_function_call_ids_and_injects_signature_bypass_only_when_reasoning() {
    let cfg = vertex_cfg();
    let messages = vec![
        Message::user_text("hi"),
        Message {
            role: Role::Assistant,
            content: crate::message_content![ContentPart::ToolCall(ToolCall::new(
                "call_from_openai",
                "bash",
                r#"{"cmd":"ls"}"#
            ))],
        },
        Message::tool_result("call_from_openai", "ok", false),
    ];

    let with_reasoning = ChatRequest {
        messages: messages.clone(),
        reasoning: Some(ReasoningConfig::enabled()),
        ..Default::default()
    };
    let body = inspect_request(&cfg, &with_reasoning, false).unwrap().body;
    let fc_part = &body["contents"][1]["parts"][0];
    assert!(fc_part["functionCall"].get("id").is_none());
    assert_eq!(
        fc_part["thoughtSignature"],
        "skip_thought_signature_validator"
    );
    assert!(
        body["contents"][2]["parts"][0]["functionResponse"]
            .get("id")
            .is_none()
    );

    // 非思考模型（reasoning = None）不得注入 thoughtSignature。
    let without_reasoning = ChatRequest {
        messages,
        reasoning: None,
        ..Default::default()
    };
    let body = inspect_request(&cfg, &without_reasoning, false)
        .unwrap()
        .body;
    assert!(
        body["contents"][1]["parts"][0]
            .get("thoughtSignature")
            .is_none()
    );
}

#[test]
fn thinking_budget_mode_and_off_behave_without_mixing_level() {
    let mut cfg = gemini_cfg();
    cfg.extra_body.insert(
        "generationConfig".into(),
        json!({"thinkingConfig": {"thinkingBudget": -1}}),
    );
    let enabled = ChatRequest {
        messages: vec![Message::user_text("q")],
        reasoning: Some(ReasoningConfig {
            enabled: true,
            effort: Some(Effort::High),
            summary: Some(ReasoningSummary::Omitted),
        }),
        ..Default::default()
    };
    let body = inspect_request(&cfg, &enabled, false).unwrap().body;
    assert_eq!(
        body["generationConfig"]["thinkingConfig"],
        json!({"thinkingBudget": -1, "includeThoughts": false})
    );
    assert_eq!(cfg.wire_effort(enabled.reasoning.as_ref()), None);

    let off = ChatRequest {
        messages: vec![Message::user_text("q")],
        reasoning: Some(ReasoningConfig {
            enabled: false,
            effort: Some(Effort::None),
            summary: None,
        }),
        ..Default::default()
    };
    let body_off = inspect_request(&cfg, &off, false).unwrap().body;
    assert_eq!(
        body_off["generationConfig"]["thinkingConfig"],
        json!({"thinkingBudget": 0})
    );

    // 非预算模式下关闭思考直接移除 thinkingConfig，避免不支持 thinkingBudget: 0 的 Gemini 3+ 报 400。
    let level_cfg = gemini_cfg();
    let body_level_off = inspect_request(&level_cfg, &off, false).unwrap().body;
    assert!(
        body_level_off
            .pointer("/generationConfig/thinkingConfig")
            .is_none()
    );
}

#[test]
fn decodes_response_usage_tool_calls_and_google_rpc_errors() {
    let cfg = gemini_cfg();
    let raw = json!({
        "responseId": "resp_1",
        "modelVersion": "gemini-3-pro-preview",
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [
                    {"thought": true, "text": "plan"},
                    {"functionCall": {"name": "read", "args": {"path": "x.rs"}}, "thoughtSignature": "sig_1"},
                    {"functionCall": {"name": "find", "args": {}}}
                ]
            },
            "finishReason": "STOP"
        }],
        "usageMetadata": {
            "promptTokenCount": 120,
            "cachedContentTokenCount": 80,
            "candidatesTokenCount": 30,
            "thoughtsTokenCount": 50,
            "totalTokenCount": 200
        }
    });
    let resp = decode_response(&cfg, &ChatRequest::default(), raw.to_string().as_bytes())
        .expect("解码成功");
    assert_eq!(resp.id.as_deref(), Some("resp_1"));
    assert_eq!(resp.model.as_deref(), Some("gemini-3-pro-preview"));
    assert_eq!(resp.finish_reason, FinishReason::ToolCalls);
    assert_eq!(
        resp.usage,
        Usage {
            input_tokens: 120,
            output_tokens: 80,
            total_tokens: Some(200),
            cached_input_tokens: Some(80),
            cache_creation_input_tokens: None,
            reasoning_tokens: Some(50),
        }
    );
    assert_eq!(
        resp.message.content.to_vec(),
        vec![
            ContentPart::Reasoning(ReasoningBlock::Text {
                text: "plan".into(),
                signature: None,
            }),
            ContentPart::ToolCall(ToolCall::new(
                "moc_gemini_call_0",
                "read",
                r#"{"path":"x.rs"}"#
            )),
            ContentPart::Reasoning(ReasoningBlock::ThoughtSignature {
                signature: "sig_1".into(),
            }),
            ContentPart::ToolCall(ToolCall::new("moc_gemini_call_1", "find", "{}")),
        ]
    );

    // 合成 ID 不得回传至 functionCall.id；原样回传 thoughtSignature。
    let next_req = ChatRequest {
        messages: vec![
            Message::user_text("go"),
            resp.message.clone(),
            Message::tool_result("moc_gemini_call_0", "ok1", false),
            Message::tool_result("moc_gemini_call_1", "ok2", false),
        ],
        options: RequestOptions {
            echo_reasoning: ReasoningEcho::Protocol,
            ..Default::default()
        },
        ..Default::default()
    };
    let next_body = inspect_request(&cfg, &next_req, false).unwrap().body;
    assert!(
        next_body["contents"][1]["parts"][1]["functionCall"]
            .get("id")
            .is_none()
    );
    assert_eq!(
        next_body["contents"][1]["parts"][1]["thoughtSignature"],
        "sig_1"
    );

    // Google RPC 数组包装错误与签名错误识别。
    let err_body = json!([{
        "error": {
            "code": 400,
            "message": "Function call is missing a thought_signature in functionCall parts.",
            "status": "INVALID_ARGUMENT"
        }
    }]);
    let api_err = decode_error(
        &cfg,
        400,
        &reqwest::header::HeaderMap::new(),
        err_body.to_string().as_bytes(),
    );
    assert_eq!(api_err.kind, ApiErrorKind::ThinkingSignatureInvalid);
    assert_eq!(api_err.code.as_deref(), Some("INVALID_ARGUMENT"));

    // HTTP 400 + INVALID_ARGUMENT + details[].reason = API_KEY_INVALID 须识别为 Auth。
    let key_err_body = json!({
        "error": {
            "code": 400,
            "message": "API key not valid. Please pass a valid API key.",
            "status": "INVALID_ARGUMENT",
            "details": [{"reason": "API_KEY_INVALID"}]
        }
    });
    let key_err = decode_error(
        &cfg,
        400,
        &reqwest::header::HeaderMap::new(),
        key_err_body.to_string().as_bytes(),
    );
    assert_eq!(key_err.kind, ApiErrorKind::Auth);
    assert_eq!(key_err.code.as_deref(), Some("INVALID_ARGUMENT"));

    // functionCall.args 为 null 时应归一为空对象，确保可重新编码。
    let null_args_raw = json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [{"functionCall": {"name": "ping", "args": null}}]
            },
            "finishReason": "STOP"
        }]
    });
    let null_resp = decode_response(
        &cfg,
        &ChatRequest::default(),
        null_args_raw.to_string().as_bytes(),
    )
    .expect("null args 解码成功");
    let roundtrip = ChatRequest {
        messages: vec![
            Message::user_text("ping"),
            null_resp.message,
            Message::tool_result("moc_gemini_call_0", "pong", false),
        ],
        ..Default::default()
    };
    let rt_body = inspect_request(&cfg, &roundtrip, false).unwrap().body;
    assert_eq!(
        rt_body["contents"][1]["parts"][0]["functionCall"]["args"],
        json!({})
    );
}

#[test]
fn merges_adjacent_assistants_and_encodes_standalone_thought_signature() {
    let cfg = gemini_cfg();
    let req = ChatRequest {
        messages: vec![
            Message::user_text("run"),
            Message::assistant_text("let me check"),
            Message {
                role: Role::Assistant,
                content: crate::message_content![
                    ContentPart::Reasoning(ReasoningBlock::ThoughtSignature {
                        signature: "sig_leading".into(),
                    }),
                    ContentPart::ToolCall(ToolCall::new("c1", "read", r#"{"path":"a"}"#)),
                ],
            },
            Message::tool_result("c1", "ok", false),
        ],
        options: RequestOptions {
            echo_reasoning: ReasoningEcho::Protocol,
            ..Default::default()
        },
        ..Default::default()
    };
    let body = inspect_request(&cfg, &req, false).unwrap().body;
    // 相邻两条 assistant 合并入同一 model turn；第二条的独立 ThoughtSignature 附着于前导文本或占空文本。
    assert_eq!(body["contents"][1]["role"], "model");
    assert_eq!(
        body["contents"][1]["parts"][0],
        json!({"text": "let me check"})
    );
    assert_eq!(
        body["contents"][1]["parts"][1],
        json!({"text": "", "thoughtSignature": "sig_leading"})
    );
    assert_eq!(
        body["contents"][2]["parts"][0]["functionResponse"]["name"],
        "read"
    );
}

#[tokio::test]
async fn stream_decodes_trailing_usage_and_rejects_premature_eof() {
    use bytes::Bytes;
    use futures_core::Stream;
    use std::collections::VecDeque;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    struct Chunks(VecDeque<reqwest::Result<Bytes>>);
    impl Stream for Chunks {
        type Item = reqwest::Result<Bytes>;
        fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            Poll::Ready(self.0.pop_front())
        }
    }

    let cfg = gemini_cfg();
    let req = ChatRequest::default();

    // 完整流：思考 → 正文分片 → 末帧签名 + finishReason → 尾帧纯 usageMetadata → EOF。
    let frames = vec![
        Ok(Bytes::from(
            "data: {\"responseId\":\"r1\",\"modelVersion\":\"gemini-3-pro\",\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"thought\":true,\"text\":\"think \"}]}}]}\n\n",
        )),
        Ok(Bytes::from(
            "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"thought\":true,\"text\":\"more\"},{\"text\":\"hel\"}]}}]}\n\n",
        )),
        Ok(Bytes::from(
            "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"lo\",\"thoughtSignature\":\"sig_final\"}]},\"finishReason\":\"STOP\"}]}\n\n",
        )),
        Ok(Bytes::from(
            "data: {\"usageMetadata\":{\"promptTokenCount\":10,\"candidatesTokenCount\":5,\"thoughtsTokenCount\":7,\"totalTokenCount\":22}}\n\n",
        )),
    ];
    let mut stream = ChatStream::new(Box::pin(Chunks(VecDeque::from(frames))), &cfg, &req);
    let mut events = Vec::new();
    while let Some(ev) = stream.next_event().await {
        events.push(ev.expect("正常事件"));
    }
    assert!(events.iter().any(|e| matches!(
        e,
        StreamEvent::Done {
            finish_reason: FinishReason::Stop
        }
    )));
    let resp = stream.finish().await.expect("完整终态");
    assert_eq!(resp.finish_reason, FinishReason::Stop);
    assert_eq!(resp.usage.input_tokens, 10);
    assert_eq!(resp.usage.output_tokens, 12);
    assert_eq!(resp.usage.reasoning_tokens, Some(7));
    assert_eq!(
        resp.message.content.to_vec(),
        vec![
            ContentPart::Reasoning(ReasoningBlock::Text {
                text: "think more".into(),
                signature: None,
            }),
            ContentPart::Text("hello".into()),
            ContentPart::Reasoning(ReasoningBlock::ThoughtSignature {
                signature: "sig_final".into(),
            }),
        ]
    );

    // 异常断连：无 finishReason 直接 EOF 必须报 Stream 错误。
    let broken = vec![Ok(Bytes::from(
        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"partial\"}]}}]}\n\n",
    ))];
    let stream = ChatStream::new(Box::pin(Chunks(VecDeque::from(broken))), &cfg, &req);
    let err = stream.finish().await.unwrap_err();
    assert!(matches!(err, LlmError::Stream(_)), "{err:?}");

    // promptFeedback 与 finishMessage 诊断信息须保留在 ChatResponse::finish_detail。
    let blocked_frames = vec![Ok(Bytes::from(
        "data: {\"promptFeedback\":{\"blockReason\":\"SAFETY\",\"blockReasonMessage\":\"Blocked image\",\"safetyRatings\":[{\"category\":\"HARM_CATEGORY_DANGEROUS_CONTENT\",\"blocked\":true}]}}\n\n",
    ))];
    let stream = ChatStream::new(Box::pin(Chunks(VecDeque::from(blocked_frames))), &cfg, &req);
    let resp = stream.finish().await.expect("拦截帧带终态信号");
    assert_eq!(resp.finish_reason, FinishReason::ContentFilter);
    let detail = resp.finish_detail.as_deref().unwrap_or("");
    assert!(
        detail.contains("blockReason=SAFETY: Blocked image"),
        "{detail}"
    );
    assert!(
        detail.contains("HARM_CATEGORY_DANGEROUS_CONTENT"),
        "{detail}"
    );

    let raw_finish_msg = json!({
        "candidates": [{
            "content": {"role": "model", "parts": []},
            "finishReason": "OTHER",
            "finishMessage": "Upstream gateway returned empty candidate"
        }]
    });
    let decoded = decode_response(
        &cfg,
        &ChatRequest::default(),
        raw_finish_msg.to_string().as_bytes(),
    )
    .expect("解码成功");
    assert_eq!(decoded.finish_reason, FinishReason::Other("OTHER".into()));
    assert_eq!(
        decoded.finish_detail.as_deref(),
        Some("Upstream gateway returned empty candidate")
    );
}
