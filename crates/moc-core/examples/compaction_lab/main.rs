//! 上下文压缩实验的唯一入口。仅 run 和 probe 调用用户现场指定的模型。

mod cache_cost;
mod driver;
mod report;
mod runner;
mod scenario;
mod score;
mod snapshot;
#[cfg(test)]
mod tests;

use std::fs::File;
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Serialize, de::DeserializeOwned};

const HELP: &str = "压缩交付回归（run 和 probe 会调用真实模型）
  compaction_lab run --model <供应商/模型[:等级]> --case <场景名|all> --output <新目录>
      [--suite <场景集.json>] [--config <config.toml>] [--probes]
      [--baseline moc] [--candidate eocc] [--generations 3] [--attempts 3]
  compaction_lab score <实验目录>         离线复评，不读取供应商配置
  compaction_lab --cache-cost <会话日志>… 离线配对纯裁剪用量
  compaction_lab probe --model <供应商/模型[:等级]> --snapshot <快照.jsonl>
      --mode <direct|retrieval> --question <问题> --output <新目录> [--config <config.toml>]";

fn save(path: impl AsRef<Path>, value: &impl Serialize) -> Result<()> {
    let mut file = BufWriter::new(File::create(path)?);
    serde_json::to_writer_pretty(&mut file, value)?;
    file.write_all(b"\n")?;
    file.flush()?;
    Ok(())
}

fn read<T: DeserializeOwned>(path: impl AsRef<Path>) -> Result<T> {
    let path = path.as_ref();
    serde_json::from_reader(BufReader::new(
        File::open(path).with_context(|| path.display().to_string())?,
    ))
    .with_context(|| format!("解析 {}", path.display()))
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        None | Some("--help" | "-h") => println!("{HELP}"),
        Some("--cache-cost") => cache_cost::run(args.map(PathBuf::from))?,
        Some("score") => {
            let root = args.next().context("score 需要实验目录")?;
            ensure!(args.next().is_none(), "score 只接受一个实验目录");
            report::generate(Path::new(&root))?;
        }
        Some(command @ ("run" | "probe")) => {
            let options = runner::Options::parse(command, args)?;
            runner::run(options, moc_core::sandbox::detect()).await?;
        }
        _ => bail!("{HELP}"),
    }
    Ok(())
}
