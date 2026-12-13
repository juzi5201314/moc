// 会话附属状态释放注册表：各辅助 store 自行注册清理回调，
// 避免 lifecycle.ts 反向静态导入业务/懒加载 store 而引入循环依赖、额外分包耦合或模块加载副作用。

type SessionCleanup = (sessionId: string) => void;

const cleanups = new Set<SessionCleanup>();

/** 注册会话关闭或删除时的清理回调。 */
export function registerSessionCleanup(cleanup: SessionCleanup): void {
  cleanups.add(cleanup);
}

/** 触发所有已加载辅助 store 的指定会话清理回调。 */
export function runSessionCleanups(sessionId: string): void {
  for (const cleanup of cleanups) {
    cleanup(sessionId);
  }
}
