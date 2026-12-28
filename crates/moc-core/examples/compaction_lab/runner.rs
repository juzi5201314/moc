//! 固定模型、工作进度和提示。每份交接重新导入原文，每次续做只复制同一份冻结快照。

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use moc_core::sandbox::SandboxSupport;
use moc_core::session::entries::{Entry, SessionOrigin};
use moc_core::session::store::{SessionFile, SessionStore};
use moc_core::{Core, CoreConfig, ResolvedModel};
use moc_protocol::methods::{SessionEngine, SessionPermission};
use serde::{Deserialize, Serialize};
use serde_json::json;
use xxhash_rust::xxh3::Xxh3;

use crate::driver::{Kind, Session, Task};
use crate::scenario::{Policy, Suite};
use crate::{report, save, snapshot};

pub struct Options {
    model: String,
    config: PathBuf,
    output: PathBuf,
    job: Job,
}

enum Job {
    Run {
        case: String,
        suite: Option<PathBuf>,
        plan: Plan,
    },
    Probe {
        snapshot: PathBuf,
        kind: Kind,
        question: String,
    },
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Plan {
    pub baseline: String,
    pub candidate: String,
    pub generations: usize,
    pub attempts: usize,
    pub probes: bool,
}

impl Options {
    pub fn parse(command: &str, mut args: impl Iterator<Item = String>) -> Result<Self> {
        let mut flags = BTreeMap::new();
        let mut probes = false;
        while let Some(flag) = args.next() {
            if flag == "--probes" && command == "run" {
                probes = true;
                continue;
            }
            let value = args
                .next()
                .filter(|value| !value.trim().is_empty() && !value.starts_with("--"))
                .with_context(|| format!("{flag} 缺少参数"))?;
            ensure!(flags.insert(flag, value).is_none(), "选项重复");
        }
        let model = flags
            .remove("--model")
            .context("请在本次运行时通过 --model 指定模型")?;
        let output = flags.remove("--output").context("缺少 --output")?.into();
        let config = flags
            .remove("--config")
            .map(PathBuf::from)
            .unwrap_or_else(|| CoreConfig::default().home.join("config.toml"));
        let job = if command == "probe" {
            let kind = match flags.remove("--mode").as_deref() {
                Some("direct") => Kind::Direct,
                Some("retrieval") => Kind::Retrieval,
                _ => bail!("请用 --mode 指定 direct 或 retrieval"),
            };
            Job::Probe {
                snapshot: flags
                    .remove("--snapshot")
                    .context("缺少 --snapshot")?
                    .into(),
                question: flags.remove("--question").context("缺少 --question")?,
                kind,
            }
        } else {
            let plan = Plan {
                baseline: flags.remove("--baseline").unwrap_or_else(|| "moc".into()),
                candidate: flags.remove("--candidate").unwrap_or_else(|| "eocc".into()),
                generations: flags
                    .remove("--generations")
                    .map(|v| v.parse())
                    .transpose()?
                    .unwrap_or(3),
                attempts: flags
                    .remove("--attempts")
                    .map(|v| v.parse())
                    .transpose()?
                    .unwrap_or(3),
                probes,
            };
            ensure!(
                plan.generations > 0 && plan.attempts > 0,
                "生成和续做次数必须为正"
            );
            for method in [&plan.baseline, &plan.candidate] {
                serde_json::from_value::<moc_core::config::CompactionMethod>(json!(method))?;
            }
            Job::Run {
                case: flags
                    .remove("--case")
                    .context("请用 --case 指定场景名或 all")?,
                suite: flags.remove("--suite").map(PathBuf::from),
                plan,
            }
        };
        if let Some(flag) = flags.keys().next() {
            bail!("未知参数：{flag}");
        }
        Ok(Self {
            model,
            config,
            output,
            job,
        })
    }
}

#[derive(Serialize, Deserialize)]
pub struct Manifest {
    pub plan: Plan,
    pub model: String,
    pub protocol: moc_llm::Protocol,
    pub context_window: u64,
    pub reasoning: String,
    pub policy: Policy,
    pub raw_http_recorded: bool,
    pub binary_xxh3: String,
    pub config_xxh3: String,
    pub suite_xxh3: String,
    pub corpus_xxh3: BTreeMap<String, String>,
}

pub fn digest(path: &Path) -> Result<String> {
    let mut hasher = Xxh3::new();
    let mut file = BufReader::new(File::open(path)?);
    loop {
        let bytes = file.fill_buf()?;
        if bytes.is_empty() {
            break;
        }
        hasher.update(bytes);
        let len = bytes.len();
        file.consume(len);
    }
    Ok(format!("{:032x}", hasher.digest128()))
}

fn isolated_config(config: &Path, selector: &str) -> Result<toml::Value> {
    let provider = selector
        .split_once('/')
        .context("需要供应商/模型[:等级]")?
        .0;
    let user: toml::Value = toml::from_str(&fs::read_to_string(config)?)
        .map_err(|_| anyhow::anyhow!("无法解析供应商配置 {}", config.display()))?;
    let selected = user
        .get("providers")
        .and_then(|v| v.get(provider))
        .context("配置中没有指定的供应商")?;
    // 只导入指定供应商及模型缺省值；用户的工具授权、插件、项目提示等不能进入实验。
    let mut settings = toml::Value::try_from(json!({
        "models":{"roles":{"title":"local", "explore":"none", "browser":"none"}},
        "mcp":{"enabled":false}, "plugins":{"enabled":false}, "skills":{"enabled":false},
        "context_files":{"enabled":false}, "web_fetch":{"enabled":false},
        "tools":{"browser":{"enabled":false}, "report":{"enabled":false}},
        "session":{"compress":false, "retention":{"enabled":false}},
        "sandbox":{"default_mode":"workspace_only", "on_denied":"deny", "network":false,
                   "allow_unsandboxed":false, "extra_read_paths":[], "deny_write_paths":[]},
        "compaction":{"enabled":true, "auto":false,"auto_continue":false, "method":"moc"},
    }))?;
    let table = settings.as_table_mut().unwrap();
    table.insert(
        "providers".into(),
        toml::Value::Table([(provider.into(), selected.clone())].into_iter().collect()),
    );
    if let Some(defaults) = user.get("defaults") {
        table.insert("defaults".into(), defaults.clone());
    }
    Ok(settings)
}

fn runtime(root: &Path) -> Result<CoreConfig> {
    let cwd = root.join("work");
    let home = root.join("home");
    fs::create_dir(&cwd)?;
    // Linux 沙盒需要打开禁写目标才能挂载只读遮罩。这里只创建实验临时目录。
    fs::create_dir(cwd.join(".moc"))?;
    fs::create_dir(&home)?;
    Ok(CoreConfig {
        cwd,
        home,
        user_home: Some(root.join("user")),
        session_dir: Some(root.join("sessions")),
        ..CoreConfig::default()
    })
}

struct Experiment {
    settings: toml::Value,
    support: SandboxSupport,
    model: ResolvedModel,
    policy: Policy,
}

impl Experiment {
    async fn prepare(
        config: &Path,
        selector: &str,
        policy: Policy,
        support: SandboxSupport,
    ) -> Result<Self> {
        let mut settings = isolated_config(config, selector)?;
        let tmp = tempfile::tempdir()?;
        let core = Core::new_with_settings(
            runtime(tmp.path())?,
            support.clone(),
            Some(settings.clone()),
        )?;
        let model = core.config_snapshot().resolve_model(selector)?;
        core.shutdown().await;
        ensure!(
            model.fusion.is_none() && !model.image_gen,
            "仅支持单一对话模型"
        );
        ensure!(
            model.max_output_tokens >= policy.max_output_tokens,
            "场景输出上限超过模型配置，请使用匹配的场景或模型"
        );
        let models = settings["providers"][&model.provider_id]
            .get_mut("models")
            .and_then(toml::Value::as_table_mut)
            .context("供应商缺少模型表")?;
        models.retain(|id, _| id == model.model_id);
        let selected = models
            .get_mut(&model.model_id)
            .and_then(toml::Value::as_table_mut)
            .context("配置中缺少指定模型的参数表")?;
        selected.insert(
            "max_output_tokens".into(),
            i64::from(policy.max_output_tokens).into(),
        );
        Ok(Self {
            settings,
            support,
            model,
            policy,
        })
    }

