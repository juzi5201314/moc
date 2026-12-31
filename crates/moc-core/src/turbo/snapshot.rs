//! 文件内容只存一份。组基线、候选和验收都用相同的相对路径及内容指纹。
use super::{Result, error};
use crate::worktree::{
    reflink,
    turbo::{checked, git},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Blob {
    pub hash: String,
    pub mode: u32,
    pub link: bool,
}

pub(crate) type Image = BTreeMap<String, Blob>;
pub(crate) type Patch = BTreeMap<String, (Option<Blob>, Option<Blob>)>;

pub(crate) fn delta(base: &Image, image: &Image) -> Patch {
    base.keys()
        .chain(image.keys().filter(|p| !base.contains_key(*p)))
        .filter_map(|p| {
            let (a, b) = (base.get(p), image.get(p));
            (a != b).then(|| (p.clone(), (a.cloned(), b.cloned())))
        })
        .collect()
}

pub(crate) fn fingerprint(value: &impl Serialize) -> Result<String> {
    Ok(hash(&serde_json::to_vec(value).map_err(error)?))
}

fn hash(bytes: &[u8]) -> String {
    format!("{:032x}", xxhash_rust::xxh3::xxh3_128(bytes))
}

#[derive(Clone)]
pub(crate) struct Store {
    pub dir: PathBuf,
    pub denied: Vec<PathBuf>,
    pub scope: PathBuf,
    pub exclude_env: bool,
}

pub(crate) fn safe_path(root: &Path, rel: &str) -> Result<PathBuf> {
    let mut path = root.to_owned();
    if rel.is_empty() || root.canonicalize()? != root {
        return Err(error("无法核实目录"));
    }
    let mut iter = Path::new(rel).components().peekable();
    while let Some(part) = iter.next() {
        let Component::Normal(name) = part else {
            return Err(error("路径越界"));
        };
        if name.eq_ignore_ascii_case(".git") {
            return Err(error("禁止修改 Git 元数据"));
        }
        path.push(name);
        if iter.peek().is_some() {
            match fs::symlink_metadata(&path) {
                Ok(m) if m.is_dir() => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                _ => return Err(error(format!("上级路径已改变：{rel}"))),
            }
        }
    }
    Ok(path)
}

fn check_link(root: &Path, path: &Path, target: &Path) -> Result<()> {
    let mut dir = path.parent().unwrap().to_owned();
    for part in target.components() {
        match part {
            Component::Normal(name) if !name.eq_ignore_ascii_case(".git") => dir.push(name),
            Component::ParentDir if dir != root => {
                dir.pop();
            }
            Component::CurDir => (),
            _ => return Err(error("链接越界")),
        }
    }
    if dir.starts_with(root) {
        return Ok(());
    }
    Err(error(format!("不支持外部链接：{}", path.display())))
}

#[cfg(unix)]
pub(super) fn set_mode(file: &fs::File, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(mode & 0o777))?;
    Ok(())
}
#[cfg(not(unix))]
pub(super) fn set_mode(_: &fs::File, _: u32) -> Result<()> {
    Ok(())
}

async fn listing(root: &Path, scope: &Path, include_unignored: bool) -> Result<BTreeSet<String>> {
    let tracked = checked(root, &["ls-files", "-z", "--stage"]).await?;
    let others = checked(root, &["ls-files", "-z", "--others", "--exclude-standard"]).await?;
    let mut paths = BTreeSet::new();
    for entry in tracked.split_terminator('\0') {
        let (mode, path) = entry
            .split_once('\t')
            .ok_or_else(|| error("无效的 Git 清单"))?;
        if mode.starts_with("160000") || !mode.ends_with(" 0") {
            return Err(error(format!("不支持子模块或未解决的冲突：{path}")));
        }
        if !Path::new(path).starts_with(scope) {
            continue;
        }
        paths.insert(path.to_owned());
    }
    for path in others.split_terminator('\0') {
        if !Path::new(path).starts_with(scope) {
            continue;
        }
        if path.ends_with('/') {
            return Err(error(format!("不支持嵌套仓库：{path}")));
        }
        if include_unignored
            || !path.split('/').any(|s| {
                matches!(
                    s,
                    "target" | "node_modules" | "__pycache__" | ".venv" | ".pytest_cache"
                )
            })
        {
            paths.insert(path.to_owned());
        }
    }
    Ok(paths)
}

