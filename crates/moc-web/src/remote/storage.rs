//! 配置和设备授权整体原子替换。独立锁文件不会随配置重命名，避免多个实例丢失撤销操作。

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::Error;

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct Standard {
    pub domain: String,
    pub token: String,
}

impl Standard {
    pub fn fingerprint(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(self.domain.as_bytes());
        hash.update([0]);
        hash.update(self.token.as_bytes());
        format!("{:x}", hash.finalize())
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct Device {
    pub id: String,
    pub digest: String,
    pub last_used: u64,
    #[serde(default)]
    pub name: String,
    /// Direct 设备绑定协议和主机；端口变化不影响同一工作台的授权。
    pub site: Option<String>,
}

#[derive(Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Saved {
    pub standard: Option<Standard>,
    pub scope: Option<String>,
    pub login_seed: Option<String>,
    /// 只有用户选择自动连接且回源验证成功后，才记录对应的启动目录。
    pub auto_start: Option<PathBuf>,
    pub devices: Vec<Device>,
}

impl Saved {
    pub fn configure(&self, profile: &Standard, remember: bool) -> Self {
        // 端口仅是 cloudflared 的回源地址，更换端口不改变设备所属的隧道。
        let scope = profile.fingerprint();
        let mut next = if self.scope.as_deref() == Some(&scope) {
            self.clone()
        } else {
            Self {
                scope: Some(scope),
                ..Self::default()
            }
        };
        next.login_seed.get_or_insert_with(super::auth::secret);
        next.standard = remember.then(|| profile.clone());
        next.auto_start = None;
        next
    }
}

#[derive(Clone)]
pub(super) struct Store {
    home: Arc<PathBuf>,
    name: Arc<str>,
}

impl Store {
    pub fn new(home: PathBuf) -> Self {
        Self {
            home: Arc::new(home),
            name: "web-remote".into(),
        }
    }

    pub fn direct(home: &Path, scope: &str) -> Self {
        Self {
            home: Arc::new(home.join("web-direct")),
            name: scope.into(),
        }
    }

    fn path(&self) -> PathBuf {
        self.home.join(format!("{}.toml", self.name))
    }

    pub fn lock(&self) -> Result<File, Error> {
        fs::create_dir_all(&*self.home).map_err(|_| Error::Storage)?;
        let file = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.home.join(format!(".{}.lock", self.name)))
            .map_err(|_| Error::Storage)?;
        file.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => Error::Locked,
            fs::TryLockError::Error(_) => Error::Storage,
        })?;
        Ok(file)
    }

    pub fn load(&self) -> Result<Saved, Error> {
        self.read()
    }

    pub fn read<T: serde::de::DeserializeOwned + Default>(&self) -> Result<T, Error> {
        let text = match crate::credentials::read_private(&self.path(), 128 * 1024) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
            Err(_) => return Err(Error::Storage),
        };
        toml::from_str(&text).map_err(|_| Error::Storage)
    }

    pub fn save(&self, data: &Saved) -> Result<(), Error> {
        if data.standard.is_none() && data.login_seed.is_none() && data.devices.is_empty() {
            return self.clear();
        }
        self.write(data)
    }

    pub fn write(&self, data: &impl Serialize) -> Result<(), Error> {
        let text = toml::to_string(data).map_err(|_| Error::Storage)?;
        let tmp = crate::credentials::temporary(&self.home, text.as_bytes())
            .map_err(|_| Error::Storage)?;
        tmp.persist(self.path()).map_err(|_| Error::Storage)?;
        Ok(())
    }

    pub fn clear(&self) -> Result<(), Error> {
        match fs::remove_file(self.path()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(Error::Storage),
        }
    }
}
