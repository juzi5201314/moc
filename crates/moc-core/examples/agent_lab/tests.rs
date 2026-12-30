use super::*;
use crate::grade::Verdict;
use crate::observation::Trial;
use moc_core::sandbox::SandboxSupport;
use moc_core::service::{CallOutcome, CallPhase, ModelCall};
use moc_llm::{FinishReason, Usage};
use moc_protocol::methods::{ModelPricing, SessionPermission};
use serde_json::{Value, json};
use std::fs;

#[test]
fn rejects_bad_contracts_and_missing_authorization() {
    for (pointer, value) in [
        ("/policy/timeout_secs", json!(0)),
        ("/cases/0/id", json!("locate")),
        ("/cases/0/checker", json!("exec")),
        ("/cases/2/tools/0", json!("bash")),
        ("/cases/3/initial", json!({"../outside":"no"})),
    ] {
        let mut data: Value = serde_json::from_slice(FIXTURES).unwrap();
        *data.pointer_mut(pointer).unwrap() = value;
        assert!(Suite::parse(&serde_json::to_vec(&data).unwrap()).is_err());
    }
    assert!(Options::parse("run", std::iter::empty()).is_err());
    assert!(
        Options::parse(
            "offline",
            ["--model", "local/fixture:off"]
                .into_iter()
                .map(str::to_owned)
        )
        .is_err()
    );
    let mut support = SandboxSupport::full_only();
    assert!(environment::require_sandbox(&support).is_err());
    support.modes.push(SessionPermission::WorkspaceOnly);
    assert!(environment::require_sandbox(&support).is_err());
}

#[tokio::test]
async fn grades_deliverables_not_claims() -> Result<()> {
    let suite = Suite::parse(FIXTURES)?;
    for case in &suite.cases {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        case.setup(root)?;
        assert_ne!(grade::check(case, root, "Done.").await?, Verdict::Pass);
        let mut answer = "";
        match case.checker {
            scenario::Checker::Timeout => {
                fs::write(
                    root.join("config/client.json"),
                    r#"{"timeoutSeconds":3,"retries":2}"#,
                )?;
                fs::write(
                    root.join("src/client.js"),
                    "function timeoutMs(c,o){return 1000*(o.timeoutSeconds||c.timeoutSeconds)}",
                )?;
                assert_eq!(
                    grade::check(case, root, answer).await?,
                    Verdict::WrongTimeout
                );
                fs::write(
                    root.join("src/client.js"),
                    "function timeoutMs(c,o){return 1000*(o.timeoutSeconds??c.timeoutSeconds)}",
                )?;
            }
            scenario::Checker::Decision => {
                fs::write(
                    root.join("release.json"),
                    r#"{"region":"us-east","batch":12,"audit":true}"#,
                )?;
                assert_eq!(
                    grade::check(case, root, answer).await?,
                    Verdict::StaleDecision
                );
                fs::write(
                    root.join("release.json"),
                    r#"{"region":"eu-west","batch":12,"audit":true}"#,
                )?;
            }
            scenario::Checker::Symbol => {
                answer = r#"{"definition":{"symbol":"buildKey","path":"src/cache/key.js","line":3},"call":{"symbol":"cacheKey","path":"src/http/routes.js","line":4}}"#;
                assert_eq!(
                    grade::check(case, root, &answer.replace("cacheKey", "buildKey")).await?,
                    Verdict::WrongLocation
                );
            }
            scenario::Checker::Overlap => {
                fs::write(
                    root.join("src/window.js"),
                    "function overlapMs(a,b,c,d){return Math.min(b,d)-Math.max(a,c)}",
                )?;
                assert_eq!(
                    grade::check(case, root, answer).await?,
                    Verdict::NegativeDuration
                );
                fs::write(
                    root.join("src/window.js"),
                    "function overlapMs(a,b,c,d){return Math.max(0,Math.min(b,d)-Math.max(a,c))}",
                )?;
            }
        }
        assert_eq!(grade::check(case, root, answer).await?, Verdict::Pass);
        fs::create_dir(root.join("unexpected"))?;
        assert_eq!(grade::check(case, root, answer).await?, Verdict::OutOfScope);
        #[cfg(unix)]
        {
            fs::remove_dir(root.join("unexpected"))?;
            std::os::unix::fs::symlink(tmp.path(), root.join("link"))?;
            assert_eq!(grade::check(case, root, answer).await?, Verdict::OutOfScope);
        }
    }
    Ok(())
}

