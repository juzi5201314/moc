//! 主动决策遵循交互重试策略；压缩辅助仅尝试一次，不影响供应商健康状态。

use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};

use moc_i18n::t;
use moc_llm::{DecisionQuestion, DecisionRequest, DecisionResponse};
use moc_protocol::{DecisionSample, DecisionTestResult};
use tokio_util::sync::CancellationToken;

use super::{Core, CoreInner};
use crate::CoreError;

impl Core {
    /// 使用当前项目已配置的决策模型。selector 是不含思考等级的完整供应商/模型 ID。
    pub async fn decide(
        &self,
        cwd: &Path,
        selector: &str,
        request: &DecisionRequest,
        cancel: &CancellationToken,
    ) -> Result<DecisionResponse, CoreError> {
        self.inner
            .request_decision(cwd, selector, request, cancel)
            .await
    }
}

impl CoreInner {
    pub(crate) async fn score_evidence(
        &self,
        session: &str,
        model: &crate::ResolvedDecisionModel,
        request: &DecisionRequest,
        cancel: &CancellationToken,
    ) -> Result<Option<DecisionResponse>, CoreError> {
        let gate = self.provider_gate(&model.config.provider_id);
        let Some(permit) = gate.try_decision(model) else {
            return Ok(None);
        };
        let started = Instant::now();
        let attempt = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(CoreError::Cancelled),
            _ = self.shutdown.cancelled() => return Err(CoreError::Cancelled),
            attempt = tokio::time::timeout(Duration::from_millis(1500), self.client.decision_attempt(&model.config, request)) => attempt,
        };
        drop(permit);
        let Ok(Ok(attempt)) = attempt else {
            return Ok(None);
        };
        if let Some(usage) = &attempt.usage {
            let outcome = if attempt.answers.is_ok() {
                super::CallOutcome::Finished(moc_llm::FinishReason::Stop)
            } else {
                super::CallOutcome::Failed
            };
            super::record_model_usage(
                self,
                session,
                &moc_shared::model::decision_usage_key(&model.id),
                moc_llm::Usage {
                    input_tokens: usage.input_tokens,
                    output_tokens: usage.output_tokens.unwrap_or_default(),
                    ..Default::default()
                },
                started.elapsed().as_millis() as u64,
                None,
                outcome,
            )
            .await?;
        }
        Ok(attempt.answers.ok().map(|answers| DecisionResponse {
            answers,
            usage: attempt.usage,
        }))
    }

    async fn request_decision(
        &self,
        cwd: &Path,
        selector: &str,
        request: &DecisionRequest,
        cancel: &CancellationToken,
    ) -> Result<DecisionResponse, CoreError> {
        let run = async {
            let config = self.config_for_key(cwd, true).await?;
            let model = config.resolve_decision_model(selector)?;
            let gate = self.provider_gate(&model.config.provider_id);
            let retry = &model.config.retry;
            let mut attempt = 0;
            loop {
                let mut permit = gate
                    .acquire_decision(&model, cancel)
                    .await
                    .ok_or(CoreError::Cancelled)?;
                attempt += 1;
                match self.client.decide(&model.config, request).await {
                    Ok(response) => {
                        permit.report_success();
                        return Ok(response);
                    }
                    Err(error) => {
                        if let Some(api) = error.api_error() {
                            permit.report_api_error(api, retry);
                            if api.is_rate_limit()
                                && let Some(delay) = retry.delay(attempt, api.retry_after)
                            {
                                drop(permit);
                                tokio::time::sleep(delay).await;
                                continue;
                            }
                        }
                        return Err(error.into());
                    }
                }
            }
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(CoreError::Cancelled),
            _ = self.shutdown.cancelled() => Err(CoreError::Cancelled),
            result = run => result,
        }
    }
}

