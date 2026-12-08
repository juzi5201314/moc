// 输入框左下的「+」：上传本地文件、选取 core 所在机器上的文件，或向输入框插入
// @ / / / 资源 URI 前缀并弹出对应补全。只列 moc 已有的引用能力；插入前缀后统一复用输入框补全。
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
import { type ReactNode, useRef } from "react";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { type MsgKey, useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { CHIP } from "./composer-parts";

export type AttachKind = "file" | "dir";

/** 插入输入框的前缀；`kind` 只约束 `@` 工作区补全，`/` 走斜杠命令补全。 */
const ITEMS: { label: MsgKey; icon: ReactNode; prefix: string; kind?: AttachKind }[] = [
  { label: "ac.files", icon: <FileTextIcon />, prefix: "@", kind: "file" },
  { label: "ac.folders", icon: <FolderIcon />, prefix: "@", kind: "dir" },
  { label: "ac.commands", icon: <SquareSlashIcon />, prefix: "/" },
  { label: "ac.skills", icon: <BookOpenIcon />, prefix: "skill://" },
  { label: "ac.plans", icon: <ClipboardListIcon />, prefix: "local://" },
  { label: "ac.history", icon: <HistoryIcon />, prefix: "history://" },
  { label: "ac.artifacts", icon: <PackageIcon />, prefix: "artifact://" },
];

export function AddContextMenu({
  disabled,
  canCommand,
  hideCommands = false,
  canReference,
  canSkill,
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
  /** 其他资源补全需要已建立的会话。 */
  canReference: boolean;
  /** 技能来自工作目录，草稿无需建立会话即可引用。 */
  canSkill: boolean;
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
  const canInsert = (prefix: string) => {
    if (prefix === "/") return canCommand;
    if (prefix === "skill://") return canSkill;
    return canReference;
  };
  return (
    <DropdownMenu>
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
        <DropdownMenuItem onSelect={onUpload}>
          <UploadIcon />
          {t("ac.upload")}
        </DropdownMenuItem>
        <DropdownMenuItem
          onSelect={() => {
            pending.current = onBrowseServer;
          }}
        >
          <ServerIcon />
          {t("ac.server")}
        </DropdownMenuItem>
        {onDrawSketch && (
          <DropdownMenuItem
            onSelect={() => {
              pending.current = onDrawSketch;
            }}
          >
            <PenToolIcon />
            {t("ac.draw_sketch")}
          </DropdownMenuItem>
        )}
        <DropdownMenuSeparator />
        {ITEMS.filter((item) => !(hideCommands && item.prefix === "/")).map((item) => (
          <DropdownMenuItem
            key={item.label}
            disabled={!canInsert(item.prefix)}
            onSelect={() => {
              pending.current = () => onInsert(item.prefix, item.kind);
            }}
          >
            {item.icon}
            {t(item.label)}
          </DropdownMenuItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