// 与 compaction_lab 的协议测试一样，显式注入测试能力。只连回环，不能作为主机隔离验收。
fn test_support() -> SandboxSupport {
    let mut support = SandboxSupport::full_only();
    support.modes.push(SessionPermission::WorkspaceOnly);
    support.offline_modes.push(SessionPermission::WorkspaceOnly);
    support
}

#[tokio::test]
async fn rpc_two_runs_compare_and_merge() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let suite = Suite::parse(FIXTURES)?;
    let server = offline::start().await;
    let env = Environment::prepare(
        offline::config(&server),
        offline::SELECTOR,
        true,
        test_support(),
        &suite.policy,
    )
    .await?;
    let cases = suite.select("all")?;
    let plan = Manifest::new(&suite, &cases, 1, &env)?;
    let mut parts = vec![];
    let full = tmp.path().join("full");
    for split in [true, false] {
        let mut trials = Vec::new();
        for case in &cases {
            let trial = driver::run(&env, case, &suite.policy, 1).await;
            assert_eq!(trial.status, Status::Passed, "{trial:?}");
            assert!(trial.observed && trial.tools.values().any(|c| c.completed > 0));
            assert_eq!(trial.checkpoints, case.history.len());
            assert!(trial.calls.iter().all(|c| c.usage.is_some()));
            assert!(
                trial
                    .calls
                    .iter()
                    .filter(|c| c.phase == CallPhase::Prompt)
                    .all(|c| c.max_output_tokens == Some(4096))
            );
            if case.feedback.is_some() {
                assert_eq!(trial.before_feedback, Some(Verdict::NegativeDuration));
                assert_eq!(trial.prompts, 2);
            }
            if split {
                let dir = report::create_root(&tmp.path().join(&case.id))?;
                let mut one = plan.clone();
                one.cases.retain(|id, _| id == &case.id);
                report::append(&mut report::begin(&dir, &one)?, &trial)?;
                parts.push(dir);
            }
            trials.push(trial);
        }
        if !split {
            let dir = report::create_root(&full)?;
            let mut log = report::begin(&dir, &plan)?;
            for trial in &trials {
                report::append(&mut log, trial)?;
            }
            report::finish(&dir, &plan, &trials)?;
        }
    }
    let merged = tmp.path().join("merged");
    report::summarize(&parts, Some(&merged), Some(1), Some("all"))?;
    assert!(report::summarize(&parts[1..], Some(&merged), Some(1), Some("all")).is_err());
    let baseline = Report::read(&merged)?;
    let mut candidate = Report::read(&full)?;
    baseline.compare(&candidate)?;
    for (a, b) in baseline.trials.iter().zip(&candidate.trials) {
        assert_eq!(
            (a.status, a.verdict, a.calls.len()),
            (b.status, b.verdict, b.calls.len())
        );
    }
    candidate.manifest.model.offline = false;
    assert!(baseline.compare(&candidate).is_err());
    let mut log = fs::OpenOptions::new()
        .append(true)
        .open(full.join("trials.jsonl"))?;
    report::append(&mut log, &candidate.trials[0])?;
    assert!(Report::read(&full).is_err());
    Ok(())
}

