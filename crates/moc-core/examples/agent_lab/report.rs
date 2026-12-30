//! 清单先于请求落盘。复算、合并和对照只读清单与逐次记录，不信任已有 summary。
use crate::environment::{Environment, Model};
use crate::metrics::{self, Summary};
use crate::observation::{Status, Trial};
use crate::scenario::{Case, FIXTURES, Policy, Suite};
use anyhow::{Context, Result, ensure};
use moc_protocol::methods::ModelPricing;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Component, Path, PathBuf};
use xxhash_rust::xxh3::Xxh3;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Conditions {
    pub mode: String,
    pub tools: Vec<String>,
    pub initial: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub format: u32,
    pub checker_version: u32,
    pub suite_version: u32,
    pub suite: String,
    pub binary: String,
    pub model: Model,
    pub policy: Policy,
    pub cases: BTreeMap<String, Conditions>,
    pub attempts: u32,
    pub manual_usd_per_million: Option<ModelPricing>,
}

fn binary() -> Result<String> {
    let mut digest = Xxh3::new();
    let mut exe = BufReader::with_capacity(256 * 1024, File::open(std::env::current_exe()?)?);
    loop {
        let bytes = exe.fill_buf()?;
        if bytes.is_empty() {
            break;
        }
        digest.update(bytes);
        let n = bytes.len();
        exe.consume(n);
    }
    Ok(format!("{:032x}", digest.digest128()))
}

fn conditions(cases: &[&Case]) -> Result<BTreeMap<String, Conditions>> {
    cases
        .iter()
        .map(|c| {
            Ok((
                c.id.clone(),
                Conditions {
                    mode: c.mode.clone(),
                    tools: c.tools.clone(),
                    initial: crate::fingerprint(&serde_json::to_vec(&c.initial)?),
                },
            ))
        })
        .collect()
}

impl Manifest {
    pub fn new(suite: &Suite, cases: &[&Case], attempts: u32, env: &Environment) -> Result<Self> {
        Ok(Self {
            format: 1,
            checker_version: 1,
            suite_version: suite.version,
            suite: crate::fingerprint(FIXTURES),
            binary: binary()?,
            model: env.model.clone(),
            policy: suite.policy.clone(),
            cases: conditions(cases)?,
            attempts,
            manual_usd_per_million: env.pricing,
        })
    }

    fn compatible(&self, other: &Self, merging: bool) -> Result<()> {
        ensure!(
            self.format == other.format
                && self.checker_version == other.checker_version
                && self.suite_version == other.suite_version
                && self.suite == other.suite
                && self.model == other.model
                && self.policy == other.policy
                && self.attempts == other.attempts,
            "题库、判分、运行模式、模型、预算或试次数不一致"
        );
        if merging {
            ensure!(
                self.binary == other.binary
                    && self.manual_usd_per_million == other.manual_usd_per_million,
                "合并要求同一二进制和价格"
            );
        } else {
            ensure!(self.cases == other.cases, "题目或权限不一致，无法对照");
        }
        Ok(())
    }
}

pub fn create_root(output: &Path) -> Result<PathBuf> {
    let name = output.file_name().context("需要新的输出目录名")?;
    ensure!(
        output.components().all(|c| c != Component::ParentDir),
        "输出路径不允许 .."
    );
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .canonicalize()?;
    ensure!(
        !parent.starts_with(repo) && !parent.ancestors().any(|p| p.join(".git").exists()),
        "报告必须在仓库外"
    );
    let root = parent.join(name);
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&root).context("无法独占创建输出目录")?;
    Ok(root)
}

pub struct Report {
    pub manifest: Manifest,
    pub trials: Vec<Trial>,
}

fn save(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut file = File::create_new(path)?;
    serde_json::to_writer_pretty(&mut file, value)?;
    writeln!(file)?;
    file.sync_data()?;
    Ok(())
}

pub fn begin(root: &Path, manifest: &Manifest) -> Result<File> {
    save(&root.join("manifest.json"), manifest)?;
    Ok(File::options()
        .create_new(true)
        .append(true)
        .open(root.join("trials.jsonl"))?)
}

pub fn append(log: &mut File, trial: &Trial) -> Result<()> {
    let mut line = serde_json::to_vec(trial)?;
    line.push(b'\n');
    log.write_all(&line)?;
    log.sync_data()?;
    Ok(())
}

