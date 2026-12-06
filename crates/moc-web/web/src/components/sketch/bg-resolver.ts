// 底图资源解析器：将工作区相对/绝对路径与会话内部 URI（如 `artifact://browser/*.png`）
// 通过受控 `resource/inspect` + `/fs/raw` 通道转为浏览器可读图片并测量自然像素尺寸。

import { resolveAnchorTarget } from "@/lib/file-target";
import { rawFileUrl } from "@/lib/web-api";
import { rpc } from "@/protocol/client";
import type { ResourceInspectResult } from "@/protocol/types";
import { useTranscript } from "@/store/transcript";
import type { BackgroundImageResolver } from "./compiler";
import { loadHtmlImage } from "./geometry";

/** 为指定会话构造受控底图解析器，支持 `artifact://`、工作区相对路径、绝对路径与直接图片 URL。 */
export function createSessionBackgroundResolver(
  sessionId?: string | null,
): BackgroundImageResolver {
  return async (rawRef: string) => {
    const ref = rawRef.trim();
    if (!ref) return null;

    let imageUrl: string | null = null;
    if (/^(?:data:image\/|blob:|https?:\/\/|\/fs\/raw)/i.test(ref)) {
      imageUrl = ref;
    } else {
      const cwd = sessionId ? (useTranscript.getState().bySession[sessionId]?.info.cwd ?? "") : "";
      const parsed = resolveAnchorTarget(ref, cwd);
      if (parsed?.target.kind === "fs") {
        imageUrl = rawFileUrl(parsed.target.path);
      } else if (parsed?.target.kind === "resource") {
        if (!sessionId || sessionId === "draft-session") return null;
        try {
          const result = await rpc.call<ResourceInspectResult>("resource/inspect", {
            session_id: sessionId,
            refs: [parsed.target.uri],
          });
          const info = result.refs[0];
          if (
            info?.detail &&
            (info.kind === "artifact" || info.kind === "local" || info.kind === "skill")
          ) {
            imageUrl = rawFileUrl(info.detail);
          }
        } catch {
          return null;
        }
      }
    }

    if (!imageUrl) return null;
    try {
      const img = await loadHtmlImage(imageUrl);
      if (img.naturalWidth > 0 && img.naturalHeight > 0) {
        return {
          src: imageUrl,
          naturalWidth: img.naturalWidth,
          naturalHeight: img.naturalHeight,
        };
      }
    } catch {
      return null;
    }
    return null;
  };
}
