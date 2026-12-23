//! 进程级共享有界 grep 工作线程池。
//!
//! 所有并发 `Search::run` 共享固定数量常驻工作线程，通过轮转请求队列与单请求滑动窗口
//! 实现公平调度、无队头阻塞与有界内存占用。

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, OnceLock};

use parking_lot::{Condvar, Mutex};

use super::{Matches, Search};

/// 单个工作线程每次轮转认领的文件数上限：小粒度切分避免长耗时大仓扫描独占全部线程。
const WORKER_BATCH: usize = 4;

static GREP_POOL: OnceLock<GrepPool> = OnceLock::new();

pub(super) fn global_pool() -> &'static GrepPool {
    GREP_POOL.get_or_init(GrepPool::new)
}

pub(super) struct GrepPool {
    workers: usize,
    state: Arc<PoolShared>,
}

struct PoolShared {
    queue: Mutex<PoolQueue>,
    available: Condvar,
}

#[derive(Default)]
struct PoolQueue {
    /// 可立即认领文件的活跃请求（队头弹出、队尾回插，保证多请求轮转公平）。
    ready: VecDeque<Arc<SearchJob>>,
    /// 因单请求滑动窗口已满而暂时挂起的请求，待消费方推进后唤醒。
    parked: Vec<Arc<SearchJob>>,
}

struct JobControl {
    consumed_idx: AtomicUsize,
    stop: AtomicBool,
    parked: AtomicBool,
    window_size: usize,
}

struct SearchJob {
    search: Arc<Search>,
    paths: Arc<[PathBuf]>,
    next_idx: Arc<AtomicUsize>,
    ctrl: Arc<JobControl>,
    tx: SyncSender<(usize, std::io::Result<Matches>)>,
}

/// 调用方持有的任务句柄（不持有 `SyncSender`，确保任务停止或完成时通道自动关闭）。
pub(super) struct JobHandle {
    pool: &'static GrepPool,
    ctrl: Arc<JobControl>,
    next_idx: Arc<AtomicUsize>,
    rx: Receiver<(usize, std::io::Result<Matches>)>,
}

impl SearchJob {
    fn is_stopped(&self) -> bool {
        self.ctrl.stop.load(Ordering::Acquire) || self.search.stopped()
    }

    fn has_unclaimed(&self) -> bool {
        self.next_idx.load(Ordering::Acquire) < self.paths.len()
    }

    fn has_window_capacity(&self) -> bool {
        let next = self.next_idx.load(Ordering::Acquire);
        let consumed = self.ctrl.consumed_idx.load(Ordering::SeqCst);
        next.saturating_sub(consumed) < self.ctrl.window_size
    }

    /// 仅在持有 `PoolQueue` 锁时调用，认领至多 `WORKER_BATCH` 个窗口内的文件索引。
    fn claim_batch(&self) -> Option<std::ops::Range<usize>> {
        if self.is_stopped() {
            return None;
        }
        let next = self.next_idx.load(Ordering::Acquire);
        if next >= self.paths.len() {
            return None;
        }
        let consumed = self.ctrl.consumed_idx.load(Ordering::SeqCst);
        let window_limit = consumed.saturating_add(self.ctrl.window_size);
        if next >= window_limit {
            return None;
        }
        let end = next
            .saturating_add(WORKER_BATCH)
            .min(self.paths.len())
            .min(window_limit);
        self.next_idx.store(end, Ordering::Release);
        Some(next..end)
    }
}

impl GrepPool {
    fn new() -> Self {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 8);
        Self::with_workers(workers)
    }

    fn with_workers(workers: usize) -> Self {
        let workers = workers.max(1);
        let state = Arc::new(PoolShared {
            queue: Mutex::new(PoolQueue::default()),
            available: Condvar::new(),
        });
        for index in 0..workers {
            let shared = Arc::clone(&state);
            std::thread::Builder::new()
                .name(format!("moc-grep-worker-{index}"))
                .spawn(move || worker_loop(shared))
                .expect("failed to spawn grep worker thread");
        }
        Self { workers, state }
    }

    pub(super) fn worker_count(&self) -> usize {
        self.workers
    }

    pub(super) fn submit(&'static self, search: Arc<Search>, paths: Arc<[PathBuf]>) -> JobHandle {
        let window_size = (self.workers * 8).clamp(32, 64);
        let (tx, rx) = sync_channel(window_size);
        let ctrl = Arc::new(JobControl {
            consumed_idx: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
            parked: AtomicBool::new(false),
            window_size,
        });
        let next_idx = Arc::new(AtomicUsize::new(0));
        let job = Arc::new(SearchJob {
            search,
            paths,
            next_idx: Arc::clone(&next_idx),
            ctrl: Arc::clone(&ctrl),
            tx,
        });
        {
            let mut queue = self.state.queue.lock();
            queue.ready.push_back(job);
            // 通知所有空闲工作线程并行介入，避免仅唤醒单个线程导致冷启动延迟。
            self.state.available.notify_all();
        }
        JobHandle {
            pool: self,
            ctrl,
            next_idx,
            rx,
        }
    }

    fn wake_parked(&self) {
        let mut queue = self.state.queue.lock();
        let mut woke_any = false;
        let parked = std::mem::take(&mut queue.parked);
        let mut remaining = Vec::with_capacity(parked.len());
        for job in parked {
            if job.is_stopped() || !job.has_unclaimed() {
                job.ctrl.parked.store(false, Ordering::SeqCst);
                continue;
            }
            if job.has_window_capacity() {
                job.ctrl.parked.store(false, Ordering::SeqCst);
                queue.ready.push_back(job);
                woke_any = true;
            } else {
                remaining.push(job);
            }
        }
        queue.parked = remaining;
        if woke_any {
            self.state.available.notify_all();
        }
    }

    fn purge_stopped(&self) {
        let mut queue = self.state.queue.lock();
        queue.ready.retain(|job| !job.is_stopped());
        queue.parked.retain(|job| {
            let keep = !job.is_stopped();
            if !keep {
                job.ctrl.parked.store(false, Ordering::SeqCst);
            }
            keep
        });
    }
}

