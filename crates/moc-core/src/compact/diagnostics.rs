//! 默认摘要的宿主采纳记录。只在检查点提交后写入，不参与会话回放或下一次摘要。

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use crate::cache::CacheDir;
use serde::{Deserialize, Serialize};

use super::guard::VerdictKind;
use super::input::Stage;
use super::soft::SOFT_MAX_ATTEMPTS;
use crate::session::store::SessionPaths;

pub(super) const SCHEMA_VERSION: u8 = 1;
// 每次评审只含枚举、布尔值和计数。实验导出的缩进版也须能在此上限内重载。
const MAX_BYTES: usize = 4096;
const MAX_RECORDS: usize = 128;

fn valid_id(id: &str) -> bool {
    id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 写入前给当前条目留一格。时间戳相同也不能把本次诊断当作旧记录淘汰。
fn reserve_slot(cache: &CacheDir<'_>, current: &str) -> io::Result<()> {
    cache.retain_newest(
        MAX_RECORDS - 1,
        ((MAX_RECORDS - 1) * MAX_BYTES) as u64,
        |name| {
            name.strip_suffix(".json")
                .is_some_and(|id| valid_id(id) && id != current)
        },
    )
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdoptionPath {
    GuardAccepted,
    CoverageRelaxed,
    DeterministicFallback,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Review {
    pub verdict: VerdictKind,
    pub anchor_hits: usize,
    pub reported_missing_required: usize,
    pub locations_completed: bool,
    /// 产生这份候选的采样调用序号，包含此前因容量拒绝而未产生候选的调用。
    pub sampler_request: u32,
    pub input_stage: Stage,
    pub omitted_user_turns: usize,
}

/// `selected_attempt` 从 1 起计，指向按评审顺序排列的 `candidates`。回退时没有入选候选。
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Adoption {
    pub(super) schema_version: u8,
    pub(super) entry_id: String,
    pub path: AdoptionPath,
    pub attempts: u32,
    pub selected_attempt: Option<u32>,
    pub sampler_requests: u32,
    pub(super) repeated_payload_projection: bool,
    pub(super) anchor_total: usize,
    pub(super) required_hits: usize,
    pub(super) acceptable_hits: usize,
    pub(super) required_total: usize,
    pub(super) missing_required_report_limit: usize,
    pub(super) candidates: Vec<Review>,
}

impl Adoption {
    pub(super) async fn persist(self, paths: &SessionPaths) -> io::Result<()> {
        let directory = paths.compaction_diagnostics();
        moc_shared::task::spawn_blocking(move || {
            let data = serde_json::to_vec(&self)?;
            if data.len() > MAX_BYTES || !valid_id(&self.entry_id) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "采纳诊断超过上限或条目 ID 无效",
                ));
            }
            let cache = CacheDir::lock(&directory)?;
            reserve_slot(&cache, &self.entry_id)?;
            cache.publish(&directory.join(format!("{}.json", self.entry_id)), &data)
        })
        .await
        .map_err(io::Error::other)?
    }

    /// 按已提交的条目 ID 查找，不能用最近一次的诊断替代本次缺失的记录。
    pub fn load(paths: &SessionPaths, entry_id: &str) -> io::Result<Option<Self>> {
        // 新记录的 ID 均由 ids::entry_id 生成；导入的旧日志不能用任意路径寻址。
        if !valid_id(entry_id) {
            return Ok(None);
        }
        let path = paths
            .compaction_diagnostics()
            .join(format!("{entry_id}.json"));
        Self::read(&path, entry_id)
    }

    /// 会话和离线实验共用同一读取边界。缺失、版本不支持或关联不符均为未知。
    pub fn read(path: &Path, entry_id: &str) -> io::Result<Option<Self>> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut bytes = Vec::new();
        file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > MAX_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "采纳诊断超过大小上限",
            ));
        }
        // 先核对版本和关联键，其他版本的候选结构未必能按当前格式解析。
        let data: serde_json::Value = serde_json::from_slice(&bytes)?;
        if data["schema_version"] != SCHEMA_VERSION || data["entry_id"] != entry_id {
            return Ok(None);
        }
        let record: Self = serde_json::from_value(data)?;
        let valid_selection = match record.path {
            AdoptionPath::DeterministicFallback => record.selected_attempt.is_none(),
            _ => record
                .selected_attempt
                .is_some_and(|n| (1..=record.attempts).contains(&n)),
        };
        if !valid_selection
            || !(1..=SOFT_MAX_ATTEMPTS).contains(&record.attempts)
            || record.candidates.len() != record.attempts as usize
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "采纳诊断的候选序号无效",
            ));
        }
        Ok(Some(record))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_newest_diagnostics_and_ignores_unrelated_files() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..=MAX_RECORDS {
            let f = File::create(dir.path().join(format!("{i:08x}.json"))).unwrap();
            f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(i as u64))
                .unwrap();
        }
        let unrelated = dir.path().join("other.json");
        std::fs::write(&unrelated, b"other").unwrap();
        let unfinished = dir.path().join(".cache-write-abc123");
        let unrelated_temp = dir.path().join(".cache-write-notes.md");
        File::create(&unfinished).unwrap();
        File::create(&unrelated_temp).unwrap();
        reserve_slot(&CacheDir::lock(dir.path()).unwrap(), "00000000").unwrap();
        assert!(unrelated.exists());
        assert!(!unfinished.exists() && unrelated_temp.exists());
        assert!(dir.path().join("00000000.json").exists());
        assert!(!dir.path().join("00000001.json").exists());
        assert!(dir.path().join("00000002.json").exists());
    }
}
