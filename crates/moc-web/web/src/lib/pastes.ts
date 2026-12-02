// 大文本只在草稿里保存为占位，发送与复制时单次展开，正文里的引用标记不再递归解析。
export type TextPaste = {
  id: string;
  content: string;
  lines: number;
  characters: number;
  preview: string;
};

export const pasteToken = (id: string): string => `[paste#${id}]`;

export function isLargePaste(text: string): boolean {
  let characters = 0;
  let lines = 1;
  let previous = "";
  for (const char of text) {
    characters++;
    if (char === "\r" || (char === "\n" && previous !== "\r")) lines++;
    if (characters >= 1000 || lines >= 4) return true;
    previous = char;
  }
  return false;
}

export function createPaste(id: string, content: string): TextPaste {
  let characters = 0;
  let lines = 1;
  let previous = "";
  for (const char of content) {
    characters++;
    if (char === "\r" || (char === "\n" && previous !== "\r")) lines++;
    previous = char;
  }
  return {
    id,
    content,
    characters,
    lines,
    preview: content.slice(0, 240),
  };
}

export function pasteSpans(text: string, pastes: readonly TextPaste[]) {
  const byId = new Map(pastes.map((paste) => [paste.id, paste]));
  return Array.from(text.matchAll(/\[paste#([\w-]+)\]/g)).flatMap((match) => {
    const paste = byId.get(match[1]);
    return paste ? [{ from: match.index, to: match.index + match[0].length, paste }] : [];
  });
}

export function expandPastes(text: string, pastes: readonly TextPaste[] = []): string {
  const byId = new Map(pastes.map((paste) => [paste.id, paste.content]));
  return text.replace(/\[paste#([\w-]+)\]/g, (token, id: string) => byId.get(id) ?? token);
}