    async fn execute(
        &self,
        initial: &BTreeMap<String, String>,
        output: &Path,
        task: Task<'_>,
    ) -> Result<()> {
        // 随机临时路径避免通过 cwd 泄露题名、组别或其他试次的位置。
        let tmp = tempfile::tempdir()?;
        let boot = runtime(tmp.path())?;
        for (name, text) in initial {
            let path = boot.cwd.join(name);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, text)?;
        }
        let mut settings = self.settings.clone();
        settings["sandbox"]["deny_write_paths"] = toml::Value::try_from([boot.cwd.join(".moc")])?;
        let id = moc_core::ids::session_id();
        let session_dir = boot
            .session_dir
            .clone()
            .expect("runtime 始终指定独立的会话目录");
        let paths = SessionStore::new(&session_dir).paths_for(&boot.cwd, &id, 0);
        let session = Session {
            id,
            paths,
            session_dir,
            model: &self.model.selector,
            policy: &self.policy,
            output,
        };
        fs::create_dir_all(output)?;
        match task {
            Task::History { method, .. } => {
                if let Some(method) = method {
                    settings["compaction"]["method"] = method.into();
                }
                let mut header = Entry::header(
                    session.id.clone(),
                    boot.cwd.to_string_lossy().into_owned(),
                    session.model.into(),
                    SessionEngine::Standard,
                    SessionPermission::WorkspaceOnly,
                    SessionOrigin::root(),
                    "上下文压缩实验".into(),
                    0,
                );
                if let Entry::Header { id, .. } = &mut header {
                    *id = "lab-header".into();
                }
                SessionFile::create_with_header(&session.paths.transcript, &header).await?;
            }
            Task::Prompt { snapshot, kind, .. } => {
                // 禁止在续做时触发溢出压缩，尤其不能把原文对照变成另一份交接。
                settings["compaction"]["enabled"] = false.into();
                snapshot::fork(snapshot, &session, &boot.cwd, kind)?;
                if kind == Kind::Retrieval {
                    let mut readable = vec![session.paths.transcript.clone()];
                    let archive = session.paths.compaction();
                    if archive.is_dir() {
                        readable.push(archive);
                    }
                    settings["sandbox"]["extra_read_paths"] = toml::Value::try_from(readable)?;
                }
            }
        }
        let work = boot.cwd.clone();
        let core = Core::new_with_settings(boot, self.support.clone(), Some(settings))?;
        let outcome = session.execute(core, task).await;
        if matches!(task, Task::Prompt { .. }) {
            snapshot::copy_tree(&work, &output.join("work"))?;
        }
        outcome
    }
}

