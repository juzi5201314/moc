//! grep 按请求轮转认领文件，按路径下标有序交付。工作线程按需启动，空闲后退出。

use std::collections::VecDeque;
use std::io;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

use super::{Matches, Search, ToolError};

const WORKER_BATCH: usize = 4;
const IDLE_TIMEOUT: Duration = Duration::from_secs(5);
const CANCEL_POLL: Duration = Duration::from_millis(20);

pub(super) fn global_pool() -> &'static GrepPool {
    static GREP_POOL: OnceLock<GrepPool> = OnceLock::new();
    GREP_POOL.get_or_init(|| {
        let workers = std::thread::available_parallelism().map_or(1, usize::from);
        GrepPool::with_workers(workers.min(8), IDLE_TIMEOUT)
    })
}

pub(super) struct GrepPool {
    limit: usize,
    state: Arc<PoolShared>,
}

struct PoolShared {
    queue: Mutex<PoolQueue>,
    available: Condvar,
    idle_timeout: Duration,
}

#[derive(Default)]
struct PoolQueue {
    workers: usize,
    ready: VecDeque<Pending>,
    parked: Vec<Pending>,
}

/// 每个尚有文件待认领的请求只在一个队列中出现一次；下标只在队列锁内推进。
struct Pending {
    job: Arc<SearchJob>,
    next: usize,
}

struct JobControl {
    consumed: AtomicUsize,
    stop: AtomicBool,
    window: usize,
}

struct SearchJob {
    search: Arc<Search>,
    paths: Arc<[PathBuf]>,
    batch: usize,
    ctrl: Arc<JobControl>,
    tx: SyncSender<Message>,
}

enum Message {
    File(usize, io::Result<Matches>),
    Panicked,
}

pub(super) struct JobHandle<'a> {
    pool: &'a GrepPool,
    search: Arc<Search>,
    ctrl: Arc<JobControl>,
    rx: Receiver<Message>,
    consumed: usize,
    // 未消费的下标都在同一个滑动窗口内，按窗口长度取模不会覆盖未读结果。
    slots: Vec<Option<io::Result<Matches>>>,
}

impl SearchJob {
    fn stopped(&self) -> bool {
        self.ctrl.stop.load(Ordering::Relaxed) || self.search.stopped()
    }
}

impl GrepPool {
    fn with_workers(limit: usize, idle_timeout: Duration) -> Self {
        Self {
            limit,
            state: Arc::new(PoolShared {
                queue: Mutex::new(PoolQueue::default()),
                available: Condvar::new(),
                idle_timeout,
            }),
        }
    }

    pub(super) fn worker_limit(&self) -> usize {
        self.limit
    }

    pub(super) fn submit(
        &self,
        search: Arc<Search>,
        paths: Arc<[PathBuf]>,
    ) -> Result<JobHandle<'_>, ToolError> {
        self.submit_with(search, paths, |shared| {
            std::thread::Builder::new()
                .name("moc-grep-worker".into())
                .spawn(move || {
                    let mut cache = None;
                    worker_loop(shared, |search, path| search.search_file(path, &mut cache));
                })?;
            Ok(())
        })
    }

    fn submit_with(
        &self,
        search: Arc<Search>,
        paths: Arc<[PathBuf]>,
        mut spawn: impl FnMut(Arc<PoolShared>) -> io::Result<()>,
    ) -> Result<JobHandle<'_>, ToolError> {
        debug_assert!(!paths.is_empty() && (1..=8).contains(&self.limit));
        // 启动、退出与入队共用一把锁，避免请求交给刚决定退出的最后一个线程。
        let mut queue = self.state.queue.lock();
        while queue.workers < self.limit.min(paths.len()) {
            if let Err(error) = spawn(self.state.clone()) {
                if queue.workers == 0 {
                    return Err(ToolError::new("E_GREP", format!("grep worker: {error}")));
                }
                // 部分启动成功时由现有线程完成扫描，下次提交再补足。
                break;
            }
            queue.workers += 1;
        }
        let window = (queue.workers * 8).clamp(32, 64);
        let capacity = paths.len().min(window);
        let (tx, rx) = sync_channel(capacity);
        let ctrl = Arc::new(JobControl {
            consumed: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
            window,
        });
        let job = Arc::new(SearchJob {
            search: search.clone(),
            batch: paths.len().div_ceil(queue.workers).min(WORKER_BATCH),
            paths,
            ctrl: ctrl.clone(),
            tx,
        });
        queue.ready.push_back(Pending { job, next: 0 });
        self.state.available.notify_all();
        drop(queue);
        Ok(JobHandle {
            pool: self,
            search,
            ctrl,
            rx,
            consumed: 0,
            slots: (0..capacity).map(|_| None).collect(),
        })
    }
}

