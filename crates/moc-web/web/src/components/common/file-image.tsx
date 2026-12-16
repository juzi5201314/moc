// 正文与文件侧栏共享文件图片加载：会话资源先查真实路径，再走带认证的原始字节通道。

import { useMemo } from "react";
import { ProseImage } from "@/components/common/prose-image";
import type { FileTarget } from "@/lib/file-target";
import { useRefLookup } from "@/lib/ref-inspect";
import { rawFileUrl } from "@/lib/web-api";

export function isImageFile(target: FileTarget): boolean {
  const path = target.kind === "fs" ? target.path : target.uri;
  return /\.(?:png|jpe?g|gif|webp|avif|bmp|ico|svg)$/i.test(path);
}

export function FileImage({
  sessionId,
  target,
  alt,
  title,
  selectable,
}: {
  sessionId: string | null;
  target: FileTarget;
  alt?: string;
  title?: string;
  selectable?: boolean;
}) {
  const uri = target.kind === "resource" ? target.uri : null;
  const tokens = useMemo(() => (uri ? [uri] : []), [uri]);
  const inspectSessionId = sessionId === "draft-session" ? null : sessionId;
  const lookup = useRefLookup(inspectSessionId, tokens);
  let src: string | undefined;
  let pending = false;
  if (target.kind === "fs") {
    src = rawFileUrl(target.path);
  } else if (uri) {
    const state = lookup(uri);
    pending = Boolean(inspectSessionId) && state.status === "pending";
    // 仅文件型资源的 detail 是路径；工具与技能根的 detail 是说明文字。
    if (
      state.status === "valid" &&
      state.info.detail &&
      (state.info.kind === "artifact" ||
        state.info.kind === "local" ||
        (state.info.kind === "skill" && uri.slice("skill://".length).includes("/")))
    ) {
      src = rawFileUrl(state.info.detail);
    }
  }
  return (
    <ProseImage
      key={src ?? uri}
      src={src}
      alt={alt}
      title={title}
      pending={pending}
      sessionId={sessionId}
      file={target.kind === "fs" ? target.path : target.uri}
      selectable={selectable}
    />
  );
}
