use super::*;

fn row(index: usize, cost: u64) -> Row {
    Row {
        index,
        cost,
        line: format!("完整原文 {index}\n"),
        pool: Pool::Document,
    }
}

fn item(index: usize, cost: u64, selected: Option<usize>) -> Candidate {
    Candidate {
        row: row(index, cost),
        selected,
        detail: usize::from(selected.is_none()),
        text: format!("摘录 {index}"),
        source: "output",
        bytes: 64,
        other_record: None,
    }
}

fn response(scores: &[f64]) -> DecisionResponse {
    DecisionResponse {
        usage: None,
        answers: scores
            .iter()
            .enumerate()
            .map(|(i, &score)| {
                (
                    format!("q{i}"),
                    DecisionAnswer::Score {
                        score,
                        probabilities: vec![],
                        confidence: None,
                    },
                )
            })
            .collect(),
    }
}

#[test]
fn large_document_requires_enough_low_value_competitors() {
    for (scores, changed) in [
        ([0.5, 1.5, 2.9], true),
        ([0.5, 2.0, 2.9], false),
        ([0.5, 1.5, 1.8], false),
    ] {
        let mut quotes = Quotes {
            limits: [100, 0, 0, 0],
            // 中间一行不允许外发，不能被替换。
            rows: vec![row(0, 40), row(1, 20), row(2, 35)],
            ..Default::default()
        };
        let task = "核实当前执行位置";
        let items = batch(
            vec![item(0, 40, Some(0)), item(2, 35, Some(2))],
            vec![item(3, 80, None)],
            quotes.slack(),
            task,
        )
        .unwrap();
        let contest = Contest::request(task.into(), items).unwrap();
        assert_eq!(contest.apply(&mut quotes, &response(&scores)), changed);
        let positions: Vec<_> = quotes.rows.iter().map(|r| r.index).collect();
        if changed {
            assert_eq!(positions, [1, 3]);
            assert_eq!(quotes.rows[1].line, "完整原文 3\n");
            assert_eq!(quotes.slack()[0], 0);
        } else {
            assert_eq!(positions, [0, 1, 2]);
        }
    }
}

#[test]
fn repeated_payload_is_bounded_and_preview_never_copies_summary() {
    let coverage = Coverage::new("private_summary: verify_worker status");
    let raw = format!(
        "[src/worker.rs#1234]\n{}\n61│ verify_worker();\n",
        "30│ unrelated();\n".repeat(80)
    );
    let (detail, text) = coverage.preview(&raw);
    assert_eq!(detail, 1);
    assert_eq!(text, "[src/worker.rs#1234]\n61│ verify_worker();\n");
    let mut items: Vec<_> = (0..MAX_ITEMS).map(|i| item(i, 20, None)).collect();
    for c in &mut items {
        c.text = format!("{} {}", c.row.index, "word ".repeat(300));
        c.bytes = c.text.len() + 50;
    }
    let candidates = batch(vec![item(20, 20, Some(0))], items, [0; 4], "check").unwrap();
    let contest = Contest::request("check".into(), candidates).unwrap();
    let size = serde_json::to_vec(&contest.request.input).unwrap().len();
    let count = contest.request.questions.len();
    assert!((2..MAX_ITEMS).contains(&count));
    assert!(size * count <= MAX_QUESTION_BYTES);
}
