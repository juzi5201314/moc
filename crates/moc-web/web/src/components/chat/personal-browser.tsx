import {
  CameraIcon,
  GlobeIcon,
  MonitorUpIcon,
  PanelRightOpenIcon,
  SquareIcon,
  XIcon,
} from "lucide-react";
import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { DropdownMenuItem, DropdownMenuSeparator } from "@/components/ui/dropdown-menu";
import { Input } from "@/components/ui/input";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { usePanel } from "@/store/panel";
import {
  type Candidate,
  control,
  disconnect,
  listTabs,
  patchPersonal,
  shareDisplay,
  stopDisplay,
  usePersonal,
} from "@/store/personal-browser";
import { useUi } from "@/store/ui";
import { DisplayPreview } from "./display-preview";
import { ImagePreview } from "./image-preview-dialog";

type Props = { sessionId: string };
function useLabel(key: string) {
  const t = useT(),
    { source, stream } = usePersonal(key);
  return stream
    ? t("personal.sharing")
    : source
      ? `${source.title || "Browser"} · ${source.write ? t("personal.allowed") : t("personal.view")}`
      : null;
}
export function BrowserChoices({ sessionId: key }: Props) {
  const t = useT(),
    label = useLabel(key);
  return (
    <>
      {label && (
        <>
          <DropdownMenuItem onSelect={() => patchPersonal(key, { dialog: "manage" })}>
            <span className="truncate">{label}</span>
          </DropdownMenuItem>
          <DropdownMenuSeparator />
        </>
      )}
      <DropdownMenuItem onSelect={() => listTabs(key)}>
        <GlobeIcon />
        {t("personal.use")}
      </DropdownMenuItem>
      <DropdownMenuItem onSelect={() => void shareDisplay(key)}>
        <MonitorUpIcon />
        {t("personal.share")}
      </DropdownMenuItem>
      <DropdownMenuItem onSelect={() => usePanel.getState().openTab(key, { kind: "browser" })}>
        <PanelRightOpenIcon />
        {t("personal.open")}
      </DropdownMenuItem>
    </>
  );
}
export function BrowserSource({ sessionId: key }: Props) {
  const t = useT(),
    label = useLabel(key),
    { stream } = usePersonal(key);
  if (!label) return null;
  return (
    <div className="flex min-w-0 items-center">
      <Button
        variant="ghost"
        size="sm"
        className="max-w-40"
        onClick={() => patchPersonal(key, { dialog: stream ? "preview" : "manage" })}
      >
        <span className="truncate">{label}</span>
      </Button>
      {stream && (
        <Button
          size="sm"
          variant="destructive"
          aria-label={t("personal.stop")}
          onClick={() => stopDisplay(key)}
        >
          <SquareIcon />
        </Button>
      )}
    </div>
  );
}
function TabChooser({ sessionId: key }: Props) {
  const t = useT(),
    { tabs, error } = usePersonal(key);
  const [query, search] = useState(""),
    [chosen, select] = useState<Candidate>();
  const filtered = tabs?.filter((tab) =>
    `${tab.title} ${tab.url}`.toLowerCase().includes(query.toLowerCase()),
  );
  if (error)
    return (
      <>
        <p className="text-ui text-muted-foreground">
          {key === "draft-session" ? t("personal.draft") : t("personal.config")}
        </p>
        <div className="flex flex-wrap gap-2">
          <Button
            variant="secondary"
            onClick={() => {
              disconnect(key);
              useUi.getState().set({ settings: { open: true, section: "browser" } });
            }}
          >
            Browser settings
          </Button>
          <Button onClick={() => void shareDisplay(key)}>{t("personal.share")}</Button>
        </div>
      </>
    );
  if (chosen)
    return (
      <>
        <div className="break-words text-sm">
          {chosen.title}
          <div className="text-ui text-muted-foreground">{chosen.url}</div>
        </div>
        <div className="flex flex-wrap gap-2">
          <Button onClick={() => control(key, { type: "confirm", id: chosen.id, write: false })}>
            {t("personal.view")}
          </Button>
          <Button
            variant="secondary"
            onClick={() => control(key, { type: "confirm", id: chosen.id, write: true })}
          >
            {t("personal.allow")}
          </Button>
          <Button variant="ghost" onClick={() => select(undefined)}>
            {t("personal.back")}
          </Button>
        </div>
      </>
    );
  return (
    <>
      <div className="flex gap-2">
        <Input
          placeholder={t("personal.search")}
          value={query}
          onChange={(e) => search(e.target.value)}
        />
        <Button variant="secondary" onClick={() => listTabs(key)}>
          {t("personal.refresh")}
        </Button>
      </div>
      <div className="flex max-h-[50dvh] flex-col overflow-y-auto">
        {filtered?.map((tab) => (
          <Button
            key={tab.id}
            variant="ghost"
            className="h-auto flex-col items-start gap-0.5"
            onClick={() => select(tab)}
          >
            <span className="max-w-full truncate">{tab.title || tab.url}</span>
            <span className="max-w-full truncate text-xs text-muted-foreground">{tab.url}</span>
          </Button>
        ))}
        {!filtered?.length && (
          <span className="text-ui text-muted-foreground">
            {filtered ? t("personal.empty") : "…"}
          </span>
        )}
      </div>
    </>
  );
}
export function PersonalDialog({ sessionId: key }: Props) {
  const { dialog, stream, source } = usePersonal(key),
    t = useT();
  useEffect(
    () => () => {
      stopDisplay(key);
    },
    [key],
  );
  if (!dialog) return null;
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) {
          if (dialog === "choose") disconnect(key);
          else patchPersonal(key, { dialog: undefined });
        }
      }}
    >
      <DialogContent
        className={cn("max-h-[90dvh] overflow-y-auto max-sm:p-4", stream && "sm:max-w-3xl")}
      >
        <DialogHeader className="pr-8">
          <DialogTitle>
            {stream ? t("personal.sharing") : source?.title || t("personal.use")}
          </DialogTitle>
          <DialogDescription>
            {stream ? t("personal.local") : t("personal.scope")}
          </DialogDescription>
        </DialogHeader>
        {dialog === "choose" ? (
          <TabChooser sessionId={key} />
        ) : stream ? (
          <DisplayPreview stream={stream} sessionId={key} />
        ) : (
          source && (
            <div className="flex flex-wrap gap-2">
              <Button onClick={() => control(key, { type: "pick" })}>{t("personal.pick")}</Button>
              <Button variant="secondary" onClick={() => control(key, { type: "capture" })}>
                <CameraIcon />
                {t("personal.capture")}
              </Button>
              <Button
                variant="secondary"
                onClick={() => control(key, { type: "grant", write: !source.write })}
              >
                {source.write ? t("personal.revoke") : t("personal.allow")}
              </Button>
              <Button variant="destructive" onClick={() => disconnect(key)}>
                {t("personal.disconnect")}
              </Button>
            </div>
          )
        )}
      </DialogContent>
    </Dialog>
  );
}
export function PersonalAttachments({ sessionId: key, base }: Props & { base: number }) {
  const t = useT(),
    { items, sending } = usePersonal(key);
  if (!items.length) return null;
  let number = base;
  return (
    <div className="flex flex-wrap items-center gap-2 py-1">
      {items.map((item) => (
        <div
          key={item.id}
          className="flex min-w-0 items-center gap-1 rounded-lg bg-accent px-1 text-xs"
        >
          {item.image && (
            <>
              <ImagePreview
                placement="attachment"
                src={`data:image/png;base64,${item.image}`}
                title={t("th.image_preview")}
                alt={item.name || t("personal.capture")}
              >
                {(preview) => (
                  <Button
                    aria-label={t("th.image_preview")}
                    variant="ghost"
                    className="size-10 p-0"
                    onClick={preview}
                  >
                    <img
                      alt=""
                      className="size-10 rounded-md object-cover"
                      src={`data:image/png;base64,${item.image}`}
                    />
                  </Button>
                )}
              </ImagePreview>
              <span>#{++number}</span>
            </>
          )}
          {item.ref && <span className="max-w-40 truncate">{item.name || item.role}</span>}
          <Button
            disabled={sending}
            variant="ghost"
            size="sm"
            aria-label={t("personal.remove")}
            onClick={() => patchPersonal(key, { items: items.filter((i) => i !== item) })}
          >
            <XIcon />
          </Button>
        </div>
      ))}
    </div>
  );
}
