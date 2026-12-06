// 画板右键上下文菜单：区分空白画布与元素选区，复用 DESIGN.md 统一浮层原语。

import {
  ContextMenu,
  ContextMenuCheckboxItem,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuShortcut,
  ContextMenuSub,
  ContextMenuSubContent,
  ContextMenuSubTrigger,
  ContextMenuTrigger,
} from "@/components/ui/context-menu";
import type { AlignDirection, DistributeAxis } from "./snapping";
import type { ReorderDirection } from "./style-utils";

export type SketchContextMenuProps = {
  children: React.ReactNode;
  selectionCount: number;
  hasClipboard: boolean;
  hasCopiedStyle: boolean;
  canGroup: boolean;
  canUngroup: boolean;
  allLocked: boolean;
  canWrapText: boolean;
  canUnbindText: boolean;
  canCropImage: boolean;
  hasBackgroundImage: boolean;
  hasElements: boolean;
  showGrid: boolean;
  snapObjects: boolean;
  snapGrid: boolean;
  arrowBinding: boolean;
  onCut: () => void;
  onCopy: () => void;
  onPaste: () => void;
  onDuplicate: () => void;
  onCopyStyle: () => void;
  onPasteStyle: () => void;
  onGroup: () => void;
  onUngroup: () => void;
  onReorder: (dir: ReorderDirection) => void;
  onAlign: (dir: AlignDirection) => void;
  onDistribute: (axis: DistributeAxis) => void;
  onFlip: (axis: "horizontal" | "vertical") => void;
  onToggleLock: () => void;
  onWrapText: () => void;
  onUnbindText: () => void;
  onCropImage: () => void;
  onCropBackground: () => void;
  onSelectAll: () => void;
  onZoomToFit: () => void;
  onToggleGrid: () => void;
  onToggleSnapObjects: () => void;
  onToggleSnapGrid: () => void;
  onToggleArrowBinding: () => void;
  onCopyAsPng: (selectionOnly: boolean) => void;
  onCopyAsSvg: (selectionOnly: boolean) => void;
  onDelete: () => void;
  onRequestClear: () => void;
};

