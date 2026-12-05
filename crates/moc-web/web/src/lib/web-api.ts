// `moc web` 进程内 JSON 端点的类型化读取：这些路由不进 JSON-RPC，
// 令牌经 ?token= 传递（与 /ws 握手同一套校验）。

import { accessToken } from "@/protocol/client";

async function apiFetch<T>(
  path: string,
  params: Record<string, string> = {},
  signal?: AbortSignal,
): Promise<T> {
  const response = await fetch(authedUrl(path, params), { signal });
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  return (await response.json()) as T;
}

export type FeatureRow = {
  key: string;
  stage: string;
  enabled: boolean;
  contextTokens: number | null;
  summary: string;
  toggle: string;
};

export const fetchFeatures = () => apiFetch<{ features: FeatureRow[] }>("/features.json");

export type DoctorInfo = {
  version: string;
  os: string;
  arch: string;
  configHome: string;
  sandbox: { runner: string | null; modes: string[]; homeOverlay: boolean };
  gitVersion: string | null;
  browser?: {
    enabled: boolean;
    resolved: string | null;
    path: string | null;
    guidance: string | null;
  };
};

export const fetchDoctor = () => apiFetch<DoctorInfo>("/doctor.json");

export type ProcSample = {
  ageMs: number;
  rssBytes: number;
  cpuPct: number;
  diskReadBytes: number;
  diskWriteBytes: number;
  netRxBytes: number;
  netTxBytes: number;
};

export type ProcStats = {
  intervalSecs: number;
  windowSecs: number;
  samples: ProcSample[];
};

export const fetchProcStats = () => apiFetch<ProcStats>("/procstats.json");

export type ReportSeverity = "high" | "medium" | "low";
export type ReportKind = "failure" | "usability" | "error_message" | "missing_capability" | "other";

export type ToolReport = {
  fingerprint: string;
  occurrences: number;
  first_seen_at: string;
  last_seen_at: string;
  last_seen_ms: number;
  tool: string;
  tool_origin: "builtin" | "mcp" | "plugin" | "unknown";
  kind: ReportKind;
  severity: ReportSeverity;
  error_code?: string;
  summary: string;
  cause?: string;
  suggestion?: string;
  moc_version: string;
  os: string;
  arch: string;
  provider: string;
  model: string;
  thinking?: string;
  engine: string;
  mode: string;
  subagent: boolean;
  role?: string;
};

export type ReportMonth = {
  months: string[];
  month: string;
  records: ToolReport[];
  had_damage: boolean;
};

export function fetchReportMonth(month: string, signal: AbortSignal): Promise<ReportMonth> {
  return apiFetch<ReportMonth>("/reports.json", month ? { month } : {}, signal);
}

// ---------- /fs/raw 与 /pty：令牌拼 query，与 /ws 同一套校验 ----------

/** 拼上令牌的 HTTP 地址；path 之外的参数调用方给。 */
export function authedUrl(path: string, params: Record<string, string>): string {
  const query = new URLSearchParams({ token: accessToken ?? "", ...params });
  return `${path}?${query.toString()}`;
}

/** `/fs/raw` 下载/预览地址。 */
export function rawFileUrl(path: string, download = false): string {
  return authedUrl("/fs/raw", download ? { path, download: "1" } : { path });
}

export type PtyInfo = {
  id: number;
  cwd: string;
  shell: string;
  created_at_ms: number;
  exit_code: number | null;
  exited: boolean;
};

/** `GET /pty/list`：cwd 子树下的终端（服务端按创建时间排序）。 */
export async function listPty(cwd: string): Promise<PtyInfo[]> {
  const response = await fetch(authedUrl("/pty/list", { cwd }));
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  return (await response.json()) as PtyInfo[];
}

/** `POST /pty`：新建终端。 */
export async function createPty(cwd: string, cols = 120, rows = 32): Promise<PtyInfo> {
  const response = await fetch(authedUrl("/pty", {}), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ cwd, cols, rows }),
  });
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  return (await response.json()) as PtyInfo;
}

/** `DELETE /pty/{id}`。 */
export async function deletePty(id: number): Promise<void> {
  const response = await fetch(authedUrl(`/pty/${id}`, {}), { method: "DELETE" });
  if (!response.ok && response.status !== 404) throw new Error(`HTTP ${response.status}`);
}

