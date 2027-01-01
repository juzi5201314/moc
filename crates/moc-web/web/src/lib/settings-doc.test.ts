import { describe, expect, it } from "vitest";
import { breadcrumbs } from "./format";
import {
  choiceDisplay,
  formatBytesHuman,
  formatField,
  getPath,
  parseByteSize,
  parseField,
  renameModelInDoc,
  renameProviderInDoc,
  setPath,
  valuesEqual,
} from "./settings-doc";

describe("settings document paths", () => {
  it("压缩辅助仅按完整决策 ID 更新引用", () => {
    const path = ["models", "roles", "compaction_evidence"];
    const doc = {
      models: { roles: { compaction_evidence: "p/m:off" } },
      providers: { p: { models: { m: {}, "m:off": { decision: true } } } },
    };
    const chat = renameModelInDoc(doc, "p", "m", "other");
    expect(chat.updatedRefs).toBe(0);
    const decision = renameModelInDoc(chat.doc, "p", "m:off", "a/b.1:high");
    expect(decision.updatedRefs).toBe(1);
    expect(getPath(renameProviderInDoc(decision.doc, "p", "d").doc, path)).toBe("d/a/b.1:high");
  });

  it("reads nested values and returns undefined for missing ones", () => {
    const doc = { a: { b: { c: 1 } } };
    expect(getPath(doc, ["a", "b", "c"])).toBe(1);
    expect(getPath(doc, ["a", "x", "c"])).toBeUndefined();
  });

  it("sets values immutably and prunes emptied parents on delete", () => {
    const doc = { a: { b: 1 }, keep: true };
    const updated = setPath(doc, ["a", "c"], 2);
    expect(updated).toEqual({ a: { b: 1, c: 2 }, keep: true });
    expect(doc).toEqual({ a: { b: 1 }, keep: true });
    expect(setPath(doc, ["a", "b"], undefined)).toEqual({ keep: true });
  });

  it("重置最后一个运行参数时保留模型本身", () => {
    const doc = { providers: { p: { models: { m: { retry: { jitter: false } } } } } };
    const path = ["providers", "p", "models", "m"];
    const reset = setPath(doc, [...path, "retry", "jitter"], undefined);
    expect(getPath(reset, path)).toEqual({});
    expect(getPath(setPath(reset, path, undefined), path)).toBeUndefined();
  });
});

describe("field parsing", () => {
  it("accepts scaled integers and thousands separators", () => {
    expect(parseField("200k", { type: "integer" })).toEqual({ ok: true, value: 200_000 });
    expect(parseField("1m", { type: "integer" })).toEqual({ ok: true, value: 1_000_000 });
    expect(parseField("12,345", { type: "integer" })).toEqual({ ok: true, value: 12_345 });
    expect(parseField("1.5", { type: "integer" }).ok).toBe(false);
  });

  it("rejects negative numbers and maps empty text to undefined", () => {
    expect(parseField("0.5", { type: "number" })).toEqual({ ok: true, value: 0.5 });
    expect(parseField("-1", { type: "number" }).ok).toBe(false);
    expect(parseField("   ", { type: "number" })).toEqual({ ok: true, value: undefined });
  });

  it("按字段类型接受有符号数与任意 JSON 并精确回读", () => {
    expect(parseField("-42", { type: "signed_integer" })).toEqual({ ok: true, value: -42 });
    expect(parseField("-2k", { type: "signed_integer" })).toEqual({ ok: true, value: -2000 });
    expect(parseField("-0.5", { type: "signed_number" })).toEqual({ ok: true, value: -0.5 });
    expect(parseField("9007199254740993", { type: "signed_integer" }).ok).toBe(false);
    expect(parseField("-1", { type: "integer" }).ok).toBe(false);
    for (const value of ["a,b\nEND", ["a,b", "\nEND"], { type: "function", name: "read" }]) {
      expect(parseField(formatField(value, { type: "json" }), { type: "json" })).toEqual({
        ok: true,
        value,
      });
    }
    expect(parseField("", { type: "optional_bool" })).toEqual({ ok: true, value: undefined });
    expect(parseField("false", { type: "optional_bool" })).toEqual({ ok: true, value: false });
  });

  it("splits string lists and round-trips through formatField", () => {
    const parsed = parseField(" a, b ,,c ", { type: "strings" });
    expect(parsed).toEqual({ ok: true, value: ["a", "b", "c"] });
    expect(formatField(["a", "b"], { type: "strings" })).toBe("a, b");
  });

  it("requires JSON objects for object fields", () => {
    expect(parseField('{"x":1}', { type: "object" })).toEqual({ ok: true, value: { x: 1 } });
    expect(parseField("[1]", { type: "object" }).ok).toBe(false);
    expect(parseField("{", { type: "object" }).ok).toBe(false);
  });

  it("shows choice labels once when equal to the value", () => {
    expect(choiceDisplay({ value: "on", label: "on" })).toBe("on");
    expect(choiceDisplay({ value: "on", label: "On" })).toBe("On (on)");
  });

  it("解析并格式化人类可读字节大小", () => {
    expect(formatBytesHuman(52_428_800)).toBe("50 MiB");
    expect(formatBytesHuman(8 * 1024 ** 3)).toBe("8 GiB");
    expect(parseByteSize("50m")).toEqual({ ok: true, value: 52_428_800 });
    expect(parseByteSize("8 GiB")).toEqual({ ok: true, value: 8 * 1024 ** 3 });
    expect(parseByteSize("256kb")).toEqual({ ok: true, value: 262_144 });
    expect(parseByteSize("-1").ok).toBe(false);
    expect(valuesEqual({ a: 1, b: [2, 3] }, { b: [2, 3], a: 1 })).toBe(true);
    expect(valuesEqual({ a: 1 }, { a: 2 })).toBe(false);
  });
});

