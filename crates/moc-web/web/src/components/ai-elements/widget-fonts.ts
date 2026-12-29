import { useEffect, useState } from "react";
import { fontDataUrl } from "@/lib/font-data";
import { buildUploadedFontFaceRule, type UploadedFontFaceRef, uploadedFontFileUrl } from "@/lib/fonts";
import { isRemote } from "@/lib/remote-entry";
import { buildWidgetFontCss } from "./widget-document";

async function inlineFace(face: UploadedFontFaceRef) {
  const data = await fontDataUrl(new URL(uploadedFontFileUrl(face.fileId), location.origin).href);
  return buildUploadedFontFaceRule(face, () => data);
}

/** 沙盒没有同源权限。只由已配对的父页读取实际引用的字面，不把凭据交给 Widget。 */
export function useWidgetFontCss(faces: readonly UploadedFontFaceRef[]) {
  const [loaded, setLoaded] = useState<{ faces: readonly UploadedFontFaceRef[]; css: string }>();
  useEffect(() => {
    if (!isRemote || !faces.length) return;
    let active = true;
    void Promise.all(faces.map((face) => inlineFace(face).catch(() => ""))).then((rules) => {
      if (active) setLoaded({ faces, css: rules.join("\n") });
    });
    return () => { active = false; };
  }, [faces]);
  if (!isRemote) return buildWidgetFontCss(faces);
  return buildWidgetFontCss() + (loaded?.faces === faces ? loaded.css : "");
}
