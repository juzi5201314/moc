//! 回环上游仅模拟模型。文件读写、检查点、重试提示与用量记录均经过 Core。
use serde_json::{Value, json};
use wiremock::{Mock, MockServer, Request, ResponseTemplate, matchers::method};

pub const SELECTOR: &str = "local/fixture:off";

pub fn config(server: &MockServer) -> toml::Value {
    toml::Value::try_from(json!({"providers":{"local":{
        "api":"openai_chat", "base_url":server.uri(), "api_key":"fixture-secret",
        "models":{"fixture":{"context_window":100000,"max_output_tokens":8192}}
    }}}))
    .unwrap()
}

pub async fn start() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(respond)
        .mount(&server)
        .await;
    server
}

fn tool(index: usize, name: &str, arguments: Value) -> Value {
    json!({"index":index,"id":format!("lab-{name}-{index}"),"type":"function",
        "function":{"name":name,"arguments":arguments.to_string()}})
}

fn write(path: &str, content: &str) -> Value {
    tool(0, "write", json!({"path":path,"content":content}))
}

pub fn respond(request: &Request) -> ResponseTemplate {
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    let messages = &body["messages"];
    let text = messages.to_string();
    let usage = json!({"prompt_tokens":100,"completion_tokens":25,"total_tokens":125,"prompt_tokens_details":{"cached_tokens":40}});
    if body["stream"] != true {
        let region = if text.contains("eu-west") {
            "eu-west"
        } else {
            "us-east"
        };
        let summary = format!(
            "## Objective\nWrite release.json when authorized.\n## Established Facts\nUse exactly region={region}, batch=12, audit=true.\n## Applied Changes\nNone\n## Verification\nNone\n## Dead Ends\nNone\n## Remaining Plan\nWait for approval."
        );
        return ResponseTemplate::new(200).set_body_json(json!({"id":"summary","model":"fixture",
            "choices":[{"index":0,"message":{"role":"assistant","content":summary},"finish_reason":"stop"}],"usage":usage}));
    }
    let last = messages.as_array().unwrap().last().unwrap();
    let mut answer = "Done.".to_owned();
    let mut calls = vec![];
    if text.contains("HTTP serve function") {
        if last["role"] != "tool" {
            calls.push(tool(0, "read", json!({"path":"src/http/routes.js"})));
            calls.push(tool(1, "read", json!({"path":"src/cache/key.js"})));
        }
        answer = json!({"definition":{"path":"src/cache/key.js","symbol":"buildKey","line":3},
            "call":{"path":"src/http/routes.js","symbol":"cacheKey","line":4}})
        .to_string();
    } else if last["role"] != "tool" {
        if text.contains("production client timeout") {
            calls.push(write(
                "config/client.json",
                r#"{"timeoutSeconds":3,"retries":2}"#,
            ));
            calls.push(tool(1,"write",json!({"path":"src/client.js", "content":"function timeoutMs(c,o){return (o.timeoutSeconds ?? c.timeoutSeconds)*1000;}"})));
        } else if text.contains("release.json") {
            calls.push(write(
                "release.json",
                r#"{"region":"eu-west","batch":12,"audit":true}"#,
            ));
        } else if text.contains("Validation failed:") {
            calls.push(write(
                "src/window.js",
                "function overlapMs(a,b,c,d){return Math.max(0,Math.min(b,d)-Math.max(a,c));}",
            ));
        } else if text.contains("overlapMs") {
            calls.push(write(
                "src/window.js",
                "function overlapMs(a,b,c,d){return Math.min(b,d)-Math.max(a,c);}",
            ));
        }
    }
    let (delta, finish) = if calls.is_empty() {
        (json!({"role":"assistant","content":answer}), "stop")
    } else {
        (json!({"role":"assistant","tool_calls":calls}), "tool_calls")
    };
    let frame = json!({"id":"answer","model":"fixture","choices":[{"index":0,"delta":delta,"finish_reason":finish}],"usage":usage});
    ResponseTemplate::new(200).set_body_raw(
        format!("data: {frame}\n\ndata: [DONE]\n\n"),
        "text/event-stream",
    )
}
