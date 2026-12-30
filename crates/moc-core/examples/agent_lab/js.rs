//! 单个样本一个进程。子进程只得到源码和调用表达式，不得到预期值。
use anyhow::{Result, ensure};
use rquickjs::{Context, Runtime};
use std::io::{Read, Write};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

pub const ENTRY: &str = "--agent-lab-js";
pub const SOURCE_LIMIT: usize = 32 * 1024;
const INPUT_LIMIT: usize = SOURCE_LIMIT + 1024;
const UNAVAILABLE: i32 = 3;

fn evaluate(source: &str, call: &str) -> Result<Option<f64>> {
    let runtime = Runtime::new()?;
    runtime.set_memory_limit(8 * 1024 * 1024);
    runtime.set_max_stack_size(256 * 1024);
    let deadline = Instant::now() + Duration::from_millis(150);
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)));
    let context = Context::full(&runtime)?;
    Ok(context.with(|ctx| {
        ctx.eval::<(), _>(source).ok()?;
        ctx.eval::<rquickjs::Value, _>(call)
            .ok()?
            .as_number()
            .filter(|n| n.is_finite())
    }))
}

pub fn worker() -> i32 {
    #[cfg(target_os = "linux")]
    if moc_core::sandbox::restrict_worker().is_err() {
        return UNAVAILABLE;
    }
    let mut input = String::new();
    if std::io::stdin()
        .take(INPUT_LIMIT as u64 + 1)
        .read_to_string(&mut input)
        .is_err()
        || input.len() > INPUT_LIMIT
    {
        return 2;
    }
    let Some((call, source)) = input.split_once('\n') else {
        return 2;
    };
    match evaluate(source, call) {
        Ok(Some(value)) if std::io::stdout().write_all(&value.to_le_bytes()).is_ok() => 0,
        Ok(_) => 2,
        Err(_) => UNAVAILABLE,
    }
}

pub async fn run(source: &str, call: &str) -> Result<Option<f64>> {
    ensure!(
        source.len() <= SOURCE_LIMIT && call.len() < 1024 && !call.contains('\n'),
        "检查器输入过长"
    );
    // 单元测试仅运行本文件和测试夹具中的常量；offline 使用与在线完全相同的子进程。
    if cfg!(test) {
        return evaluate(source, call);
    }
    let dir = tempfile::tempdir()?;
    let mut child = Command::new(std::env::current_exe()?)
        .arg(ENTRY)
        .env_clear()
        .current_dir(dir.path())
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut output = child.stdout.take().unwrap().take(9);
    let mut input = child.stdin.take().unwrap();
    let exchange = async {
        let sent = input
            .write_all(format!("{call}\n{source}").as_bytes())
            .await;
        drop(input);
        let mut bytes = Vec::new();
        output.read_to_end(&mut bytes).await?;
        let status = child.wait().await?;
        ensure!(status.code() != Some(UNAVAILABLE), "JS 隔离或初始化不可用");
        if !status.success() || bytes.len() != 8 {
            return Ok(None);
        }
        sent?;
        Ok(Some(f64::from_le_bytes(bytes.try_into().unwrap())))
    };
    match tokio::time::timeout(Duration::from_secs(2), exchange).await {
        Ok(result) => result,
        Err(_) => {
            child.kill().await?;
            Ok(None)
        }
    }
}

#[test]
fn only_finite_numbers_without_host_access() {
    for invalid in [
        "while(true){}",
        "'1'",
        "({})",
        "NaN",
        "require('fs')",
        "fetch('file:')",
        "process.env",
        "new ArrayBuffer(32*1024*1024)",
    ] {
        assert_eq!(evaluate("", invalid).unwrap(), None);
    }
    assert_eq!(
        evaluate("function f(x){return x*2}", "f(4)").unwrap(),
        Some(8.0)
    );
}
