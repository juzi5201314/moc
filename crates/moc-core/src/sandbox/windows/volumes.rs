//! 同一卷可能有多个盘符或目录挂载点。按卷标识合并后把策略投影到每个入口。
use super::path::{dos, wide};
use crate::sandbox::is_within;
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    io,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_FILES, HANDLE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::*,
};

struct Volumes(HANDLE);
impl Drop for Volumes {
    fn drop(&mut self) {
        unsafe {
            FindVolumeClose(self.0);
        }
    }
}

#[derive(Debug)]
pub(super) struct Volume {
    pub paths: Vec<PathBuf>,
    pub fixed: bool,
}

fn names(volume: &[u16]) -> io::Result<Vec<PathBuf>> {
    let mut buf = vec![0u16; 1024];
    let mut needed = 0;
    loop {
        let ok = unsafe {
            GetVolumePathNamesForVolumeNameW(
                volume.as_ptr(),
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut needed,
            )
        };
        if ok != 0 {
            break;
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_MORE_DATA as i32) {
            return Err(error);
        }
        buf.resize(needed as usize, 0);
    }
    Ok(buf
        .split(|&c| c == 0)
        .take_while(|v| !v.is_empty())
        .map(|v| PathBuf::from(OsString::from_wide(v)))
        .collect())
}

pub(super) fn list() -> io::Result<Vec<Volume>> {
    let mut name = [0u16; 128];
    let handle = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let search = Volumes(handle);
    let mut volumes = BTreeMap::new();
    loop {
        let paths = names(&name)?;
        if !paths.is_empty() {
            let fixed = unsafe { GetDriveTypeW(name.as_ptr()) } == 3;
            let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            volumes.insert(OsString::from_wide(&name[..len]), Volume { paths, fixed });
        }
        if unsafe { FindNextVolumeW(search.0, name.as_mut_ptr(), name.len() as u32) } == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                break;
            }
            return Err(err);
        }
    }
    let mask = unsafe { GetLogicalDrives() };
    if mask == 0 {
        return Err(io::Error::last_os_error());
    }
    for index in 0..26 {
        if mask & (1 << index) == 0 {
            continue;
        }
        let root = format!("{}:\\", char::from(b'A' + index));
        if volumes
            .values()
            .any(|v| v.paths.iter().any(|p| p == Path::new(&root)))
        {
            continue;
        }
        // SUBST 等未归属到卷的本地别名不能绕过同卷拒绝。网络映射默认拒绝。
        let kind = unsafe { GetDriveTypeW(wide(OsStr::new(&root)).as_ptr()) };
        if kind == 3 {
            return Err(io::Error::other("unverified local drive alias"));
        }
        volumes.insert(
            root.clone().into(),
            Volume {
                paths: vec![root.into()],
                fixed: false,
            },
        );
    }
    Ok(volumes.into_values().collect())
}

/// 未映射到盘符的远程共享也要有拒绝祖先，只开放经批准的具体目录。
pub(super) fn include_share(volumes: &mut Vec<Volume>, path: &Path) {
    use std::path::{Component, Prefix};
    if let Some(Component::Prefix(prefix)) = path.components().next()
        && let Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) = prefix.kind()
    {
        let root = PathBuf::from(format!(
            r"\\{}\{}\",
            server.to_string_lossy(),
            share.to_string_lossy()
        ));
        if !volumes
            .iter()
            .any(|v| v.paths.iter().any(|p| is_within(&root, p)))
        {
            volumes.push(Volume {
                paths: vec![root],
                fixed: false,
            });
        }
    }
}
pub(super) fn aliases(volumes: &[Volume], path: &Path) -> io::Result<Vec<PathBuf>> {
    let normalized = PathBuf::from(dos(path)?);
    let (volume, root) = volumes
        .iter()
        .flat_map(|v| v.paths.iter().map(move |r| (v, r)))
        .filter(|(_, r)| is_within(&normalized, r))
        .max_by_key(|(_, r)| r.components().count())
        .ok_or_else(|| io::Error::other("path has no verified volume binding"))?;
    let tail = normalized
        .components()
        .skip(root.components().count())
        .collect::<PathBuf>();
    Ok(volume.paths.iter().map(|r| r.join(&tail)).collect())
}
