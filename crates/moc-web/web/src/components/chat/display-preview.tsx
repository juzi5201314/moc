import { type PointerEvent, useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { displayCrop, type Point } from "@/lib/display-crop";
import { useT } from "@/lib/i18n";
import { attachLocal, personal, stopDisplay } from "@/store/personal-browser";

export function DisplayPreview({ sessionId, stream }: { sessionId: string; stream: MediaStream }) {
  const t = useT();
  const video = useRef<HTMLVideoElement>(null),
    canvas = useRef<HTMLCanvasElement>(null);
  const start = useRef<Point | null>(null);
  const [frozen, freeze] = useState(false);
  const [crop, setCrop] = useState<ReturnType<typeof displayCrop>>(null);
  const [ready, setReady] = useState(false);
  useEffect(() => {
    const v = video.current;
    if (!v) return;
    v.srcObject = stream;
    return () => {
      v.srcObject = null;
    };
  }, [stream]);
  function snap() {
    const v = video.current,
      c = canvas.current;
    if (!v?.videoWidth || !v.videoHeight || !c) return false;
    c.width = v.videoWidth;
    c.height = v.videoHeight;
    const ctx = c.getContext("2d");
    if (!ctx) return false;
    ctx.drawImage(v, 0, 0);
    freeze(true);
    return true;
  }
  function reset() {
    start.current = null;
    freeze(false);
    setCrop(null);
    if (canvas.current) canvas.current.width = 0;
  }
  function update(e: PointerEvent<HTMLCanvasElement>) {
    const c = e.currentTarget;
    if (!start.current || !c.hasPointerCapture(e.pointerId)) return;
    setCrop(
      displayCrop(c.getBoundingClientRect(), c.width, c.height, start.current, {
        x: e.clientX,
        y: e.clientY,
      }),
    );
  }
  function capture(full: boolean) {
    const c = canvas.current;
    if (!c || (!frozen && !snap()) || personal(sessionId).stream !== stream) return;
    const area = full ? { x: 0, y: 0, width: c.width, height: c.height } : crop;
    if (!area?.width || !area.height) return;
    const out = document.createElement("canvas");
    out.width = area.width;
    out.height = area.height;
    const ctx = out.getContext("2d");
    if (!ctx) return;
    ctx.drawImage(c, area.x, area.y, area.width, area.height, 0, 0, area.width, area.height);
    const image = out.toDataURL("image/png").split(",")[1];
    if (image) attachLocal(sessionId, [{ image }]);
    reset();
  }
  return (
    <>
      <div className="relative overflow-hidden rounded-xl bg-code">
        <video
          muted
          autoPlay
          playsInline
          ref={video}
          className="block max-h-[55dvh] w-full object-contain"
          onLoadedData={() => setReady(true)}
          onResize={reset}
        />
        <canvas
          ref={canvas}
          className="absolute inset-0 size-full cursor-crosshair touch-none object-contain"
          onPointerDown={(e) => {
            if (!ready || !e.isPrimary || e.button !== 0 || (!frozen && !snap())) return;
            e.currentTarget.setPointerCapture(e.pointerId);
            start.current = { x: e.clientX, y: e.clientY };
            setCrop(null);
          }}
          onPointerMove={update}
          onPointerUp={(e) => {
            update(e);
            start.current = null;
          }}
          onPointerCancel={reset}
        />
        {frozen && crop && canvas.current && (
          <svg
            aria-hidden="true"
            className="pointer-events-none absolute inset-0 size-full text-brand"
            viewBox={`0 0 ${canvas.current.width} ${canvas.current.height}`}
          >
            <rect
              {...crop}
              fill="currentColor"
              fillOpacity=".1"
              stroke="currentColor"
              vectorEffect="non-scaling-stroke"
              strokeWidth="2"
            />
          </svg>
        )}
      </div>
      <div className="flex flex-wrap items-center gap-2">
        <Button disabled={!ready} variant="secondary" onClick={() => capture(true)}>
          {t("personal.full")}
        </Button>
        <Button disabled={!crop} onClick={() => capture(false)}>
          {t("personal.region")}
        </Button>
        {frozen && (
          <Button variant="ghost" onClick={reset}>
            {t("personal.cancel")}
          </Button>
        )}
        <Button className="ml-auto" variant="destructive" onClick={() => stopDisplay(sessionId)}>
          {t("personal.stop")}
        </Button>
      </div>
    </>
  );
}
