//! 类型擦除的 Tokio 任务派发辅助：把跨工作区重复生成的 Tokio 任务 harness 集中到本 crate。
//!
//! 在 `dev`（`-O0`）下，每次直接调用 `tokio::spawn` / `tokio::task::spawn_blocking` 都会为
//! 独立闭包类型在 `current_thread` / `multi_thread`（以及 debug 自动装箱分支）下重复实例化
//! 多套 `new_task`、`poll_future`、`catch_unwind` 与 vtable。通过先擦除闭包/future 类型再进入
//! 单一非泛型入口，全工作区只编译一份 Tokio 调度 harness。

use std::any::Any;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio::task::{JoinError, JoinHandle};

/// 返回 `()` 的装箱 Send future。
pub type BoxUnitFuture = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

type BoxAny = Box<dyn Any + Send + 'static>;

/// 统一处理返回 `()` 的异步任务派发，只在 `moc-shared` 内实例化一份 Tokio 任务 harness。
#[inline(never)]
pub fn spawn_boxed(future: BoxUnitFuture) -> JoinHandle<()> {
    tokio::spawn(crate::environment::run(
        crate::environment::current(),
        future,
    ))
}

/// 装箱后派发返回 `()` 的异步任务，避免调用方重复单态化 `tokio::runtime::task::*`。
#[inline]
pub fn spawn<F>(future: F) -> JoinHandle<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    spawn_boxed(Box::pin(future))
}

/// 在指定 Tokio 运行时句柄上派发已装箱的 `()` 异步任务。
#[inline(never)]
pub fn spawn_on_boxed(handle: &Handle, future: BoxUnitFuture) -> JoinHandle<()> {
    handle.spawn(crate::environment::run(
        crate::environment::current(),
        future,
    ))
}

/// 装箱后在指定运行时句柄上派发返回 `()` 的异步任务。
#[inline]
pub fn spawn_on<F>(handle: &Handle, future: F) -> JoinHandle<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    spawn_on_boxed(handle, Box::pin(future))
}

enum ErasedBlockingState {
    Waiting {
        receiver: oneshot::Receiver<BoxAny>,
        handle: JoinHandle<()>,
    },
    Joining(JoinHandle<()>),
    Done,
}

struct ErasedBlockingHandle {
    state: ErasedBlockingState,
}

impl ErasedBlockingHandle {
    #[inline(never)]
    fn abort(&self) {
        match &self.state {
            ErasedBlockingState::Waiting { handle, .. } | ErasedBlockingState::Joining(handle) => {
                handle.abort();
            }
            ErasedBlockingState::Done => {}
        }
    }
}

impl Future for ErasedBlockingHandle {
    type Output = Result<BoxAny, JoinError>;

    #[inline(never)]
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        loop {
            match &mut self.state {
                ErasedBlockingState::Waiting { receiver, .. } => {
                    match Pin::new(receiver).poll(cx) {
                        Poll::Pending => return Poll::Pending,
                        Poll::Ready(Ok(value)) => {
                            self.state = ErasedBlockingState::Done;
                            return Poll::Ready(Ok(value));
                        }
                        Poll::Ready(Err(_)) => {
                            let prev =
                                std::mem::replace(&mut self.state, ErasedBlockingState::Done);
                            if let ErasedBlockingState::Waiting { handle, .. } = prev {
                                self.state = ErasedBlockingState::Joining(handle);
                            }
                        }
                    }
                }
                ErasedBlockingState::Joining(handle) => match Pin::new(handle).poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Err(error)) => {
                        self.state = ErasedBlockingState::Done;
                        return Poll::Ready(Err(error));
                    }
                    Poll::Ready(Ok(())) => {
                        unreachable!("spawn_blocking 发送端仅在 panic 或取消时未发送即释放");
                    }
                },
                ErasedBlockingState::Done => {
                    panic!("BlockingHandle 在完成后被重复 poll");
                }
            }
        }
    }
}