impl JobHandle<'_> {
    /// 只等到本次搜索的截止时间；即使所有工作线程都阻塞在其他请求的 I/O 中，也能取消。
    pub(super) fn next(&mut self) -> Result<Option<io::Result<Matches>>, ToolError> {
        while !self.search.stopped() {
            let capacity = self.slots.len();
            if let Some(result) = self.slots[self.consumed % capacity].take() {
                self.consumed += 1;
                if self.consumed.is_multiple_of(self.ctrl.window / 4) {
                    self.advance_window();
                }
                return Ok(Some(result));
            }
            let remaining = self
                .search
                .deadline
                .saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(remaining.min(CANCEL_POLL)) {
                Ok(Message::File(index, result)) => {
                    debug_assert!((self.consumed..self.consumed + capacity).contains(&index));
                    let slot = &mut self.slots[index % capacity];
                    debug_assert!(slot.is_none());
                    *slot = Some(result);
                }
                Ok(Message::Panicked) => {
                    return Err(ToolError::new("E_GREP", "grep worker panicked"));
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) if self.search.stopped() => break,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(ToolError::new("E_GREP", "grep worker disconnected"));
                }
            }
        }
        Ok(None)
    }

    fn advance_window(&self) {
        // 每消费四分之一个窗口才发布一次进度。发布与挂起在同一把锁下，不会丢失唤醒。
        let mut queue = self.pool.state.queue.lock();
        self.ctrl.consumed.store(self.consumed, Ordering::Relaxed);
        if let Some(index) = queue
            .parked
            .iter()
            .position(|pending| Arc::ptr_eq(&pending.job.ctrl, &self.ctrl))
        {
            let pending = queue.parked.swap_remove(index);
            queue.ready.push_back(pending);
            self.pool.state.available.notify_all();
        }
    }
}

impl Drop for JobHandle<'_> {
    fn drop(&mut self) {
        self.ctrl.stop.store(true, Ordering::Relaxed);
        let mut queue = self.pool.state.queue.lock();
        let keep = |pending: &Pending| !Arc::ptr_eq(&pending.job.ctrl, &self.ctrl);
        queue.ready.retain(keep);
        queue.parked.retain(keep);
    }
}

impl PoolShared {
    fn next_batch(&self) -> Option<(Arc<SearchJob>, Range<usize>)> {
        let mut queue = self.queue.lock();
        loop {
            let Some(pending) = queue.ready.pop_front() else {
                let wait = self.available.wait_for(&mut queue, self.idle_timeout);
                if wait.timed_out() && queue.ready.is_empty() && queue.parked.is_empty() {
                    queue.workers -= 1;
                    return None;
                }
                continue;
            };
            let Pending { job, next } = pending;
            if job.stopped() {
                continue;
            }
            let limit = job.ctrl.consumed.load(Ordering::Relaxed) + job.ctrl.window;
            let end = (next + job.batch).min(job.paths.len()).min(limit);
            debug_assert!(next < end);
            if end < job.paths.len() {
                let pending = Pending {
                    job: job.clone(),
                    next: end,
                };
                if end == limit {
                    queue.parked.push(pending);
                } else {
                    queue.ready.push_back(pending);
                }
            }
            return Some((job, next..end));
        }
    }
}

