# Compact Excalidraw v2 editing contract

When a user edits a diagram in **Edit in Sketch** and sends back `artifact://sketches/<name>-vN.json`, WebUI saves a **compact Excalidraw v2** JSON document (with collaboration noise stripped and images externalized to `files[id].ref`). Read this contract before surgically editing `-vN.json` into `-v(N+1).json`.

## 1. Document skeleton & format separation

```json
{
  "type": "excalidraw",
  "version": 2,
  "source": "moc-sketch",
  "title": "Human-readable title",
  "style": "hand-drawn",
  "elements": [ ... ],
  "appState": { "viewBackgroundColor": "transparent" },
  "files": {
    "file-id": { "id": "file-id", "mimeType": "image/png", "ref": "..." }
  }
}
```

- **Never mix formats**: when `"type": "excalidraw"` is present, the compiler bypasses `SketchSpec` completely and ignores `nodes`, `edges`, `groups`, and `layout`. Either edit Excalidraw v2 `elements` directly, or write a fresh `SketchSpec` document (without `"type": "excalidraw"`).
- **Never overwrite `-vN.json`**: always write your update to `-v(N+1).json` and embed the new URI.

## 2. Omitted compact defaults & font IDs

WebUI strips default fields to keep JSON small; you may omit them when adding elements too:
- Common defaults: `strokeColor: "#1e1e1e"`, `backgroundColor: "transparent"`, `fillStyle: "solid"`, `strokeWidth: 2`, `strokeStyle: "solid"`, `roughness: 1` (`0` for clean), `opacity: 100`, `angle: 0`.
- Text defaults: `fontSize: 20`, `fontFamily: 5`, `textAlign: "left"`, `verticalAlign: "top"`, `lineHeight: 1.25`.
- `fontFamily` numeric IDs:
  - `5` = **Excalifont** (hand-drawn default)
  - `6` = **Nunito** (clean sans-serif)
  - `3` = **Cascadia** (monospace — preserved across Hand-drawn/Clean toggles)
- Recommended semantic light-base hex palette (auto-inverted cleanly by Excalidraw in Dark mode):
  - `neutral`: stroke `#3f3f46`, fill `#f4f4f5`, text `#18181b`
  - `blue`: stroke `#2563eb`, fill `#e8f0fe`, text `#1e3a8a`
  - `green`: stroke `#15803d`, fill `#e6f7ed`, text `#14532d`
  - `amber`: stroke `#b45309`, fill `#fef3c7`, text `#78350f`
  - `violet`: stroke `#6d28d9`, fill `#f3e8ff`, text `#4c1d95`
  - `rose`: stroke `#be123c`, fill `#ffe4e6`, text `#881337`
  - `cyan`: stroke `#0e7490`, fill `#cffafe`, text `#164e63`

## 3. Bound text inside shapes (paired two-element rule)

Excalidraw shapes (`rectangle`, `ellipse`, `diamond`) do **NOT** have a `label` field. Text inside a shape is ALWAYS a separate `type: "text"` element linked bidirectionally:

1. On the container shape: include `"boundElements": [{ "id": "<text-id>", "type": "text" }]` (alongside any bound arrows).
2. On the text element: set `"containerId": "<shape-id>"`, `"textAlign": "center"`, `"verticalAlign": "middle"`, and set **both** `"text"` and `"originalText"` to the new string!
3. If renaming existing bound text, update **both** `"text"` and `"originalText"` (and widen the container `width` / `height` if the new text is noticeably longer).

```json
{
  "id": "cache",
  "type": "rectangle",
  "x": 420,
  "y": 140,
  "width": 160,
  "height": 64,
  "strokeColor": "#b45309",
  "backgroundColor": "#fef3c7",
  "roundness": { "type": 3 },
  "boundElements": [{ "id": "cache-text", "type": "text" }]
},
{
  "id": "cache-text",
  "type": "text",
  "x": 436,
  "y": 154,
  "width": 128,
  "height": 36,
  "strokeColor": "#78350f",
  "text": "Redis\nCache",
  "originalText": "Redis\nCache",
  "fontSize": 16,
  "fontFamily": 5,
  "textAlign": "center",
  "verticalAlign": "middle",
  "containerId": "cache"
}
```

## 4. Arrows, lines & bindings

- `points` are **relative** to the element's `(x, y)` origin, always starting at `[0, 0]`:
  - Straight horizontal arrow from `(200, 170)` to `(420, 170)`: `x: 200, y: 170, width: 220, height: 1, points: [[0, 0], [220, 0]]`.
  - Orthogonal elbow arrow: set `"elbowed": true` and give explicit orthogonal waypoints (e.g. `[[0, 0], [110, 0], [110, 80], [220, 80]]`).
  - Curved arrow: set `"roundness": { "type": 2 }` with 3+ control points.
- Bindings:
  - Set `"startBinding": { "elementId": "<from-id>", "focus": 0, "gap": 5 }` and `"endBinding": { "elementId": "<to-id>", "focus": 0, "gap": 5 }` on the arrow.
  - Add `{ "id": "<arrow-id>", "type": "arrow" }` to both shapes' `boundElements` arrays.
  - Only bind to `rectangle`, `ellipse`, or `diamond` (never bind arrows to bare `text` elements).
- Arrow label: attach a paired `type: "text"` with `"containerId": "<arrow-id>"` and add `{ "id": "<label-id>", "type": "text" }` to the arrow's `boundElements`.

## 5. Groups, user `freedraw` strokes & embedded images

- **Group containers** compiled by moc are `type: "rectangle"` with `"customData": { "mocRole": "group", "title": "..." }` (placed early in `elements` so they render behind nodes) plus a separate `"<group-id>-title"` `type: "text"` element. When adding a node inside an existing group, expand the group's `width`/`height` if needed so it still encloses all child nodes.
- **User hand-drawn markups (`type: "freedraw"`)**:
  - Inspect the attached `#N` PNG to see what the user circled, crossed out, or pointed to.
  - If the user used red scribbles as temporary review instructions (e.g. "move this box here" or "delete this"), apply the requested change and remove those instruction strokes; if they drew permanent diagram content, keep them untouched.
- **Embedded images (`type: "image"` + `files`)**:
  - Background images have `id: "moc-bg-image"`, `locked: true`, `customData: { "mocRole": "background" }`.
  - Every `type: "image"` references a `fileId` in top-level `files`:
    ```json
    "files": {
      "bg-abc": { "id": "bg-abc", "mimeType": "image/png", "ref": "/path/or/artifact://..." }
    }
    ```
  - **Always preserve existing `files[id].ref` entries** for every surviving image element. Never strip `files` or paste giant Base64 `dataURL` strings.
  - You can add new images to an Excalidraw v2 canvas by adding a `type: "image"` element and a `files[newId]` entry whose `ref` is an `artifact://browser/...`, `artifact://images/...`, workspace path, or `#N` user image.

## 6. Surgical edit checklist

Before finishing your `write` to `-v(N+1).json`:
1. Every element `id` is unique; no SketchSpec keys (`nodes`/`edges`/`groups`/`layout`) remain.
2. Every newly added shape text uses a paired `type: "text"` with `containerId` + `originalText` + container `boundElements`.
3. Every `startBinding`/`endBinding`/`containerId` points to an active element ID in `elements`.
4. Every surviving `type: "image"` has its matching `files[fileId].ref` preserved.
5. Check the `write` tool receipt for any `[Sketch error/hint ...]` diagnostics and fix before replying.