#[inline(never)]
fn spawn_blocking_erased(f: Box<dyn FnOnce() -> BoxAny + Send + 'static>) -> ErasedBlockingHandle {
    let env = crate::environment::current();
    let (tx, rx) = oneshot::channel::<BoxAny>();
    let handle = tokio::task::spawn_blocking(move || {
        let value = crate::environment::scope(env, f);
        let _ = tx.send(value);
    });
    ErasedBlockingHandle {
        state: ErasedBlockingState::Waiting {
            receiver: rx,
            handle,
        },
    }
}

/// 共享单一 Tokio 阻塞任务 harness 的句柄，对外保持 `Future<Output = Result<R, JoinError>>`
///（含 panic/cancel 的 `JoinError` 透传）及 `abort` 语义。
pub struct BlockingHandle<R> {
    inner: ErasedBlockingHandle,
    _marker: PhantomData<fn() -> R>,
}

impl<R> BlockingHandle<R> {
    /// 尝试取消尚未开始执行的阻塞任务。
    pub fn abort(&self) {
        self.inner.abort();
    }
}

impl<R: 'static> Future for BlockingHandle<R> {
    type Output = Result<R, JoinError>;

    #[inline]
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match Pin::new(&mut self.inner).poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Ok(boxed)) => Poll::Ready(Ok(*boxed
                .downcast::<R>()
                .expect("spawn_blocking 返回类型与声明一致"))),
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
        }
    }
}

#[inline(never)]
fn spawn_erased(
    future: Pin<Box<dyn Future<Output = BoxAny> + Send + 'static>>,
) -> ErasedBlockingHandle {
    let (tx, rx) = oneshot::channel::<BoxAny>();
    let env = crate::environment::current();
    let handle = tokio::spawn(async move {
        let value = crate::environment::run(env, future).await;
        let _ = tx.send(value);
    });
    ErasedBlockingHandle {
        state: ErasedBlockingState::Waiting {
            receiver: rx,
            handle,
        },
    }
}

/// 派发带返回值的异步任务，全工作区共享唯一一份 Tokio 任务与 `oneshot` 实例化。
#[inline]
pub fn spawn_result<F, R>(future: F) -> BlockingHandle<R>
where
    F: Future<Output = R> + Send + 'static,
    R: Send + 'static,
{
    BlockingHandle {
        inner: spawn_erased(Box::pin(async move { Box::new(future.await) as BoxAny })),
        _marker: PhantomData,
    }
}

/// 在 Tokio 阻塞线程池执行闭包，全工作区共享唯一一份 `BlockingTask` 与 `oneshot` 实例化。
#[inline]
pub fn spawn_blocking<F, R>(f: F) -> BlockingHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    BlockingHandle {
        inner: spawn_blocking_erased(Box::new(move || Box::new(f()) as BoxAny)),
        _marker: PhantomData,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn spawn_and_spawn_blocking_preserve_values_and_panics() {
        let (tx, rx) = oneshot::channel();
        spawn(async move {
            let _ = tx.send(42u32);
        })
        .await
        .expect("spawn 完成");
        assert_eq!(rx.await.unwrap(), 42);

        let value = spawn_blocking(|| "ok".to_owned())
            .await
            .expect("阻塞任务成功");
        assert_eq!(value, "ok");

        let panic_err = spawn_blocking(|| -> i32 { panic!("boom") })
            .await
            .expect_err("panic 必须透传为 JoinError");
        assert!(panic_err.is_panic());

        let async_value = spawn_result(async { 7usize })
            .await
            .expect("异步返回值任务成功");
        assert_eq!(async_value, 7);

        let async_panic = spawn_result(async {
            panic!("async boom");
            #[allow(unreachable_code)]
            0usize
        })
        .await
        .expect_err("异步 panic 必须透传为 JoinError");
        assert!(async_panic.is_panic());
    }
}