impl Store {
    pub fn new(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir.join("objects"))?;
        Self::open(dir)
    }
    pub fn open(dir: &Path) -> Result<Self> {
        let dir = dir.canonicalize()?;
        if !fs::symlink_metadata(dir.join("objects"))?.is_dir() {
            return Err(error("任务内容目录已变化"));
        }
        Ok(Self {
            dir,
            denied: Vec::new(),
            exclude_env: false,
            scope: PathBuf::new(),
        })
    }

    fn object(&self, id: &str) -> Result<PathBuf> {
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(error("无效的内容指纹"));
        }
        Ok(self.dir.join("objects").join(id))
    }

    pub fn put(&self, bytes: &[u8], source: Option<&Path>) -> Result<String> {
        let id = hash(bytes);
        let path = self.object(&id)?;
        if !path.try_exists()? {
            let dir = path.parent().unwrap();
            let mut temp = tempfile::NamedTempFile::new_in(dir)?;
            if let Some(source) = source {
                let copy = temp.path().with_extension("cow");
                if reflink::cow_clone_path(source, &copy).unwrap_or(false) {
                    let copy = tempfile::TempPath::try_from_path(copy)?;
                    if fs::read(&copy)? != bytes {
                        return Err(error("采集时源文件发生变化"));
                    }
                    fs::File::open(&copy)?.sync_all()?;
                    copy.persist(&path).map_err(|e| e.error)?;
                    return Ok(id);
                }
                let _ = fs::remove_file(copy);
            }
            temp.write_all(bytes)?;
            temp.as_file().sync_all()?;
            temp.persist(&path).map_err(|e| e.error)?;
        }
        Ok(id)
    }

    pub fn bytes(&self, b: &Blob) -> Result<Vec<u8>> {
        let bytes = fs::read(self.object(&b.hash)?)?;
        if hash(&bytes) != b.hash {
            return Err(error("内容指纹不符"));
        }
        Ok(bytes)
    }

    pub fn read(&self, root: &Path, rel: &str) -> Result<Option<Blob>> {
        if !Path::new(rel).starts_with(&self.scope) {
            return Err(error("文件超出会话目录"));
        }
        if self.denied.iter().any(|p| Path::new(rel).starts_with(p)) {
            return Err(error(format!("路径不可读：{rel}")));
        }
        let file = safe_path(root, rel)?;
        let meta = match fs::symlink_metadata(&file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            v => v?,
        };
        if meta.is_symlink() {
            let target = fs::read_link(&file)?;
            check_link(&root.join(&self.scope), &file, &target)?;
            if let Ok(resolved) = file.canonicalize()
                && (!resolved.starts_with(root.join(&self.scope))
                    || self
                        .denied
                        .iter()
                        .any(|p| resolved.starts_with(root.join(p))))
            {
                return Err(error(format!("链接指向未授权文件：{rel}")));
            }
            let hash = self.put(
                target
                    .to_str()
                    .ok_or_else(|| error("非 UTF-8 链接"))?
                    .as_bytes(),
                None,
            )?;
            return Ok(Some(Blob {
                hash,
                mode: 0,
                link: true,
            }));
        }
        if !meta.is_file() {
            return Err(error(format!("不是普通文件：{rel}")));
        }
        #[cfg(unix)]
        let mode = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o777;
        #[cfg(not(unix))]
        let mode = 0;
        let hash = self.put(&fs::read(&file)?, Some(&file))?;
        Ok(Some(Blob {
            hash,
            mode,
            link: false,
        }))
    }

    fn include(&self, rel: &str) -> bool {
        !self.exclude_env || !rel.split('/').any(|name| name.eq_ignore_ascii_case(".env"))
    }
    pub async fn capture(&self, root: &Path, base: Option<&Image>) -> Result<Image> {
        let list = listing(root, &self.scope, self.exclude_env).await?;
        let mut names = list.clone();
        if let Some(base) = base {
            names.extend(base.keys().cloned());
        }
        let store = self.clone();
        let path = root.to_owned();
        let image = tokio::task::spawn_blocking(move || -> Result<Image> {
            let mut files = Image::new();
            for rel in &names {
                if !store.include(rel) {
                    continue;
                }
                if let Some(blob) = store.read(&path, rel)? {
                    files.insert(rel.clone(), blob);
                }
            }
            for rel in &names {
                if !store.include(rel) {
                    continue;
                }
                if store.read(&path, rel)?.as_ref() != files.get(rel) {
                    return Err(error(format!("采集时文件发生变化：{rel}")));
                }
            }
            super::sync_dir(&store.dir.join("objects"))?;
            Ok(files)
        })
        .await
        .map_err(error)??;
        if listing(root, &self.scope, self.exclude_env).await? != list {
            return Err(error("采集时文件清单发生变化"));
        }
        Ok(image)
    }

    pub fn materialize(&self, image: &Image, root: &Path) -> Result<()> {
        for (rel, b) in image {
            let path = safe_path(root, rel)?;
            if fs::symlink_metadata(&path).is_ok() {
                return Err(error(format!("目标已存在：{rel}")));
            }
            fs::create_dir_all(path.parent().unwrap())?;
            if b.link {
                let target = PathBuf::from(String::from_utf8(self.bytes(b)?).map_err(error)?);
                check_link(&root.join(&self.scope), &path, &target)?;
                reflink::create_link(&target, &path)?;
            } else {
                reflink::copy_file_prefer_cow(&self.object(&b.hash)?, &path)?;
                set_mode(&fs::File::open(&path)?, b.mode)?;
            }
        }
        Ok(())
    }

    pub async fn apply(&self, image: &mut Image, patch: &Patch) -> Result<()> {
        self.merge(image, patch, false).await.map(|_| ())
    }

    /// 只有相互协作的内部增量可以交给整合者；用户目录漂移始终严格拒绝冲突。
    pub fn text(&self, b: &Blob) -> Result<String> {
        let bytes = self.bytes(b)?;
        if b.link || bytes.contains(&0) {
            return Err(error("不能整合链接或二进制内容"));
        }
        String::from_utf8(bytes).map_err(error)
    }

    pub async fn merge(
        &self,
        image: &mut Image,
        patch: &Patch,
        internal: bool,
    ) -> Result<Vec<String>> {
        let mut conflicts = Vec::new();
        for (path, (base, new)) in patch {
            let current = image.get(path);
            if current == new.as_ref() {
                continue;
            }
            let next = if current == base.as_ref() {
                new.clone()
            } else {
                let conflict = || error(format!("合并冲突：{path}"));
                let (Some(u), Some(w)) = (current, new) else {
                    return Err(conflict());
                };
                let empty;
                let s = if let Some(s) = base {
                    s
                } else if internal {
                    empty = Blob {
                        hash: self.put(&[], None)?,
                        mode: u.mode,
                        link: false,
                    };
                    &empty
                } else {
                    return Err(conflict());
                };
                let mode = if u.mode == s.mode {
                    w.mode
                } else if w.mode == s.mode || u.mode == w.mode {
                    u.mode
                } else {
                    return Err(conflict());
                };
                for file in [u, s, w] {
                    self.text(file).map_err(|_| conflict())?;
                }
                let out = git(
                    &self.dir.join("objects"),
                    &[
                        "merge-file",
                        "--diff3",
                        "-L",
                        "current",
                        "-L",
                        "base",
                        "-L",
                        "incoming",
                        "-p",
                        "--",
                        &u.hash,
                        &s.hash,
                        &w.hash,
                    ],
                )
                .await?;
                if !out.success {
                    if !internal || !matches!(out.code, Some(1..=127)) {
                        return Err(conflict());
                    }
                    conflicts.push(path.clone());
                }
                Some(Blob {
                    hash: self.put(&out.stdout, None)?,
                    mode,
                    link: false,
                })
            };
            if let Some(next) = next {
                image.insert(path.clone(), next);
            } else {
                image.remove(path);
            }
        }
        Ok(conflicts)
    }
}
