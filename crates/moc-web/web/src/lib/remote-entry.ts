// 仅专用监听器的入口 HTML 带此标记，不能根据域名或 URL 参数切换认证方式。
export const isRemote =
  typeof document !== "undefined" && document.querySelector('meta[name="moc-remote"]') !== null;
