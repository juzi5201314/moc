// 「+」菜单：附件、工作区路径、命令与技能、已有会话资源。引用统一复用输入框补全。
import {
  BookOpenIcon,
  ClipboardListIcon,
  FileTextIcon,
  FolderIcon,
  HistoryIcon,
  PackageIcon,
  PenToolIcon,
  PlusIcon,
  ServerIcon,
  SquareSlashIcon,
  UploadIcon,
} from "lucide-react";
import { useRef, useState } from "react";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuShortcut,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { rpc } from "@/protocol/client";
import type { ResourceCompleteResult } from "@/protocol/types";
import { CHIP } from "./composer-parts";

export type AttachKind = "file" | "dir";

const SESSION_ITEMS = [
  { label: "ac.plans", icon: <ClipboardListIcon />, prefix: "local://" },
  { label: "ac.history", icon: <HistoryIcon />, prefix: "history://" },
  { label: "ac.artifacts", icon: <PackageIcon />, prefix: "artifact://" },
] as const;

export function AddContextMenu({
  disabled,
  canCommand,
  hideCommands = false,
  canWorkspace,
  sessionId,
  onUpload,
  onBrowseServer,
  onDrawSketch,
  onInsert,
  onClose,
}: {
  disabled: boolean;
  /** 斜杠命令只在空输入框里生效。 */
  canCommand: boolean;
  /** Ask 补充输入模式下屏蔽斜杠命令，直接隐藏 Commands 项。 */
  hideCommands?: boolean;
  /** 草稿选定工作目录后即可补全路径和技能。 */
  canWorkspace: boolean;
  /** 草稿不查询或展示会话资源。 */
  sessionId?: string;
  /** 浏览器文件框：选前端本地文件，上传到会话目录。 */
  onUpload: () => void;
  /** 服务端文件选取器：直接引用 core 所在机器上的文件，不复制。 */
  onBrowseServer: () => void;
  /** 打开矢量草图画板：绘制完成后附到输入框。 */
  onDrawSketch?: () => void;
  onInsert: (prefix: string, kind?: AttachKind) => void;
  /** 菜单关闭后把焦点还给输入框，插入前缀后可直接接着打字。 */
  onClose: () => void;
}) {
  const t = useT();
  // 插入推迟到菜单完全关闭：菜单的外部点击层还在时弹出补全，补全会被当作外部交互立刻关掉
  const pending = useRef<(() => void) | null>(null);
  const defer = (action: () => void) => () => {
    pending.current = action;
  };
  const insert = (prefix: string, kind?: AttachKind) => defer(() => onInsert(prefix, kind));

  const [sessionItems, setSessionItems] = useState<readonly (typeof SESSION_ITEMS)[number][]>([]);
  const request = useRef(0);
  // 每次打开只查一次，关闭后忽略迟到的结果；同一会话重开时保留上一次的菜单高度。
  const onOpenChange = async (open: boolean) => {
    const seq = ++request.current;
    if (!open || !sessionId) return;
    const result = await rpc
      .call<ResourceCompleteResult>("resource/complete", {
        session_id: sessionId,
        prefix: "//",
        kind: "session",
      })
      .catch(() => null);
    if (seq !== request.current) return;
    setSessionItems(
      SESSION_ITEMS.filter((item) => result?.candidates.some(({ uri }) => uri === item.prefix)),
    );
  };
  return (
    <DropdownMenu onOpenChange={onOpenChange}>
      <Tooltip>
        <TooltipTrigger asChild>
          <DropdownMenuTrigger asChild>
            <button
              type="button"
              disabled={disabled}
              className={cn(CHIP, "w-8 justify-center px-0")}
              aria-label={t("ac.title")}
            >
              <PlusIcon className="size-4" />
            </button>
          </DropdownMenuTrigger>
        </TooltipTrigger>
        <TooltipContent side="top">{t("ac.hint")}</TooltipContent>
      </Tooltip>
      <DropdownMenuContent
        align="start"
        side="top"
        sideOffset={8}
        className="w-56 p-1"
        // 关闭后焦点交给输入框而不是「+」
        onCloseAutoFocus={(event) => {
          event.preventDefault();
          onClose();
          pending.current?.();
          pending.current = null;
        }}
      >
        <DropdownMenuGroup>
          <DropdownMenuItem onSelect={onUpload}>
            <UploadIcon />
            {t("ac.upload")}
          </DropdownMenuItem>
          <DropdownMenuItem onSelect={defer(onBrowseServer)}>
            <ServerIcon />
            {t("ac.server")}
          </DropdownMenuItem>
          {onDrawSketch && (
            <DropdownMenuItem onSelect={defer(onDrawSketch)}>
              <PenToolIcon />
              {t("ac.draw_sketch")}
            </DropdownMenuItem>
          )}
        </DropdownMenuGroup>
        <DropdownMenuSeparator />
        <DropdownMenuGroup>
          <DropdownMenuItem disabled={!canWorkspace} onSelect={insert("@", "file")}>
            <FileTextIcon />
            {t("ac.files")}
            <DropdownMenuShortcut aria-hidden>@</DropdownMenuShortcut>
          </DropdownMenuItem>
          <DropdownMenuItem disabled={!canWorkspace} onSelect={insert("@", "dir")}>
            <FolderIcon />
            {t("ac.folders")}
            <DropdownMenuShortcut aria-hidden>@</DropdownMenuShortcut>
          </DropdownMenuItem>
        </DropdownMenuGroup>
        <DropdownMenuSeparator />
        <DropdownMenuGroup>
          {!hideCommands && (
            <DropdownMenuItem disabled={!canCommand} onSelect={insert("/")}>
              <SquareSlashIcon />
              {t("ac.commands")}
              <DropdownMenuShortcut aria-hidden>/</DropdownMenuShortcut>
            </DropdownMenuItem>
          )}
          <DropdownMenuItem disabled={!canWorkspace} onSelect={insert("skill://")}>
            <BookOpenIcon />
            {t("ac.skills")}
            <DropdownMenuShortcut aria-hidden>$</DropdownMenuShortcut>
          </DropdownMenuItem>
        </DropdownMenuGroup>
        {sessionItems.length > 0 && (
          <>
            <DropdownMenuSeparator />
            <DropdownMenuGroup>
              {sessionItems.map((item) => (
                <DropdownMenuItem key={item.prefix} onSelect={insert(item.prefix)}>
                  {item.icon}
                  {t(item.label)}
                </DropdownMenuItem>
              ))}
            </DropdownMenuGroup>
          </>
        )}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
