//! 题目只能选择固定的检查器、权限和步骤，不能指定要执行的命令。
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::Path};

pub const FIXTURES: &[u8] = include_bytes!("cases.json");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Suite {
    pub version: u32,
    pub policy: Policy,
    pub cases: Vec<Case>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub sandbox: String,
    pub max_turns: u32,
    pub max_output_tokens: u32,
    pub timeout_secs: u64,
    pub keep_recent_tokens: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Checker {
    Timeout,
    Decision,
    Symbol,
    Overlap,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub id: String,
    pub checker: Checker,
    pub mode: String,
    pub tools: Vec<String>,
    pub initial: BTreeMap<String, String>,
    pub prompt: String,
    #[serde(default)]
    pub history: Vec<Vec<(String, String)>>,
    pub feedback: Option<String>,
}

fn relative(name: &str) -> bool {
    name.split('/').all(|part| {
        !part.is_empty()
            && !part.starts_with('.')
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
    })
}

impl Suite {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let suite: Self = serde_json::from_slice(bytes)?;
        let policy = &suite.policy;
        ensure!(
            suite.version == 1 && suite.cases.len() == 4,
            "题库版本或题数不符"
        );
        ensure!(
            policy.sandbox == "workspace_only"
                && (1..=8).contains(&policy.max_turns)
                && (1..=4096).contains(&policy.max_output_tokens)
                && (1..=180).contains(&policy.timeout_secs)
                && policy.keep_recent_tokens == 24,
            "非法权限或预算"
        );
        for (i, case) in suite.cases.iter().enumerate() {
            let read = ["find", "grep", "read"];
            let write = ["find", "grep", "read", "edit", "write"];
            let (id, mode, tools): (_, _, &[&str]) = match case.checker {
                Checker::Timeout => ("cross-file", "normal", &write),
                Checker::Decision => ("correction", "normal", &["write"]),
                Checker::Symbol => ("locate", "ask", &read),
                Checker::Overlap => ("repair-loop", "normal", &write),
            };
            ensure!(
                case.id == id && !suite.cases[..i].iter().any(|c| c.id == id),
                "检查器不匹配或题目重复"
            );
            ensure!(
                case.mode == mode
                    && case.tools == tools
                    && case.initial.keys().all(|p| relative(p)),
                "非法工具、模式或文件名"
            );
            let groups = if case.checker == Checker::Decision {
                2
            } else {
                0
            };
            ensure!(
                !case.prompt.trim().is_empty()
                    && case.history.len() == groups
                    && case
                        .history
                        .iter()
                        .all(|g| g.len() >= 2
                            && g.iter().all(|(u, a)| !u.is_empty() && !a.is_empty()))
                    && case.feedback.is_some() == (case.checker == Checker::Overlap),
                "任务步骤不完整"
            );
        }
        Ok(suite)
    }

    pub fn select(&self, id: &str) -> Result<Vec<&Case>> {
        let cases: Vec<_> = self
            .cases
            .iter()
            .filter(|c| id == "all" || c.id == id)
            .collect();
        ensure!(!cases.is_empty(), "未知题名");
        Ok(cases)
    }
}

impl Case {
    pub fn setup(&self, work: &Path) -> Result<()> {
        fs::create_dir_all(work.join(".moc"))?;
        for (name, text) in &self.initial {
            let path = work.join(name);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, text)?;
        }
        Ok(())
    }

    pub fn writable(&self) -> &'static [&'static str] {
        match self.checker {
            Checker::Timeout => &["config/client.json", "src/client.js"],
            Checker::Decision => &["release.json"],
            Checker::Symbol => &[],
            Checker::Overlap => &["src/window.js"],
        }
    }
}
