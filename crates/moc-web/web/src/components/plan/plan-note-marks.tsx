// 在 React 的行内文字节点上切分选区，保留原有的粗体、行内代码和链接组件。
import {
  type CSSProperties,
  cloneElement,
  createContext,
  isValidElement,
  type ReactNode,
  useContext,
} from "react";
import type { ExtraProps } from "react-markdown";
import { useT } from "@/lib/i18n";
import type { ColoredNote } from "@/lib/plan-annotation";

export const MarkInteraction = createContext<{
  activeId?: string;
  hover: (id?: string) => void;
  reveal: (id: string) => void;
} | null>(null);

export function noteStyle(color: string) {
  return { "--note-color": color } as CSSProperties;
}

type Match = { note: ColoredNote; start: number; end: number };

// 交叠选区只渲染一份原文。移入某条批注时，交叠部分也跟随该条变色。
function NoteMark({ matches, end, children }: { matches: Match[]; end: number; children: string }) {
  const t = useT();
  const interaction = useContext(MarkInteraction);
  const active = matches.find(({ note }) => note.id === interaction?.activeId);
  const endings = matches.filter((match) => match.end === end);
  const { note } = active ?? endings[0] ?? matches[0];
  const reveal = () => interaction?.reveal(note.id);
  return (
    <>
      {/* 原文须保持可拖选。上标单独接收键盘焦点，同一选区也能逐条定位。 */}
      {/* biome-ignore lint/a11y/useSemanticElements: 原生按钮会截断跨节点选区。 */}
      <span
        className="moc-note-mark"
        role="button"
        tabIndex={-1}
        title={t("pr.jump_note")}
        data-active={active ? "" : undefined}
        style={noteStyle(note.color)}
        onPointerEnter={() => interaction?.hover(note.id)}
        onPointerLeave={() => interaction?.hover()}
        onFocus={() => interaction?.hover(note.id)}
        onBlur={() => interaction?.hover()}
        onClick={() => {
          if (window.getSelection()?.isCollapsed !== false) reveal();
        }}
        onKeyDown={(event) => {
          if (event.key === "Enter" || event.key === " ") {
            event.preventDefault();
            reveal();
          }
        }}
      >
        {children}
      </span>
      {endings.map(({ note: target }) => (
        <button
          key={target.id}
          type="button"
          className="moc-note-sup"
          data-note-number={target.number}
          style={noteStyle(target.color)}
          aria-label={`${t("pr.jump_note")} ${target.number}`}
          onPointerEnter={() => interaction?.hover(target.id)}
          onPointerLeave={() => interaction?.hover()}
          onFocus={() => interaction?.hover(target.id)}
          onBlur={() => interaction?.hover()}
          onClick={() => interaction?.reveal(target.id)}
        />
      ))}
    </>
  );
}

/** 只遍历同一文字块。嵌套列表有自己的锚点，链接和独立阅读器保留原交互。 */
function mapText(node: ReactNode, visit: (text: string) => ReactNode): ReactNode {
  if (typeof node === "string") return visit(node);
  if (Array.isArray(node)) return node.map((child) => mapText(child, visit));
  if (!isValidElement<ExtraProps & { children?: ReactNode }>(node)) return node;
  const tag = typeof node.type === "string" ? node.type : node.props.node?.tagName;
  if (!tag || !["p", "em", "strong", "del", "code", "span"].includes(tag)) {
    visit(tag === "br" ? "\n" : "\0");
    return node;
  }
  const children = mapText(node.props.children, visit);
  return children === node.props.children ? node : cloneElement(node, { children });
}

export function markQuotes(children: ReactNode, notes: ColoredNote[], firstLine: number) {
  const matches: Match[] = [];
  let text = "";
  if (notes.some((note) => note.quote)) {
    mapText(children, (part) => {
      text += part;
      return part;
    });
  }
  const blocks = notes.filter((note) => {
    if (!note.quote || note.start_line < firstLine) return true;
    const start = text.indexOf(note.quote);
    // 只有行范围和引文，没有列号；重复命中时不能擅自标第一处。
    if (start < 0 || start !== text.lastIndexOf(note.quote)) return true;
    matches.push({ note, start, end: start + note.quote.length });
    return false;
  });
  if (!matches.length) return { body: children, blocks };

  const boundaries = [...new Set(matches.flatMap(({ start, end }) => [start, end]))].sort(
    (a, b) => a - b,
  );
  let offset = 0;
  const body = mapText(children, (part) => {
    const start = offset;
    offset += part.length;
    const chunks: ReactNode[] = [];
    let from = start;
    for (const to of [...boundaries, offset]) {
      if (to <= from || to > offset) continue;
      const value = part.slice(from - start, to - start);
      const covered = matches.filter((match) => match.start <= from && to <= match.end);
      chunks.push(
        covered.length ? (
          <NoteMark key={from} matches={covered} end={to}>
            {value}
          </NoteMark>
        ) : (
          value
        ),
      );
      from = to;
    }
    return chunks.length === 1 ? chunks[0] : chunks;
  });
  return { body, blocks };
}
