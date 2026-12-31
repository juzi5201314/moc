import { afterEach, expect, it, vi } from "vitest";
import { restoreDraftFromStorage, sanitizeDraftForStorage } from "@/lib/draft-storage";
import { createPaste } from "@/lib/pastes";
import { applyUpdate, createView } from "@/lib/transcript-model";
import type { SessionInfo } from "@/protocol/types";
import { rebaseDraftImages, useComposer } from "./composer";
import { attachLocal, discardPersonal, personal } from "./personal-browser";
import { sendPersonal } from "./personal-send";
import { useTranscript } from "./transcript";

const prompt = vi.hoisted(() => vi.fn());
vi.mock("./actions", () => ({ sendPrompt: prompt }));

afterEach(() => {
  discardPersonal("a");
  useComposer.getState().deleteDrafts(["a"]);
  useTranscript.getState().drop("a");
  prompt.mockReset();
});

it("临时附件直发失败保留原草稿，手动重试只释放已发送项", async () => {
  useComposer.getState().setText("a", "ordinary");
  const draft = useComposer.getState().drafts.a;
  attachLocal("a", [{ image: "pixels" }]);
  const items = personal("a").items;
  prompt.mockResolvedValueOnce(undefined);
  await sendPersonal("a", draft, 4, true);
  expect(personal("a").items).toBe(items);
  expect(useComposer.getState().drafts.a).toBe(draft);
  expect(prompt).toHaveBeenCalledTimes(1);
  expect(prompt.mock.calls[0][1]).toMatchObject([
    { type: "text", text: "ordinary\n#5" },
    { type: "image", source: { Base64: { data: "pixels" } } },
  ]);
  expect(useComposer.getState().pending.a).toBeUndefined();
  prompt.mockImplementationOnce((_key, _input, options) => {
    options.personal.sent();
    attachLocal("a", [{ image: "next" }]);
    useComposer.getState().setText("a", "new text");
  });
  await sendPersonal("a", draft, 4, true);
  expect(prompt).toHaveBeenCalledTimes(2);
  expect(personal("a").items.map((i) => i.image)).toEqual(["next"]);
  expect(useComposer.getState().drafts.a.text).toBe("new text");
});

it("混合发送的入账早于回执：失败可重试，成功清理重编号后的普通图文", async () => {
  const composer = useComposer.getState();
  composer.addImage("a", { id: "img", name: "one", source: { Url: "one" } });
  composer.setText("a", "ordinary #1");
  attachLocal("a", [{ image: "pixels" }]);
  const draft = useComposer.getState().drafts.a;
  await sendPersonal("a", draft, 0, true);
  expect(useComposer.getState().drafts.a).toBe(draft);
  expect(personal("a").items).toHaveLength(1);
  prompt.mockImplementationOnce((_key, _input, options) => {
    const view = createView({ id: "a" } as SessionInfo);
    applyUpdate(view, {
      type: "user_message_committed",
      entry: {
        id: "entry",
        at_ms: 1,
        message: {
          role: "User",
          content: [
            { Text: "ordinary #1\n#2" },
            { Image: { source: { Url: "one" } } },
            { Image: { source: { Base64: { media_type: "image/png", data: "pixels" } } } },
          ],
        },
      },
    });
    expect(view.userImageCount).toBe(2);
    composer.restore("a", rebaseDraftImages(draft, view.userImageCount ?? 0));
    expect(useComposer.getState().drafts.a.text).toBe("ordinary #3");
    options.personal.sent();
  });
  await sendPersonal("a", draft, 0, true);
  expect(prompt).toHaveBeenCalledTimes(2);
  expect(prompt.mock.calls[1][1]).toEqual(prompt.mock.calls[0][1]);
  expect(personal("a").items).toHaveLength(0);
  expect(useComposer.getState().drafts.a).toEqual({ text: "", images: [], files: [] });
});

