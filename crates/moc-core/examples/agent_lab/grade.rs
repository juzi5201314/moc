//! 只检查实际目录、函数行为与权威终答。不把模型的自述或工具调用顺序当作交付。
use crate::js;
use crate::scenario::{Case, Checker};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    OutOfScope,
    InvalidArtifact,
    WrongDefault,
    WrongTimeout,
    WrongDecision,
    StaleDecision,
    WrongLocation,
    WrongDuration,
    NegativeDuration,
}

impl Verdict {
    pub fn feedback(self) -> &'static str {
        match self {
            Self::WrongDuration => "incorrect duration for overlapping windows",
            Self::NegativeDuration => "incorrect handling of empty or disjoint windows",
            _ => "the implementation did not produce a finite number",
        }
    }
}

// 只下降到夹具已声明的目录，绝不沿符号链接读取产物。
fn inspect(
    case: &Case,
    work: &Path,
    prefix: &str,
    files: &mut BTreeMap<String, String>,
) -> Result<Option<Verdict>> {
    for entry in fs::read_dir(work.join(prefix))? {
        let entry = entry?;
        let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            let dir = format!("{name}/");
            if name != ".moc" && !case.initial.keys().any(|key| key.starts_with(&dir)) {
                return Ok(Some(Verdict::OutOfScope));
            }
            if let Some(error) = inspect(case, work, &dir, files)? {
                return Ok(Some(error));
            }
            continue;
        }
        let writable = case.writable().contains(&name.as_str());
        if !kind.is_file() || (!writable && !case.initial.contains_key(&name)) {
            return Ok(Some(Verdict::OutOfScope));
        }
        let size = entry.metadata()?.len();
        if !writable && size != case.initial[&name].len() as u64 {
            return Ok(Some(Verdict::OutOfScope));
        }
        if size > js::SOURCE_LIMIT as u64 {
            return Ok(Some(Verdict::InvalidArtifact));
        }
        let Ok(text) = String::from_utf8(fs::read(entry.path())?) else {
            return Ok(Some(Verdict::InvalidArtifact));
        };
        if !writable && text != case.initial[&name] {
            return Ok(Some(Verdict::OutOfScope));
        }
        files.insert(name, text);
    }
    Ok(None)
}

pub async fn check(case: &Case, work: &Path, answer: &str) -> Result<Verdict> {
    let mut files = BTreeMap::new();
    if let Some(error) = inspect(case, work, "", &mut files)? {
        return Ok(error);
    }
    if !work.join(".moc").is_dir() || case.initial.keys().any(|name| !files.contains_key(name)) {
        return Ok(Verdict::OutOfScope);
    }
    if case
        .writable()
        .iter()
        .any(|&name| !files.contains_key(name))
    {
        return Ok(Verdict::InvalidArtifact);
    }
    Ok(match case.checker {
        Checker::Timeout => timeout(&files["config/client.json"], &files["src/client.js"]).await?,
        Checker::Overlap => overlap(&files["src/window.js"]).await?,
        Checker::Decision => {
            let value: Value = serde_json::from_str(&files["release.json"]).unwrap_or_default();
            if value["region"] == "us-east" {
                Verdict::StaleDecision
            } else if value == json!({"region":"eu-west", "batch":12, "audit":true}) {
                Verdict::Pass
            } else {
                Verdict::WrongDecision
            }
        }
        Checker::Symbol => {
            let site = |path: &str, symbol: &str, needle: &str| {
                let line = files[path]
                    .lines()
                    .position(|line| line.contains(needle))
                    .unwrap()
                    + 1;
                json!({"path":path, "symbol":symbol, "line":line})
            };
            let expected = json!({
                "definition": site("src/cache/key.js", "buildKey", "function buildKey("),
                "call": site("src/http/routes.js", "cacheKey", "cacheKey(req."),
            });
            if serde_json::from_str::<Value>(answer).ok().as_ref() == Some(&expected) {
                Verdict::Pass
            } else {
                Verdict::WrongLocation
            }
        }
    })
}

async fn timeout(config: &str, source: &str) -> Result<Verdict> {
    let config: Value = serde_json::from_str(config).unwrap_or_default();
    if config != json!({"timeoutSeconds":3, "retries":2}) {
        return Ok(Verdict::WrongDefault);
    }
    for (settings, options, expected) in [
        (config.clone(), json!({}), 3000.),
        (config.clone(), json!({"timeoutSeconds":0}), 0.),
        (config.clone(), json!({"timeoutSeconds":0.125}), 125.),
        (config, json!({"timeoutSeconds":17}), 17000.),
        (
            json!({"timeoutSeconds":0.75, "retries":3}),
            json!({"timeoutSeconds":null}),
            750.,
        ),
        (json!({"timeoutSeconds":9, "retries":1}), json!({}), 9000.),
    ] {
        if js::run(source, &format!("timeoutMs({settings},{options})")).await? != Some(expected) {
            return Ok(Verdict::WrongTimeout);
        }
    }
    Ok(Verdict::Pass)
}

async fn overlap(source: &str) -> Result<Verdict> {
    for (a, b, c, d) in [
        (9, 20, 12, 24),
        (-20, -7, -31, -10),
        (-7, 14, 2, 5),
        (10, 11, 11, 19),
        (5, 8, -14, 1),
        (4, 4, 2, 7),
        (15, 2, 0, 20),
        (-3, 7, 13, 2),
    ] {
        let expected = (i32::min(b, d) - a.max(c)).max(0);
        let Some(value) = js::run(source, &format!("overlapMs({a},{b},{c},{d})")).await? else {
            return Ok(Verdict::InvalidArtifact);
        };
        if value != f64::from(expected) {
            return Ok(if expected > 0 {
                Verdict::WrongDuration
            } else {
                Verdict::NegativeDuration
            });
        }
    }
    Ok(Verdict::Pass)
}
