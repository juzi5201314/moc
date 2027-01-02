use super::*;
use moc_protocol::ConfigScope;
use serde_json::json;

#[test]
fn all_chat_protocol_switches_clean_both_layers_and_the_encoded_request() {
    let protocols = [
        (
            "openai_chat",
            json!({"temperature":0.4,"reasoning_effort":"medium","logit_bias":{"1":2}}),
            "/temperature",
            "/reasoning_effort",
            "logit_bias",
            "OpenAI-Project",
        ),
        (
            "openai_responses",
            json!({"temperature":0.4,"reasoning":{"effort":"medium"},"truncation":"auto"}),
            "/temperature",
            "/reasoning/effort",
            "truncation",
            "OpenAI-Project",
        ),
        (
            "anthropic_messages",
            json!({"temperature":0.4,"output_config":{"effort":"medium"},"speed":"fast"}),
            "/temperature",
            "/output_config/effort",
            "speed",
            "Anthropic-Beta",
        ),
        (
            "gemini_generate_content",
            json!({"generationConfig":{"temperature":0.4,"thinkingConfig":{"thinkingLevel":"medium"}},"cachedContent":"cache"}),
            "/generationConfig/temperature",
            "/generationConfig/thinkingConfig/thinkingLevel",
            "cachedContent",
            "X-Goog-User-Project",
        ),
    ];
    let request = moc_llm::ChatRequest {
        messages: vec![moc_llm::Message::user_text("问题")],
        max_output_tokens: Some(128),
        ..Default::default()
    };
    for (source, defaults, _, effort, obsolete, header) in &protocols {
        let mut overrides = defaults.clone();
        *overrides.pointer_mut(effort).unwrap() = json!("high");
        overrides["vendor"] = json!({"verbosity":"private"});
        for (target, _, temperature, target_effort, _, target_header) in &protocols {
            if source == target {
                continue;
            }
            let dir = tempfile::tempdir().unwrap();
            let boot = core_config(dir.path(), dir.path(), vec![]);
            let scope = ConfigScope::Global;
            let headers = json!({(*header):"example","X-Private":"keep"});
            let initial = json!({"providers":{"p":{
                "api":source,"base_url":"https://example.invalid","headers":headers,
                "extra_body":defaults,"models":{"m":{"compat":{"headers":headers,"extra_body":overrides}}}
            }}});
            let revision = editor::inspect(&boot, scope, &boot.cwd).unwrap().revision;
            editor::save(&boot, scope, &boot.cwd, initial, &revision).unwrap();
            let mut view = editor::inspect(&boot, scope, &boot.cwd).unwrap();
            view.document["providers"]["p"]["api"] = json!(target);
            let saved = editor::save_with_view(
                &boot,
                scope,
                &boot.cwd,
                view.document,
                &view.revision,
                |_, _, _| Ok(()),
            )
            .unwrap();
            let p = &saved.saved_document["providers"]["p"];
            for (layer, value) in [(p, "medium"), (&p["models"]["m"]["compat"], "high")] {
                let body = &layer["extra_body"];
                assert_eq!(
                    body.pointer(target_effort),
                    Some(&json!(value)),
                    "{source} → {target}: {body}"
                );
                assert!(body.pointer(effort).is_none());
                assert!(body.get(*obsolete).is_none());
                assert_eq!(
                    layer["headers"].get(*header).is_some(),
                    header == target_header
                );
                assert_eq!(layer["headers"]["X-Private"], "keep");
            }
            let config = ResolvedConfig::load(&boot).unwrap();
            let model = config.resolve_model("p/m").unwrap();
            assert_eq!(model.thinking_level, ThinkingLevel::High);
            let body = moc_llm::inspect_request(&model.llm, &request, true)
                .unwrap()
                .body;
            assert_eq!(body.pointer(temperature), Some(&json!(0.4)));
            assert!(body.get(*obsolete).is_none());
            assert!(body.pointer(effort).is_none());
            assert_eq!(body["vendor"], json!({"verbosity":"private"}));
            assert_eq!(
                editor::inspect(&boot, scope, &boot.cwd).unwrap().document,
                saved.saved_document
            );
        }
    }
}

#[test]
fn inherited_protocol_cleans_project_edits_without_copying_defaults_or_touching_other_modes() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let project = root.path().join("project");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(project.join(".moc")).unwrap();
    let boot = core_config(&home, &project, vec![]);
    fs::write(
        home.join("config.toml"),
        r#"
[providers.p]
api = "openai_responses"
base_url = "https://example.invalid"
extra_body.text.verbosity = "low"
[providers.p.models.m]
[providers.p.models.img]
image_gen = true
[providers.p.models.judge]
decision = true
"#,
    )
    .unwrap();
    fs::write(
        project.join(".moc/config.toml"),
        r#"
[providers.p]
extra_body.verbosity = "high"
extra_body.stop = "end"
[providers.p.models.img.compat.extra_body]
stop = "private"
[providers.p.models.judge.compat.extra_body]
stop = "private"
"#,
    )
    .unwrap();
    let scope = ConfigScope::Project;
    let view = editor::inspect(&boot, scope, &project).unwrap();
    let p = &view.document["providers"]["p"];
    assert_eq!(p["extra_body"], json!({"text":{"verbosity":"high"}}));
    assert!(p.get("api").is_none());
    for id in ["img", "judge"] {
        assert_eq!(p["models"][id]["compat"]["extra_body"]["stop"], "private");
    }
    assert_eq!(
        view.effective["providers"]["p"]["extra_body"],
        p["extra_body"]
    );
    let config = ResolvedConfig::load(&boot)
        .unwrap()
        .for_project(&project)
        .unwrap();
    let model = config.resolve_model("p/m").unwrap();
    assert_eq!(model.llm.extra_body["text"]["verbosity"], "high");
    assert!(!model.llm.extra_body.contains_key("stop"));
}
