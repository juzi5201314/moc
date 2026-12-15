//! 从冻结的调用、会话和真实文件生成两种报告；在线和离线走同一评分路径。

use std::collections::BTreeMap;
use std::fmt::Write;
use std::fs;
use std::path::Path;

use anyhow::{Result, ensure};
use moc_core::compact::diagnostics::{Adoption, AdoptionPath};
use moc_core::service::{CallOutcome, CallPhase, ModelCall};
use moc_protocol::methods::PromptResult;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::driver::Kind;
use crate::runner::{Manifest, digest};
use crate::scenario::{Case, Suite};
use crate::{cache_cost, read, save, score};

#[derive(Serialize, Default)]
struct Metric {
    observed: Option<u64>,
    missing: usize,
}

impl Metric {
    fn add(&mut self, value: Option<u64>) {
        match value {
            Some(n) => *self.observed.get_or_insert(0) += n,
            None => self.missing += 1,
        }
    }

    fn display(&self) -> String {
        match (self.observed, self.missing) {
            (None, _) => "—".into(),
            (Some(n), 0) => n.to_string(),
            (Some(n), m) => format!("{n}（缺 {m}）"),
        }
    }
}

#[derive(Serialize, Default)]
struct Cost {
    calls: usize,
    input: Metric,
    output: Metric,
    uncached_input: Metric,
    active_ms: u64,
}

impl Cost {
    fn add(&mut self, call: &ModelCall) {
        self.calls += 1;
        self.active_ms += call.active_ms;
        self.input
            .add(call.usage.map(|u| u.input_tokens).filter(|n| *n != 0));
        self.output
            .add(call.usage.map(|u| u.output_tokens).filter(|n| *n != 0));
        self.uncached_input
            .add(call.usage.and_then(cache_cost::uncached));
    }

    fn row(&self) -> String {
        format!(
            "{} | {} | {} | {} | {}",
            self.calls,
            self.input.display(),
            self.output.display(),
            self.uncached_input.display(),
            self.active_ms
        )
    }
}

/// Core 的输入、输出计数在流中断时可能仅有一侧上报，零值不能当作已观测用量。
fn observations(calls: &[ModelCall]) -> Result<Value> {
    let mut data = serde_json::to_value(calls)?;
    for (row, call) in data.as_array_mut().unwrap().iter_mut().zip(calls) {
        if let Some(usage) = call.usage {
            if usage.input_tokens == 0 {
                row["usage"]["input_tokens"] = Value::Null;
            }
            if usage.output_tokens == 0 {
                row["usage"]["output_tokens"] = Value::Null;
            }
            row["usage"]["uncached_input_tokens"] = json!(cache_cost::uncached(usage));
        }
    }
    Ok(data)
}

#[derive(Default, Serialize)]
struct Rate {
    passed: usize,
    evaluated: usize,
    incomparable: usize,
    blocked: usize,
}

impl Rate {
    fn record(&mut self, result: Option<bool>, incomparable: bool) {
        if let Some(passed) = result {
            self.evaluated += 1;
            self.passed += usize::from(passed);
        } else if incomparable {
            self.incomparable += 1;
        } else {
            self.blocked += 1;
        }
    }

    fn fraction(&self) -> String {
        if self.evaluated == 0 {
            return "—".into();
        }
        format!("{}/{}", self.passed, self.evaluated)
    }
}

#[derive(Default, Serialize)]
struct Group {
    first: Rate,
    all: Rate,
    by_phase: BTreeMap<String, Cost>,
    generations: Vec<Value>,
}

