//! 取证只接受宿主从实际动作提取的对象；不给审批方开放路径或工具。
use super::{Access, Binding, Scope, ToolCtx};
use serde_json::{Value, json};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, PartialEq)]
pub(super) struct Target {
    path: PathBuf,
    resolved: PathBuf,
    identity: (u64, u64),
}
fn identity(_path: &Path, m: &fs::Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((m.dev(), m.ino()))
    }
    #[cfg(windows)]
    {
        let (device, inode, _) = crate::sandbox::windows::identity(_path).ok()?;
        Some((device, inode))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = m;
        None
    }
}
impl Target {
    fn capture(path: &Path) -> Option<Self> {
        let mut parent = path;
        loop {
            match parent.canonicalize() {
                Ok(resolved) => {
                    return Some(Self {
                        path: path.into(),
                        identity: identity(&resolved, &resolved.symlink_metadata().ok()?)?,
                        resolved,
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => parent = parent.parent()?,
                _ => return None,
            }
        }
    }
    pub fn valid(&self) -> bool {
        Self::capture(&self.path).as_ref() == Some(self)
    }
}

pub(super) struct Script {
    target: Target,
    bytes: Vec<u8>,
}
impl Script {
    pub fn read(path: &Path) -> Option<Self> {
        let target = Target::capture(path)?;
        if target.resolved != path || !path.symlink_metadata().ok()?.is_file() {
            return None;
        }
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options.open(path).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || identity(path, &meta)? != target.identity || meta.len() > 65536 {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(65537).read_to_end(&mut bytes).ok()?;
        (bytes.len() <= 65536 && target.valid()).then_some(Self { target, bytes })
    }
    pub fn valid(&self) -> bool {
        Self::read(&self.target.path)
            .is_some_and(|s| s.target == self.target && s.bytes == self.bytes)
    }
}

pub(super) fn sensitive(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        ".env",
        ".ssh",
        ".aws",
        ".gnupg",
        "credentials",
        ".netrc",
        ".npmrc",
        ".pem",
        "id_rsa",
        "id_ed25519",
        "keychain",
        ".kube",
        "/secrets/",
        ".p12",
        ".pfx",
        "auth.json",
        "token.json",
        "password",
        "secrets.",
        "private_key",
        "service-account",
    ]
    .iter()
    .any(|s| lower.contains(s))
}

// 关键动作不能脱敏后继续批准。可选材料按整段舍弃，避免多行密钥只掩掉首行。
pub(super) fn secret(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "authorization:",
        "bearer ",
        "private key-----",
        "sk-",
        "ghp_",
        "github_pat_",
        "akia",
        "xoxb-",
        "password=",
        "passwd=",
        "token=",
        "api_key=",
        "apikey=",
        "api-key:",
        "cookie:",
        "client_secret",
        "--password ",
        "--token ",
        "access_key_id",
        "\"password\"",
        "\"token\"",
        "\"api_key\"",
        "secret=",
        "api-key=",
        "api_key:",
        "api-key ",
        "password:",
        "access_token",
        "secret_key",
        "x-api-key",
        "--password=",
        "--token=",
        "token:",
        "authorization=",
        "ssh-rsa ",
        "ssh-ed25519 ",
    ]
    .iter()
    .any(|s| lower.contains(s))
        || lower
            .split_whitespace()
            .any(|s| s.contains("://") && s.contains('@'))
        || text
            .split(|c: char| !c.is_ascii_alphanumeric() && !"+/_=-".contains(c))
            .any(|s| {
                s.len() >= 32
                    && !s.contains('/')
                    && s.bytes().any(|b| b.is_ascii_digit())
                    && s.bytes().any(|b| b.is_ascii_alphabetic())
            })
}

pub(super) struct Material {
    pub action: Value,
    pub evidence: serde_json::Map<String, Value>,
    pub full: bool,
    pub credentials: bool,
    pub opaque: bool,
}

/// 仅提取直接执行的静态脚本，不将 echo 的参数或复合命令里的任意路径当作脚本。
fn direct_script(command: &str) -> Option<String> {
    use moc_bash_guard::syntax::{self, Cmd};
    let tree = syntax::tree(command)?;
    let [item] = tree.items.as_slice() else {
        return None;
    };
    let [(_, pipe)] = item.chain.as_slice() else {
        return None;
    };
    let [Cmd::Simple(simple)] = pipe.commands.as_slice() else {
        return None;
    };
    let (first, args) = simple.argv.split_first()?;
    let program = first.value.as_deref()?;
    let word = match program.rsplit('/').next()? {
        "sh" | "bash" | "zsh" | "python" | "python3" | "node" | "deno" | "pwsh" => args.first()?,
        _ if program.contains('/') => first,
        _ => return None,
    };
    word.value
        .clone()
        .filter(|path| !word.glob && !path.starts_with('-'))
}
impl Material {
    pub fn build(
        ctx: &ToolCtx,
        scope: Scope<'_>,
        name: &str,
        binding: &mut Binding,
    ) -> Option<Self> {
        let args = &ctx.op.approval.args;
        let policy = ctx.sandbox_policy();
        let mut evidence = serde_json::Map::new();
        let mut targets = Vec::new();
        let mut target = |path: &Path, access: Access| -> Option<()> {
            let t = Target::capture(path)?;
            if targets.len() < 3
                && matches!(
                    policy.check(path, Access::Read),
                    crate::sandbox::Decision::Allow
                )
                && !sensitive(path.to_str()?)
            {
                evidence.insert(
                    format!("target{}", targets.len()),
                    json!({"path":path,"exists":path.exists(),"directory":path.is_dir()}),
                );
            }
            targets.push(json!({"path":path,"resolved_or_existing_parent":t.resolved,"access":format!("{access:?}")}));
            binding.targets.push(t);
            Some(())
        };
        let mut mode = ctx.permission;
        let mut retry = Value::Null;
        match scope {
            Scope::Paths(paths, access) => {
                for path in paths {
                    target(path, access)?;
                }
            }
            Scope::Directories(grants) => {
                for g in grants {
                    target(&g.directory.path, g.access)?;
                }
            }
            Scope::Rerun(f) => {
                let s = &f.snapshot;
                target(&s.grant.directory.path, s.grant.access)?;
                retry = json!({"exited":f.code,"reason":format!("{:?}",f.reason),"target":s.target,"rollback":false,"rerun_once":true});
            }
            Scope::Dangerous => (),
            Scope::Elevate(to) => mode = to,
        }
        let mut action = json!({"tool":name,"from":ctx.permission.as_str(),"to":mode.as_str(),"targets":targets,"retry":retry,"workspace":ctx.cwd});
        let mut opaque = false;
        if name == "bash" {
            let command = args["command"].as_str()?;
            let cwd = crate::tools::bash::resolve_cwd(&ctx.cwd, args["cwd"].as_str()).ok()?;
            binding.targets.push(Target::capture(&cwd)?);
            action["cwd"] = json!(cwd);
            action["shell"] = json!(format!("{:?}", ctx.command_shell().ok()?.kind));
            action["command"] = json!(command);
            for key in ["async", "lifecycle", "pty", "timeout_secs"] {
                action[key] = args[key].clone();
            }
            action["environment_keys"] = json!(
                args["env"]
                    .as_object()
                    .map(|map| map.keys().collect::<Vec<_>>())
            );
            action["has_stdin"] = json!(!args["stdin"].is_null());
            opaque =
                !args["stdin"].is_null() || args["env"].as_object().is_some_and(|m| !m.is_empty());
            for word in direct_script(command).into_iter() {
                let path = cwd.join(word);
                if !matches!(
                    path.extension().and_then(|x| x.to_str()),
                    Some("sh" | "bash" | "js" | "mjs" | "py" | "ps1" | "cmd" | "bat")
                ) {
                    continue;
                }
                if binding.scripts.len() == 3
                    || !path.starts_with(&ctx.cwd)
                    || sensitive(path.to_str()?)
                    || !matches!(
                        policy.check(&path, Access::Read),
                        crate::sandbox::Decision::Allow
                    )
                {
                    opaque = true;
                    continue;
                }
                let Some(script) = Script::read(&path) else {
                    opaque = true;
                    continue;
                };
                let text = std::str::from_utf8(&script.bytes).ok()?;
                if !secret(text) {
                    evidence.insert(format!("script{}",binding.scripts.len()),json!({"path":path,"excerpt":text.chars().take(1300).collect::<String>(),"truncated":text.chars().count()>1300}));
                }
                binding.scripts.push(Arc::new(script));
            }
        } else if name != "image_gen" {
            if matches!(name, "write" | "edit") && sensitive(&action.to_string()) {
                return None;
            }
            action["arguments"] = args.as_ref().clone();
        }
        let text = action.to_string();
        if secret(&text) {
            return None;
        }
        Some(Self {
            action,
            evidence,
            credentials: sensitive(&text),
            full: mode.is_unsandboxed(),
            opaque,
        })
    }
}
