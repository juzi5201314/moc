use super::*;
use serde_json::json;

fn search(root: &Path, args: Value, anchors: &AnchorStore) -> SearchOutput {
    Search::new(
        serde_json::from_value(args).unwrap(),
        root.to_owned(),
        Default::default(),
        CancellationToken::new(),
    )
    .unwrap()
    .run(anchors, 4 * 1024 * 1024)
    .unwrap()
}

#[test]
fn nul_hole_reports_incomplete_and_text_retry_finds_the_tail() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let file = root.join("app.log");
    // 空洞在 read 的 8 KiB 二进制探测范围之外。
    let mut bytes = b"log line\n".repeat(1024);
    bytes.extend_from_slice(b"\0\0\nlast hit\n");
    std::fs::write(&file, bytes).unwrap();
    let anchors = AnchorStore::new();
    let mut args = json!({"path":"app.log", "pattern":"hit", "literal":true, "offset":1026});
    let skipped = search(root, args.clone(), &anchors);
    assert!(skipped.incomplete && !skipped.content.contains("No matches found"));
    assert!(skipped.content.contains("NUL") && skipped.content.contains("text=true"));

    args["text"] = true.into();
    args["context_before"] = 1.into();
    let retry = search(root, args, &anchors);
    assert!(!retry.incomplete && retry.content.contains("1026:last hit"));
    assert!(!retry.content.contains('\0'));
    assert!(anchors.served(&file.canonicalize().unwrap()).is_none());
    let directory = search(root, json!({"pattern":"hit"}), &anchors);
    assert_eq!(directory.content, "No matches found");
    let error = Search::new(
        serde_json::from_value(json!({"pattern":"hit", "text":true})).unwrap(),
        root.to_owned(),
        Default::default(),
        CancellationToken::new(),
    )
    .err()
    .expect("强制文本模式只支持单文件");
    assert_eq!(error.code, "E_ARGUMENT");
}

#[test]
fn explicit_large_file_returns_read_only_positions_without_raising_directory_limit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let file = root.join("bundle.js");
    let prefix = "x".repeat(4 * 1024 * 1024);
    std::fs::write(&file, format!("{prefix}中hit\nhit\n")).unwrap();
    let anchors = AnchorStore::new();
    let directory = search(root, json!({"pattern":"hit"}), &anchors);
    assert!(directory.incomplete && directory.content.contains("4194304"));
    let args = json!({"path":"bundle.js", "pattern":"hit"});
    let page = search(root, args.clone(), &anchors);
    assert!(!page.incomplete && page.matches == 2, "{}", page.content);
    assert!(page.content.contains("中hit") && page.content.contains("2:hit"));
    assert_eq!(page.reads[0]["byte_offset"], prefix.len() + '中'.len_utf8());
    assert_eq!(page.reads[1]["offset"], 2);
    assert!(page.reads.iter().all(|r| r["line_ref"].is_string()));
    assert!(anchors.served(&file.canonicalize().unwrap()).is_none());

    std::fs::File::create(file)
        .unwrap()
        .set_len(64 * 1024 * 1024 + 1)
        .unwrap();
    let skipped = search(root, args, &anchors);
    assert!(skipped.incomplete && !skipped.content.contains("No matches found"));
    assert!(skipped.content.contains("67108864"));
}