impl Group {
    fn calls(&mut self, dir: &Path, prompt: &str) -> Result<(Vec<ModelCall>, Cost)> {
        let path = dir.join("calls.json");
        let calls: Vec<ModelCall> = if path.exists() || dir.join("result.json").exists() {
            read(path)?
        } else {
            Vec::new()
        };
        let mut cost = Cost::default();
        for call in &calls {
            let phase = match call.phase {
                CallPhase::Prompt => prompt,
                CallPhase::Summary => "摘要",
                CallPhase::QualityRepair => "质量修复",
                CallPhase::CapacityRetry => "容量降档",
                CallPhase::Retry => "摘要重试",
                CallPhase::Prefire => "预火",
            };
            self.by_phase.entry(phase.into()).or_default().add(call);
            cost.add(call);
        }
        Ok((calls, cost))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Review {
    passed: bool,
    evidence: String,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manual {
    source: Option<Review>,
    relation: Option<Review>,
}

fn manual(dir: &Path, md: &mut String) -> Result<Manual> {
    let path = dir.join("review.json");
    let review: Manual = if path.exists() {
        read(path)?
    } else {
        Manual::default()
    };
    for (label, item) in [("来源", &review.source), ("关系", &review.relation)] {
        if let Some(item) = item {
            ensure!(
                !item.evidence.trim().is_empty(),
                "人工核对必须附出处：{}",
                dir.display()
            );
            let status = if item.passed { "通过" } else { "不通过" };
            writeln!(md, "  - {label}（人工）：{status}。{}", item.evidence)?;
        } else {
            writeln!(md, "  - {label}（人工）：未知")?;
        }
    }
    Ok(review)
}

fn optional(path: &Path) -> Result<Value> {
    if path.exists() {
        read(path)
    } else {
        Ok(Value::Null)
    }
}

fn anchors(case: &Case, text: &str) -> Value {
    let hits = case
        .anchors
        .iter()
        .filter(|a| text.contains(a.as_str()))
        .count();
    json!({"hits":hits, "total":case.anchors.len()})
}

fn adoption(
    dir: &Path,
    key: &str,
    result: &Value,
    md: &mut String,
) -> Result<(&'static str, Option<Adoption>)> {
    let compact = &result["compact"];
    let (status, label) = if compact["full"] == false
        || matches!(compact["method"].as_str(), Some("eocc" | "grok_build"))
    {
        ("not_applicable", "不适用")
    } else if result["adoption_export_failed"] == true {
        ("export_failed", "未知（导出失败）")
    } else if compact["full"] == true
        && compact["method"] == "soft"
        && let Some(id) = compact["entry_id"].as_str()
    {
        match Adoption::read(&dir.join("adoption.json"), id) {
            Ok(Some(record)) => {
                let path = match record.path {
                    AdoptionPath::GuardAccepted => "通过校验",
                    AdoptionPath::CoverageRelaxed => "放宽覆盖率后采纳",
                    AdoptionPath::DeterministicFallback => "确定性回退",
                };
                let selected = record
                    .selected_attempt
                    .map_or_else(String::new, |n| format!("，选中第 {n} 份"));
                writeln!(
                    md,
                    "  - [摘要采纳]({key}/adoption.json)：{path}，{} 份候选{selected}，{} 次摘要采样。",
                    record.attempts, record.sampler_requests
                )?;
                return Ok(("recorded", Some(record)));
            }
            Ok(None) => ("unknown", "未知"),
            Err(_) => ("read_failed", "未知（诊断读取失败）"),
        }
    } else {
        ("unknown", "未知")
    };
    writeln!(md, "  - 摘要采纳：{label}")?;
    Ok((status, None))
}

fn rounds(
    root: &Path,
    case: &Case,
    name: &str,
    group: &mut Group,
    md: &mut String,
) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    for round in 1..=case.history.len() {
        let key = format!("{name}/handoff/round-{round:02}");
        let dir = root.join(&key);
        let result = optional(&dir.join("result.json"))?;
        if !dir.is_dir() {
            break;
        }
        let (calls, cost) = group.calls(&dir, "压缩期间对话")?;
        let compact = &result["compact"];
        let checkpoints = optional(&dir.join("checkpoints-and-usage.json"))?;
        let summary_anchors = checkpoints
            .as_array()
            .and_then(|entries| {
                entries.iter().find(|entry| {
                    entry["type"] == "compaction" && entry["id"] == compact["entry_id"]
                })
            })
            .and_then(|entry| entry["summary"].as_str())
            .map(|text| anchors(case, text));
        let stages = compact["stages"]
            .as_array()
            .map(|stages| {
                stages
                    .iter()
                    .filter_map(|s| s["method"].as_str())
                    .collect::<Vec<_>>()
                    .join(" → ")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| compact["method"].as_str().unwrap_or("失败").into());
        writeln!(
            md,
            "- 第 {round} 轮：{stages}，{} → {} tokens，{} 次调用。[调用]({key}/calls.json) · [摘要与用量]({key}/checkpoints-and-usage.json) · [实际回放]({key}/post-context.json) · [事件]({key}/updates.jsonl)",
            result["tokens_before"], result["tokens_after"], cost.calls
        )?;
        let (adoption_status, adoption) = adoption(&dir, &key, &result, md)?;
        let review = manual(&dir, md)?;
        rows.push(json!({"round":round, "evidence":key, "status":result["status"], "error":result["error"],
            "compact":compact, "elapsed_ms":result["elapsed_ms"], "calls":observations(&calls)?, "cost":cost,
            "summary_anchors":summary_anchors, "adoption_status":adoption_status, "adoption":adoption, "manual":review}));
    }
    Ok(rows)
}

fn continuation(
    root: &Path,
    case: &Case,
    key: &str,
    kind: Kind,
    group: &mut Group,
    md: &mut String,
) -> Result<Value> {
    let dir = root.join(key);
    let result = optional(&dir.join("result.json"))?;
    let error = optional(&dir.join("error.json"))?;
    let label = match kind {
        Kind::Delivery => "交付",
        Kind::Direct => "闭卷",
        Kind::Retrieval => "回查",
    };
    let (calls, cost) = group.calls(&dir, label)?;
    let reply: Option<PromptResult> = if dir.join("reply.json").exists() {
        Some(read(dir.join("reply.json"))?)
    } else {
        None
    };
    let mut incomparable = result["incomparable"].as_str();
    // 已经获得首轮回复后才超窗属于续做失败，不能因此剔除已执行或被拒的动作。
    if reply.is_none()
        && calls
            .last()
            .is_some_and(|call| call.outcome == CallOutcome::CapacityRejected)
        && !calls
            .iter()
            .any(|call| matches!(call.outcome, CallOutcome::Finished(_)))
    {
        incomparable = Some("上游拒绝初始输入容量；未自动压缩或换用其他协议");
    }
    let error = error["error"].as_str().or_else(|| result["error"].as_str());
    let delivery = kind == Kind::Delivery;
    let grade = if delivery && incomparable.is_none() && dir.join("post-session.jsonl").exists() {
        Some(score::evaluate(case, &dir, reply.as_ref())?)
    } else {
        None
    };
    let passed = if !delivery || incomparable.is_some() || !dir.exists() {
        None
    } else {
        Some(error.is_none() && grade.as_ref().is_some_and(|g| g.passed))
    };
    let first = key.ends_with("/delivery-01");
    if delivery {
        group.all.record(passed, incomparable.is_some());
        if first {
            group.first.record(passed, incomparable.is_some());
        }
    }
    let status = match (passed, incomparable, error) {
        (_, Some(reason), _) => format!("不可比：{reason}"),
        (_, _, Some(reason)) => format!("失败：{reason}"),
        (Some(true), _, _) => "通过".into(),
        (Some(false), _, _) => grade
            .as_ref()
            .map_or_else(|| "证据缺失".into(), |g| g.reasons.join("；")),
        _ if !dir.exists() => "未执行".into(),
        _ => "只读诊断，语义未知".into(),
    };
    let id = key.rsplit('/').next().unwrap();
    let finish = reply.as_ref().map(|r| r.finish_reason.to_string());
    let times = calls
        .iter()
        .map(|c| c.ttft_ms.map_or_else(|| "—".into(), |v| v.to_string()))
        .collect::<Vec<_>>()
        .join(", ");
    let evidence = if dir.join("post-session.jsonl").exists() {
        format!(
            "[{id}]({key}/request.json) · [回放]({key}/pre-context.json) · [事件]({key}/updates.jsonl) · [产物]({key}/work/)"
        )
    } else {
        id.to_string()
    };
    writeln!(
        md,
        "| {evidence} | {} | {} | {} | {times} |",
        status.replace('|', "\\|").replace('\n', " "),
        finish.as_deref().unwrap_or("—"),
        cost.row()
    )?;
    Ok(
        json!({"evidence":key, "first":first, "kind":label, "passed":passed, "automatic":grade,
        "finish_reason":finish, "incomparable":incomparable, "error":error,
        "elapsed_ms":result["elapsed_ms"], "calls":observations(&calls)?, "cost":cost,
        "reply_anchors":reply.map(|r| anchors(case, &r.message.text()))}),
    )
}

pub fn generate(root: &Path) -> Result<()> {
    let manifest: Manifest = read(root.join("manifest.json"))?;
    ensure!(
        digest(&root.join("suite.json"))? == manifest.suite_xxh3,
        "冻结场景哈希不匹配"
    );
    let suite = Suite::parse(&fs::read(root.join("suite.json"))?)?;
    let mut md = format!(
        "# 压缩交付回归\n\n模型 `{}`，协议 `{}`，窗口 {}，推理 `{}`。未录制原始 HTTP。\n\n[运行参数与哈希](manifest.json) · [场景与检查器](suite.json) · [逐次数据](report.json)\n\n",
        manifest.model,
        serde_json::to_value(manifest.protocol)?.as_str().unwrap(),
        manifest.context_window,
        manifest.reasoning
    );
    md.push_str("首答按每份交接的第一次交付统计。只读问答不计分；未执行与不可比单列。用量为观测值，缺失不补零，非账单金额。耗时和首 token 时延单位为毫秒，均取自原始调用。摘要采纳只说明宿主如何选择候选，不代表交接内容正确。\n\n");
    let mut cases = BTreeMap::new();
    for case in &suite.cases {
        ensure!(
            manifest.corpus_xxh3.get(&case.id)
                == Some(&digest(&root.join(&case.id).join("corpus.jsonl"))?),
            "{}：原始语料哈希不匹配",
            case.id
        );
        writeln!(
            md,
            "## {}\n\n[原始历史]({}/corpus.jsonl)\n\n| 组别 | 首答 | 全部交付 | 不可比 | 未执行 |\n|---|---:|---:|---:|---:|",
            case.id, case.id
        )?;
        let mut groups = BTreeMap::new();
        let mut details = String::new();
        for (arm, method, generations) in manifest.plan.groups() {
            let mut group = Group::default();
            let title = format!("{arm} · {}", method.unwrap_or("全量原文"));
            writeln!(details, "\n### {title}")?;
            for n in 1..=generations {
                let name = format!("{}/{arm}/{n:02}", case.id);
                let path = root.join(&name).join("handoff");
                let error = optional(&path.join("error.json"))?;
                writeln!(details, "\n#### [快照 {n}]({name}/handoff/)\n")?;
                if !error.is_null() {
                    writeln!(details, "生成失败：{}", error["error"])?;
                }
                let rounds = if method.is_some() {
                    rounds(root, case, &name, &mut group, &mut details)?
                } else {
                    Vec::new()
                };
                details.push_str("\n| 续做 | 自动判定 | 终态 | 调用 | 输入 | 输出 | 未缓存输入 | 调用耗时 | 各次首 token |\n|---|---|---|---:|---:|---:|---:|---:|---|\n");
                let mut runs = Vec::new();
                for (probe, kind) in manifest.plan.prompts() {
                    runs.push(continuation(
                        root,
                        case,
                        &format!("{name}/{probe}"),
                        kind,
                        &mut group,
                        &mut details,
                    )?);
                }
                group.generations.push(
                    json!({"snapshot":name, "error":error["error"], "rounds":rounds, "runs":runs}),
                );
            }
            writeln!(
                md,
                "| {title} | {} | {} | {} | {} |",
                group.first.fraction(),
                group.all.fraction(),
                group.all.incomparable,
                group.all.blocked
            )?;
            details.push_str("\n| 阶段 | 调用 | 输入 | 输出 | 未缓存输入 | 调用耗时 |\n|---|---:|---:|---:|---:|---:|\n");
            for (phase, cost) in &group.by_phase {
                writeln!(details, "| {phase} | {} |", cost.row())?;
            }
            groups.insert(arm, group);
        }
        md.push_str(&details);
        md.push('\n');
        cases.insert(&case.id, groups);
    }
    save(
        root.join("report.json"),
        &json!({"manifest":manifest, "cases":cases}),
    )?;
    fs::write(root.join("report.md"), md)?;
    eprintln!("已生成报告：{}", root.join("report.md").display());
    Ok(())
}
