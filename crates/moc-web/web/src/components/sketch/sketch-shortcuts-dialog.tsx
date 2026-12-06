// 画板快捷键速查弹窗：按工具、视图、编辑排版三栏呈现。

import { XIcon } from "lucide-react";

const SHORTCUT_GROUPS: { title: string; items: [string, string][] }[] = [
  {
    title: "Tools",
    items: [
      ["Hand (pan)", "H / Space+Drag"],
      ["Select", "V / 1"],
      ["Rectangle", "R / 2"],
      ["Ellipse", "O / 3"],
      ["Diamond", "D"],
      ["Database", "C"],
      ["Group frame", "F"],
      ["Arrow", "A / 4"],
      ["Line", "L / 5"],
      ["Pen", "P / 6"],
      ["Text", "T / 7"],
      ["Step callout", "N / 8"],
      ["Insert image", "9"],
      ["Eraser", "E / 0"],
      ["Highlighter", "M"],
      ["Redact", "X"],
      ["Spotlight", "S"],
      ["Bucket fill", "B"],
      ["Draw to shape", "Shift+X"],
      ["Eyedropper", "I"],
      ["Lock tool", "Q"],
    ],
  },
  {
    title: "View & Canvas",
    items: [
      ["Zoom in / out", "Ctrl++ / -"],
      ["Reset 100%", "Ctrl+0"],
      ["Zoom to fit", "Shift+1"],
      ["Zoom selection", "Shift+2"],
      ["Toggle grid", "Ctrl+'"],
      ["Snap objects", "Alt+S"],
      ["Skip snap", "Hold Ctrl"],
      ["45° / Square", "Hold Shift"],
      ["Center resize", "Hold Alt"],
      ["Quick text", "Dbl-click canvas"],
      ["Edit text", "Dbl-click / Enter"],
      ["Multi-point", "Click · Enter"],
      ["Submit sketch", "Ctrl+Enter"],
    ],
  },
  {
    title: "Edit & Arrange",
    items: [
      ["Undo / Redo", "Ctrl+Z / Shift+Z"],
      ["Cut / Copy", "Ctrl+X / C"],
      ["Paste", "Ctrl+V"],
      ["Duplicate", "Ctrl+D / Alt+Drag"],
      ["Select all", "Ctrl+A"],
      ["Cycle overlap", "Alt+Click"],
      ["Deep select", "Ctrl+Click"],
      ["Group / Ungroup", "Ctrl+G / Shift+G"],
      ["Lock / Unlock", "Ctrl+Shift+L"],
      ["Layer +/-", "Ctrl+] / ["],
      ["Front / Back", "Ctrl+Shift+] / ["],
      ["Flip H / V", "Shift+H / V"],
      ["Copy / Paste style", "Ctrl+Alt+C / V"],
      ["Nudge 1 / 10px", "Arrows / Shift"],
      ["Delete", "Del / Backspace"],
    ],
  },
];

export function SketchShortcutsOverlay({ onClose }: { onClose: () => void }) {
  return (
    // biome-ignore lint/a11y/noStaticElementInteractions: 点击背景关闭快捷键速查浮层
    <div
      className="absolute inset-0 z-40 flex items-center justify-center bg-black/30 p-4 backdrop-blur-[2px]"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="max-h-[84%] w-full max-w-4xl overflow-y-auto rounded-2xl bg-popover/98 p-5 text-foreground shadow-[var(--elevation-dialog)]">
        <div className="mb-4 flex items-center justify-between">
          <h3 className="text-heading font-medium">Keyboard shortcuts</h3>
          <button
            type="button"
            onClick={onClose}
            aria-label="Close shortcuts"
            className="flex size-7 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
          >
            <XIcon className="size-4" />
          </button>
        </div>

        <div className="grid grid-cols-1 gap-x-6 gap-y-5 md:grid-cols-2 lg:grid-cols-3">
          {SHORTCUT_GROUPS.map((group) => (
            <div key={group.title} className="space-y-2">
              <div className="text-2xs font-medium text-text-tertiary">{group.title}</div>
              <div className="space-y-1.5">
                {group.items.map(([label, keys]) => (
                  <div key={label} className="flex items-center justify-between gap-2 text-xs">
                    <span className="whitespace-nowrap text-muted-foreground">{label}</span>
                    <kbd className="shrink-0 whitespace-nowrap rounded-md bg-accent px-1.5 py-0.5 font-mono text-2xs text-foreground">
                      {keys}
                    </kbd>
                  </div>
                ))}
              </div>
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}
