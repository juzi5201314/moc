//! 工作树根和 Git 管理目录各自取证。不能以路径存在、目录名相同或 Git 认为干净作为删除依据。
use super::*;
use crate::turbo::snapshot::Blob;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Dir(u64, u64);

fn directory(path: &Path) -> Result<Dir> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || path.canonicalize()? != path {
        return Err(invalid());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(Dir(meta.dev(), meta.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, GetFileInformationByHandle,
        };
        let file = fs::File::options()
            .access_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        // 句柄由 file 持有；只有 API 成功后才能读取已初始化的缓冲。
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let info = unsafe { info.assume_init() };
        Ok(Dir(
            info.dwVolumeSerialNumber as u64,
            (info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64,
        ))
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err(invalid())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Identity {
    bucket: Dir,
    root: Dir,
    git: Dir,
}

impl Identity {
    pub fn read(row: &Registration) -> Result<Self> {
        Ok(Self {
            bucket: directory(row.path.parent().ok_or_else(invalid)?)?,
            root: directory(&row.path)?,
            git: directory(&owner(row)?.gitdir)?,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Storage {
    root: Dir,
    cache: Dir,
    objects: Dir,
}

impl Storage {
    pub fn read(dir: &Path) -> Result<Self> {
        Ok(Self {
            root: directory(dir)?,
            cache: directory(&dir.join("cache"))?,
            objects: directory(&dir.join("objects"))?,
        })
    }

    pub fn verify(&self, dir: &Path, removing: bool) -> Result<()> {
        if directory(dir)? != self.root {
            return Err(invalid());
        }
        for (sub, id) in [("objects", &self.objects), ("cache", &self.cache)] {
            let path = dir.join(sub);
            if removing
                && matches!(fs::symlink_metadata(&path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
            {
                continue;
            }
            if directory(&path)? != *id {
                return Err(CoreError::Session(format!(
                    "私有目录已替换：{}",
                    path.display()
                )));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum Entry {
    Directory(Dir),
    File(Blob),
}

type Files = BTreeMap<PathBuf, Entry>;

fn entry(path: &Path) -> Result<Entry> {
    let m = fs::symlink_metadata(path)?;
    if m.is_dir() {
        return Ok(Entry::Directory(directory(path)?));
    }
    let link = m.is_symlink();
    let (hash, mode) = if link {
        (
            xxhash_rust::xxh3::xxh3_128(
                fs::read_link(path)?
                    .to_str()
                    .ok_or_else(invalid)?
                    .as_bytes(),
            ),
            0,
        )
    } else if m.is_file() {
        #[cfg(unix)]
        let mode = std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o7777;
        #[cfg(not(unix))]
        let mode = 0;
        let mut file = fs::File::open(path)?;
        let mut digest = xxhash_rust::xxh3::Xxh3::new();
        let mut buf = [0u8; 32 * 1024];
        loop {
            let n = std::io::Read::read(&mut file, &mut buf)?;
            if n == 0 {
                break;
            }
            digest.update(&buf[..n]);
        }
        (digest.digest128(), mode)
    } else {
        return Err(invalid());
    };
    Ok(Entry::File(Blob {
        hash: format!("{hash:032x}"),
        mode,
        link,
    }))
}

fn scan(root: &Path) -> Result<Files> {
    let mut files = Files::new();
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        for file in fs::read_dir(dir)? {
            let path = file?.path();
            let rel = path.strip_prefix(root).map_err(|_| invalid())?.to_owned();
            if rel.to_str().is_none() || (rel != Path::new(".git") && rel.ends_with(".git")) {
                return Err(invalid());
            }
            let e = entry(&path)?;
            if matches!(e, Entry::Directory(_)) {
                dirs.push(path);
            }
            files.insert(rel, e);
        }
    }
    Ok(files)
}

/// 只登记本次成功克隆的依赖文件。额外的忽略文件、执行检查时修改过的依赖都不能据此删除。
pub(super) fn dependencies(root: &Path, scope: &Path, cloned: &[PathBuf]) -> Result<Image> {
    let mut image = Image::new();
    for path in cloned {
        let rel = scope.join(path);
        for (file, entry) in scan(&root.join(&rel))? {
            if let Entry::File(blob) = entry {
                let key = rel
                    .join(file)
                    .to_str()
                    .ok_or_else(invalid)?
                    .replace(std::path::MAIN_SEPARATOR, "/");
                image.insert(key, blob);
            }
        }
    }
    Ok(image)
}

fn check_metadata(git: &Files) -> Result<()> {
    if git.iter().any(|(p, e)| {
        matches!(e, Entry::File(b) if b.link)
            || p.extension().is_some_and(|s| s == "lock")
            || matches!(
                p.to_str(),
                Some(
                    "locked"
                        | "MERGE_HEAD"
                        | "CHERRY_PICK_HEAD"
                        | "REVERT_HEAD"
                        | "rebase-merge"
                        | "rebase-apply"
                        | "BISECT_LOG"
                        | "modules"
                )
            )
    }) {
        return Err(invalid());
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Manifest {
    identity: Identity,
    root: Files,
    git: Files,
    pub head: String,
    pub index: String,
}

impl Manifest {
    /// 已登记但目录先被移走（例如创建失败）。不能凭同名 gitdir 核销。
    pub fn missing_root(row: &Registration) -> Result<Self> {
        let o = owner(row)?;
        let identity = o.identity.clone().ok_or_else(invalid)?;
        if directory(&o.gitdir)? != identity.git
            || directory(row.path.parent().ok_or_else(invalid)?)? != identity.bucket
            || o.gitdir.join("locked").try_exists()?
            || o.gitdir.join("index.lock").try_exists()?
        {
            return Err(invalid());
        }
        let head = fs::read_to_string(o.gitdir.join("HEAD"))?;
        let symbolic = format!("ref: refs/heads/{}", row.manifest.branch);
        if !(head.trim() == row.start_oid
            && (o.binding.base.is_none() || o.phase == Phase::Creating)
            || o.binding.base.is_some() && head.trim() == symbolic)
        {
            return Err(invalid());
        }
        let git = scan(&o.gitdir)?;
        check_metadata(&git)?;
        Ok(Self {
            identity,
            root: Files::new(),
            git,
            head: row.start_oid.clone(),
            index: o.index.clone(),
        })
    }
    pub fn same_input(&self, other: &Self) -> bool {
        self.identity == other.identity
            && self.root == other.root
            && self.index == other.index
            && self.head == other.head
    }
    pub fn changes(&self, base: &Image) -> Vec<String> {
        let image = self
            .root
            .iter()
            .filter_map(|(p, e)| match e {
                Entry::File(b) if p != Path::new(".git") => Some((
                    p.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/"),
                    b.clone(),
                )),
                _ => None,
            })
            .collect();
        crate::turbo::snapshot::delta(base, &image)
            .into_keys()
            .collect()
    }
    pub async fn read(row: &Registration) -> Result<Self> {
        verify(row)?;
        let identity = Identity::read(row)?;
        let head = checked(&row.path, &["rev-parse", "--verify", "HEAD^{commit}"]).await?;
        let index = index(&row.path).await?;
        let path = row.path.clone();
        let gitdir = owner(row)?.gitdir.clone();
        let (root, git) = tokio::task::spawn_blocking(move || -> Result<_> {
            Ok((scan(&path)?, scan(&gitdir)?))
        })
        .await
        .map_err(|_| invalid())??;
        check_metadata(&git)?;
        Ok(Self {
            identity,
            root,
            git,
            head,
            index,
        })
    }

    pub fn matches(&self, image: &Image, scope: &Path, partial: bool) -> bool {
        let mut count = 0;
        for (rel, e) in &self.root {
            if rel == Path::new(".git") {
                continue;
            }
            match e {
                Entry::Directory(_) => {
                    let prefix = format!(
                        "{}/",
                        rel.to_string_lossy()
                            .replace(std::path::MAIN_SEPARATOR, "/")
                    );
                    if !scope.starts_with(rel)
                        && !image
                            .range(prefix.clone()..)
                            .next()
                            .is_some_and(|(p, _)| p.starts_with(&prefix))
                    {
                        return false;
                    }
                }
                Entry::File(blob) => {
                    let Some(name) = rel.to_str() else {
                        return false;
                    };
                    if image.get(&name.replace(std::path::MAIN_SEPARATOR, "/")) != Some(blob) {
                        return false;
                    }
                    count += 1;
                }
            }
        }
        partial || count == image.len()
    }

    pub fn remaining(&self, row: &Registration, git: bool) -> Result<()> {
        if directory(row.path.parent().ok_or_else(invalid)?)? != self.identity.bucket {
            return Err(invalid());
        }
        let (path, id, files) = if git {
            (&owner(row)?.gitdir, &self.identity.git, &self.git)
        } else {
            (&row.path, &self.identity.root, &self.root)
        };
        if directory(path)? != *id {
            return Err(invalid());
        }
        let residual = scan(path)?;
        if residual.iter().any(|(rel, e)| files.get(rel) != Some(e)) {
            return Err(invalid());
        }
        // 反向指针留到最后；中间任一步失败，下一次仍能重新核对归属。
        let mut entries: Vec<_> = residual.into_iter().rev().collect();
        if git {
            entries.sort_by_key(|(p, _)| p == Path::new("gitdir"));
        }
        for (rel, e) in entries {
            let file = path.join(rel);
            let parent = file.parent().ok_or_else(invalid)?;
            if parent.canonicalize()? != parent || directory(path)? != *id || entry(&file)? != e {
                return Err(invalid());
            }
            if matches!(e, Entry::Directory(_)) {
                fs::remove_dir(file)?;
            } else {
                fs::remove_file(file)?;
            }
        }
        fs::remove_dir(path)?;
        Ok(())
    }
}
