import { formatLineRange } from "@/lib/plan-annotation";

export type FeedbackNote = {
  id: string;
  range?: string;
  quote?: string;
  body: string;
};

export type PlanFeedback = {
  version: string;
  title: string;
  notes: FeedbackNote[];
  text: string;
};

// compose_revision_prompt（moc-core/src/service/mode.rs）以普通用户消息发送。
// 从当时的消息取意见和引文，历史页无需等待计划版本加载。
const HEADER = /^Review notes for plan (\S+) \(v(\d+): (.+?)\) at local:\/\/\1\.md\. /;
const ANNOTATION =
  /^### (\d+)\. Lines (\d+)-(\d+)\nOriginal:\n((?:> [^\n]*\n)+)(?:Selected text:\n((?:> [^\n]*\n)+))?Note:\n/;
const OVERALL = "### Overall\n";

/** 轮次刻度的历史摘要只保留开头 140 个字符，通常还没到首条批注。 */
export function planFeedbackTitle(text: string): string | undefined {
  const header = HEADER.exec(text);
  return header ? `Plan v${header[2]} · ${header[3]}` : undefined;
}

export function parsePlanFeedback(text: string): PlanFeedback | null {
  const header = HEADER.exec(text);
  if (!header) return null;
  const headerEnd = text.indexOf("\n\n");
  if (!text.endsWith("then call exit_plan.", headerEnd)) return null;
  const notes: FeedbackNote[] = [];
  let offset = headerEnd + 2;
  while (offset < text.length) {
    if (text.startsWith(OVERALL, offset)) {
      notes.push({ id: "overall", body: text.slice(offset + OVERALL.length).trimEnd() });
      break;
    }
    const annotation = ANNOTATION.exec(text.slice(offset));
    if (!annotation || Number(annotation[1]) !== notes.length + 1) return null;
    const [, id, start, end, original, selection] = annotation;
    offset += annotation[0].length;
    const next = nextSection(text, offset);
    notes.push({
      id,
      range: formatLineRange(Number(start), Number(end)),
      quote: (selection ?? original).replace(/^> /gm, "").trimEnd(),
      body: text.slice(offset, next).trimEnd(),
    });
    offset = next;
  }
  if (!notes.length || notes.some((note) => !note.body.trim())) return null;
  return {
    version: header[2],
    title: header[3],
    notes,
    text: notes.map(({ range, body }) => (range ? `${range}\n${body}` : body)).join("\n\n"),
  };
}

// 替换建议里的 Markdown 标题属于建议正文。
function nextSection(text: string, offset: number): number {
  const markers = /^```|\n\n(?=### (?:\d+\. Lines \d+-\d+\nOriginal:\n|Overall\n))/gm;
  markers.lastIndex = offset;
  let fenced = false;
  for (const marker of text.matchAll(markers)) {
    if (marker[0] === "```") fenced = !fenced;
    else if (!fenced) return marker.index + 2;
  }
  return text.length;
}
