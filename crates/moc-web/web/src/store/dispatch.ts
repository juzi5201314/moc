// 只消费 Core 有序事件。重连、空闲和关闭设置均不触发发送。
import { queueChanged, steeringApplied } from "./queue";
import { subscribeSessionUpdate } from "./subscriptions";

subscribeSessionUpdate(({ session_id: sid, update, operation_id }) => {
  if (update.type === "queue_changed") queueChanged(sid, update.queue);
  if (update.type === "steering_applied") steeringApplied(sid, operation_id, update.id);
});