#[tokio::test]
async fn unique_enabled_model_and_scrubbed_reports() -> Result<()> {
    let server = offline::start().await;
    let suite = Suite::parse(FIXTURES)?;
    let mut config = offline::config(&server);
    let other = config["providers"]["local"].clone();
    config["providers"]
        .as_table_mut()
        .unwrap()
        .insert("other".into(), other);
    for name in ["fixture:low", "missing:low", "local/fixture:bad"] {
        assert!(
            Environment::prepare(config.clone(), name, false, test_support(), &suite.policy)
                .await
                .is_err()
        );
    }
    let providers = config["providers"].as_table_mut().unwrap();
    providers
        .get_mut("other")
        .unwrap()
        .as_table_mut()
        .unwrap()
        .insert("enabled".into(), false.into());
    config["providers"]["other"]["api_key"] = "!forbidden".into();
    let mut invalid = config.clone();
    invalid["providers"]["local"]["api_key"] = "!forbidden".into();
    assert!(
        Environment::prepare(invalid, "fixture:low", false, test_support(), &suite.policy)
            .await
            .is_err()
    );
    assert!(server.received_requests().await.unwrap().is_empty());
    let mut unsupported = config.clone();
    unsupported["providers"]["local"]["models"]["fixture"]
        .as_table_mut()
        .unwrap()
        .insert("reasoning".into(), false.into());
    assert!(
        Environment::prepare(
            unsupported,
            "fixture:low",
            false,
            test_support(),
            &suite.policy
        )
        .await
        .is_err()
    );
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("config.toml");
    fs::write(&path, toml::to_string(&config)?)?;
    let out = tmp.path().join("out");
    let options = Options::parse(
        "run",
        [
            "--config",
            path.to_str().unwrap(),
            "--model",
            "fixture:low",
            "--case",
            "locate",
            "--output",
            out.to_str().unwrap(),
        ]
        .into_iter()
        .map(str::to_owned),
    )?;
    run(options, false, test_support()).await?;
    let report = Report::read(&out)?;
    assert_eq!(report.manifest.model.selector, "local/fixture:low");
    assert_eq!(report.trials[0].status, Status::Passed);
    for name in ["manifest.json", "trials.jsonl", "summary.json"] {
        let data = fs::read_to_string(out.join(name))?;
        for hidden in [
            "fixture-secret",
            "!forbidden",
            "src/http/routes.js",
            &server.uri(),
        ] {
            assert!(!data.contains(hidden));
        }
    }
    Ok(())
}

#[tokio::test]
async fn auth_stops_before_next_attempt_and_timeout_cancels() -> Result<()> {
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};
    let server = MockServer::start().await;
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("config.toml");
    let output = temp.path().join("out");
    fs::write(&path, toml::to_string(&offline::config(&server))?)?;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(401)
                .set_body_json(json!({"error":{"message":"sensitive-upstream-text"}})),
        )
        .mount(&server)
        .await;
    let args = [
        "--config",
        path.to_str().unwrap(),
        "--model",
        offline::SELECTOR,
        "--output",
        output.to_str().unwrap(),
        "--case",
        "locate",
        "--attempts",
        "3",
    ];
    let options = Options::parse("run", args.into_iter().map(str::to_owned))?;
    assert!(run(options, false, test_support()).await.is_err());
    let report = Report::read(&output)?;
    assert_eq!(report.trials.len(), 1);
    let trial = &report.trials[0];
    assert_eq!(trial.status, Status::Upstream);
    assert_eq!(
        trial.failure.as_ref().and_then(|f| f.http_status),
        Some(401)
    );
    assert!(!fs::read_to_string(output.join("trials.jsonl"))?.contains("sensitive-upstream-text"));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    server.reset().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_delay(std::time::Duration::from_secs(5)))
        .mount(&server)
        .await;
    let mut suite = Suite::parse(FIXTURES)?;
    suite.policy.timeout_secs = 1;
    let env = Environment::prepare(
        offline::config(&server),
        offline::SELECTOR,
        true,
        test_support(),
        &suite.policy,
    )
    .await?;
    let trial = driver::run(&env, suite.select("locate")?[0], &suite.policy, 1).await;
    assert_eq!(trial.status, Status::Timeout);
    assert_eq!(trial.calls.len(), 1);
    assert_eq!(trial.calls[0].outcome, CallOutcome::Cancelled);
    Ok(())
}

