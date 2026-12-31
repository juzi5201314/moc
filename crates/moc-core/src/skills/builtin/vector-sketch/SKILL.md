---
name: vector-sketch
description: Author or edit editable Excalidraw vector diagrams, wireframes, and image annotations inline in WebUI.
when-to-use: architectures, flowcharts, data/module flows, concept maps, wireframes, image/screenshot annotations, or editing `artifact://sketches/*.json` (prefer over mermaid/svg; reserve mermaid for sequence/gantt/git graphs and svg for exact geometry)
---
# vector-sketch

WebUI renders editable Excalidraw vector canvases inline in the chat stream (hand-drawn by default, one-click toggleable to clean, full Excalidraw editing with immutable version history and PNG/SVG/`.excalidraw` export).

## When to use vs other visual tools

- **Use `vector-sketch`**: system/module architectures, layered flows, decision flowcharts, concept maps, UI wireframes, annotated screenshots/images, and any diagram the user may want to drag, edit, or iterate on visually.
- **Use `mermaid`**: sequence diagrams, Gantt charts, git graphs, quick ER/state diagrams.
- **Use `svg`**: exact mathematical geometry or custom vector illustration.
- **Use `generative-ui`**: interactive controls, calculators, live simulations, dynamic charts, or clickable UI prototypes.
- **Use `image_gen`**: raster photos, illustrations, textures, or banners (a rough `vector-sketch` layout can feed into `image_gen` `sketch-to-render`).

## Authoring modes & delivery rules