export function SketchContextMenu(props: SketchContextMenuProps) {
  const hasSel = props.selectionCount > 0;

  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>{props.children}</ContextMenuTrigger>
      <ContextMenuContent className="w-56">
        {hasSel ? (
          <>
            <ContextMenuItem onSelect={props.onCut}>
              Cut
              <ContextMenuShortcut>Ctrl+X</ContextMenuShortcut>
            </ContextMenuItem>
            <ContextMenuItem onSelect={props.onCopy}>
              Copy
              <ContextMenuShortcut>Ctrl+C</ContextMenuShortcut>
            </ContextMenuItem>
            <ContextMenuItem disabled={!props.hasClipboard} onSelect={props.onPaste}>
              Paste
              <ContextMenuShortcut>Ctrl+V</ContextMenuShortcut>
            </ContextMenuItem>
            <ContextMenuItem onSelect={props.onDuplicate}>
              Duplicate
              <ContextMenuShortcut>Ctrl+D</ContextMenuShortcut>
            </ContextMenuItem>

            <ContextMenuSeparator />

            <ContextMenuItem onSelect={props.onCopyStyle}>
              Copy styles
              <ContextMenuShortcut>Ctrl+Alt+C</ContextMenuShortcut>
            </ContextMenuItem>
            <ContextMenuItem disabled={!props.hasCopiedStyle} onSelect={props.onPasteStyle}>
              Paste styles
              <ContextMenuShortcut>Ctrl+Alt+V</ContextMenuShortcut>
            </ContextMenuItem>

            {(props.canWrapText || props.canUnbindText || props.canCropImage) && (
              <>
                <ContextMenuSeparator />
                {props.canWrapText && (
                  <ContextMenuItem onSelect={props.onWrapText}>
                    Wrap text in container
                  </ContextMenuItem>
                )}
                {props.canUnbindText && (
                  <ContextMenuItem onSelect={props.onUnbindText}>Unbind text</ContextMenuItem>
                )}
                {props.canCropImage && (
                  <ContextMenuItem onSelect={props.onCropImage}>Crop image</ContextMenuItem>
                )}
              </>
            )}

            <ContextMenuSeparator />

            {props.canGroup && (
              <ContextMenuItem onSelect={props.onGroup}>
                Group selection
                <ContextMenuShortcut>Ctrl+G</ContextMenuShortcut>
              </ContextMenuItem>
            )}
            {props.canUngroup && (
              <ContextMenuItem onSelect={props.onUngroup}>
                Ungroup
                <ContextMenuShortcut>Ctrl+Shift+G</ContextMenuShortcut>
              </ContextMenuItem>
            )}

            <ContextMenuSub>
              <ContextMenuSubTrigger>Layers</ContextMenuSubTrigger>
              <ContextMenuSubContent className="w-48">
                <ContextMenuItem onSelect={() => props.onReorder("front")}>
                  Bring to front
                  <ContextMenuShortcut>Ctrl+Shift+]</ContextMenuShortcut>
                </ContextMenuItem>
                <ContextMenuItem onSelect={() => props.onReorder("forward")}>
                  Bring forward
                  <ContextMenuShortcut>Ctrl+]</ContextMenuShortcut>
                </ContextMenuItem>
                <ContextMenuItem onSelect={() => props.onReorder("backward")}>
                  Send backward
                  <ContextMenuShortcut>Ctrl+[</ContextMenuShortcut>
                </ContextMenuItem>
                <ContextMenuItem onSelect={() => props.onReorder("back")}>
                  Send to back
                  <ContextMenuShortcut>Ctrl+Shift+[</ContextMenuShortcut>
                </ContextMenuItem>
              </ContextMenuSubContent>
            </ContextMenuSub>

            {props.selectionCount >= 2 && (
              <ContextMenuSub>
                <ContextMenuSubTrigger>Align & distribute</ContextMenuSubTrigger>
                <ContextMenuSubContent className="w-48">
                  <ContextMenuItem onSelect={() => props.onAlign("left")}>
                    Align left
                  </ContextMenuItem>
                  <ContextMenuItem onSelect={() => props.onAlign("center-h")}>
                    Center horizontally
                  </ContextMenuItem>
                  <ContextMenuItem onSelect={() => props.onAlign("right")}>
                    Align right
                  </ContextMenuItem>
                  <ContextMenuSeparator />
                  <ContextMenuItem onSelect={() => props.onAlign("top")}>Align top</ContextMenuItem>
                  <ContextMenuItem onSelect={() => props.onAlign("center-v")}>
                    Center vertically
                  </ContextMenuItem>
                  <ContextMenuItem onSelect={() => props.onAlign("bottom")}>
                    Align bottom
                  </ContextMenuItem>
                  {props.selectionCount >= 3 && (
                    <>
                      <ContextMenuSeparator />
                      <ContextMenuItem onSelect={() => props.onDistribute("horizontal")}>
                        Distribute horizontally
                      </ContextMenuItem>
                      <ContextMenuItem onSelect={() => props.onDistribute("vertical")}>
                        Distribute vertically
                      </ContextMenuItem>
                    </>
                  )}
                </ContextMenuSubContent>
              </ContextMenuSub>
            )}

            <ContextMenuItem onSelect={() => props.onFlip("horizontal")}>
              Flip horizontal
              <ContextMenuShortcut>Shift+H</ContextMenuShortcut>
            </ContextMenuItem>
            <ContextMenuItem onSelect={() => props.onFlip("vertical")}>
              Flip vertical
              <ContextMenuShortcut>Shift+V</ContextMenuShortcut>
            </ContextMenuItem>
            <ContextMenuItem onSelect={props.onToggleLock}>
              {props.allLocked ? "Unlock" : "Lock"}
              <ContextMenuShortcut>Ctrl+Shift+L</ContextMenuShortcut>
            </ContextMenuItem>

            <ContextMenuSeparator />

            <ContextMenuItem onSelect={() => props.onCopyAsPng(true)}>
              Copy selection as PNG
            </ContextMenuItem>
            <ContextMenuItem onSelect={() => props.onCopyAsSvg(true)}>
              Copy selection as SVG
            </ContextMenuItem>

            <ContextMenuSeparator />

            <ContextMenuItem variant="destructive" onSelect={props.onDelete}>
              Delete
              <ContextMenuShortcut>Del</ContextMenuShortcut>
            </ContextMenuItem>
          </>
        ) : (
          <>
            <ContextMenuItem disabled={!props.hasClipboard} onSelect={props.onPaste}>
              Paste
              <ContextMenuShortcut>Ctrl+V</ContextMenuShortcut>
            </ContextMenuItem>
            <ContextMenuItem disabled={!props.hasElements} onSelect={props.onSelectAll}>
              Select all
              <ContextMenuShortcut>Ctrl+A</ContextMenuShortcut>
            </ContextMenuItem>
            <ContextMenuItem onSelect={props.onZoomToFit}>
              Zoom to fit
              <ContextMenuShortcut>Shift+1</ContextMenuShortcut>
            </ContextMenuItem>

            <ContextMenuSeparator />

            <ContextMenuCheckboxItem checked={props.showGrid} onSelect={props.onToggleGrid}>
              Show grid
              <ContextMenuShortcut>Ctrl+'</ContextMenuShortcut>
            </ContextMenuCheckboxItem>
            <ContextMenuCheckboxItem
              checked={props.snapObjects}
              onSelect={props.onToggleSnapObjects}
            >
              Snap to objects
              <ContextMenuShortcut>Alt+S</ContextMenuShortcut>
            </ContextMenuCheckboxItem>
            <ContextMenuCheckboxItem checked={props.snapGrid} onSelect={props.onToggleSnapGrid}>
              Snap to grid
            </ContextMenuCheckboxItem>
            <ContextMenuCheckboxItem
              checked={props.arrowBinding}
              onSelect={props.onToggleArrowBinding}
            >
              Arrow binding
            </ContextMenuCheckboxItem>

            {props.hasBackgroundImage && (
              <>
                <ContextMenuSeparator />
                <ContextMenuItem onSelect={props.onCropBackground}>Crop background</ContextMenuItem>
              </>
            )}

            <ContextMenuSeparator />

            <ContextMenuItem
              disabled={!props.hasElements && !props.hasBackgroundImage}
              onSelect={() => props.onCopyAsPng(false)}
            >
              Copy as PNG
            </ContextMenuItem>
            <ContextMenuItem
              disabled={!props.hasElements && !props.hasBackgroundImage}
              onSelect={() => props.onCopyAsSvg(false)}
            >
              Copy as SVG
            </ContextMenuItem>

            {props.hasElements && (
              <>
                <ContextMenuSeparator />
                <ContextMenuItem variant="destructive" onSelect={props.onRequestClear}>
                  Clear canvas
                </ContextMenuItem>
              </>
            )}
          </>
        )}
      </ContextMenuContent>
    </ContextMenu>
  );
}
