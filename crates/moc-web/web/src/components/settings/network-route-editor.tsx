import { useState } from "react";
import { Input } from "@/components/ui/input";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { useT } from "@/lib/i18n";
import type { ChoiceOption, ConfigField } from "@/protocol/types";
import { writeField } from "./settings-store";

function validProxy(value: string): boolean {
  if (!/^(https?|socks5h?):\/\/[^\s/@?#,;\\]+\/?$/i.test(value)) return false;
  try {
    const url = new URL(value);
    return !!url.hostname && url.port !== "0" && (!url.protocol.startsWith("socks") || !!url.port);
  } catch {
    return false;
  }
}

export function NetworkRouteEditor({
  field,
  options,
  value,
  fallback,
  onError,
}: {
  field: ConfigField;
  options: ChoiceOption[];
  value: string;
  fallback: unknown;
  onError: (error: string | null) => void;
}) {
  const t = useT();
  const saved = value.includes("://") ? value : null;
  // 切到固定代理只展开输入框，地址有效且确认后才替换原策略。
  const [draft, setDraft] = useState(saved);
  const commit = () => {
    const url = draft?.trim();
    if (!url || url === value) {
      setDraft(saved);
      onError(null);
      return;
    }
    if (!validProxy(url)) {
      onError(t("sd.network_invalid"));
      return;
    }
    onError(null);
    void writeField(field.path, url, "global");
  };

  return (
    <div className="flex flex-col gap-1.5">
      <Select
        value={draft === null ? value : "fixed"}
        onValueChange={(next) => {
          onError(null);
          if (next === "fixed") {
            setDraft(saved ?? "");
            return;
          }
          setDraft(null);
          if (next !== value)
            void writeField(field.path, next === fallback ? undefined : next, "global");
        }}
      >
        <SelectTrigger size="sm" className="h-8 w-full rounded-lg text-ui" aria-label={field.label}>
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {options.map((option) => (
            <SelectItem key={option.value} value={option.value}>
              {option.label}
            </SelectItem>
          ))}
          <SelectItem value="fixed">{t("sd.network_fixed")}</SelectItem>
        </SelectContent>
      </Select>
      {draft !== null && (
        <Input
          type="url"
          value={draft}
          aria-label={t("sd.network_url", { name: field.label })}
          autoComplete="off"
          spellCheck={false}
          placeholder="http://127.0.0.1:7890"
          className="h-8 rounded-lg font-mono text-xs"
          onChange={(event) => setDraft(event.target.value)}
          onBlur={commit}
          onKeyDown={(event) => {
            if (event.key === "Enter") event.currentTarget.blur();
            if (event.key === "Escape") {
              event.stopPropagation();
              setDraft(saved);
              onError(null);
            }
          }}
        />
      )}
    </div>
  );
}
