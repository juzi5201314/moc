// 入口由服务端在校验 Host 和对端后标记，不从 URL 参数推断。
const marker =
  typeof document === "undefined"
    ? null
    : document.querySelector<HTMLMetaElement>('meta[name="moc-remote"]');
export const isRemote = marker !== null;
export const isDirect = marker?.content === "direct";
