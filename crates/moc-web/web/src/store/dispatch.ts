// 待发区派发：steer 被 core 应用后移出待发区；队列项在操作结束且在线同步完成后自动发送。
// 设置或全局 skills 维护期间暂停派发，解除后补发。
// Unattended 自动批准由 Core 在收尾边界处理。

import { dispatchNext } from "./actions";
import { useComposer } from "./composer";
import { getSubscription, subscribeSessionUpdate, useSubscriptions } from "./subscriptions";
import { dispatchPaused, useUi } from "./ui";

subscribeSessionUpdate(({ session_id: sessionId, update }) => {
  if (update.type === "steering_applied") {
    const item = (useComposer.getState().pending[sessionId] ?? []).find(
      (entry) => entry.kind === "steer" && entry.steerId === update.id,
    );
    if (item) useComposer.getState().removePending(sessionId, item.key);
  } else if (update.type === "prompt_finished" || update.type === "operation_finished") {
    // 仅在 Core 确已空闲且本连接同步完成时续发待发队列（dispatchNext 内校验在线与同步状态）。
    queueMicrotask(() => dispatchNext(sessionId));
  }
});

// 完成事件可能已包含在快照中，不会再次推送。只在提交快照、回放完缓冲事件后续发，
// 不把取消 attach 或 detach 导致的同步标记清除当作成功。
useSubscriptions.subscribe(({ syncing }, previous) => {
  for (const id of Object.keys(previous.syncing)) {
    if (!syncing[id] && getSubscription(id)?.subscriptionId) dispatchNext(id);
  }
});

let wasPaused = dispatchPaused(useUi.getState());
useUi.subscribe((state) => {
  const paused = dispatchPaused(state);
  if (wasPaused && !paused) {
    for (const sessionId of Object.keys(useComposer.getState().pending)) dispatchNext(sessionId);
  }
  wasPaused = paused;
});