#[test]
fn charges_failures_and_preserves_unknowns() -> Result<()> {
    let suite = Suite::parse(FIXTURES)?;
    let mut plan = Manifest {
        format: 1,
        checker_version: 1,
        suite_version: 1,
        suite: "fixture".into(),
        binary: "test".into(),
        model: environment::Model {
            offline: true,
            selector: "fixture".into(),
            protocol: "fixture".into(),
            thinking_level: "off".into(),
            context_window: 10000,
            max_output_tokens: 4096,
            parameters: Value::Null,
        },
        policy: suite.policy,
        cases: BTreeMap::new(),
        attempts: 2,
        manual_usd_per_million: Some(ModelPricing {
            input: 1e6,
            output: 1e6,
            cache_read: Some(1e6),
            cache_write: Some(1e6),
        }),
    };
    let mut trials = vec![];
    for id in ["a", "b"] {
        plan.cases.insert(
            id.into(),
            report::Conditions {
                mode: "normal".into(),
                tools: vec![],
                initial: "fixture".into(),
            },
        );
        for n in 1..=2 {
            let mut trial = Trial::new(id, n);
            trial.status = if id == "a" && n == 2 {
                Status::Failed
            } else {
                Status::Passed
            };
            trial.observed = true;
            trial.calls.push(ModelCall {
                phase: CallPhase::Prompt,
                outcome: CallOutcome::Finished(FinishReason::Stop),
                max_output_tokens: Some(4096),
                active_ms: 10,
                ttft_ms: None,
                usage: Some(Usage {
                    input_tokens: 24,
                    output_tokens: 6,
                    cached_input_tokens: Some(4),
                    ..Default::default()
                }),
            });
            trials.push(trial);
        }
    }
    let summary = metrics::calculate(&plan, &trials);
    assert_eq!(summary.first_pass_rate, Some(1.));
    assert_eq!(summary.stable_rate, Some(0.5));
    assert_eq!(summary.totals.estimated_usd, Some(120.));
    assert_eq!(summary.per_success.estimated_usd, Some(40.));
    assert_eq!(summary.totals.uncached, Some(80.));
    assert!(
        metrics::calculate(&plan, &trials[..3])
            .stable_rate
            .is_none()
    );
    trials[2].calls[0]
        .usage
        .as_mut()
        .unwrap()
        .cached_input_tokens = Some(25);
    assert!(metrics::calculate(&plan, &trials).totals.uncached.is_none());
    trials[2].calls[0].usage = None;
    assert!(
        metrics::calculate(&plan, &trials)
            .per_success
            .input
            .is_none()
    );
    for trial in &mut trials {
        trial.status = Status::Failed;
    }
    assert!(
        metrics::calculate(&plan, &trials)
            .per_success
            .model_calls
            .is_none()
    );
    assert!(Status::Upstream.stop(None));
    assert!(Status::Transient.stop(Some(Status::Transient)));
    assert!(!Status::Transient.stop(Some(Status::Passed)));
    Ok(())
}

#[test]
fn private_output_does_not_alias_repo() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let report = report::create_root(&tmp.path().join("private"))?;
    assert!(report::create_root(&report).is_err());
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    assert!(report::create_root(&repo.join("invalid-lab-report")).is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        assert_eq!(report.metadata()?.permissions().mode() & 0o777, 0o700);
        symlink(repo, tmp.path().join("back"))?;
        assert!(report::create_root(&tmp.path().join("back/invalid-lab-report")).is_err());
    }
    Ok(())
}
