// 用户消息正文：有效引用（`#N` 图片、`#name` 文件、`@` 路径、资源 URI）渲染成可点击引用胶囊，
// 其余原样输出。复制时控件带出原始 token，粘贴回输入框不丢引用。

import { memo, useState } from "react";
import { ImagePreviewDialog } from "@/components/chat/image-preview-dialog";
import { LineBlocks, splitInlineNodesByLine } from "@/components/common/plain-lines";
import { RefChip, type RefChipData } from "@/components/common/ref-chip";
import { artifactKindOf, basenameOfUri, resolveArtifactTitle } from "@/lib/artifacts";
import { isResourceUri } from "@/lib/file-target";
import { useT } from "@/lib/i18n";
import { imageSrc, messageImageTarget } from "@/lib/image-attachments";
import { useRefInfo } from "@/lib/ref-inspect";
import { scanRefs } from "@/lib/refs";
import { formatResourceChipDetail } from "@/lib/session-artifacts";
import type { UserAttachment } from "@/lib/transcript-model";
import type { ImageSource } from "@/protocol/types";
import { openFile, revealDir, useFiles } from "@/store/files";
import { useTranscript } from "@/store/transcript";

export const RefText = memo(function RefText({
  sessionId,
  messageId,
  text,
  images,
  imageNumbers,
  attachments,
  className,
}: {
  sessionId: string;
  messageId?: string;
  text: string;
  images: ImageSource[];
  imageNumbers?: number[];
  attachments: UserAttachment[];
  className?: string;
}) {
  const t = useT();
  const [preview, setPreview] = useState<{
    src: string;
    number: number;
    messageId?: string;
    index: number;
  } | null>(null);
  const canNavigate = sessionId !== "draft-session";
  const known = useTranscript((state) => state.bySession[sessionId]?.userImages);
  const count = useTranscript((state) => state.bySession[sessionId]?.userImageCount ?? 0);
  const plans = useTranscript((state) =>
    canNavigate ? state.bySession[sessionId]?.plans : undefined,
  );
  const resourceTitles = useFiles((state) =>
    canNavigate ? state.bySession[sessionId]?.resourceTitles : undefined,
  );
  const files = attachments.flatMap((attachment) =>
    attachment.ref ? [{ name: attachment.ref.slice(1), path: attachment.path }] : [],
  );
  const leadGoal = /^\s*\/goal(?=\s|$)/.exec(text);
  const command = leadGoal ? { start: leadGoal[0].indexOf("/"), end: leadGoal[0].length } : null;
  const spans = scanRefs(text, {
    command,
    imageCount: Math.max(count, imageNumbers?.at(-1) ?? images.length),
    fileNames: files.map((file) => file.name),
  });
  const tokens = [
    ...new Set(spans.filter((span) => span.kind === "resource").map((span) => span.token)),
  ];
  const refInfo = useRefInfo(canNavigate ? sessionId : null, tokens);
  const out: React.ReactNode[] = [];
  let cursor = 0;
  for (const span of spans) {
    let chip: RefChipData | null | undefined;
    let onClick: (() => void) | undefined;
    if (span.kind === "command") {
      chip = { kind: "command", label: span.token };
    } else if (span.kind === "image") {
      const n = Number(span.token.slice(1));
      const index = imageNumbers ? imageNumbers.indexOf(n) : n - 1;
      const source = images[index] ? { source: images[index], messageId, index } : known?.[n];
      const src = source && imageSrc(source.source);
      chip = { kind: "image", label: span.token, thumb: src, interactive: Boolean(src) };
      if (source && src)
        onClick = () =>
          setPreview({ src, number: n, messageId: source.messageId, index: source.index });
    } else if (span.kind === "file-ref") {
      const file = files.find((entry) => entry.name === span.token.slice(1));
      if (file) {
        const clickable = canNavigate && Boolean(file.path);
        chip = {
          kind: "file-ref",
          label: file.name,
          iconPath: file.path ?? file.name,
          detail: file.path,
          interactive: clickable,
        };
        if (clickable && file.path) {
          const targetPath = file.path;
          onClick = () => openFile(sessionId, { kind: "fs", path: targetPath });
        }
      }
    } else {
      const info = refInfo(span.token);
      if (info) {
        const isAt = span.token.startsWith("@");
        const isRes = !isAt && isResourceUri(span.token);
        const clickable = canNavigate && ((isAt && Boolean(info.detail)) || isRes);
        const planTitle =
          info.kind === "local"
            ? plans?.find((plan) => plan.path === span.token)?.title
            : undefined;
        const artKind = isRes ? artifactKindOf(span.token) : null;
        const label = planTitle
          ? resolveArtifactTitle({ uri: span.token, kind: "plan", planTitle })
          : artKind && info.label === basenameOfUri(span.token)
            ? resolveArtifactTitle({
                uri: span.token,
                kind: artKind,
                backendTitle: resourceTitles?.[span.token],
              })
            : info.label;
        chip = {
          kind: info.kind,
          label,
          iconPath: isAt ? (info.detail ?? info.label) : span.token,
          detail: formatResourceChipDetail(span.token, info),
          interactive: clickable,
        };
        if (clickable) {
          if (isRes) {
            const uri = span.token;
            onClick = () => openFile(sessionId, { kind: "resource", uri });
          } else if (info.detail) {
            const targetPath = info.detail;
            onClick =
              info.kind === "dir"
                ? () => revealDir(sessionId, targetPath)
                : () => openFile(sessionId, { kind: "fs", path: targetPath });
          }
        }
      }
    }
    if (!chip) continue;
    out.push(text.slice(cursor, span.from));
    out.push(<RefChip key={span.from} chip={chip} raw={span.token} onClick={onClick} />);
    cursor = span.to;
  }
  out.push(text.slice(cursor));
  return (
    <>
      <LineBlocks lines={splitInlineNodesByLine(out)} className={className} />
      <ImagePreviewDialog
        open={preview !== null}
        src={preview?.src ?? null}
        alt={t("th.image_preview")}
        title={preview ? `#${preview.number}` : t("th.image_preview")}
        commentTarget={
          preview?.messageId
            ? messageImageTarget(sessionId, preview.messageId, preview.index, preview.number)
            : undefined
        }
        onOpenChange={(open) => !open && setPreview(null)}
      />
    </>
  );
});