impl JobHandle {
    pub(super) fn recv(
        &self,
    ) -> Result<(usize, std::io::Result<Matches>), std::sync::mpsc::RecvError> {
        self.rx.recv()
    }

    /// 消费方推进已处理下标；仅当任务处于挂起状态且窗口释放达到阈值时才加锁唤醒。
    pub(super) fn mark_consumed(&self, next_expected: usize) {
        self.ctrl
            .consumed_idx
            .store(next_expected, Ordering::SeqCst);
        if self.ctrl.parked.load(Ordering::SeqCst) {
            let next = self.next_idx.load(Ordering::Acquire);
            let in_flight = next.saturating_sub(next_expected);
            let wake_threshold = self.ctrl.window_size - (self.ctrl.window_size / 4);
            if in_flight <= wake_threshold {
                self.pool.wake_parked();
            }
        }
    }
}

impl Drop for JobHandle {
    fn drop(&mut self) {
        self.ctrl.stop.store(true, Ordering::SeqCst);
        self.pool.purge_stopped();
    }
}

fn worker_loop(shared: Arc<PoolShared>) {
    loop {
        let (job, batch) = {
            let mut queue = shared.queue.lock();
            loop {
                let Some(job) = queue.ready.pop_front() else {
                    shared.available.wait(&mut queue);
                    continue;
                };
                if job.is_stopped() {
                    job.ctrl.stop.store(true, Ordering::SeqCst);
                    continue;
                }
                let Some(batch) = job.claim_batch() else {
                    if job.has_unclaimed() && !job.is_stopped() {
                        // Dekker 双检：先置 parked=true 再重读窗口，消除与 mark_consumed 的丢失唤醒。
                        job.ctrl.parked.store(true, Ordering::SeqCst);
                        if job.has_window_capacity() && !job.is_stopped() {
                            job.ctrl.parked.store(false, Ordering::SeqCst);
                            queue.ready.push_back(job);
                        } else if !job.is_stopped() {
                            queue.parked.push(job);
                        } else {
                            job.ctrl.parked.store(false, Ordering::SeqCst);
                        }
                    }
                    continue;
                };
                // 认领完成后，若仍有未认领文件则立即放回队尾（轮转公平）或挂起。
                if job.has_unclaimed() && !job.is_stopped() {
                    if job.has_window_capacity() {
                        queue.ready.push_back(Arc::clone(&job));
                        shared.available.notify_one();
                    } else {
                        job.ctrl.parked.store(true, Ordering::SeqCst);
                        if job.has_window_capacity() && !job.is_stopped() {
                            job.ctrl.parked.store(false, Ordering::SeqCst);
                            queue.ready.push_back(Arc::clone(&job));
                            shared.available.notify_one();
                        } else if !job.is_stopped() {
                            queue.parked.push(Arc::clone(&job));
                        } else {
                            job.ctrl.parked.store(false, Ordering::SeqCst);
                        }
                    }
                }
                break (job, batch);
            }
        };

        let mut aborted = false;
        for idx in batch {
            if job.is_stopped() {
                aborted = true;
                break;
            }
            let path = &job.paths[idx];
            let result = match catch_unwind(AssertUnwindSafe(|| job.search.search_file(path))) {
                Ok(result) => result,
                Err(_) => Err(std::io::Error::other("grep worker panicked")),
            };
            // 由于滑动窗口约束了在途未消费数 <= channel 容量，此处不会阻塞工作线程。
            if job.tx.send((idx, result)).is_err() {
                aborted = true;
                break;
            }
        }

        if aborted {
            job.ctrl.stop.store(true, Ordering::SeqCst);
            let mut queue = shared.queue.lock();
            queue.ready.retain(|entry| !entry.is_stopped());
            queue.parked.retain(|entry| {
                let keep = !entry.is_stopped();
                if !keep {
                    entry.ctrl.parked.store(false, Ordering::SeqCst);
                }
                keep
            });
        }
    }
}