pub fn finish(root: &Path, manifest: &Manifest, trials: &[Trial]) -> Result<()> {
    let summary = metrics::calculate(manifest, trials);
    save(&root.join("summary.json"), &summary)?;
    summary.print(manifest.model.offline, true);
    Ok(())
}

impl Report {
    pub fn read(dir: &Path) -> Result<Self> {
        let manifest: Manifest =
            serde_json::from_reader(BufReader::new(File::open(dir.join("manifest.json"))?))?;
        ensure!(
            manifest.format == 1
                && !manifest.cases.is_empty()
                && (1..=100).contains(&manifest.attempts),
            "报告格式或计划无效"
        );
        let mut trials = Vec::new();
        let mut seen = HashSet::new();
        for line in BufReader::new(File::open(dir.join("trials.jsonl"))?).lines() {
            let trial: Trial = serde_json::from_str(&line?)?;
            ensure!(
                manifest.cases.contains_key(&trial.case)
                    && (1..=manifest.attempts).contains(&trial.attempt)
                    && seen.insert((trial.case.clone(), trial.attempt)),
                "重复或计划外的试次"
            );
            ensure!(
                trial.status != Status::Passed
                    || (trial.observed
                        && !trial.calls.is_empty()
                        && !trial.hard_error()
                        && trial.verdict == Some(crate::grade::Verdict::Pass)
                        && matches!(
                            trial.terminal,
                            Some(moc_llm::FinishReason::Stop | moc_llm::FinishReason::StopSequence)
                        )
                        && trial.checkpoints == if trial.case == "correction" { 2 } else { 0 }),
                "成功记录与检查结果矛盾"
            );
            trials.push(trial);
        }
        Ok(Self { manifest, trials })
    }

    fn summary(&self) -> Summary {
        metrics::calculate(&self.manifest, &self.trials)
    }

    pub fn compare(&self, candidate: &Self) -> Result<()> {
        self.manifest.compatible(&candidate.manifest, false)?;
        let a = self.summary();
        let b = candidate.summary();
        let money = self.manifest.manual_usd_per_million
            == candidate.manifest.manual_usd_per_million
            && a.totals.estimated_usd.is_some()
            && b.totals.estimated_usd.is_some();
        for (name, report, summary) in [("基线", self, &a), ("候选", candidate, &b)] {
            println!("{name} {}", report.manifest.binary);
            summary.print(report.manifest.model.offline, money);
        }
        if !money {
            println!("价格或用量不可比，不比较金额");
        }
        ensure!(
            a.completed == a.planned && b.completed == b.planned,
            "存在未完成或不可测的试次，不判断优劣"
        );
        for (id, before) in &a.cases {
            let after = &b.cases[id];
            println!(
                "{id} 通过数变化 {:+}",
                after.successes as i64 - before.successes as i64
            );
        }
        Ok(())
    }
}

pub fn summarize(
    inputs: &[PathBuf],
    output: Option<&Path>,
    attempts: Option<u32>,
    selection: Option<&str>,
) -> Result<()> {
    let mut reports = inputs.iter().map(|p| Report::read(p));
    let mut merged = reports.next().context("需要报告目录")??;
    let Some(output) = output else {
        ensure!(
            inputs.len() == 1 && attempts.is_none() && selection.is_none(),
            "复算只接受一个目录；合并需要新目录和计划"
        );
        merged.summary().print(merged.manifest.model.offline, true);
        return Ok(());
    };
    let suite = Suite::parse(FIXTURES)?;
    let expected = conditions(&suite.select(selection.context("合并需指定 --case")?)?)?;
    ensure!(
        attempts == Some(merged.manifest.attempts)
            && merged.manifest.suite == crate::fingerprint(FIXTURES),
        "合并计划或题库不符"
    );
    for report in reports {
        let report = report?;
        merged.manifest.compatible(&report.manifest, true)?;
        for (name, settings) in report.manifest.cases {
            ensure!(
                merged.manifest.cases.insert(name, settings).is_none(),
                "不能合并重叠题目"
            );
        }
        merged.trials.extend(report.trials);
    }
    ensure!(
        merged.manifest.cases == expected
            && merged.trials.len() == expected.len() * merged.manifest.attempts as usize,
        "合并有缺跑或题目条件不符"
    );
    let root = create_root(output)?;
    let mut log = begin(&root, &merged.manifest)?;
    for trial in &merged.trials {
        append(&mut log, trial)?;
    }
    finish(&root, &merged.manifest, &merged.trials)
}
