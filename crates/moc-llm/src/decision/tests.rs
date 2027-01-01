use super::*;
use crate::ImageSource;
use serde_json::json;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

fn sample() -> DecisionRequest {
    DecisionRequest {
        input: json!({"ticket": "Card charged twice"}),
        images: vec![],
        questions: BTreeMap::from([
            (
                "test".into(),
                DecisionQuestion::Predicate {
                    instructions: "Is this a billing issue?".into(),
                },
            ),
            (
                "team".into(),
                DecisionQuestion::Choice {
                    instructions: "Which team?".into(),
                    choices: BTreeMap::from([
                        ("billing".into(), "Payments".into()),
                        ("other".into(), "Other".into()),
                    ]),
                },
            ),
            (
                "risk".into(),
                DecisionQuestion::Score {
                    instructions: "How severe?".into(),
                    levels: vec!["Minor".into(), "Major".into()],
                },
            ),
        ]),
    }
}

#[test]
fn decision_rejects_invalid_input_and_untrusted_answers() {
    let mut req = sample();
    let mut cfg = DecisionConfig {
        model: "test".into(),
        ..Default::default()
    };
    req.images
        .push(ImageSource::Url("https://example.org/image.png".into()));
    assert!(encode::body(&cfg, &req).is_err());
    cfg.supports_images = true;
    assert!(encode::body(&cfg, &req).is_err());
    req.images.clear();
    cfg.max_request_bytes = Some(10);
    assert!(matches!(
        encode::body(&cfg, &req),
        Err(LlmError::RequestTooLarge(_))
    ));
    cfg.max_request_bytes = None;
    req.questions.retain(|name, _| name == "test");
    for raw in [
        r#"{"answers":{}}"#,
        r#"{"answers":{"test":{"type":"noul","noul":1.1}}}"#,
        r#"{"answers":{"test":{"type":"noul","noul":0},"test":{"type":"noul","noul":1}}}"#,
    ] {
        assert!(decode::response(cfg.dialect, &req.questions, raw.as_bytes()).is_err());
    }
    let refused = decode::response(
        cfg.dialect,
        &req.questions,
        br#"{"answers":{"test":{"type":"refusal"}}}"#,
    )
    .unwrap();
    assert_eq!(refused.answers["test"], DecisionAnswer::Refusal);
    req.questions.clear();
    assert!(encode::body(&cfg, &req).is_err());
}

