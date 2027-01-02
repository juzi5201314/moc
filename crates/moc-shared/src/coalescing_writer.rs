//! 通用异步单调代际合并写回器。
//!
//! 多个调用方可并发提交最新快照：写回器保证同一时刻最多只有一个后台写回任务在运行，
//! 尚未开始执行的旧快照会被新快照直接覆盖合并，确保落盘内容单调更新、永不被旧快照回滚。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::watch;

type WriteFuture = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;
type WriteFn<T> = Box<dyn Fn(T) -> WriteFuture + Send + Sync>;

struct PendingWrite<T> {
    generation: u64,
    snapshot: T,
}

struct WriterState<T> {
    pending: Option<PendingWrite<T>>,
    next_generation: u64,
    completed_generation: u64,
    running: bool,
}

struct Inner<T> {
    state: Mutex<WriterState<T>>,
    done_tx: watch::Sender<u64>,
    write: WriteFn<T>,
}

/// 异步单调代际合并写回器。
///
/// 克隆句柄共享同一后台串行队列与代际状态，适用于会话列表缓存、元数据索引等
/// 可安全覆盖合并的原子落盘场景。
pub struct CoalescingWriter<T: Send + 'static> {
    inner: Arc<Inner<T>>,
}

impl<T: Send + 'static> Clone for CoalescingWriter<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T: Send + 'static> CoalescingWriter<T> {
    /// 创建一个新的合并写回器，`write` 在后台串行执行。
    pub fn new<F, Fut>(write: F) -> Self
    where
        F: Fn(T) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let (done_tx, _) = watch::channel(0);
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(WriterState {
                    pending: None,
                    next_generation: 0,
                    completed_generation: 0,
                    running: false,
                }),
                done_tx,
                write: Box::new(move |snapshot| Box::pin(write(snapshot))),
            }),
        }
    }

    /// 调度一次快照写回并返回其单调递增代际号。
    ///
    /// 若后台正在执行上一次落盘，新快照会直接覆盖尚未取出的待写快照；
    /// 若后台处于空闲状态，立即拉起串行写回循环。
    pub fn schedule(&self, snapshot: T) -> u64 {
        let (generation, should_spawn) = {
            let mut state = self.inner.state.lock();
            state.next_generation += 1;
            let generation = state.next_generation;
            // 新快照直接覆盖尚未落盘的旧快照，确保落盘内容单调更新。
            state.pending = Some(PendingWrite {
                generation,
                snapshot,
            });
            if state.running {
                (generation, false)
            } else {
                state.running = true;
                (generation, true)
            }
        };
        if should_spawn {
            crate::task::spawn(run_loop(Arc::clone(&self.inner)));
        }
        generation
    }

    /// 等待截至调用时刻已调度的全部快照写回完成。
    pub async fn flush(&self) {
        let target = self.inner.state.lock().next_generation;
        if target == 0 {
            return;
        }
        let mut rx = self.inner.done_tx.subscribe();
        while *rx.borrow_and_update() < target {
            {
                let state = self.inner.state.lock();
                if !state.running && state.pending.is_none() {
                    break;
                }
            }
            if rx.changed().await.is_err() {
                break;
            }
        }
    }

    /// 返回当前已完成落盘的最新代际号。
    pub fn completed_generation(&self) -> u64 {
        self.inner.state.lock().completed_generation
    }
}

async fn run_loop<T: Send + 'static>(inner: Arc<Inner<T>>) {
    struct ResetRunning<'a, T: Send + 'static> {
        inner: &'a Inner<T>,
        disarmed: bool,
    }
    impl<T: Send + 'static> Drop for ResetRunning<'_, T> {
        fn drop(&mut self) {
            if self.disarmed {
                return;
            }
            let mut state = self.inner.state.lock();
            state.running = false;
            let done = state.completed_generation;
            let _ = self.inner.done_tx.send_replace(done);
        }
    }

    let mut guard = ResetRunning {
        inner: &inner,
        disarmed: false,
    };

    loop {
        let next = { inner.state.lock().pending.take() };
        let Some(PendingWrite {
            generation,
            snapshot,
        }) = next
        else {
            let mut state = inner.state.lock();
            if state.pending.is_some() {
                continue;
            }
            state.running = false;
            let done = state.completed_generation;
            let _ = inner.done_tx.send_replace(done);
            guard.disarmed = true;
            break;
        };

        (inner.write)(snapshot).await;

        let mut state = inner.state.lock();
        state.completed_generation = generation;
        let _ = inner.done_tx.send_replace(generation);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::sync::Notify;

    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn coalesces_intermediate_snapshots_and_persists_serially_in_order() {
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let written = Arc::new(Mutex::new(Vec::<u32>::new()));
        let active = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));
        let first_gate = Arc::new(Mutex::new(Some((
            Arc::clone(&started),
            Arc::clone(&release),
        ))));

        let writer = CoalescingWriter::new({
            let written = Arc::clone(&written);
            let active = Arc::clone(&active);
            let max_concurrent = Arc::clone(&max_concurrent);
            let first_gate = Arc::clone(&first_gate);
            move |value: u32| {
                let written = Arc::clone(&written);
                let active = Arc::clone(&active);
                let max_concurrent = Arc::clone(&max_concurrent);
                let first_gate = Arc::clone(&first_gate);
                async move {
                    let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_concurrent.fetch_max(cur, Ordering::SeqCst);
                    let gate = first_gate.lock().take();
                    if let Some((started, release)) = gate {
                        started.notify_one();
                        release.notified().await;
                    }
                    written.lock().push(value);
                    active.fetch_sub(1, Ordering::SeqCst);
                }
            }
        });

        let g1 = writer.schedule(1);
        assert_eq!(g1, 1);
        started.notified().await;

        // 在第 1 次写回阻塞期间连续提交 2、3、4，中间值 2、3 应被合并覆盖，仅落盘 4。
        assert_eq!(writer.schedule(2), 2);
        assert_eq!(writer.schedule(3), 3);
        assert_eq!(writer.schedule(4), 4);

        release.notify_one();
        writer.flush().await;

        assert_eq!(max_concurrent.load(Ordering::SeqCst), 1);
        assert_eq!(*written.lock(), vec![1, 4]);
        assert_eq!(writer.completed_generation(), 4);
    }

    #[tokio::test]
    async fn flush_on_idle_writer_returns_immediately() {
        let writer = CoalescingWriter::new(|_: u32| async {});
        writer.flush().await;
        assert_eq!(writer.completed_generation(), 0);
    }
}