it("等待回执时切到后台，其他标签同步的重编号草稿也只清理本次已发内容", async () => {
  const composer = useComposer.getState();
  composer.addImage("a", {
    id: "img",
    name: "one",
    source: { Base64: { media_type: "image/png", data: "ordinary" } },
  });
  composer.addFile("a", { id: "file", name: "memo", path: "/memo", size: 1 });
  composer.addPaste("a", createPaste("long", "ordinary"));
  composer.setText("a", "[paste#long] #1 #memo");
  const draft = useComposer.getState().drafts.a;
  attachLocal("a", [{ image: "pixels" }]);
  prompt.mockImplementationOnce((_key, _input, options) => {
    const saved = sanitizeDraftForStorage("a", rebaseDraftImages(draft, 2));
    const synced = restoreDraftFromStorage(structuredClone(saved));
    if (!synced) throw Error("未恢复普通草稿");
    composer.restore("a", synced);
    composer.addImage("a", { id: "next", name: "next", source: { Url: "next" } }, 2);
    options.personal.sent();
  });
  await sendPersonal("a", draft, 0, true);
  expect(useComposer.getState().drafts.a).toEqual({
    text: "",
    images: [{ id: "next", name: "next", source: { Url: "next" }, number: 3 }],
    files: [],
  });
});

it("入账后输入框未挂载时保留新正文中的历史和新图引用", async () => {
  const composer = useComposer.getState();
  composer.addImage("a", { id: "sent", name: "sent", source: { Url: "sent" } });
  const draft = useComposer.getState().drafts.a;
  attachLocal("a", [{ image: "pixels" }]);
  prompt.mockImplementationOnce((_key, _input, options) => {
    composer.addImage("a", { id: "new", name: "new", source: { Url: "new" } });
    composer.setText("a", "next #1 #2");
    const transcript = useTranscript.getState();
    transcript.ensureView({ id: "a" } as SessionInfo);
    transcript.mutate("a", (view) => {
      view.userImageCount = 2;
    });
    options.personal.sent();
  });
  await sendPersonal("a", draft, 0, true);
  expect(useComposer.getState().drafts.a).toMatchObject({
    text: "next #1 #3",
    images: [{ id: "new", number: 3 }],
  });
});

it("混合发送后保留等待回执时的新文字、新附件和同 ID 的图片编辑", async () => {
  const composer = useComposer.getState();
  for (const id of ["sent", "edited"])
    composer.addImage("a", { id, name: id, source: { Url: id } });
  composer.setText("a", "ordinary #1 #2");
  attachLocal("a", [{ image: "pixels" }]);
  const draft = useComposer.getState().drafts.a;
  prompt.mockImplementationOnce((_key, _input, options) => {
    composer.restore("a", rebaseDraftImages(draft, 3));
    composer.updateImage("a", "edited", { source: { Url: "replacement" } });
    composer.addImage("a", { id: "new", name: "new", source: { Url: "new" } }, 3);
    composer.setText("a", "next #4 #5 #6");
    attachLocal("a", [{ image: "next" }]);
    options.personal.sent();
  });
  await sendPersonal("a", draft, 0, true);
  expect(useComposer.getState().drafts.a).toMatchObject({
    text: "next #1 #4 #5",
    images: [
      { id: "edited", number: 4, source: { Url: "replacement" } },
      { id: "new", number: 5 },
    ],
  });
  expect(personal("a").items.map((item) => item.image)).toEqual(["next"]);
});

it("重复提交或校验时关闭对话不能发送，重开同名新草稿不继承附件", async () => {
  attachLocal("a", [{ image: "pixels" }]);
  const one = sendPersonal("a", undefined, 0, true);
  const two = sendPersonal("a", undefined, 0, true);
  discardPersonal("a");
  await Promise.all([one, two]);
  expect(prompt).not.toHaveBeenCalled();
  expect(personal("a").items).toEqual([]);
});