#[tokio::test]
async fn invalid_answers_preserve_only_valid_usage_without_relaxing_decide() {
    let server = MockServer::builder().start().await;
    for (i, usage) in [
        r#"{"input_tokens":23}"#,
        r#"{"input_tokens":23,"output_tokens":-1}"#,
        "null",
    ]
    .iter()
    .enumerate()
    {
        let raw = format!(r#"{{"answers":{{}},"usage":{usage}}}"#);
        Mock::given(method("POST"))
            .and(path(format!("/test{i}/v1/systemone")))
            .respond_with(ResponseTemplate::new(200).set_body_string(raw))
            .mount(&server)
            .await;
        let cfg = DecisionConfig {
            model: "test".into(),
            base_url: format!("{}/test{i}/v1", server.uri()),
            ..Default::default()
        };
        let client = Client::new();
        let attempt = client.decision_attempt(&cfg, &sample()).await.unwrap();
        assert!(attempt.answers.is_err());
        assert_eq!(
            attempt.usage.map(|u| u.input_tokens),
            (i == 0).then_some(23)
        );
        assert!(matches!(
            client.decide(&cfg, &sample()).await,
            Err(LlmError::Decode { .. })
        ));
    }
}

#[test]
fn sensenova_respects_the_configured_root() {
    for root in [
        "https://token.sensenova.cn/sensenova-decision/v1",
        "https://token.sensenova.cn/v1",
        "https://example.org/proxy/v1",
    ] {
        let cfg = DecisionConfig {
            dialect: DecisionDialect::Sensenova,
            base_url: format!("{root}/"),
            ..Default::default()
        };
        assert_eq!(DecisionConfig::root_url(cfg.dialect, &cfg.base_url), root);
        assert_eq!(cfg.endpoint_url(), format!("{root}/systemone"));
    }
}

#[test]
fn sensenova_checks_image_count_and_dimensions() {
    use base64::{Engine, prelude::BASE64_STANDARD};
    let cfg = DecisionConfig {
        dialect: DecisionDialect::Sensenova,
        model: "sensenova-decision".into(),
        supports_images: true,
        ..Default::default()
    };
    let png = |width| {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(width, 8)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        ImageSource::Base64 {
            media_type: "image/png".into(),
            data: BASE64_STANDARD.encode(bytes.into_inner()),
        }
    };
    let mut req = sample();
    req.images = vec![png(1600); 4];
    assert!(encode::body(&cfg, &req).is_ok());
    req.images.push(png(1600));
    assert!(encode::body(&cfg, &req).is_err());
    req.images = vec![png(1601)];
    assert!(encode::body(&cfg, &req).is_err());
}

#[tokio::test]
async fn decision_dialects_send_one_batch_and_preserve_probabilities() {
    use DecisionDialect::*;
    let server = MockServer::start().await;
    let client = Client::new();
    let ImageSource::Base64 { data, .. } = sample_image().unwrap() else {
        unreachable!()
    };
    for (dialect, root, endpoint) in [
        (SystemOne, "", "/v1/systemone"),
        (
            Sensenova,
            "/sensenova-decision/v1/",
            "/sensenova-decision/v1/systemone",
        ),
        (Vllm, "/v1/", "/v1/systemone"),
        (Openrouter, "/api/v1", "/api/v1/decisions"),
        (Google, "", "/v1beta/decisions"),
        (Openai, "/gateway#", "/gateway/decisions"),
    ] {
        server.reset().await;
        let answers = if dialect == Openai {
            json!([
                {"type":"choice","name":"team","choice":"billing","probabilities":[{"value":"billing","probability":0.9},{"value":"other","probability":0.1}],"confidence":0.8},
                {"type":"score","name":"risk","score":0.7,"probabilities":[{"value":1,"probability":0.7},{"value":0,"probability":0.3}]},
                {"type":"predicate","name":"test","probability":0.75}
            ])
        } else {
            json!({"test":{"type":"noul","noul":0.75},"team":{"type":"choice","choice":"billing","probabilities":{"billing":0.9,"other":0.1},"confidence":0.8},"risk":{"type":"score","score":0.7,"probabilities":{"0":0.3,"1":0.7}}})
        };
        let usage = if dialect == Google {
            json!({"total_input_tokens":23,"total_output_tokens":0})
        } else {
            json!({"input_tokens":23,"output_tokens":0})
        };
        Mock::given(method("POST"))
            .and(path(endpoint))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"answers":answers,"usage":usage})),
            )
            .expect(2)
            .mount(&server)
            .await;
        let cfg = DecisionConfig {
            dialect,
            model: "test/id:free".into(),
            base_url: format!("{}{root}", server.uri()),
            supports_images: true,
            auth: Auth::Bearer("sample-token".into()),
            extra_body:
                json!({"model":"wrong","messages":[],"stream":true,"questions":null,"custom":1})
                    .as_object()
                    .unwrap()
                    .clone(),
            ..Default::default()
        };
        let mut req = sample();
        if matches!(dialect, SystemOne | Sensenova) {
            req.input = json!("moc_image_00000000");
        }
        client.decide(&cfg, &req).await.unwrap();
        req.images.push(ImageSource::Base64 {
            media_type: "image/png".into(),
            data: data.clone(),
        });
        let reply = client.decide(&cfg, &req).await.unwrap();
        assert_eq!(reply.usage.unwrap().input_tokens, 23);
        assert!(
            matches!(&reply.answers["risk"], DecisionAnswer::Score { probabilities, .. } if probabilities == &[0.3,0.7])
        );
        assert!(matches!(
            reply.answers["team"],
            DecisionAnswer::Choice {
                confidence: Some(0.8),
                ..
            }
        ));
        assert!(matches!(
            reply.answers["test"],
            DecisionAnswer::Predicate {
                probability: 0.75,
                ..
            }
        ));
        let sent = server.received_requests().await.unwrap();
        let headers = &sent[1].headers;
        assert_eq!(headers.contains_key("x-goog-api-key"), dialect == Google);
        assert_eq!(headers.contains_key("authorization"), dialect != Google);
        let body = sent[1].body_json::<Value>().unwrap();
        assert_eq!(body["model"], "test/id:free");
        assert!(body.get("messages").is_none() && body.get("stream").is_none());
        assert_eq!(body["custom"], 1);
        if dialect == Openai {
            assert_eq!(body["questions"][0]["levels"][0]["label"], "Minor");
            assert_eq!(body["questions"][1]["choices"][0]["value"], "billing");
            assert_eq!(body["questions"][2]["type"], "predicate");
        } else {
            assert_eq!(body["questions"]["test"]["type"], "noul");
            assert_eq!(body["questions"]["team"]["criteria"]["billing"], "Payments");
        }
        let url = format!("data:image/png;base64,{data}");
        match dialect {
            SystemOne | Sensenova => {
                let text = sent[0].body_json::<Value>().unwrap();
                assert_eq!(text["state"], req.input);
                assert!(text.get("assets").is_none());
                for (kind, header) in [
                    (SystemOne, "typesafe-danger-zone-images"),
                    (Sensenova, "sensenova-danger-zone-images"),
                ] {
                    assert!(!sent[0].headers.contains_key(header));
                    assert_eq!(headers.contains_key(header), dialect == kind);
                    if dialect == kind {
                        assert_eq!(headers[header], "true");
                    }
                }
                let (id, asset) = body["assets"].as_object().unwrap().iter().next().unwrap();
                assert_ne!(id, "moc_image_00000000");
                let reference = if dialect == Sensenova {
                    format!("<asset:{id}>")
                } else {
                    id.clone()
                };
                assert_eq!(body["state"], json!([req.input, reference]));
                assert_eq!(
                    asset,
                    &json!({"type":"image", "format":"png", "data_base64":data})
                );
            }
            Openai => {
                assert_eq!(body["input"][0]["content"][0]["type"], "input_json");
                assert_eq!(body["input"][0]["content"][1]["image_url"], url);
            }
            Google => assert_eq!(body["input"][1]["data"], data),
            Openrouter => assert_eq!(body["state"][1]["image_url"]["url"], url),
            Vllm => assert_eq!(body["images"][0], url),
        }
    }
}

#[tokio::test]
async fn decision_errors_do_not_echo_the_request_or_authentication() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(401)
                .insert_header("x-request-id", "private-request-id")
                .set_body_json(json!({"error":{"message":"private-echo: private-token"}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let cfg = DecisionConfig {
        base_url: server.uri(),
        model: "id".into(),
        auth: Auth::Bearer("private-token".into()),
        supports_images: true,
        ..Default::default()
    };
    let mut request = sample();
    request.images.push(sample_image().unwrap());
    let error = Client::new().decide(&cfg, &request).await.unwrap_err();
    assert_eq!(error.api_error().unwrap().status, Some(401));
    let detail = format!("{error} {error:?}");
    for hidden in ["private-", "Card charged twice", "iVBORw0KGgo"] {
        assert!(!detail.contains(hidden));
    }
}
