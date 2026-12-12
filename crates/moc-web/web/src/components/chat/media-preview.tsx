import { useEffect, useState } from "react";
import { formatDuration } from "@/lib/format";
import { useT } from "@/lib/i18n";
import { rawFileUrl } from "@/lib/web-api";
import type { ComposerFile } from "@/store/composer";

function mediaKind(name: string) {
  if (/\.(mp4|mov|m4v|webm|mpeg|mpg|avi)$/i.test(name)) return "video";
  if (/\.(mp3|wav|ogg|oga|flac|aac|m4a)$/i.test(name)) return "audio";
  return null;
}

export function MediaPreview({
  file,
  inputs,
}: {
  file: ComposerFile;
  inputs?: readonly string[] | null;
}) {
  const kind = mediaKind(file.path ?? file.blob?.name ?? file.name);
  if (!kind) return null;
  return <Preview file={file} kind={kind} native={inputs?.includes(kind)} />;
}

function Preview({
  file,
  kind,
  native,
}: {
  file: ComposerFile;
  kind: "audio" | "video";
  native?: boolean;
}) {
  const t = useT();
  const [local, setLocal] = useState<string>();
  const [duration, setDuration] = useState(0);
  useEffect(() => {
    if (!file.blob) return;
    const url = URL.createObjectURL(file.blob);
    setLocal(url);
    return () => URL.revokeObjectURL(url);
  }, [file.blob]);
  const src = file.path ? rawFileUrl(file.path) : local;
  const Player = kind;
  return (
    <>
      {src && (
        <Player
          src={src}
          muted
          playsInline
          preload="metadata"
          aria-hidden="true"
          className={kind === "video" ? "size-6 shrink-0 rounded object-cover" : "hidden"}
          onLoadedMetadata={(event) => setDuration(event.currentTarget.duration)}
        />
      )}
      {Number.isFinite(duration) && duration > 0 && (
        <span className="text-2xs text-muted-foreground tabular-nums">
          {formatDuration(duration * 1000)}
        </span>
      )}
      {native !== undefined && (
        <span
          className={native ? "text-2xs text-muted-foreground" : "text-2xs text-warn"}
          title={native ? t("cb.send_media") : t("cb.path_only_hint")}
        >
          {native ? t("cb.native_media") : t("cb.path_only")}
        </span>
      )}
    </>
  );
}
