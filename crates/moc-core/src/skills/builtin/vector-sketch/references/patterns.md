# vector-sketch patterns & recipes

Complete, validated JSON templates for the most common canvas workflows. Adapt IDs, titles (in the user's language), tones, and copy to fit the task.

## 1. Layered system architecture (`TB` + nested groups + critical path)

Use `TB` when there are 3+ architectural tiers or >5 nodes, highlight the main request path with `strokeWidth: 3`, mark async/background paths with `style: "dashed"`, and reserve `fontFamily: "mono"` for endpoints/queues.

```json
{
  "title": "Order Processing Architecture",
  "layout": "TB",
  "spacing": { "node": 48, "layer": 84 },
  "groups": [
    { "id": "edge", "label": "Edge Layer", "tone": "neutral", "dashed": true },
    { "id": "core", "label": "Core Services", "tone": "blue", "dashed": true },
    { "id": "data", "label": "Storage & Messaging", "tone": "neutral", "dashed": true }
  ],
  "nodes": [
    { "id": "client", "label": "Client App", "shape": "ellipse", "tone": "blue" },
    { "id": "gw", "label": "API Gateway", "sublabel": "POST /orders", "fontFamily": "mono", "group": "edge", "tone": "cyan" },
    { "id": "order", "label": "Order Service", "sublabel": "Rust / Axum", "group": "core", "tone": "violet" },
    { "id": "pay", "label": "Payment Worker", "sublabel": "Idempotent retry", "group": "core", "tone": "violet" },
    { "id": "pg", "label": "PostgreSQL", "sublabel": "Orders ledger", "group": "data", "tone": "green" },
    { "id": "mq", "label": "Kafka", "sublabel": "order.created", "fontFamily": "mono", "group": "data", "tone": "amber" }
  ],
  "edges": [
    { "from": "client", "to": "gw", "label": "HTTPS", "strokeWidth": 3, "tone": "blue" },
    { "from": "gw", "to": "order", "label": "gRPC", "strokeWidth": 3, "tone": "violet" },
    { "from": "order", "to": "pg", "label": "write tx", "strokeWidth": 3, "tone": "green" },
    { "from": "order", "to": "mq", "label": "publish", "style": "dashed", "tone": "amber" },
    { "from": "mq", "to": "pay", "label": "consume", "style": "dashed", "tone": "amber" },
    { "from": "pay", "to": "pg", "label": "update status", "style": "dashed", "tone": "green" }
  ]
}
```

## 2. Decision flowchart (`diamond` with ultra-short labels)

Keep `diamond` labels to 1–2 words (`"Cached?"`, `"Valid?"`) because diamonds expand `1.65x`. Use `ellipse` for start/end states and color outcome edges semantically (`green` = success, `rose` = error, `amber` = fallback).

```json
{
  "title": "Token Validation Flow",
  "layout": "TB",
  "nodes": [
    { "id": "start", "label": "Incoming Request", "shape": "ellipse", "tone": "blue" },
    { "id": "parse", "label": "Parse Bearer JWT", "tone": "neutral" },
    { "id": "valid", "label": "Signature OK?", "shape": "diamond", "tone": "amber" },
    { "id": "expired", "label": "Expired?", "shape": "diamond", "tone": "amber" },
    { "id": "allow", "label": "Allow Request", "shape": "ellipse", "tone": "green" },
    { "id": "refresh", "label": "Try Refresh Token", "tone": "violet" },
    { "id": "reject", "label": "401 Unauthorized", "shape": "ellipse", "tone": "rose" }
  ],
  "edges": [
    { "from": "start", "to": "parse" },
    { "from": "parse", "to": "valid" },
    { "from": "valid", "to": "expired", "label": "yes", "tone": "green" },
    { "from": "valid", "to": "reject", "label": "no", "tone": "rose" },
    { "from": "expired", "to": "allow", "label": "no", "tone": "green" },
    { "from": "expired", "to": "refresh", "label": "yes", "style": "dashed", "tone": "amber" },
    { "from": "refresh", "to": "allow", "label": "ok", "tone": "green" },
    { "from": "refresh", "to": "reject", "label": "fail", "tone": "rose" }
  ]
}
```

## 3. Clean UI wireframe (freeform grid + z-order + `style: "clean"`)

Rules for crisp wireframes:
- Set `"style": "clean"` and a consistent pixel grid (multiples of `20px` inside `1200 x 760`).
- Order `elements` strictly back-to-front: outer window `frame` -> layout regions -> cards/controls -> labels -> annotation arrows.
- Use `neutral` for structural chrome, `blue` for the primary CTA / active nav item, and `fillMode: "none"` for subtle dividers or placeholder slots.

```json
{
  "title": "Settings Page Wireframe",
  "style": "clean",
  "width": 1200,
  "height": 760,
  "elements": [
    { "kind": "frame", "id": "win", "x": 40, "y": 40, "w": 1120, "h": 680, "title": "Workspace Settings", "tone": "neutral", "dashed": false },
    { "kind": "box", "id": "sidebar", "x": 60, "y": 100, "w": 220, "h": 600, "tone": "neutral", "fillMode": "solid", "cornerStyle": "sharp" },
    { "kind": "box", "id": "nav1", "x": 80, "y": 120, "w": 180, "h": 44, "text": "General", "tone": "blue", "align": "left" },
    { "kind": "box", "id": "nav2", "x": 80, "y": 176, "w": 180, "h": 44, "text": "Models", "tone": "neutral", "fillMode": "none", "align": "left" },
    { "kind": "box", "id": "nav3", "x": 80, "y": 232, "w": 180, "h": 44, "text": "Sandbox", "tone": "neutral", "fillMode": "none", "align": "left" },
    { "kind": "box", "id": "topbar", "x": 300, "y": 100, "w": 840, "h": 64, "text": "General Preferences", "sublabel": "Applies to this workspace", "tone": "neutral", "fillMode": "none", "align": "left" },
    { "kind": "box", "id": "card1", "x": 300, "y": 184, "w": 840, "h": 180, "text": "Theme & Density", "sublabel": "[ System | Light | Dark ]   [ Standard | Wide ]", "tone": "neutral", "align": "left" },
    { "kind": "box", "id": "card2", "x": 300, "y": 384, "w": 840, "h": 180, "text": "Canvas Defaults", "sublabel": "Style: Hand-drawn / Clean   |   Visual Boost: On", "tone": "neutral", "align": "left" },
    { "kind": "box", "id": "cancel", "x": 860, "y": 620, "w": 120, "h": 44, "text": "Cancel", "tone": "neutral", "fillMode": "none" },
    { "kind": "box", "id": "save", "x": 1000, "y": 620, "w": 140, "h": 44, "text": "Save Changes", "tone": "blue" }
  ]
}
```

## 4. Screenshot review with numbered callouts, highlight box & redaction

Use `backgroundImage` (`#1`, `artifact://browser/shot.png`, or workspace path) + `"coords": "normalized"`:
- Empty `box` highlights a target with a hollow border; `spotlight` draws a dashed emphasis box; `redact` masks sensitive tokens/emails; `box` with `text` draws a solid readable caption card; `callout` places numbered badges pointing directly to issues.

```json
{
  "title": "Dashboard UI Audit",
  "style": "clean",
  "backgroundImage": "artifact://browser/dashboard.png",
  "coords": "normalized",
  "elements": [
    { "kind": "redact", "x": 0.74, "y": 0.02, "w": 0.16, "h": 0.04 },
    { "kind": "spotlight", "id": "search", "x": 0.22, "y": 0.03, "w": 0.34, "h": 0.06, "tone": "amber" },
    { "kind": "box", "id": "overflow", "x": 0.78, "y": 0.24, "w": 0.18, "h": 0.09, "tone": "rose" },
    { "kind": "box", "id": "note1", "x": 0.44, "y": 0.24, "w": 0.28, "h": 0.09, "text": "Table action wraps onto 2 lines", "tone": "rose" },
    { "kind": "line", "shape": "arrow", "from": "note1", "to": "overflow", "arrowType": "sharp", "tone": "rose" },
    { "kind": "callout", "x": 0.18, "y": 0.14, "number": 1, "pointer": [0.24, 0.07], "tone": "amber" },
    { "kind": "callout", "x": 0.88, "y": 0.42, "number": 2, "pointer": [0.87, 0.33], "tone": "rose" }
  ]
}
```

## 5. UML / Module relationship diagram (arrowheads)

Use UML arrowheads (`triangle_outline` = implements/extends, `diamond_outline` = aggregates, `diamond` = owns/composes, `dashed` + `arrow` = depends on).

```json
{
  "title": "Storage Trait Hierarchy",
  "layout": "TB",
  "nodes": [
    { "id": "store", "label": "trait SessionStore", "sublabel": "load() / append()", "fontFamily": "mono", "tone": "blue" },
    { "id": "fs", "label": "FsSessionStore", "sublabel": "zstd JSONL", "fontFamily": "mono", "tone": "green" },
    { "id": "mem", "label": "MemoryStore", "sublabel": "unit tests", "fontFamily": "mono", "tone": "neutral" },
    { "id": "svc", "label": "SessionService", "sublabel": "lifecycle + lock", "tone": "violet" }
  ],
  "edges": [
    { "from": "fs", "to": "store", "endArrow": "triangle_outline", "style": "dashed", "label": "impl" },
    { "from": "mem", "to": "store", "endArrow": "triangle_outline", "style": "dashed", "label": "impl" },
    { "from": "svc", "to": "store", "startArrow": "diamond_outline", "endArrow": "none", "label": "Arc<dyn>" }
  ]
}
```

## 6. Multi-image comparison / storyboard board (Excalidraw v2)

When comparing multiple screenshots (e.g. Before vs After from `artifact://browser/...` or `artifact://images/...` or `#1`/`#2`), write compact Excalidraw v2 JSON directly with multiple `type: "image"` elements referencing `files[id].ref` (zero Base64 bloat). See `skill://vector-sketch/references/excalidraw-v2.md` for full v2 rules.

```json
{
  "type": "excalidraw",
  "version": 2,
  "title": "Checkout Redesign Comparison",
  "style": "clean",
  "elements": [
    { "id": "t-before", "type": "text", "x": 40, "y": 20, "width": 220, "height": 28, "text": "Before (Current)", "originalText": "Before (Current)", "fontSize": 20, "fontFamily": 6, "strokeColor": "#3f3f46" },
    { "id": "img-before", "type": "image", "x": 40, "y": 60, "width": 520, "height": 340, "fileId": "f-before" },
    { "id": "t-after", "type": "text", "x": 620, "y": 20, "width": 220, "height": 28, "text": "After (Proposed)", "originalText": "After (Proposed)", "fontSize": 20, "fontFamily": 6, "strokeColor": "#2563eb" },
    { "id": "img-after", "type": "image", "x": 620, "y": 60, "width": 520, "height": 340, "fileId": "f-after" },
    { "id": "arr", "type": "arrow", "x": 566, "y": 230, "width": 48, "height": 1, "points": [[0, 0], [48, 0]], "strokeColor": "#2563eb", "strokeWidth": 3, "endArrowhead": "arrow" }
  ],
  "files": {
    "f-before": { "id": "f-before", "mimeType": "image/png", "ref": "artifact://browser/before.png" },
    "f-after": { "id": "f-after", "mimeType": "image/png", "ref": "artifact://browser/after.png" }
  }
}
```