fn worker_loop(
    shared: Arc<PoolShared>,
    mut scan: impl FnMut(&Search, &Path) -> io::Result<Matches>,
) {
    while let Some((job, batch)) = shared.next_batch() {
        for index in batch {
            if job.stopped() {
                break;
            }
            let result = catch_unwind(AssertUnwindSafe(|| scan(&job.search, &job.paths[index])));
            let message = match result {
                Ok(result) => Message::File(index, result),
                Err(_) => {
                    job.ctrl.stop.store(true, Ordering::Relaxed);
                    Message::Panicked
                }
            };
            // 每个已认领下标最多发送一次，在途下标总数不超过通道容量。
            if job.tx.send(message).is_err() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use tokio_util::sync::CancellationToken;

    use super::*;

    const WAIT: Duration = Duration::from_secs(3);

    fn search(root: &Path, timeout: Duration) -> Arc<Search> {
        Search::new(
            serde_json::from_value(serde_json::json!({"pattern": "hit"})).unwrap(),
            root.to_owned(),
            crate::config::GrepConfig {
                timeout_ms: timeout.as_millis() as u64,
                ..Default::default()
            },
            CancellationToken::new(),
        )
        .unwrap()
    }

    #[test]
    fn queued_requests_stop_and_rotate_behind_busy_worker() {
        let root = tempfile::tempdir().unwrap();
        let pool = GrepPool::with_workers(1, WAIT);
        let (events, seen) = channel();
        let (release, gate) = channel();
        let mut gate = Some(gate);
        let request = search(root.path(), WAIT);
        let slow = pool
            .submit_with(
                request.clone(),
                vec![PathBuf::from("slow"); 3 * WORKER_BATCH].into(),
                |shared| {
                    let mut gate = gate.take();
                    let events = events.clone();
                    std::thread::spawn(move || {
                        worker_loop(shared, |_, path| {
                            events.send(path.to_owned()).unwrap();
                            if let Some(gate) = gate.take() {
                                gate.recv_timeout(WAIT).unwrap();
                            }
                            assert_ne!(path, Path::new("panic"));
                            Ok(Matches::default())
                        });
                    });
                    Ok(())
                },
            )
            .unwrap();
        // 唯一的线程已认领慢请求，直到显式释放前都不能处理其余请求。
        assert_eq!(seen.recv_timeout(WAIT).unwrap(), Path::new("slow"));
        let enqueue = |search, name: &str| {
            pool.submit(search, vec![PathBuf::from(name)].into())
                .unwrap()
        };
        let mut timed = enqueue(search(root.path(), Duration::from_millis(20)), "timeout");
        assert!(timed.next().unwrap().is_none());
        drop(timed);
        let cancelled = search(root.path(), WAIT);
        let mut queued = enqueue(cancelled.clone(), "cancel");
        cancelled.cancel.cancel();
        assert!(queued.next().unwrap().is_none());
        drop(queued);
        let mut fast = enqueue(request.clone(), "fast");
        assert_eq!(pool.state.queue.lock().ready.len(), 2);
        release.send(()).unwrap();
        assert!(matches!(fast.next(), Ok(Some(Ok(_)))));
        for _ in 1..2 * WORKER_BATCH {
            assert_eq!(seen.recv_timeout(WAIT).unwrap(), Path::new("slow"));
        }
        assert_eq!(seen.recv_timeout(WAIT).unwrap(), Path::new("fast"));
        drop(slow);
        let mut failed = enqueue(request.clone(), "panic");
        assert_eq!(failed.next().err().unwrap().code, "E_GREP");
        assert!(matches!(enqueue(request, "next").next(), Ok(Some(Ok(_)))));
    }

    #[test]
    fn failed_start_does_not_strand_jobs_or_idle_workers() {
        let root = tempfile::tempdir().unwrap();
        let pool = GrepPool::with_workers(2, Duration::from_millis(10));
        let request = search(root.path(), WAIT);
        let path = root.path().join("file");
        std::fs::write(&path, "hit").unwrap();
        let paths: Arc<[PathBuf]> = vec![path; 40].into();
        let failure = pool.submit_with(request.clone(), paths.clone(), |_| {
            Err(io::Error::other("spawn failed"))
        });
        assert_eq!(failure.err().unwrap().code, "E_GREP");
        assert!(pool.state.queue.lock().ready.is_empty());

        // 首个线程成功、第二个线程失败，已启动的线程必须能独立推进整个窗口并回收。
        let (exit, exited) = channel();
        let mut exit = Some(exit);
        let mut job = pool
            .submit_with(request.clone(), paths.clone(), |shared| {
                let Some(exit) = exit.take() else {
                    return Err(io::Error::other("spawn failed"));
                };
                std::thread::spawn(move || {
                    worker_loop(shared, |_, _| Ok(Matches::default()));
                    exit.send(()).unwrap();
                });
                Ok(())
            })
            .unwrap();
        for _ in paths.iter() {
            assert!(matches!(job.next(), Ok(Some(Ok(_)))));
        }
        drop(job);
        exited.recv_timeout(WAIT).unwrap();
        assert_eq!(pool.state.queue.lock().workers, 0);
        let mut restarted = pool.submit(request, paths).unwrap();
        assert!(matches!(restarted.next(), Ok(Some(Ok(hit))) if hit.matches == 1));
    }
}
