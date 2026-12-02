// 用户上传的自定义字体清单状态：从 `GET /fonts` 加载，上传/删除后通过
// BroadcastChannel 同步到同浏览器的其他标签页；删除正在使用的字体时自动复位为系统默认。

import { create } from "zustand";
import {
  ALLOWED_FONT_EXTENSIONS,
  MAX_FONT_UPLOAD_BYTES,
  MAX_FONT_ZIP_UPLOAD_BYTES,
  uploadedFontValue,
} from "@/lib/fonts";
import { t } from "@/lib/i18n";
import {
  deleteUploadedFont,
  listUploadedFonts,
  type UploadedFont,
  uploadFontFile,
} from "@/lib/web-api";
import { clientListeners } from "@/protocol/client";
import { usePrefs } from "@/store/prefs";

type FontsStore = {
  fonts: UploadedFont[];
  loaded: boolean;
  loading: boolean;
  uploading: boolean;
  refresh: () => Promise<void>;
  upload: (file: File) => Promise<UploadedFont>;
  remove: (id: string) => Promise<void>;
};

const channel =
  typeof BroadcastChannel === "undefined" ? null : new BroadcastChannel("moc-web-fonts");

function hasAllowedExtension(fileName: string): boolean {
  const lower = fileName.toLowerCase();
  return ALLOWED_FONT_EXTENSIONS.some((ext) => lower.endsWith(ext));
}

export const useUploadedFonts = create<FontsStore>()((set, get) => ({
  fonts: [],
  loaded: false,
  loading: false,
  uploading: false,

  refresh: async () => {
    set({ loading: true });
    try {
      const fonts = await listUploadedFonts();
      set({ fonts, loaded: true, loading: false });
    } catch {
      set({ loading: false });
    }
  },

  upload: async (file) => {
    if (!hasAllowedExtension(file.name)) {
      throw new Error(t("ss.font_upload_invalid_ext"));
    }
    const isZip = file.name.toLowerCase().endsWith(".zip");
    if (file.size > (isZip ? MAX_FONT_ZIP_UPLOAD_BYTES : MAX_FONT_UPLOAD_BYTES)) {
      throw new Error(t(isZip ? "ss.font_upload_zip_too_large" : "ss.font_upload_too_large"));
    }
    set({ uploading: true });
    try {
      const uploaded = await uploadFontFile(file);
      const next = [...get().fonts.filter((item) => item.id !== uploaded.id), uploaded];
      set({ fonts: next, loaded: true, uploading: false });
      channel?.postMessage({ type: "sync", fonts: next });
      return uploaded;
    } catch (error) {
      set({ uploading: false });
      throw error;
    }
  },

  remove: async (id) => {
    await deleteUploadedFont(id);
    const next = get().fonts.filter((item) => item.id !== id);
    set({ fonts: next });
    channel?.postMessage({ type: "sync", fonts: next });

    // 删除正在生效的上传字体时自动回退到系统默认，避免悬空引用。
    const target = uploadedFontValue(id);
    const prefs = usePrefs.getState();
    const patch: { fontFamily?: string; codeFontFamily?: string } = {};
    if (prefs.fontFamily === target) patch.fontFamily = "";
    if (prefs.codeFontFamily === target) patch.codeFontFamily = "";
    if (patch.fontFamily !== undefined || patch.codeFontFamily !== undefined) {
      prefs.set(patch);
    }
  },
}));

clientListeners.ready.add(() => {
  void useUploadedFonts.getState().refresh();
});

channel?.addEventListener(
  "message",
  (event: MessageEvent<{ type?: string; fonts?: UploadedFont[] }>) => {
    if (event.data?.type === "sync" && Array.isArray(event.data.fonts)) {
      useUploadedFonts.setState({ fonts: event.data.fonts, loaded: true });
    }
  },
);