impl Plan {
    pub fn groups(&self) -> [(&'static str, Option<&str>, usize); 3] {
        [
            ("original", None, 1),
            ("baseline", Some(&self.baseline), self.generations),
            ("candidate", Some(&self.candidate), self.generations),
        ]
    }

    pub fn prompts(&self) -> impl Iterator<Item = (String, Kind)> {
        (1..=self.attempts)
            .map(|i| (format!("delivery-{i:02}"), Kind::Delivery))
            .chain(
                [
                    ("direct".into(), Kind::Direct),
                    ("retrieval".into(), Kind::Retrieval),
                ]
                .into_iter()
                .filter(|_| self.probes),
            )
    }
}

fn create_root(output: &Path) -> Result<PathBuf> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(output)
        .context("输出目录必须是尚不存在的新目录")?;
    Ok(output.canonicalize()?)
}

pub async fn run(options: Options, support: SandboxSupport) -> Result<()> {
    let Options {
        config,
        model,
        output,
        job,
    } = options;
    let (case_id, suite, plan) = match job {
        Job::Probe {
            snapshot,
            kind,
            question,
        } => {
            let policy = Suite::parse(include_bytes!("scenarios.json"))?.policy;
            let experiment = Experiment::prepare(&config, &model, policy, support).await?;
            let root = create_root(&output)?;
            let task = Task::Prompt {
                snapshot: &snapshot,
                kind,
                text: &question,
            };
            return experiment.execute(&BTreeMap::new(), &root, task).await;
        }
        Job::Run { case, suite, plan } => (case, suite, plan),
    };
    let mut suite = match suite {
        Some(path) => Suite::parse(&fs::read(path)?)?,
        None => Suite::parse(include_bytes!("scenarios.json"))?,
    };
    suite
        .cases
        .retain(|case| case_id == "all" || case_id == case.id);
    ensure!(!suite.cases.is_empty(), "没有匹配的场景：{case_id}");
    let experiment = Experiment::prepare(&config, &model, suite.policy.clone(), support).await?;
    let root = create_root(&output)?;
    save(root.join("suite.json"), &suite)?;
    let model = &experiment.model;
    let mut corpus_xxh3 = BTreeMap::new();
    for case in &suite.cases {
        let dir = root.join(&case.id);
        fs::create_dir(&dir)?;
        let corpus = dir.join("corpus.jsonl");
        case.corpus(File::create(&corpus)?)?;
        corpus_xxh3.insert(case.id.clone(), digest(&corpus)?);
    }
    let manifest = Manifest {
        model: model.selector.clone(),
        protocol: model.llm.protocol,
        context_window: model.context_window,
        reasoning: model.thinking_level.as_str().into(),
        policy: suite.policy.clone(),
        raw_http_recorded: false,
        plan,
        binary_xxh3: digest(&std::env::current_exe()?)?,
        config_xxh3: format!(
            "{:032x}",
            xxhash_rust::xxh3::xxh3_128(toml::to_string(&experiment.settings)?.as_bytes())
        ),
        suite_xxh3: digest(&root.join("suite.json"))?,
        corpus_xxh3,
    };
    save(root.join("manifest.json"), &manifest)?;
    let plan = &manifest.plan;
    for case in &suite.cases {
        let corpus = root.join(&case.id).join("corpus.jsonl");
        for (group, method, generations) in plan.groups() {
            for n in 1..=generations {
                let name = format!("{}/{group}/{n:02}", case.id);
                let dir = root.join(&name);
                let handoff = dir.join("handoff");
                let task = Task::History {
                    corpus: &corpus,
                    method,
                };
                eprintln!("生成交接：{name}");
                let result = experiment.execute(&case.initial, &handoff, task).await;
                if let Err(error) = result {
                    fs::create_dir_all(&handoff)?;
                    save(
                        handoff.join("error.json"),
                        &json!({"error":format!("{error:#}")}),
                    )?;
                    eprintln!("交接失败：{name}，已记录错误");
                    continue;
                }
                let source = if method.is_none() {
                    handoff
                } else {
                    handoff.join(format!("round-{:02}", case.history.len()))
                };
                let snapshot = source.join("post-session.jsonl");
                for (probe, kind) in plan.prompts() {
                    let output = dir.join(&probe);
                    eprintln!("独立续做：{name}/{probe}");
                    let text = if kind == Kind::Delivery {
                        &case.request
                    } else {
                        &case.question
                    };
                    let task = Task::Prompt {
                        snapshot: &snapshot,
                        kind,
                        text,
                    };
                    if let Err(error) = experiment.execute(&case.initial, &output, task).await {
                        fs::create_dir_all(&output)?;
                        save(
                            output.join("error.json"),
                            &json!({"error":format!("{error:#}")}),
                        )?;
                        eprintln!("续做失败：{name}/{probe}，已记录错误");
                    }
                }
            }
        }
    }
    report::generate(&root)
}
