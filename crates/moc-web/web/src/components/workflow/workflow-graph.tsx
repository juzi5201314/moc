// workflow 编排图：@xyflow/react 自上而下分层图，对齐 DESIGN.md 表面与动效规范。
// 布局走 lib/workflow-graph 的最长路径分层；data=实线、order=虚线、back=右侧弧线回边标注 ↺。

import type {
  EdgeProps,
  Edge as FlowEdge,
  Node as FlowNode,
  NodeProps,
  ReactFlowState,
  Rect,
  Viewport,
} from "@xyflow/react";
import {
  Background,
  BaseEdge,
  EdgeLabelRenderer,
  getNodesBounds,
  getSmoothStepPath,
  getViewportForBounds,
  Handle,
  MarkerType,
  Position,
  ReactFlow,
  ReactFlowProvider,
  useReactFlow,
  useStore,
} from "@xyflow/react";
import "@xyflow/react/dist/style.css";
import {
  CheckIcon,
  CircleDashedIcon,
  CircleHelpIcon,
  Loader2Icon,
  Maximize2Icon,
  MinusIcon,
  PlusIcon,
  XIcon,
} from "lucide-react";
import { type RefObject, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { type MsgKey, useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { layoutPhases, phaseNodeInfo, type WorkflowPlan } from "@/lib/workflow-graph";

const NODE_W = 216;
const NODE_H = 88;
const LAYER_GAP = 64;
const COL_GAP = 36;
const MIN_ZOOM = 0.2;
const MAX_ZOOM = 1.8;
const FIT_PADDING = 0.16;

type PhaseStatusMeta = {
  icon: typeof CheckIcon;
  iconBg: string;
  ring: string;
  label: MsgKey;
};

function phaseStatusMeta(status: string): PhaseStatusMeta {
  switch (status) {
    case "running":
      return {
        icon: Loader2Icon,
        iconBg: "bg-brand/12 text-brand [&_svg]:motion-safe:animate-spin",
        ring: "ring-brand/50",
        label: "todo.running",
      };
    case "throttled":
    case "suspended":
      return {
        icon: CircleDashedIcon,
        iconBg: "bg-warn/15 text-warn",
        ring: "ring-warn/50",
        label: "ag.throttled",
      };
    case "open":
      return {
        icon: CircleHelpIcon,
        iconBg: "bg-warn/15 text-warn",
        ring: "ring-warn/50",
        label: "wfr.holes",
      };
    case "done":
    case "completed":
      return {
        icon: CheckIcon,
        iconBg: "bg-success/15 text-success",
        ring: "ring-border-subtle",
        label: "todo.done",
      };
    case "failed":
    case "errored":
      return {
        icon: XIcon,
        iconBg: "bg-destructive/15 text-destructive",
        ring: "ring-destructive/45",
        label: "wfr.errored",
      };
    case "cancelled":
    case "stopped":
      return {
        icon: MinusIcon,
        iconBg: "bg-muted text-text-tertiary",
        ring: "ring-border-subtle",
        label: "wfr.stopped",
      };
    default:
      return {
        icon: CircleDashedIcon,
        iconBg: "bg-muted text-text-tertiary",
        ring: "ring-border-subtle",
        label: "wfr.pending",
      };
  }
}

type PhaseNodeData = {
  name: string;
  status: string;
  detail: string;
  clickable: boolean;
  info: { roles: string[]; asks: number; worlds: number; hole: boolean };
};

function PhaseNode({ data }: NodeProps) {
  const t = useT();
  const nodeData = data as PhaseNodeData;
  const { icon: StatusIcon, iconBg, ring, label } = phaseStatusMeta(nodeData.status);
  const { roles, asks, worlds, hole } = nodeData.info;
  const stats: string[] = [];
  if (asks > 0) stats.push(`${asks} ask${asks > 1 ? "s" : ""}`);
  if (worlds > 0) stats.push(`${worlds} cmd${worlds > 1 ? "s" : ""}`);

  return (
    <div
      className={cn(
        "relative w-[216px] rounded-xl bg-card px-3 py-2.5 ring-1 ring-inset transition-colors",
        ring,
        nodeData.clickable && "cursor-pointer hover:bg-accent/35",
      )}
    >
      <Handle
        type="target"
        position={Position.Top}
        className="!size-1.5 !border-0 !bg-border-strong !opacity-0"
      />
      <div className="flex items-center gap-2">
        <span
          role="img"
          aria-label={t(label)}
          title={t(label)}
          className={cn("flex size-5 shrink-0 items-center justify-center rounded-full", iconBg)}
        >
          <StatusIcon className="size-3" />
        </span>
        <span className="min-w-0 flex-1 truncate text-ui font-medium text-foreground">
          {nodeData.name}
        </span>
        {hole && nodeData.status !== "open" && (
          <CircleHelpIcon className="size-3.5 shrink-0 text-warn" aria-label={t("wfr.holes")} />
        )}
      </div>
      {(roles.length > 0 || stats.length > 0 || nodeData.detail) && (
        <div className="mt-2 space-y-1.5">
          {roles.length > 0 && (
            <div className="flex flex-wrap gap-1">
              {roles.map((role) => (
                <span
                  key={role}
                  className="max-w-full truncate rounded-md bg-code px-1.5 py-0.5 text-2xs text-muted-foreground"
                >
                  {role}
                </span>
              ))}
            </div>
          )}
          {(stats.length > 0 || nodeData.detail) && (
            <div className="flex items-center justify-between gap-2 text-2xs text-text-tertiary tabular-nums">
              <span>{stats.join(" · ")}</span>
              {nodeData.detail && <span className="truncate font-mono">{nodeData.detail}</span>}
            </div>
          )}
        </div>
      )}
      <Handle
        type="source"
        position={Position.Bottom}
        className="!size-1.5 !border-0 !bg-border-strong !opacity-0"
      />
    </div>
  );
}

type WorkflowEdgeData = {
  edgeKind: "data" | "order" | "back";
  active?: boolean;
};

function WorkflowEdge({ id, sourceX, sourceY, targetX, targetY, markerEnd, data }: EdgeProps) {
  const edgeData = (data ?? {}) as WorkflowEdgeData;
  const kind = edgeData.edgeKind ?? "data";
  const active = Boolean(edgeData.active);

  if (kind === "back") {
    // 回边从节点右侧平滑绕回上层，避免压穿中间节点，并附轻量 ↺ 标签。
    const offset = Math.max(48, Math.abs(sourceY - targetY) * 0.25);
    const rightX = Math.max(sourceX, targetX) + NODE_W / 2 + offset;
    const edgePath = `M ${sourceX} ${sourceY} C ${rightX} ${sourceY + 24}, ${rightX} ${targetY - 24}, ${targetX} ${targetY}`;
    const labelX = rightX - 6;
    const labelY = (sourceY + targetY) / 2;
    return (
      <>
        <BaseEdge
          id={id}
          path={edgePath}
          markerEnd={markerEnd}
          style={{
            stroke: active ? "var(--brand)" : "var(--text-tertiary)",
            strokeWidth: active ? 1.75 : 1.25,
            strokeDasharray: "4 3",
          }}
        />
        <EdgeLabelRenderer>
          <span
            style={{
              position: "absolute",
              transform: `translate(-50%, -50%) translate(${labelX}px,${labelY}px)`,
              pointerEvents: "none",
            }}
            className="rounded-full bg-card px-1.5 py-0.5 text-2xs leading-none text-text-tertiary ring-1 ring-inset ring-border-subtle"
          >
            ↺
          </span>
        </EdgeLabelRenderer>
      </>
    );
  }

  const [edgePath] = getSmoothStepPath({
    sourceX,
    sourceY,
    sourcePosition: Position.Bottom,
    targetX,
    targetY,
    targetPosition: Position.Top,
    borderRadius: 12,
  });

  return (
    <BaseEdge
      id={id}
      path={edgePath}
      markerEnd={markerEnd}
      style={{
        stroke: active
          ? "var(--brand)"
          : kind === "order"
            ? "var(--border-strong)"
            : "var(--text-tertiary)",
        strokeWidth: active ? 1.75 : 1.25,
        ...(kind === "order" ? { strokeDasharray: "4 4" } : {}),
      }}
    />
  );
}

const nodeTypes = { phase: PhaseNode };
const edgeTypes = { workflow: WorkflowEdge };

// 受控节点没有回写 measured；只用 React Flow 内部的实际测量结果。
function measuredBounds({ nodeLookup, nodeOrigin }: ReactFlowState): Rect | null {
  if (!nodeLookup.size) return null;
  for (const { measured } of nodeLookup.values()) {
    if (!measured.width || !measured.height) return null;
  }
  return getNodesBounds([...nodeLookup.keys()], { nodeLookup, nodeOrigin });
}

function equalBounds(a: Rect | null, b: Rect | null): boolean {
  return (
    a === b ||
    (!!a && !!b && a.x === b.x && a.y === b.y && a.width === b.width && a.height === b.height)
  );
}

function FitOnResize({
  canvas,
  onFit,
}: {
  canvas: RefObject<HTMLDivElement | null>;
  onFit: (viewport: Viewport) => void;
}) {
  const bounds = useStore(measuredBounds, equalBounds);
  const lastFit = useRef<Viewport | null>(null);
  useEffect(() => {
    const container = canvas.current;
    if (!container || !bounds) return;
    const adaptViewport = () => {
      const { clientWidth: width, clientHeight: height } = container;
      if (!width || !height) return;
      const viewport = getViewportForBounds(bounds, width, height, MIN_ZOOM, MAX_ZOOM, FIT_PADDING);
      const previous = lastFit.current;
      if (
        previous?.x === viewport.x &&
        previous.y === viewport.y &&
        previous.zoom === viewport.zoom
      )
        return;
      lastFit.current = viewport;
      onFit(viewport);
    };
    const observer = new ResizeObserver(adaptViewport);
    observer.observe(container);
    window.addEventListener("resize", adaptViewport);
    adaptViewport();
    return () => {
      observer.disconnect();
      window.removeEventListener("resize", adaptViewport);
    };
  }, [canvas, bounds, onFit]);
  return null;
}

function GraphToolbar({
  canvas,
  onFit,
}: {
  canvas: RefObject<HTMLDivElement | null>;
  onFit: (viewport: Viewport) => void;
}) {
  const { zoomIn, zoomOut } = useReactFlow();
  const bounds = useStore(measuredBounds, equalBounds);
  const handleFit = useCallback(() => {
    const container = canvas.current;
    if (!container || !bounds) return;
    const { clientWidth: width, clientHeight: height } = container;
    if (!width || !height) return;
    onFit(getViewportForBounds(bounds, width, height, MIN_ZOOM, MAX_ZOOM, FIT_PADDING));
  }, [bounds, canvas, onFit]);

  return (
    <div className="pointer-events-auto absolute right-2.5 bottom-2.5 z-10 flex items-center gap-0.5 rounded-lg bg-popover/90 p-0.5 ring-1 ring-inset ring-border-subtle backdrop-blur-sm">
      <button
        type="button"
        onClick={() => void zoomOut({ duration: 120 })}
        aria-label="Zoom out"
        className="flex size-7 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
      >
        <MinusIcon className="size-3.5" />
      </button>
      <button
        type="button"
        onClick={() => void zoomIn({ duration: 120 })}
        aria-label="Zoom in"
        className="flex size-7 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
      >
        <PlusIcon className="size-3.5" />
      </button>
      <button
        type="button"
        onClick={handleFit}
        aria-label="Fit view"
        className="flex size-7 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
      >
        <Maximize2Icon className="size-3.5" />
      </button>
    </div>
  );
}

export type WorkflowGraphProps = {
  plan: WorkflowPlan | null | undefined;
  /** phase_id → 运行态；审批态全 pending。 */
  statusOf?: (phaseId: string) => { status: string; detail?: string };
  className?: string;
  /** 点击节点（run 面板可用来聚焦对应阶段或角色）。 */
  onNodeClick?: (phaseId: string) => void;
};

export function WorkflowGraph({ plan, statusOf, className, onNodeClick }: WorkflowGraphProps) {
  const t = useT();
  const canvas = useRef<HTMLDivElement>(null);
  const [viewport, setViewport] = useState<Viewport>({ x: 0, y: 0, zoom: 1 });
  const { nodes, edges } = useMemo(() => {
    if (!plan) return { nodes: [] as FlowNode[], edges: [] as FlowEdge[] };
    const layout = layoutPhases(plan);
    const statusById = new Map<string, string>();
    const nodes: FlowNode[] = layout.nodes.map((node) => {
      const phase = plan.phases?.find((p) => p.id === node.id);
      const state = statusOf?.(node.id) ?? { status: "pending" };
      statusById.set(node.id, state.status);
      const layerSize = layout.layers[node.layer]?.length ?? 1;
      // 同层节点相对中轴对称排布，避免阶梯式偏左。
      const x = (node.index - (layerSize - 1) / 2) * (NODE_W + COL_GAP);
      const y = node.layer * (NODE_H + LAYER_GAP);
      return {
        id: node.id,
        type: "phase",
        position: { x, y },
        data: {
          name: node.name,
          status: state.status,
          detail: state.detail ?? "",
          clickable: Boolean(onNodeClick),
          info: phase ? phaseNodeInfo(phase, plan) : { roles: [], asks: 0, worlds: 0, hole: false },
        } satisfies PhaseNodeData,
      };
    });
    const edges: FlowEdge[] = layout.edges.map((edge, index) => {
      const targetStatus = statusById.get(edge.to);
      const sourceStatus = statusById.get(edge.from);
      const active =
        targetStatus === "running" &&
        (sourceStatus === "done" || sourceStatus === "completed" || sourceStatus === "running");
      return {
        id: `e-${index}-${edge.from}-${edge.to}-${edge.kind}`,
        source: edge.from,
        target: edge.to,
        type: "workflow",
        data: { edgeKind: edge.kind, active } satisfies WorkflowEdgeData,
        markerEnd: {
          type: MarkerType.ArrowClosed,
          color: active
            ? "var(--brand)"
            : edge.kind === "order"
              ? "var(--border-strong)"
              : "var(--text-tertiary)",
          width: 14,
          height: 14,
        },
      };
    });
    return { nodes, edges };
  }, [plan, statusOf, onNodeClick]);

  return (
    <ReactFlowProvider initialMinZoom={MIN_ZOOM} initialMaxZoom={MAX_ZOOM}>
      <div
        className={cn(
          "flex h-full min-w-0 flex-col overflow-hidden rounded-xl bg-widget-stage ring-1 ring-inset ring-border-subtle",
          className,
        )}
      >
        <div className="flex shrink-0 items-center justify-between border-b border-border-subtle bg-card/60 px-3 py-1.5">
          <p className="text-2xs text-text-tertiary">{t("wfr.edge_legend")}</p>
        </div>
        <div ref={canvas} className="relative min-h-0 flex-1">
          <ReactFlow
            nodes={nodes}
            edges={edges}
            nodeTypes={nodeTypes}
            edgeTypes={edgeTypes}
            className="moc-workflow-canvas"
            minZoom={MIN_ZOOM}
            maxZoom={MAX_ZOOM}
            panOnDrag
            panOnScroll
            selectionOnDrag={false}
            nodesDraggable={false}
            nodesConnectable={false}
            elementsSelectable={false}
            zoomOnDoubleClick={false}
            fitView={false}
            viewport={viewport}
            onViewportChange={setViewport}
            onNodeClick={(_, node) => onNodeClick?.(node.id)}
            proOptions={{ hideAttribution: true }}
          >
            <Background bgColor="var(--widget-stage)" color="var(--border)" gap={20} size={1} />
            <FitOnResize canvas={canvas} onFit={setViewport} />
            <GraphToolbar canvas={canvas} onFit={setViewport} />
          </ReactFlow>
        </div>
      </div>
    </ReactFlowProvider>
  );
}
