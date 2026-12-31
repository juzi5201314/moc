// 只在用户明确提交时组装独立载荷，不修改用于存储、广播及历史的 Draft。
import { toast } from "sonner";
import { t } from "@/lib/i18n";
import { expandPastes } from "@/lib/pastes";
import { remapFileRefs, remapImageRefs } from "@/lib/refs";
import { isCompacting } from "@/lib/transcript-model";
import { sendPrompt } from "./actions";
import {
  type Attachment,
  type Draft,
  imageBase,
  rebaseDraftImages,
  sameImage,
  toInput,
  useComposer,
} from "./composer";
import { patchPersonal, personal, validateLocal } from "./personal-browser";
import { useTranscript } from "./transcript";

function busy(key: string) {
  const view = useTranscript.getState().bySession[key];
  return view?.running || view?.activeOperationId || view?.mainOperationId || isCompacting(view);
}

// 后台会话可能从其他标签读回结构化克隆；按内容识别已发附件，不把同 ID 的编辑当成重编号。
function sameAttachment(a: Attachment, b: Attachment) {
  return (
    a === b ||
    (a.name === b.name &&
      a.detail === b.detail &&
      a.sketchUri === b.sketchUri &&
      sameImage(a.source, b.source) &&
      (a.comment === b.comment || JSON.stringify(a.comment) === JSON.stringify(b.comment)) &&
      (a.sketch === b.sketch || JSON.stringify(a.sketch) === JSON.stringify(b.sketch)))
  );
}

// 入账通知可能先于 RPC 回执，输入框此时已把普通图片和正文中的 #N 一起重编号。
function releaseSentDraft(key: string, sent: Draft | undefined) {
  const composer = useComposer.getState();
  const draft = composer.drafts[key];
  if (!sent || !draft || draft.prompt) return;
  if (draft === sent) return composer.clearDraft(key);

  // 切到其他对话时输入框已卸载，可能尚未按入账通知重编号。
  const base = useTranscript.getState().bySession[key]?.userImageCount ?? imageBase(draft.images);
  const current = rebaseDraftImages(draft, base);
  const sentBase = imageBase(sent.images);
  const sentIndices = new Map(sent.images.map((image, i) => [image.id, i]));
  const images: Attachment[] = [];
  const numbers = current.images.map((image) => {
    const old = sentIndices.get(image.id);
    // 用户在回执前继续引用已入账的图片时，改回它在聊天记录里的编号。
    if (old !== undefined && sameAttachment(sent.images[old], image)) {
      const number = sentBase + old + 1;
      return number <= base ? number : null;
    }
    const number = base + images.length + 1;
    images.push({ ...image, number });
    return number;
  });
  const sentFiles = new Map(sent.files.map((file) => [file.id, file]));
  const files = current.files.filter((file) => {
    const old = sentFiles.get(file.id);
    return !old || old.path !== file.path || old.name !== file.name || old.size !== file.size;
  });
  const sameText =
    current.text === rebaseDraftImages(sent, base).text &&
    (current.pastes === sent.pastes ||
      expandPastes(current.text, current.pastes) === expandPastes(current.text, sent.pastes)) &&
    current.planGrill === sent.planGrill;
  if (sameText) {
    if (!images.length && !files.length) return composer.clearDraft(key);
    return composer.restore(key, { text: "", images, files });
  }
  if (images.length === current.images.length && files.length === current.files.length) return;
  const remaining = new Set(files.map((file) => file.name));
  const text = remapFileRefs(
    remapImageRefs(current.text, base + numbers.length, (n) =>
      n > base ? numbers[n - base - 1] : n,
    ),
    current.files.map((file) => file.name),
    (name) => (remaining.has(name) ? name : null),
  );
  composer.restore(key, { ...current, text, images, files });
}

export async function sendPersonal(
  key: string,
  draft: Draft | undefined,
  base: number,
  acceptsImages: boolean,
) {
  const { items, sending } = personal(key);
  if (sending || !items.length) return;
  const { text = "", images = [], files = [], pastes = [] } = draft ?? {};
  if (busy(key) || draft?.prompt || text.startsWith("!") || files.some((f) => !f.path)) {
    toast.warning(t("personal.retry"));
    return;
  }
  if (!acceptsImages && (images.length || items.some((item) => item.image))) {
    toast.warning(t("cb.images_retained"));
    return;
  }
  let target = key;
  let success = false;
  patchPersonal(key, { sending: true });
  try {
    if (
      !(await validateLocal(key, items)) ||
      personal(key).items !== items ||
      useComposer.getState().drafts[key] !== draft ||
      busy(key)
    )
      return;
    const attachments: Attachment[] = [...images];
    const descriptions = items.map((item) => {
      const number = base + attachments.length + 1;
      if (item.image) {
        attachments.push({
          id: item.id,
          name: "capture.png",
          number,
          source: { Base64: { media_type: "image/png", data: item.image } },
        });
      }
      return [
        item.image && `#${number}`,
        item.ref &&
          `page.ref(${JSON.stringify(item.ref)}) ${JSON.stringify([item.role, item.name])}`,
      ]
        .filter(Boolean)
        .join(" ");
    });
    const input = toInput(
      [expandPastes(text.trim(), pastes), ...descriptions].filter(Boolean).join("\n"),
      attachments,
      files,
    );
    await sendPrompt(key, input, {
      personal: {
        target(id) {
          if (personal(key).items !== items || busy(id)) return false;
          if (id !== key) {
            patchPersonal(id, { items, sending: true });
            patchPersonal(key, { items: [], sending: false });
            target = id;
          }
          return true;
        },
        sent() {
          success = true;
        },
      },
    });
    if (success) {
      patchPersonal(target, { items: personal(target).items.filter((i) => !items.includes(i)) });
      releaseSentDraft(target, draft);
    }
  } finally {
    if (personal(target).sending) patchPersonal(target, { sending: false });
    if (!success) toast.warning(t("personal.retry"));
  }
}
