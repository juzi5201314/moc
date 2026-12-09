// workflow 编排图的纯函数层：plan → phase 节点 + 边 + 最长路径分层布局。
// 与编译器 `PhaseNode.id`（phase 级边）和历史 site 级边双兼容；回边不参与分层。

export type WorkflowPlanPhase = {
  id: string;
  name: string;
  kind?: string;
  sites?: string[];
};

export type WorkflowPlanEdge = { from: string; to: string; kind?: string };

export type WorkflowPlanRole = {
  role_id?: string;
  name_pattern?: string;
  persona_excerpt?: string;
  fan_out?: boolean;
  ask_sites?: string[];
  model_source?: { kind?: string; model?: string; refs?: string[] };
};

export type WorkflowPlanModelRef = {
  ref_id?: string;
  model_id?: string;
};

export type WorkflowPlan = {
  phases?: WorkflowPlanPhase[];
  edges?: WorkflowPlanEdge[];
  roles?: WorkflowPlanRole[];
  model_refs?: WorkflowPlanModelRef[];
  commands?: { command?: string }[];
  sites?: { site_id?: string; kind?: string; phase?: string | null; label?: string }[];
};

export type GraphNode = {
  id: string;
  name: string;
  kind: string;
  layer: number;
  /** 同层内序号（稳定序）。 */
  index: number;
};

export type GraphEdge = {
  from: string;
  to: string;
  /** data=实线数据边；order=虚线顺序边；back=回到更早层的边（视觉上单独标注）。 */
  kind: "data" | "order" | "back";
};

export type GraphLayout = {
  nodes: GraphNode[];
  edges: GraphEdge[];
  layers: GraphNode[][];
};

/**
 * 最长路径分层：同时支持编译器直接输出的 phase id 边和 site id 边。
 * data 与 order 边共同决定前向层次（避免纯顺序阶段挤在第 0 层），显式 back 回边不参与分层；
 * 出现环时剩余节点压到 0 层保证仍能出图，且指向同层/更早层的 data 边标为 back。
 */
export function layoutPhases(plan: WorkflowPlan): GraphLayout {
  const phases = plan.phases ?? [];
  const phaseIds = new Set(phases.map((p) => p.id));
  const sitePhase = new Map<string, string>();
  for (const phase of phases) {
    for (const site of phase.sites ?? []) sitePhase.set(site, phase.id);
  }
  const resolvePhase = (raw: string): string | undefined =>
    phaseIds.has(raw) ? raw : sitePhase.get(raw);

  // phase 级边聚合（自环丢弃；data / order / back 各自独立去重，互不吞边）。
  const dataSet = new Set<string>();
  const orderSet = new Set<string>();
  const backSet = new Set<string>();
  const dataEdges: [string, string][] = [];
  const orderEdges: [string, string][] = [];
  const backEdges: [string, string][] = [];
  for (const edge of plan.edges ?? []) {
    const from = resolvePhase(edge.from);
    const to = resolvePhase(edge.to);
    if (!from || !to || from === to) continue;
    const key = `${from}->${to}`;
    if (edge.kind === "order") {
      if (orderSet.has(key)) continue;
      orderSet.add(key);
      orderEdges.push([from, to]);
      continue;
    }
    if (edge.kind === "back") {
      if (backSet.has(key)) continue;
      backSet.add(key);
      backEdges.push([from, to]);
      continue;
    }
    if (dataSet.has(key)) continue;
    dataSet.add(key);
    dataEdges.push([from, to]);
  }

  const forwardEdges: [string, string][] = [...dataEdges, ...orderEdges];
  const ids = phases.map((p) => p.id);
  const layer = new Map<string, number>();
  const done = new Set<string>();
  let progress = true;
  while (progress) {
    progress = false;
    for (const id of ids) {
      if (done.has(id)) continue;
      const preds = forwardEdges.filter(([, to]) => to === id);
      if (!preds.every(([from]) => done.has(from))) continue;
      const level = preds.reduce((max, [from]) => Math.max(max, (layer.get(from) ?? 0) + 1), 0);
      layer.set(id, level);
      done.add(id);
      progress = true;
    }
    if (done.size === ids.length) break;
    if (!progress) {
      // 环：剩余压 0 层，渲染仍能出图。
      for (const id of ids) {
        if (!done.has(id)) {
          layer.set(id, 0);
          done.add(id);
        }
      }
      break;
    }
  }

  const maxLayer = Math.max(0, ...ids.map((id) => layer.get(id) ?? 0));
  const layers: GraphNode[][] = Array.from({ length: maxLayer + 1 }, () => []);
  const nodes: GraphNode[] = [];
  const byId = new Map(phases.map((p) => [p.id, p]));
  for (const id of ids) {
    const phase = byId.get(id);
    const node: GraphNode = {
      id,
      name: phase?.name ?? id,
      kind: phase?.kind ?? "phase",
      layer: layer.get(id) ?? 0,
      index: layers[layer.get(id) ?? 0].length,
    };
    layers[node.layer].push(node);
    nodes.push(node);
  }

  const edges: GraphEdge[] = [];
  const emittedBack = new Set<string>();
  for (const [from, to] of dataEdges) {
    const isBack = (layer.get(to) ?? 0) <= (layer.get(from) ?? 0);
    if (isBack) emittedBack.add(`${from}->${to}`);
    edges.push({ from, to, kind: isBack ? "back" : "data" });
  }
  for (const [from, to] of orderEdges) {
    edges.push({ from, to, kind: "order" });
  }
  for (const [from, to] of backEdges) {
    if (emittedBack.has(`${from}->${to}`)) continue;
    edges.push({ from, to, kind: "back" });
  }
  return { nodes, edges, layers };
}

function stripHolePrefix(site: string): string {
  return site.replace(/^hole@[^/]+\//, "");
}

/** phase 节点卡片内容：role 名（×N）、ask/world.run 计数、hole 标识。 */
export function phaseNodeInfo(
  phase: WorkflowPlanPhase,
  plan: WorkflowPlan,
): { roles: string[]; asks: number; worlds: number; hole: boolean } {
  const sites = new Set(phase.sites ?? []);
  const roles: string[] = [];
  const seenRoles = new Set<string>();
  for (const role of plan.roles ?? []) {
    const id = role.role_id ?? "";
    const inPhase =
      (id && sites.has(id)) || (role.ask_sites?.some((site) => sites.has(site)) ?? false);
    if (inPhase && !seenRoles.has(id || (role.name_pattern ?? ""))) {
      seenRoles.add(id || (role.name_pattern ?? ""));
      roles.push(`${role.name_pattern ?? id}${role.fan_out ? " ×N" : ""}`);
    }
  }
  let asks = 0;
  let worlds = 0;
  let hole = phase.kind === "hole";
  for (const rawSite of phase.sites ?? []) {
    const site = stripHolePrefix(rawSite);
    if (site.startsWith("ask#")) asks += 1;
    else if (site.startsWith("world-run#") || site.startsWith("world#")) worlds += 1;
    else if (site.startsWith("hole#")) hole = true;
  }
  return { roles, asks, worlds, hole };
}
