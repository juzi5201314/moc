//! 研发用 Agent 评测。只有显式 run 会读取本机供应商并发出真实请求。
mod driver;
mod environment;
mod grade;
mod js;
mod metrics;
mod observation;
mod offline;
mod report;
mod scenario;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, bail, ensure};
use environment::Environment;
use observation::Status;
use report::{Manifest, Report};
use scenario::{FIXTURES, Suite};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const HELP: &str = "Agent 研发测量（run 将调用真实模型并可能产生费用）
  agent_lab offline --case <题名|all> --output <新目录> [--attempts 1]
  agent_lab run --model <[供应商/]模型[:等级]> --case <题名|all> --output <新目录>
      [--attempts 1] [--config <config.toml>]
  agent_lab summarize <目录>
  agent_lab summarize --case all --attempts <次数> --output <新目录> <各题目录…>
  agent_lab compare --baseline <目录> --candidate <目录>
题名：cross-file、correction、locate、repair-loop。输出目录必须在仓库外。";

fn fingerprint(data: &[u8]) -> String {
    format!("{:032x}", xxhash_rust::xxh3::xxh3_128(data))
}

#[derive(Default)]
struct Options {
    flags: BTreeMap<String, String>,
    inputs: Vec<PathBuf>,
}

impl Options {
    fn parse(command: &str, mut args: impl Iterator<Item = String>) -> Result<Self> {
        let allowed: &[&str] = match command {
            "run" => &["--case", "--attempts", "--output", "--model", "--config"],
            "offline" | "summarize" => &["--case", "--attempts", "--output"],
            "compare" => &["--baseline", "--candidate"],
            _ => bail!("{HELP}"),
        };
        let mut options = Self::default();
        while let Some(key) = args.next() {
            if command == "summarize" && !key.starts_with('-') {
                options.inputs.push(key.into());
                continue;
            }
            ensure!(allowed.contains(&key.as_str()), "未知参数\n{HELP}");
            let value = args
                .next()
                .filter(|v| !v.starts_with("--") && !v.is_empty())
                .context("选项缺少值")?;
            ensure!(options.flags.insert(key, value).is_none(), "重复选项");
        }
        if command == "run" {
            options.required("--model")?;
        }
        Ok(options)
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.flags.get(name).map(String::as_str)
    }
    fn required(&self, name: &str) -> Result<&str> {
        self.get(name).with_context(|| format!("需要 {name}"))
    }
    fn attempts(&self) -> Result<Option<u32>> {
        self.get("--attempts")
            .map(|s| {
                s.parse()
                    .ok()
                    .filter(|n| (1..=100).contains(n))
                    .context("次数范围 1–100")
            })
            .transpose()
    }
}

async fn run(
    options: Options,
    mock: bool,
    support: moc_core::sandbox::SandboxSupport,
) -> Result<()> {
    let suite = Suite::parse(FIXTURES)?;
    let cases = suite.select(options.required("--case")?)?;
    let attempts = options.attempts()?.unwrap_or(1);
    let root = report::create_root(Path::new(options.required("--output")?))?;
    environment::require_sandbox(&support)?;
    let server;
    let (config, selector) = if mock {
        server = offline::start().await;
        (offline::config(&server), offline::SELECTOR)
    } else {
        (
            environment::online_config(options.get("--config").map(Path::new))?,
            options.required("--model")?,
        )
    };
    let env = Environment::prepare(config, selector, mock, support, &suite.policy).await?;
    let plan = Manifest::new(&suite, &cases, attempts, &env)?;
    let mut log = report::begin(&root, &plan)?;
    let mut trials = Vec::new();
    let mut previous = None;
    for case in cases {
        for attempt in 1..=attempts {
            let trial = driver::run(&env, case, &suite.policy, attempt).await;
            report::append(&mut log, &trial)?;
            let status = trial.status;
            println!(
                "{} 第 {attempt} 次：{}，观测到模型调用 {} 次",
                case.id,
                status.label(),
                trial.calls.len()
            );
            trials.push(trial);
            if status.stop(previous) || mock && status != Status::Passed {
                report::finish(&root, &plan, &trials)?;
                bail!("已停批，保留已记录试次，不自动补跑");
            }
            previous = Some(status);
        }
    }
    report::finish(&root, &plan, &trials)
}

fn main() -> Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    if let Some(code) = moc_core::sandbox::dispatch_launcher()? {
        std::process::exit(code);
    }
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_default();
    match command.as_str() {
        js::ENTRY => std::process::exit(js::worker()),
        "" | "--help" | "-h" => {
            println!("{HELP}");
            return Ok(());
        }
        _ => {}
    }
    let options = Options::parse(&command, args)?;
    match command.as_str() {
        "summarize" => report::summarize(
            &options.inputs,
            options.get("--output").map(Path::new),
            options.attempts()?,
            options.get("--case"),
        ),
        "compare" => Report::read(Path::new(options.required("--baseline")?))?
            .compare(&Report::read(Path::new(options.required("--candidate")?))?),
        _ => {
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            moc_core::sandbox::register_launcher()?;
            moc_llm::ensure_tls_provider();
            let support = moc_core::sandbox::detect();
            tokio::runtime::Runtime::new()?.block_on(run(options, command == "offline", support))
        }
    }
}