1. **Session artifact (default for architectures, wireframes, image annotations, multi-turn work, or >5 nodes)**:
   Write `artifact://sketches/<name>.json` (single ASCII filename `[A-Za-z0-9._-]`, no leading `.`, ending in `.json`; writable even in Ask/Plan mode; always include top-level `"title"` in the user's language because WebUI shows it in the activity stream, tab bar, and header), then embed with an **empty top-level fence**:
   ```sketch src="artifact://sketches/<name>.json" title="..."
   ```
2. **Inline fence (quick small one-off diagram)**:
   ```sketch title="..." [style=hand-drawn|clean]
   { ...JSON... }
   ```
- **Top-level fences only**: never indent a `sketch` fence inside a bullet/numbered list or blockquote (indented fences render as raw JSON code blocks).
- **Inspect tool receipts**: `write` and `edit` on `artifact://sketches/*.json` run static validation (`[Sketch error/hint ...]`) for JSON syntax, dangling `from`/`to` IDs, unknown `group`/`parent`, mixed formats, Excalidraw v2 binding errors, and wide `LR` layouts. Fix confirmed errors in one targeted edit before replying.
- **Version preservation (critical)**:
  - NEVER overwrite an `artifact://sketches/<name>.json` already shown in an earlier message — earlier messages keep immutable history snapshots.
  - Always write revisions to a new versioned file (`auth-flow-v1.json` -> `auth-flow-v2.json`) and embed the new URI.
  - Invite the user to click **Edit in Sketch** when direct dragging, sketching, or visual review would speed up iteration.

## Design craft (how to draw well)

- **Scope & density**: aim for **5–14 nodes** per diagram. For large systems (>15 components), draw a clean high-level overview with grouped subsystems plus focused drill-down diagrams instead of cramped spaghetti.
- **Chat-column orientation**: prefer `"layout": "TB"` for layered architectures, trees, and >5-stage flows. Use `"LR"` only for concise **3–5 stage** horizontal pipelines so text never shrinks unreadably inside chat columns. Keep `groups` to **1–2 nesting levels**.
- **Crisp copy**:
  - Node `label`: **1–4 words** (component or action name). Put tech stack, protocol, port, or 1-line role in `sublabel`. Never pack prose paragraphs into boxes.
  - Edge `label`: **1–3 words** (`JWT`, `gRPC`, `hit`, `async`); put explanations in node `sublabel` or brief prose.
  - Use `fontFamily: "mono"` for API routes, CLI flags, filenames, and symbols (preserved even when toggling Hand-drawn/Clean).
- **Shape & stroke semantics**:
  - `rect`: services, modules, data stores, steps, UI components.
  - `diamond`: decisions/branches — keep labels **1–2 words** (e.g. `"Valid?"`), because diamonds auto-expand `1.65x` around text.
  - `ellipse`: start/end terminals, external actors, triggers (auto-expands `1.32x`).
  - `strokeStyle: "dashed"` on edges for async events, fallbacks, retries, or return paths; `solid` for primary sync flow. Use `strokeWidth: 3` sparingly to emphasize the critical path.
  - `fillMode`: `"solid"` (clean default), `"hachure"` / `"cross-hatch"` (hand-drawn spotlight on key nodes), `"none"` (external/optional/ghost boundaries).
- **Color restraint (semantic `tone` palette)**:
  Always prefer semantic `tone` over raw hex so Light and Dark modes adapt cleanly. Pick **2–4 tones** with consistent meaning — never rainbow-color every box:
  - `neutral`: infrastructure, external actors, grouping frames
  - `blue`: user/UI, primary entry, main pipeline
  - `violet`: core service, orchestrator, AI/compute
  - `green`: database/storage, verified output, success path
  - `amber`: queue, cache, decision, async/caution
  - `rose`: error path, bottleneck, critical callout/bug highlight
  - `cyan`: gateway, network, telemetry/auxiliary
- **Style & backdrop**:
  - Omit `style` on conceptual/architecture diagrams so they follow the user's global preset (default `"hand-drawn"`). Set `"style": "clean"` (and `cornerStyle: "sharp"` on frames/boxes) for UI wireframes or pixel-precise screenshot reviews.
  - Omit `background` (transparent default) so the diagram blends seamlessly into both Light and Dark WebUI stages; only set `"white"` or `"dark"` when an explicit opaque card backdrop is needed.

## Declarative SketchSpec JSON

Top-level fields:
- `title`: concise diagram title in the user's language (always set for artifacts).
- `style?: "hand-drawn" | "clean"` — omit to follow user preset.
- `background?: "transparent" | "white" | "dark" | "grid"` / `backgroundColor?: string` — omit for transparent stage.
- `width?: number`, `height?: number` — logical freeform canvas size (default `1200` x `800`).
- `layout?: "TB" | "LR" | "RL" | "BT"` — enables ELK layered auto-layout with nested groups and orthogonal routing.
- `spacing?: { node?: number, layer?: number }` — optional ELK spacing overrides (defaults: `node: 44`, `layer: 80`).
- `backgroundImage?: string` — `#N` (user session image N), `artifact://browser/...`, `artifact://images/...`, or workspace path.
- `coords?: "pixel" | "normalized"` — use `"normalized"` (`0..1` relative to `backgroundImage` width/height) for image annotations.

### Mode 1: Auto-layout graph (`layout` set)

- `groups?: [{ id, label, tone?, parent?, dashed?, color?, fillColor? }]` — nested container regions (`dashed` defaults `true`).
- `nodes: [{ id, label, sublabel?, shape?: "rect"|"ellipse"|"diamond", tone?, group?, width?, height?, fontSize?, fontFamily?: "hand"|"sans"|"mono", fillMode?: "solid"|"hachure"|"cross-hatch"|"none", strokeStyle?: "solid"|"dashed"|"dotted", strokeWidth?, cornerStyle?: "round"|"sharp", color?, fillColor? }]`
- `edges?: [{ id?, from, to, label?, tone?, color?, arrow?: "elbow"|"curved"|"sharp", style?: "solid"|"dashed"|"dotted", strokeWidth?, startArrow?, endArrow? }]`
  - Arrowheads: `"none" | "arrow" | "triangle" | "triangle_outline" | "dot" | "circle_outline" | "diamond" | "diamond_outline" | "bar"` (supports UML inheritance/aggregation/composition).
  - Edges may connect nodes or groups; every `from`/`to` must match an existing `id` or it is dropped.
- Do not specify `x`/`y` on auto-layout nodes; boxes auto-grow to fit text.
- Do not mix positioned `elements` (`box`/`frame`/`text`) into an auto-layout graph (they collide with ELK coordinates); only `line` elements referencing node IDs via `from`/`to` safely overlay an auto-layout graph.

### Mode 2: Freeform, wireframes & image annotations (`elements` array)

Array order is z-order: place background `frame`s first, then `box`es, then `text`/`callout`s, then `line`s.
- `frame`: `{ kind: "frame", id?, x, y, w, h, title?, tone?, dashed?, strokeStyle?, cornerStyle?, color?, fillColor? }`
- `box`: `{ kind: "box", id?, shape?: "rect"|"ellipse"|"diamond", x, y, w, h, text?, sublabel?, tone?, color?, fillColor?, fillMode?, strokeStyle?, strokeWidth?, cornerStyle?, fontSize?, fontFamily?, align? }`
- `line`: `{ kind: "line", id?, shape?: "arrow"|"line", from?, to?, x1?, y1?, x2?, y2?, points?, label?, arrowType?: "sharp"|"curved"|"elbow", startArrowhead?, endArrowhead?, tone?, color?, strokeStyle?, strokeWidth? }`
  - `from`/`to` automatically clip to element boundaries (never piercing text/box centers), default to `"sharp"` over images or text endpoints, and synthesize clean orthogonal bends when `arrowType: "elbow"`.
- `text`: `{ kind: "text", id?, x, y, text, fontSize?, fontFamily?, tone?, color?, align?, width? }`
- `callout`: `{ kind: "callout", id?, x, y, number?, pointer?: [px, py], tone?, color? }` — numbered circular badge with pointer arrow (ideal for step-by-step UI walk-throughs).
- `spotlight`: `{ kind: "spotlight", id?, shape?: "rect"|"ellipse", x, y, w, h, tone? }` — dashed highlight frame.
- `redact`: `{ kind: "redact", id?, x, y, w, h }` — opaque dark bar to mask secrets/PII in screenshots.

### Image & screenshot annotation craft

- Pass `"backgroundImage": "#1"` for a user-attached screenshot, `"artifact://browser/..."` for browser captures, `"artifact://images/..."` for generated images, or a workspace image path; always pair with `"coords": "normalized"` (`0..1`).
- Over `backgroundImage`, a textless `box` automatically renders as a hollow highlight border (`fillMode: "none"`, `tone: "rose"`, `strokeWidth: 3`), while a `box` **with `text`** defaults to a solid pastel label card (`fillMode: "solid"`) so captions stay legible over busy UI. Prefer a `box` with `text` (or `callout` badges + legend in prose) over bare floating `text` on dense screenshots.
- `fontSize` stays in pixels even in normalized mode (use `18`–`22` for readable labels).

## Iterating on user-edited sketches

When the user clicks **Edit in Sketch** and sends back `#N` PNG with `artifact://sketches/<name>-vN.json`:
1. Visually inspect `#N` first to understand hand-drawn `freedraw` circles, arrows, spatial tweaks, or handwritten markups.
2. `read` the `-vN.json` file (it is **compact Excalidraw v2 JSON**, not `SketchSpec`).
3. Pick the right update path and write to `-v(N+1).json` (never overwrite `-vN.json`):
   - **Preserve manual layout / drawings / embedded images**: read `skill://vector-sketch/references/excalidraw-v2.md` before editing so bound text pairs, relative arrow points, and `files[id].ref` stay intact.
   - **Full clean redraw from a rough user sketch**: author a fresh `SketchSpec` in `-v(N+1).json` capturing everything depicted in `#N`.

## Quick examples

Auto-layout architecture (TB, restrained 3-tone palette, mono sublabels):
```json
{"title":"Auth Flow","layout":"TB","groups":[{"id":"be","label":"Backend","tone":"neutral","dashed":true}],"nodes":[{"id":"ui","label":"WebUI","sublabel":"Browser SPA","tone":"blue"},{"id":"gw","label":"API Gateway","sublabel":"/api/v1/*","fontFamily":"mono","group":"be","tone":"violet"},{"id":"cache","label":"Redis","sublabel":"Session TTL","group":"be","tone":"amber"},{"id":"db","label":"PostgreSQL","sublabel":"Users & Roles","group":"be","tone":"green"}],"edges":[{"from":"ui","to":"gw","label":"Bearer JWT","strokeWidth":3},{"from":"gw","to":"cache","label":"verify","style":"dashed","tone":"amber"},{"from":"gw","to":"db","label":"SQL","tone":"green"}]}
```

Screenshot annotation (normalized coords, hollow highlight + solid caption card + numbered callout):
```json
{"title":"Header Review","style":"clean","backgroundImage":"#1","coords":"normalized","elements":[{"kind":"box","id":"btn","x":0.82,"y":0.03,"w":0.14,"h":0.07,"tone":"rose"},{"kind":"box","id":"note","x":0.46,"y":0.18,"w":0.30,"h":0.08,"text":"CTA clips at 1280px","tone":"rose"},{"kind":"line","shape":"arrow","from":"note","to":"btn","arrowType":"sharp","tone":"rose"},{"kind":"callout","x":0.14,"y":0.16,"number":1,"pointer":[0.08,0.05],"tone":"blue"}]}
```

## Reference map (read on demand)

- `skill://vector-sketch/references/patterns.md` — ready-to-adapt templates for complex layered architectures, decision flowcharts, clean UI wireframes (grid & z-order), multi-callout/redacted screenshot reviews, UML class diagrams, and multi-image comparison boards.
- `skill://vector-sketch/references/excalidraw-v2.md` — exact compact Excalidraw v2 JSON contract for surgically editing user-modified sketches and composing multi-image canvases with `files[id].ref`.