/** `/pty/{id}/ws` 的 ws(s) 地址。 */
export function ptyWsUrl(id: number): string {
  const protocol = window.location.protocol === "https:" ? "wss" : "ws";
  return `${protocol}://${window.location.host}/pty/${id}/ws?token=${encodeURIComponent(accessToken ?? "")}`;
}

/** `/browser/{sessionId}/ws` 的 ws(s) 地址。 */
export function browserWsUrl(sessionId: string): string {
  const protocol = window.location.protocol === "https:" ? "wss" : "ws";
  return `${protocol}://${window.location.host}/browser/${encodeURIComponent(sessionId)}/ws?token=${encodeURIComponent(accessToken ?? "")}`;
}

/** `PUT /fs/raw` 流式上传；409 返回 false，其余错误抛出。 */
export async function uploadFile(path: string, file: Blob, overwrite = false): Promise<boolean> {
  const response = await fetch(
    authedUrl("/fs/raw", overwrite ? { path, overwrite: "1" } : { path }),
    { method: "PUT", body: file },
  );
  if (response.status === 409) return false;
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  return true;
}

/**
 * 输入框「上传文件」：先算 SHA-256 探测会话里有没有同内容文件，有就直接复用、不再传输；
 * 没有再 `PUT` 上传。返回 core 所在机器上的绝对路径与大小。
 */
export async function uploadSessionFile(
  sessionId: string,
  file: Blob & { name?: string },
): Promise<{ path: string; size: number }> {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", await file.arrayBuffer()));
  const sha256 = Array.from(digest, (byte) => byte.toString(16).padStart(2, "0")).join("");
  const failed = async (response: Response) =>
    new Error((await response.text()) || `HTTP ${response.status}`);
  const probe = await fetch(authedUrl("/uploads", { session_id: sessionId, sha256 }));
  if (probe.ok) return (await probe.json()) as { path: string; size: number };
  if (probe.status !== 404) throw await failed(probe);
  const response = await fetch(
    authedUrl("/uploads", { session_id: sessionId, sha256, name: file.name ?? "file" }),
    { method: "PUT", body: file },
  );
  if (!response.ok) throw await failed(response);
  return (await response.json()) as { path: string; size: number };
}

// ---------- /fonts：用户自定义上传字体 ----------

export type UploadedFontFace = {
  file_id: string;
  format: "woff2" | "woff" | "ttf" | "otf";
  style: "normal" | "italic";
  weight?: string | null;
  size: number;
};

export type UploadedFont = {
  id: string;
  name: string;
  file_name: string;
  format: "woff2" | "woff" | "ttf" | "otf";
  size: number;
  uploaded_at_ms: number;
  variable?: boolean;
  faces?: UploadedFontFace[];
};

/** `GET /fonts`：列出已上传到 core 配置目录的自定义字体。 */
export async function listUploadedFonts(): Promise<UploadedFont[]> {
  const response = await fetch(authedUrl("/fonts", {}));
  if (!response.ok) throw new Error((await response.text()) || `HTTP ${response.status}`);
  const data = (await response.json()) as { fonts?: UploadedFont[] };
  return Array.isArray(data.fonts) ? data.fonts : [];
}

/** `PUT /fonts`：上传 TTF/OTF/WOFF/WOFF2 字体文件（同内容服务端自动去重）。 */
export async function uploadFontFile(file: File): Promise<UploadedFont> {
  const response = await fetch(authedUrl("/fonts", { name: file.name }), {
    method: "PUT",
    body: file,
  });
  if (!response.ok) throw new Error((await response.text()) || `HTTP ${response.status}`);
  return (await response.json()) as UploadedFont;
}

/** `DELETE /fonts/{id}`：删除指定已上传字体。 */
export async function deleteUploadedFont(id: string): Promise<void> {
  const response = await fetch(authedUrl(`/fonts/${encodeURIComponent(id)}`, {}), {
    method: "DELETE",
  });
  if (!response.ok && response.status !== 404) {
    throw new Error((await response.text()) || `HTTP ${response.status}`);
  }
}