pub(super) async fn test(
    inner: &CoreInner,
    cwd: &Path,
    provider_id: &str,
    model_id: &str,
    sample: DecisionSample,
    cancel: &CancellationToken,
) -> Result<DecisionTestResult, CoreError> {
    let selector = format!("{provider_id}/{model_id}");
    if provider_id.is_empty() || provider_id.contains('/') || model_id.is_empty() {
        return Err(CoreError::Config(
            t!("core.decision.not_enabled", id = selector).into_owned(),
        ));
    }
    let image = sample == DecisionSample::Image;
    let request = DecisionRequest {
        input: if image {
            serde_json::json!("Inspect the supplied color sample.")
        } else {
            serde_json::json!("The sample is entirely red.")
        },
        images: if image {
            vec![moc_llm::decision::sample_image()?]
        } else {
            vec![]
        },
        questions: BTreeMap::from([
            (
                "red".into(),
                DecisionQuestion::Predicate {
                    instructions: "Is the sample red?".into(),
                },
            ),
            (
                "color".into(),
                DecisionQuestion::Choice {
                    instructions: "Which color covers most of the sample?".into(),
                    choices: BTreeMap::from([
                        ("red".into(), "Red".into()),
                        ("blue".into(), "Blue".into()),
                    ]),
                },
            ),
            (
                "coverage".into(),
                DecisionQuestion::Score {
                    instructions: "How much of the sample is red?".into(),
                    levels: vec!["None".into(), "Some".into(), "All".into()],
                },
            ),
        ]),
    };
    let start = Instant::now();
    let response = tokio::time::timeout(
        Duration::from_secs(60),
        inner.request_decision(cwd, &selector, &request, cancel),
    )
    .await
    .map_err(|_| CoreError::Config(t!("core.decision.timeout").into_owned()))??;
    Ok(DecisionTestResult {
        latency_ms: start.elapsed().as_millis() as u64,
        response,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CoreConfig;
    use moc_protocol::{
        ClientBuilder, ClientInfo, ConfigAction, ConfigManage, ConfigReply, Server, transport,
    };
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };

    fn fixture(upstream: &MockServer) -> (tempfile::TempDir, CoreConfig, std::sync::Arc<Core>) {
        let root = tempfile::tempdir().unwrap();
        let boot = CoreConfig {
            home: root.path().join("home"),
            cwd: root.path().join("work"),
            user_home: Some(root.path().join("userhome")),
            session_dir: Some(root.path().join("sessions")),
            ..Default::default()
        };
        std::fs::create_dir_all(&boot.home).unwrap();
        std::fs::create_dir_all(&boot.cwd).unwrap();
        std::fs::write(
            boot.home.join("config.toml"),
            format!(
                r#"
            [providers.j]
            api = "decisions"
            base_url = "{}"
            max_concurrency = 1
            [defaults.models."demo/*"]
            input = ["text", "image"]
            [providers.j.models."demo/decision.1:free"]
            max_concurrency = 1
            retry = {{max_attempts=2, initial_backoff_secs=0.01, max_backoff_secs=0.05}}
        "#,
                upstream.uri()
            ),
        )
        .unwrap();
        let core = Core::new_with_sandbox_support(
            boot.clone(),
            crate::sandbox::SandboxSupport::full_only(),
        )
        .unwrap();
        (root, boot, core)
    }

    #[tokio::test]
    async fn optional_decision_skips_busy_gate_and_drops_disconnected_requests() {
        let server = MockServer::builder().start().await;
        let (_root, _, core) = fixture(&server);
        let mut model = core
            .inner
            .config()
            .resolve_decision_model("j/demo/decision.1:free")
            .unwrap();
        let gate = core.inner.provider_gate("j");
        let cancel = CancellationToken::new();
        let request = DecisionRequest {
            input: serde_json::json!("Sample"),
            images: vec![],
            questions: BTreeMap::from([(
                "q".into(),
                DecisionQuestion::Predicate {
                    instructions: "Is this a sample?".into(),
                },
            )]),
        };
        let holder = gate.acquire_decision(&model, &cancel).await.unwrap();
        assert!(
            core.inner
                .score_evidence("unused", &model, &request, &cancel)
                .await
                .unwrap()
                .is_none()
        );
        assert!(server.received_requests().await.unwrap().is_empty());
        drop(holder);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        model.config.base_url = format!("http://{}", listener.local_addr().unwrap());
        let disconnect = async {
            drop(listener.accept().await.unwrap());
        };
        let (answer, ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(
                core.inner
                    .score_evidence("unused", &model, &request, &cancel),
                disconnect
            )
        })
        .await
        .unwrap();
        assert!(answer.unwrap().is_none());
        assert!(gate.try_decision(&model).is_some());
        core.shutdown().await;
    }

    #[tokio::test]
    async fn decision_cancellation_frees_the_gate_and_only_rate_limits_retry() {
        use std::sync::Arc;
        let server = MockServer::start().await;
        let (_root, boot, core) = fixture(&server);
        let id = "j/demo/decision.1:free";
        let request = DecisionRequest {
            input: serde_json::json!("A red box"),
            images: vec![],
            questions: BTreeMap::from([(
                "red".into(),
                DecisionQuestion::Predicate {
                    instructions: "Is it red?".into(),
                },
            )]),
        };
        let started = Arc::new(tokio::sync::Notify::new());
        let notify = started.clone();
        Mock::given(method("POST"))
            .respond_with(move |_: &wiremock::Request| {
                notify.notify_one();
                ResponseTemplate::new(200).set_delay(Duration::from_secs(30))
            })
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        let cancel = CancellationToken::new();
        let run = async {
            let (result, ()) = tokio::join!(core.decide(&boot.cwd, id, &request, &cancel), async {
                started.notified().await;
                cancel.cancel();
            });
            assert!(matches!(result, Err(CoreError::Cancelled)));
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(429))
                .up_to_n_times(1)
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(
                        serde_json::json!({"answers":{"red":{"type":"noul","noul":1}}}),
                    ),
                )
                .up_to_n_times(1)
                .expect(1)
                .mount(&server)
                .await;
            let cancel = CancellationToken::new();
            core.decide(&boot.cwd, id, &request, &cancel).await.unwrap();
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(401))
                .expect(1)
                .mount(&server)
                .await;
            assert!(core.decide(&boot.cwd, id, &request, &cancel).await.is_err());
        };
        tokio::time::timeout(Duration::from_secs(5), run)
            .await
            .unwrap();
        core.shutdown().await;
    }
    #[tokio::test]
    async fn decision_probe_uses_saved_configuration_without_a_chat_model() {
        let upstream = MockServer::start().await;
        Mock::given(method("POST")).and(path("/v1/systemone"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "answers": {
                    "red": {"type":"noul","noul":0.97},
                    "color": {"type":"choice","choice":"red","probabilities":{"red":0.9,"blue":0.1}},
                    "coverage": {"type":"score","score":1.8,"probabilities":{"0":0.0,"1":0.2,"2":0.8}}
                }
            }))).expect(1).mount(&upstream).await;
        let (_root, boot, core) = fixture(&upstream);
        let config = core.inner.config();
        assert!(config.available_models().is_empty());
        let id = &config.available_decision_models()[0].id;
        assert_eq!(id, "j/demo/decision.1:free");
        assert!(
            config
                .resolve_decision_model(&format!("{id}:high"))
                .is_err()
        );
        assert!(config.set_model_pinned(id, true).is_err());
        let server = Server::new((*core).clone());
        let (a, b) = transport::duplex(65536);
        let connection = server.spawn(a);
        let (client, _) = ClientBuilder::new(ClientInfo {
            name: "决策试调".into(),
            version: "1".into(),
            frontend: "test".into(),
        })
        .connect(b)
        .await
        .unwrap();
        let result = client
            .call::<ConfigManage>(ConfigAction::TestDecision {
                cwd: boot.cwd.to_string_lossy().into_owned(),
                provider_id: "j".into(),
                model_id: "demo/decision.1:free".into(),
                sample: DecisionSample::Image,
            })
            .await
            .unwrap();
        assert!(
            matches!(result, ConfigReply::DecisionTest(out) if out.response.answers.len() == 3)
        );
        let sent = upstream.received_requests().await.unwrap();
        assert!(sent[0].body_json::<serde_json::Value>().unwrap()["assets"].is_object());
        client.close().await;
        connection.close();
        connection.wait().await;
        core.shutdown().await;
    }
}