describe("provider and model rename", () => {
  it("重命名模型与供应商时同步重写 roles、fusion 与含冒号模型 ID", () => {
    const raw = {
      providers: {
        acme: {
          models: {
            "qwen3:8b": { context_window: 131_072 },
            mini: { context_window: 65_536 },
          },
        },
      },
      models: {
        roles: {
          default: "acme/qwen3:8b:high",
          explore: "acme/qwen3:8b",
          browser: "acme/mini",
        },
        fusion: {
          lead: "acme/qwen3:8b:medium",
          sidekick: "fusion:acme/qwen3:8b:low+acme/mini:off",
        },
      },
    };
    const { doc: renamedModel, updatedRefs: modelRefs } = renameModelInDoc(
      raw,
      "acme",
      "qwen3:8b",
      "qwen3:14b",
    );
    expect(modelRefs).toBe(4);
    expect(getPath(renamedModel, ["providers", "acme", "models", "qwen3:8b"])).toBeUndefined();
    expect(getPath(renamedModel, ["providers", "acme", "models", "qwen3:14b"])).toEqual({
      context_window: 131_072,
    });
    expect(getPath(renamedModel, ["models", "roles", "default"])).toBe("acme/qwen3:14b:high");
    expect(getPath(renamedModel, ["models", "roles", "explore"])).toBe("acme/qwen3:14b");
    expect(getPath(renamedModel, ["models", "roles", "browser"])).toBe("acme/mini");
    expect(getPath(renamedModel, ["models", "fusion", "lead"])).toBe("acme/qwen3:14b:medium");
    expect(getPath(renamedModel, ["models", "fusion", "sidekick"])).toBe(
      "fusion:acme/qwen3:14b:low+acme/mini:off",
    );

    const { doc: renamedProvider, updatedRefs: providerRefs } = renameProviderInDoc(
      renamedModel,
      "acme",
      "local",
    );
    expect(providerRefs).toBe(5);
    expect(getPath(renamedProvider, ["providers", "acme"])).toBeUndefined();
    expect(getPath(renamedProvider, ["models", "roles", "default"])).toBe("local/qwen3:14b:high");
    expect(getPath(renamedProvider, ["models", "roles", "browser"])).toBe("local/mini");
    expect(getPath(renamedProvider, ["models", "fusion", "sidekick"])).toBe(
      "fusion:local/qwen3:14b:low+local/mini:off",
    );
  });
});

describe("folder breadcrumbs", () => {
  it("builds cumulative POSIX paths", () => {
    expect(breadcrumbs("/home/me")).toEqual([
      { name: "/", path: "/" },
      { name: "home", path: "/home" },
      { name: "me", path: "/home/me" },
    ]);
  });

  it("handles Windows drive roots", () => {
    expect(breadcrumbs("C:\\Users\\me")).toEqual([
      { name: "C:", path: "C:\\" },
      { name: "Users", path: "C:\\Users" },
      { name: "me", path: "C:\\Users\\me" },
    ]);
  });
});
