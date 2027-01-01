import { ArrowDownIcon, ArrowUpIcon, ChevronRightIcon, XIcon } from "lucide-react";
import { useMemo, useState } from "react";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { formatBytes, localDateTime, relativeTime } from "@/lib/format";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { SessionStorage, StorageReport } from "@/protocol/types";
import { SegmentedControl } from "../settings-controls";
import { Confirmation } from "./confirm";
import {
  available,
  type ConfirmationRequest,
  type Filter,
  filters,
  listSessions,
  parts,
  rowsFor,
  type SortKey,
  summarize,
} from "./model";
import { Breakdown, Overview, UsageBar } from "./overview";
import { applyStorage } from "./storage-store";
import { VirtualRows } from "./virtual-rows";

export function StorageList({
  report,
  scanning,
  updating,
}: {
  report: StorageReport;
  scanning: boolean;
  updating: boolean;
}) {
  const t = useT();
  const [grouped, setGrouped] = useState(false);
  const [cwd, setCwd] = useState<string | null>(null);
  const [search, setSearch] = useState("");
  const [filter, setFilter] = useState<Filter>("all");
  const [confirmation, request] = useState<ConfirmationRequest>();
  const [expanded, setExpanded] = useState<string | null>(null);
  const [selection, setSelection] = useState(new Set<string>());
  const [sort, setSort] = useState<SortKey>("total");
  const [dir, setDir] = useState(-1);
  const active = parts.find((key) => key === sort);
  const found = useMemo(
    () => listSessions(report.sessions, search, cwd, filter, Date.now()),
    [report.sessions, search, cwd, filter],
  );
  const rows = useMemo(() => rowsFor(found, grouped, sort, dir), [found, grouped, sort, dir]);
  const selectable = useMemo(() => (grouped ? [] : found.filter(available)), [grouped, found]);
  const selected = useMemo(
    () => (selection.size ? selectable.filter((s) => selection.has(s.id)) : []),
    [selectable, selection],
  );
  const scope = useMemo(() => summarize(selected.length ? selected : found), [found, selected]);
  const checking = scanning && report.enabled;
  function reset() {
    setSelection(new Set());
    setExpanded(null);
  }
  function pick(items: SessionStorage[], checked: boolean) {
    const next = new Set(selection);
    for (const { id } of items) {
      if (checked) next.add(id);
      else next.delete(id);
    }
    setSelection(next);
    setExpanded(null);
  }
  function sortBy(key: SortKey) {
    setExpanded(null);
    setSort(key);
    setDir(sort === key ? -dir : -1);
  }
  function column(key: SortKey) {
    const Arrow = dir === 1 ? ArrowUpIcon : ArrowDownIcon;
    const label = key === "updated_at_ms" ? ("storage.last" as const) : (`storage.${key}` as const);
    return (
      <button
        type="button"
        className={cn(
          "inline-flex items-center justify-end gap-0.5 text-right hover:text-foreground",
          key === "updated_at_ms" && "hidden sm:inline-flex",
          sort === key && "text-foreground",
        )}
        onClick={() => sortBy(key)}
      >
        {t(label)}
        {sort === key && <Arrow className="size-3 shrink-0" />}
      </button>
    );
  }
  const cols =
    "grid grid-cols-[minmax(0,1fr)_4.5rem_5rem_1rem] items-center gap-1 sm:grid-cols-[minmax(0,1fr)_6rem_6rem_7rem_1rem] sm:gap-2";
  return (
    <>
      <Overview
        report={report}
        active={active}
        onPart={(key) => sortBy(key === active ? "total" : key)}
      />
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl bg-code p-3">
        <div className="min-w-44 flex-1">
          <div className="font-medium" role="status">
            {checking
              ? t("storage.checking")
              : t("storage.available", { bytes: formatBytes(scope.free) })}
          </div>
          <div className="mt-1 text-xs text-muted-foreground">
            {t(report.enabled ? "storage.hint" : "storage.off")}
          </div>
        </div>
        <Button
          size="sm"
          disabled={scanning || updating || !report.enabled || !scope.free}
          onClick={() => request({ type: "review", items: scope.items })}
        >
          {t("storage.review")}
        </Button>
      </div>
      <div className="flex flex-wrap items-center gap-2">
        {selected.length > 0 ? (
          <>
            <span className="mr-auto text-ui">
              {t("storage.selected", { n: selected.length, bytes: formatBytes(scope.total) })}
            </span>
            <Button size="xs" variant="ghost" onClick={() => setSelection(new Set())}>
              {t("storage.clear")}
            </Button>
            <Button
              size="xs"
              variant="destructive"
              disabled={updating}
              onClick={() => request({ type: "delete", items: scope.items })}
            >
              {t("storage.remove")}
            </Button>
          </>
        ) : (
          <>
            <SegmentedControl
              value={grouped ? "workspaces" : "sessions"}
              options={[
                { value: "sessions", label: t("storage.sessions") },
                { value: "workspaces", label: t("storage.workspaces") },
              ]}
              onChange={(value) => {
                setGrouped(value === "workspaces");
                setCwd(null);
                reset();
              }}
            />
            <Input
              className="h-8 min-w-36 flex-1 text-ui"
              type="search"
              aria-label={t("storage.search")}
              placeholder={t("storage.search")}
              value={search}
              onChange={(e) => {
                setSearch(e.target.value);
                reset();
              }}
            />
            <Select
              value={filter}
              onValueChange={(v) => {
                setFilter(v as Filter);
                reset();
              }}
            >
              <SelectTrigger size="sm">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectGroup>
                  {filters.map((key) => (
                    <SelectItem key={key} value={key} disabled={checking && key === "cleanable"}>
                      {key === "30" || key === "90"
                        ? t("storage.inactive", { days: key })
                        : t(`storage.${key}`)}
                    </SelectItem>
                  ))}
                </SelectGroup>
              </SelectContent>
            </Select>
            {cwd !== null && (
              <Button
                size="xs"
                variant="secondary"
                className="max-w-full"
                onClick={() => {
                  setCwd(null);
                  reset();
                }}
              >
                <span className="truncate">{cwd}</span>
                <XIcon />
              </Button>
            )}
          </>
        )}
      </div>
      <div className="flex min-h-0 min-w-0 flex-col text-xs">
        <div className="flex items-center gap-2 pb-2 text-muted-foreground">
          {!grouped && (
            <Checkbox
              disabled={updating || !selectable.length}
              aria-label={t("storage.select_all")}
              checked={
                selected.length === 0
                  ? false
                  : selected.length === selectable.length
                    ? true
                    : "indeterminate"
              }
              onCheckedChange={(v) => pick(selectable, v === true)}
            />
          )}
          <div className={cn(cols, "flex-1 min-w-0")}>
            <span>{t("storage.count", { n: found.length })}</span>
            {column("updated_at_ms")}
            {column("free")}
            {column(active ?? "total")}
          </div>
        </div>
        {rows.length > 0 ? (
          <VirtualRows
            key={JSON.stringify([grouped, cwd, search, filter, sort, dir])}
            items={rows}
            itemKey={(row) => (grouped ? row.items[0].cwd : row.items[0].id)}
            label={t(grouped ? "storage.workspaces" : "storage.sessions")}
            estimate={54}
            className="max-h-[55dvh] min-h-[min(10rem,30dvh)]"
          >
            {(row) => {
              const item = row.items[0];
              const title = grouped ? item.cwd : item.title || t("session.new_title");
              const locked = !grouped && !available(item);
              const open = !grouped && expanded === item.id;
              const all = [item];
              let free = row.free ? formatBytes(row.free) : "—";
              if (checking) free = "…";
              if (locked) free = t(item.protected ? "storage.protected" : "storage.busy");
              return (
                <div className="border-t border-border-subtle">
                  <div
                    className={cn(
                      "flex items-center gap-2 hover:bg-surface-hover",
                      !locked && selection.has(item.id) && "bg-accent",
                    )}
                  >
                    {!grouped && (
                      <Checkbox
                        aria-label={title}
                        disabled={locked || updating}
                        checked={!locked && selection.has(item.id)}
                        onCheckedChange={(v) => pick(all, v === true)}
                      />
                    )}
                    <button
                      className={cn(cols, "min-w-0 flex-1 py-2 text-right")}
                      type="button"
                      aria-expanded={grouped ? undefined : open}
                      onClick={() => {
                        if (grouped) {
                          setCwd(item.cwd);
                          setGrouped(false);
                          reset();
                        } else setExpanded(open ? null : item.id);
                      }}
                    >
                      <span className="min-w-0 text-left">
                        <span className="block truncate text-ui font-medium" title={title}>
                          {title}
                        </span>
                        <span className="block truncate text-text-tertiary" title={item.cwd}>
                          {grouped ? t("storage.count", { n: row.items.length }) : item.cwd}
                          <span className="sm:hidden"> · {relativeTime(row.updated_at_ms)}</span>
                        </span>
                      </span>
                      <span
                        className="hidden text-muted-foreground sm:block"
                        title={localDateTime(row.updated_at_ms)}
                      >
                        {relativeTime(row.updated_at_ms)}
                      </span>
                      <span className="text-muted-foreground">{free}</span>
                      <span className="flex flex-col gap-1 font-medium">
                        {formatBytes(active ? row[active] : row.total)}
                        <UsageBar size={row} small />
                      </span>
                      <ChevronRightIcon
                        className={cn("size-3.5 text-text-tertiary", open && "rotate-90")}
                      />
                    </button>
                  </div>
                  {open && (
                    <div className="flex flex-col gap-3 rounded-lg bg-code p-3">
                      <Breakdown size={row} />
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="mr-auto text-muted-foreground">
                          {localDateTime(row.updated_at_ms)} · {formatBytes(row.total)}
                        </span>
                        <Button
                          size="xs"
                          variant="secondary"
                          disabled={scanning || updating}
                          onClick={() => void applyStorage({ type: "protect", item })}
                        >
                          {t(item.protected ? "storage.unprotect" : "storage.protect")}
                        </Button>
                        {!locked && (
                          <>
                            <Button
                              size="xs"
                              variant="secondary"
                              disabled={scanning || updating || !row.free}
                              onClick={() => request({ type: "review", items: all })}
                            >
                              {t("storage.review")}
                            </Button>
                            <Button
                              size="xs"
                              variant="destructive"
                              onClick={() => request({ type: "delete", items: all })}
                              disabled={updating}
                            >
                              {t("storage.remove")}
                            </Button>
                          </>
                        )}
                      </div>
                    </div>
                  )}
                </div>
              );
            }}
          </VirtualRows>
        ) : (
          <p className="py-6 text-center text-muted-foreground">{t("storage.none")}</p>
        )}
      </div>
      {confirmation && (
        <Confirmation
          request={confirmation}
          report={report}
          cancel={() => request(undefined)}
          apply={(op) => {
            request(undefined);
            if (op.type === "clean") setSelection(new Set());
            void applyStorage(op);
          }}
        />
      )}
    </>
  );
}
