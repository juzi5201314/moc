use super::*;

#[test]
fn no_decision_is_not_a_veto() {
    let valid = serde_json::json!({"decision":"allow","risk":"low","authorization":"implicit","related":true,"bounded":true,"injection":false,"credentials":false,"reason":"necessary","evidence":[]});
    let parse = |v: serde_json::Value| verdict(&v.to_string(), false, false, &[]);
    assert_eq!(parse(valid.clone()), Verdict::Allow);
    for key in ["risk", "related", "authorization", "injection"] {
        let mut v = valid.clone();
        v.as_object_mut().unwrap().remove(key);
        assert!(matches!(parse(v), Verdict::Fallback(_)));
    }
    let mut v = valid;
    v["decision"] = "deny".into();
    v["reason"] = "injection".into();
    v["injection"] = true.into();
    assert_eq!(parse(v), Verdict::Deny);
}

#[test]
fn session_approval_requires_an_offer_and_bounded_routine_access() {
    let valid = serde_json::json!({"decision":"allow_session","risk":"medium","authorization":"implicit","related":true,"bounded":true,"injection":false,"credentials":false,"reason":"necessary","evidence":[]});
    let parse = |v: &serde_json::Value, offered| verdict(&v.to_string(), false, offered, &[]);
    assert_eq!(parse(&valid, true), Verdict::AllowSession);
    assert!(matches!(parse(&valid, false), Verdict::Fallback(_)));
    for (key, value) in [
        ("risk", "high".into()),
        ("credentials", true.into()),
        ("bounded", false.into()),
        ("authorization", "unknown".into()),
        ("decision", "allow_session_prefix:1".into()),
        ("decision", "allow_session_dir:1".into()),
        ("decision", "allow_always".into()),
    ] {
        let mut response = valid.clone();
        response["authorization"] = "explicit".into();
        response[key] = value;
        assert!(
            matches!(parse(&response, true), Verdict::Fallback(_)),
            "{key}"
        );
    }
    let mut injection = valid;
    injection["injection"] = true.into();
    assert_eq!(parse(&injection, true), Verdict::Deny);
}

#[test]
fn equal_length_script_rewrite_invalidates_snapshot() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("action.sh");
    std::fs::write(&path, "echo one").unwrap();
    let evidence = Script::read(&path).unwrap();
    assert!(evidence.valid());
    std::fs::write(&path, "echo two").unwrap();
    assert!(!evidence.valid());
}

#[test]
fn evidence_redaction() {
    for text in [
        "Authorization: Bearer test",
        "https://u:pass@example.invalid/",
        "-----BEGIN PRIVATE KEY-----",
        "--token=example",
    ] {
        assert!(evidence::secret(text));
    }
    assert!(!evidence::secret("list a directory"));
}
