//! 清理前的跨会话引用检查。只缓存预览的命中项，执行清理时始终重新读取。
use super::Candidate;
use crate::session::{log, packed};
use crate::{CoreError, hashline::SnapshotId};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(in crate::session) struct ReferenceCache {
    patterns: HashSet<String>,
    journals: HashMap<PathBuf, (SnapshotId, Vec<String>)>,
}

/// 任务序号仅在本会话内唯一。压缩前后的日志和恢复备份共享 `<时间>_<会话>.jsonl` 前缀。
fn journal_jobs(path: &Path) -> Option<PathBuf> {
    let parent = path.parent()?;
    if parent.ends_with("compaction") && (path.extension()? == "md" || packed::is_packed(path)) {
        return Some(parent.parent()?.join("jobs"));
    }
    let (base, _) = path.file_name()?.to_str()?.split_once(".jsonl")?;
    let (_, session) = base.split_once('_')?;
    session
        .starts_with(crate::ids::SESSION_PREFIX)
        .then(|| parent.join(session).join("jobs"))
}

fn keys(file: &Candidate) -> Vec<String> {
    let logical = if packed::is_packed(&file.path) {
        file.path.with_extension("")
    } else {
        file.path.clone()
    };
    let path = logical.to_string_lossy().into_owned();
    let encoded = serde_json::to_string(&path).expect("路径字符串可序列化为 JSON");
    let mut keys = vec![path];
    if encoded[1..encoded.len() - 1] != keys[0] {
        keys.push(encoded[1..encoded.len() - 1].to_owned());
    }
    if let Ok(uri) =
        crate::resources::ArtifactStore::new(file.paths.clone()).uri_for_path(&file.path)
    {
        keys.push(uri);
    }
    keys
}

fn scan_journal(
    path: &Path,
    matcher: &aho_corasick::AhoCorasick,
    patterns: &[&str],
) -> Result<Vec<String>, CoreError> {
    // 只记录命中的模式编号，反复出现的任务 URI 在每份日志里只拼接一次路径。
    let mut matched = HashSet::new();
    let mut scan = |line: &[u8]| -> Result<(), CoreError> {
        matched.extend(matcher.find_overlapping_iter(line).map(|m| m.pattern()));
        Ok(())
    };
    if packed::is_packed(path) {
        // 分段可能在一条消息中途切开，不能按带换行提交边界的 transcript 解码。
        scan(&packed::decode(path)?)?;
    } else {
        log::for_each_line(path, &mut scan)?;
    }
    let jobs = journal_jobs(path);
    Ok(matched
        .into_iter()
        .map(|id| {
            let key = patterns[id.as_usize()];
            if let Some(name) = key.strip_prefix("artifact://jobs/")
                && let Some(dir) = &jobs
            {
                return dir.join(name).to_string_lossy().into_owned();
            }
            // 完整物理路径可跨会话引用，浏览器工件也可由根会话与子代理共享。
            key.to_owned()
        })
        .collect())
}

pub(super) fn unreferenced(
    files: Vec<Candidate>,
    journals: Vec<PathBuf>,
    mut cache: Option<&mut ReferenceCache>,
) -> Result<Vec<Candidate>, CoreError> {
    let keys: Vec<_> = files.par_iter().map(keys).collect();
    let unique: HashSet<_> = keys.iter().flatten().map(String::as_str).collect();
    // 候选减少时原匹配结果仍覆盖全部关键字；有新关键字时不能沿用旧的未命中结论。
    let mut previous = HashMap::new();
    if let Some(cache) = &mut cache
        && unique.iter().all(|key| cache.patterns.contains(*key))
    {
        previous = std::mem::take(&mut cache.journals);
    }
    let patterns: Vec<_> = unique.into_iter().collect();
    // 全部日志都命中时，连匹配器也不必构建。
    let matcher = std::sync::LazyLock::new(|| aho_corasick::AhoCorasick::new(&patterns));
    let preview = cache.is_some();
    let pending: Vec<_> = journals
        .into_iter()
        .map(|path| {
            let cached = previous.remove(&path);
            (path, cached)
        })
        .collect();
    let hits = pending
        .into_par_iter()
        .map(|(path, cached)| {
            let revision = || std::fs::metadata(&path).map(|m| SnapshotId::from_metadata(&m));
            let scan = || {
                let before = preview.then(revision).transpose()?;
                if let Some((version, hits)) = cached
                    && before == Some(version)
                {
                    return Ok((before, hits));
                }
                let matcher = matcher
                    .as_ref()
                    .map_err(|error| CoreError::Session(error.to_string()))?;
                let hits = scan_journal(&path, matcher, &patterns)?;
                let stable = before.filter(|id| revision().is_ok_and(|after| after == *id));
                Ok((stable, hits))
            };
            match scan() {
                Ok((version, hits)) => Ok((path, version, hits)),
                // 占用已返回，用户可能在预览期间删掉会话。执行清理则仍需严格读取。
                Err(CoreError::Io(error))
                    if preview && error.kind() == std::io::ErrorKind::NotFound =>
                {
                    Ok((path, None, Vec::new()))
                }
                Err(error) => Err(error),
            }
        })
        .collect::<Result<Vec<_>, CoreError>>()?;
    let referenced: HashSet<_> = hits
        .iter()
        .flat_map(|(_, _, hits)| hits)
        .map(String::as_str)
        .collect();
    let files = files
        .into_iter()
        .zip(&keys)
        .filter_map(|(file, keys)| {
            (!keys.iter().any(|key| referenced.contains(key.as_str()))).then_some(file)
        })
        .collect();
    if let Some(cache) = cache {
        cache.patterns = patterns.iter().map(|key| (*key).to_owned()).collect();
        cache.journals = hits
            .into_iter()
            .filter_map(|(path, revision, hits)| Some((path, (revision?, hits))))
            .collect();
    }
    Ok(files)
}
