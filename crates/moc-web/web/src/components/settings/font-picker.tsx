// 外观字体选择器：支持系统语义预设、上传 TTF/OTF/WOFF/WOFF2 字体管理、自定义字体族输入，
// 以及在支持 Local Font Access API 的桌面 Chromium 浏览器中按需枚举本机已安装字体。

import {
  CheckIcon,
  ChevronDownIcon,
  Loader2Icon,
  RotateCcwIcon,
  Trash2Icon,
  UploadIcon,
} from "lucide-react";
import { type ChangeEvent, type FormEvent, useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import {
  NOTO_SANS_SC_STACK,
  NOTO_SANS_SC_VALUE,
  normalizeFontPref,
  parseUploadedFontId,
  resolveDefaultUiFontStack,
  SYSTEM_FONT_MONO,
  SYSTEM_FONT_SANS,
  SYSTEM_FONT_SERIF,
  uploadedFontFamilyName,
  uploadedFontValue,
} from "@/lib/fonts";
import { useI18n, useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { useUploadedFonts } from "@/store/fonts";

type LocalFontData = { family?: string };
type WindowWithLocalFonts = Window & {
  queryLocalFonts?: () => Promise<LocalFontData[]>;
};

const MAX_VISIBLE_LOCAL_FONTS = 80;
const FONT_FILE_ACCEPT =
  ".ttf,.otf,.woff,.woff2,.zip,font/ttf,font/otf,font/woff,font/woff2,application/zip,application/x-zip-compressed";

function formatFontBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(0)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function supportsLocalFontApi(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof (window as WindowWithLocalFonts).queryLocalFonts === "function"
  );
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function FontPicker({
  kind,
  value,
  label,
  onChange,
}: {
  kind: "ui" | "code";
  value: string;
  label: string;
  onChange: (value: string) => void;
}) {
  const t = useT();
  const locale = useI18n((state) => state.locale);
  const uploadedFonts = useUploadedFonts((state) => state.fonts);
  const loaded = useUploadedFonts((state) => state.loaded);
  const uploading = useUploadedFonts((state) => state.uploading);
  const refreshFonts = useUploadedFonts((state) => state.refresh);
  const uploadFont = useUploadedFonts((state) => state.upload);
  const removeFont = useUploadedFonts((state) => state.remove);

  const [open, setOpen] = useState(false);
  const [deletingId, setDeletingId] = useState<string | null>(null);
  const [localFonts, setLocalFonts] = useState<string[] | null>(null);
  const [loadingLocal, setLoadingLocal] = useState(false);
  const fileInputRef = useRef<HTMLInputElement>(null);

  const normalized = normalizeFontPref(value);
  const uploadedId = parseUploadedFontId(normalized);
  const presetValues =
    kind === "ui" ? new Set(["", "system-ui", NOTO_SANS_SC_VALUE, "serif", "mono"]) : new Set([""]);
  const isCustom =
    normalized !== "" && uploadedId === null && !presetValues.has(normalized.toLowerCase());

  const [draft, setDraft] = useState(isCustom ? normalized : "");

  useEffect(() => {
    setDraft(isCustom ? normalized : "");
  }, [isCustom, normalized]);

  useEffect(() => {
    if (open && !loaded) {
      void refreshFonts();
    }
  }, [open, loaded, refreshFonts]);

  const presets = useMemo(() => {
    if (kind === "code") {
      return [{ value: "", label: t("ss.font_system"), preview: SYSTEM_FONT_MONO }];
    }
    return [
      { value: "", label: t("ss.font_auto"), preview: resolveDefaultUiFontStack(locale) },
      { value: "system-ui", label: t("ss.font_system"), preview: SYSTEM_FONT_SANS },
      { value: NOTO_SANS_SC_VALUE, label: "Noto Sans SC", preview: NOTO_SANS_SC_STACK },
      { value: "serif", label: t("ss.font_serif"), preview: SYSTEM_FONT_SERIF },
      { value: "mono", label: t("ss.font_mono"), preview: SYSTEM_FONT_MONO },
    ];
  }, [kind, t, locale]);

  const triggerLabel = useMemo(() => {
    if (!normalized) return t(kind === "ui" ? "ss.font_auto" : "ss.font_system");
    const lower = normalized.toLowerCase();
    if (kind === "ui" && lower === "system-ui") return t("ss.font_system");
    if (kind === "ui" && lower === NOTO_SANS_SC_VALUE) return "Noto Sans SC";
    if (kind === "ui" && lower === "serif") return t("ss.font_serif");
    if (kind === "ui" && lower === "mono") return t("ss.font_mono");
    if (uploadedId) {
      const matched = uploadedFonts.find((item) => item.id === uploadedId);
      return matched ? matched.name : t("ss.font_system");
    }
    return normalized;
  }, [kind, normalized, t, uploadedFonts, uploadedId]);

  const filteredLocalFonts = useMemo(() => {
    if (!localFonts) return [];
    const query = draft.trim().toLowerCase();
    const matched = query
      ? localFonts.filter((family) => family.toLowerCase().includes(query))
      : localFonts;
    return matched.slice(0, MAX_VISIBLE_LOCAL_FONTS);
  }, [localFonts, draft]);

  const handleSelect = (next: string) => {
    onChange(next);
    setOpen(false);
  };

  const handleApplyCustom = (event: FormEvent) => {
    event.preventDefault();
    const cleaned = normalizeFontPref(draft);
    onChange(cleaned);
    setOpen(false);
  };

  const handleFileChange = async (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    event.target.value = "";
    if (!file) return;
    try {
      const uploaded = await uploadFont(file);
      onChange(uploadedFontValue(uploaded.id));
      toast.success(t("ss.font_upload_ok", { name: uploaded.name }));
    } catch (error) {
      toast.error(t("ss.font_upload_failed", { error: errorText(error) }));
    }
  };

  const handleDelete = async (id: string, name: string) => {
    if (deletingId) return;
    setDeletingId(id);
    try {
      await removeFont(id);
      toast.success(t("ss.font_delete_ok", { name }));
    } catch (error) {
      toast.error(t("ss.font_delete_failed", { error: errorText(error) }));
    } finally {
      setDeletingId(null);
    }
  };

  const handleQueryLocalFonts = async () => {
    if (localFonts) {
      setLocalFonts(null);
      return;
    }
    const query = (window as WindowWithLocalFonts).queryLocalFonts;
    if (!query) return;
    setLoadingLocal(true);
    try {
      const items = await query();
      const unique = new Set<string>();
      for (const item of items) {
        const family = item.family?.trim();
        if (family) unique.add(family);
      }
      const sorted = [...unique].sort((a, b) => a.localeCompare(b));
      if (sorted.length === 0) {
        toast.info(t("ss.font_local_empty"));
      } else {
        setLocalFonts(sorted);
      }
    } catch {
      toast.error(t("ss.font_local_denied"));
    } finally {
      setLoadingLocal(false);
    }
  };

  const canQueryLocal = supportsLocalFontApi();

  return (
    <div className="flex w-full min-w-0 items-center justify-end gap-1">
      {normalized !== "" && (
        <button
          type="button"
          onClick={() => onChange("")}
          aria-label={`${t("sf.reset")} ${label}`}
          title={t("sf.reset")}
          className="flex size-7 shrink-0 items-center justify-center rounded-md text-text-tertiary transition-colors hover:bg-accent hover:text-foreground"
        >
          <RotateCcwIcon className="size-3.5" />
        </button>
      )}
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger asChild>
          <button
            type="button"
            role="combobox"
            aria-expanded={open}
            aria-label={label}
            title={triggerLabel}
            className="flex h-8 min-w-0 flex-1 items-center justify-between gap-2 rounded-lg bg-accent/70 px-2.5 text-left text-ui transition-colors outline-none hover:bg-accent data-[state=open]:bg-accent"
          >
            <span className="min-w-0 truncate">{triggerLabel}</span>
            <ChevronDownIcon className="size-3.5 shrink-0 text-muted-foreground" />
          </button>
        </PopoverTrigger>
        <PopoverContent
          align="end"
          className="max-h-[min(70dvh,var(--radix-popover-content-available-height))] w-[300px] max-w-[calc(100vw-1.5rem)] overflow-y-auto rounded-[10px] bg-popover/95 p-1 backdrop-blur-md"
        >
          <div className="px-2 py-1 text-2xs font-medium text-text-tertiary">
            {t("ss.font_group_presets")}
          </div>
          <div className="space-y-0.5">
            {presets.map((preset) => {
              const active =
                preset.value === "" ? normalized === "" : normalized.toLowerCase() === preset.value;
              return (
                <button
                  key={preset.value || "system"}
                  type="button"
                  onClick={() => handleSelect(preset.value)}
                  className={cn(
                    "flex w-full items-center justify-between gap-2 rounded-md px-2 py-1.5 text-left text-ui transition-colors",
                    active ? "bg-accent text-foreground" : "text-foreground hover:bg-surface-hover",
                  )}
                >
                  <span className="min-w-0 truncate" style={{ fontFamily: preset.preview }}>
                    {preset.label}
                  </span>
                  {active && <CheckIcon className="size-3.5 shrink-0 text-muted-foreground" />}
                </button>
              );
            })}
          </div>

          <div className="my-1 h-px bg-border-subtle" />

          <div className="flex items-center justify-between px-2 py-1">
            <span className="text-2xs font-medium text-text-tertiary">
              {t("ss.font_group_uploaded")}
            </span>
            <button
              type="button"
              disabled={uploading}
              onClick={() => fileInputRef.current?.click()}
              className="inline-flex h-6 items-center gap-1 rounded-md px-1.5 text-2xs text-muted-foreground transition-colors hover:bg-surface-hover hover:text-foreground disabled:pointer-events-none disabled:opacity-50"
            >
              {uploading ? (
                <Loader2Icon className="size-3 animate-spin" />
              ) : (
                <UploadIcon className="size-3" />
              )}
              {t("ss.font_upload")}
            </button>
            <input
              ref={fileInputRef}
              type="file"
              accept={FONT_FILE_ACCEPT}
              aria-label={t("ss.font_upload")}
              onChange={(event) => void handleFileChange(event)}
              className="sr-only"
            />
          </div>

          {uploadedFonts.length > 0 ? (
            <div className="max-h-36 space-y-0.5 overflow-y-auto">
              {uploadedFonts.map((font) => {
                const fontValue = uploadedFontValue(font.id);
                const active = normalized === fontValue;
                const deleting = deletingId === font.id;
                return (
                  <div
                    key={font.id}
                    className={cn(
                      "group/font flex items-center gap-1 rounded-md pr-1 transition-colors",
                      active ? "bg-accent" : "hover:bg-surface-hover",
                    )}
                  >
                    <button
                      type="button"
                      onClick={() => handleSelect(fontValue)}
                      className="flex min-w-0 flex-1 items-center justify-between gap-2 px-2 py-1.5 text-left"
                    >
                      <span className="min-w-0">
                        <span
                          className="block truncate text-ui text-foreground"
                          style={{
                            fontFamily: `"${uploadedFontFamilyName(font.id)}", ${
                              kind === "code" ? SYSTEM_FONT_MONO : SYSTEM_FONT_SANS
                            }`,
                          }}
                        >
                          {font.name}
                        </span>
                        <span className="block text-2xs text-text-tertiary">
                          {font.format.toUpperCase()}
                          {font.variable
                            ? ` ${t("ss.font_variable")}`
                            : (font.faces?.length ?? 1) > 1
                              ? ` · ${t("ss.font_faces_count", { n: font.faces?.length ?? 1 })}`
                              : ""}{" "}
                          · {formatFontBytes(font.size)}
                        </span>
                      </span>
                      {active && <CheckIcon className="size-3.5 shrink-0 text-muted-foreground" />}
                    </button>
                    <button
                      type="button"
                      disabled={deleting}
                      aria-label={t("ss.font_delete", { name: font.name })}
                      title={t("ss.font_delete", { name: font.name })}
                      onClick={() => void handleDelete(font.id, font.name)}
                      className="flex size-6 shrink-0 items-center justify-center rounded-md text-text-tertiary opacity-100 transition-colors hover:text-destructive md:opacity-0 md:group-hover/font:opacity-100 md:focus-visible:opacity-100"
                    >
                      {deleting ? (
                        <Loader2Icon className="size-3 animate-spin" />
                      ) : (
                        <Trash2Icon className="size-3" />
                      )}
                    </button>
                  </div>
                );
              })}
            </div>
          ) : (
            <p className="px-2 py-1 text-2xs text-text-tertiary">{t("ss.font_upload_hint")}</p>
          )}

          <div className="my-1 h-px bg-border-subtle" />

          <div className="flex items-center justify-between px-2 py-1">
            <span className="text-2xs font-medium text-text-tertiary">
              {t("ss.font_group_custom")}
            </span>
            {canQueryLocal && (
              <button
                type="button"
                disabled={loadingLocal}
                onClick={() => void handleQueryLocalFonts()}
                className="inline-flex h-6 items-center gap-1 rounded-md px-1.5 text-2xs text-muted-foreground transition-colors hover:bg-surface-hover hover:text-foreground disabled:pointer-events-none disabled:opacity-50"
              >
                {loadingLocal && <Loader2Icon className="size-3 animate-spin" />}
                {localFonts ? t("ss.font_local_hide") : t("ss.font_local_pick")}
              </button>
            )}
          </div>

          <form onSubmit={handleApplyCustom} className="flex items-center gap-1 px-1.5 pb-1">
            <input
              type="text"
              value={draft}
              onChange={(event) => setDraft(event.target.value)}
              placeholder={
                kind === "code" ? t("ss.code_font_placeholder") : t("ss.font_placeholder")
              }
              aria-label={t("ss.font_group_custom")}
              className="h-7 min-w-0 flex-1 rounded-md bg-accent/65 px-2 text-xs text-foreground placeholder:text-text-tertiary outline-none transition-colors hover:bg-accent focus-visible:bg-accent"
            />
            <button
              type="submit"
              className="inline-flex h-7 shrink-0 items-center rounded-md bg-success/10 px-2.5 text-xs font-medium text-success transition-colors hover:bg-success/15"
            >
              {t("ss.font_apply")}
            </button>
          </form>

          {localFonts && (
            <div className="mt-0.5 max-h-40 space-y-0.5 overflow-y-auto border-t border-border-subtle pt-1">
              {filteredLocalFonts.length === 0 ? (
                <p className="px-2 py-1.5 text-2xs text-text-tertiary">{t("ss.font_local_none")}</p>
              ) : (
                filteredLocalFonts.map((family) => {
                  const active = normalized.toLowerCase() === family.toLowerCase();
                  return (
                    <button
                      key={family}
                      type="button"
                      onClick={() => handleSelect(family)}
                      className={cn(
                        "flex w-full items-center justify-between gap-2 rounded-md px-2 py-1 text-left text-xs transition-colors",
                        active
                          ? "bg-accent text-foreground"
                          : "text-foreground hover:bg-surface-hover",
                      )}
                    >
                      <span
                        className="min-w-0 truncate"
                        style={{
                          fontFamily: `"${family.replaceAll('"', "")}", ${
                            kind === "code" ? SYSTEM_FONT_MONO : SYSTEM_FONT_SANS
                          }`,
                        }}
                      >
                        {family}
                      </span>
                      {active && <CheckIcon className="size-3 shrink-0 text-muted-foreground" />}
                    </button>
                  );
                })
              )}
            </div>
          )}
        </PopoverContent>
      </Popover>
    </div>
  );
}
