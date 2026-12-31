# Widget examples

Native moc selector and controls (works without Tailwind):

```html
<main data-moc-design="native" class="moc-compare">
  <section class="moc-card">
    <div class="moc-segments" data-moc-interactive aria-label="Density">
      <button aria-pressed="true">Comfortable</button>
      <button disabled>Auto</button>
      <button><span class="moc-recommended">Compact</span></button>
    </div>
    <div class="moc-tabs" data-moc-interactive aria-label="Details">
      <button id="t1" aria-controls="summary" aria-selected="true">Summary</button>
      <button id="t2" aria-controls="log">Log</button>
    </div>
    <div id="summary"><span class="moc-badge">Ready</span></div>
    <pre class="moc-terminal" hidden id="log">$ density <span class="moc-recommended">compact</span></pre>
  </section>
  <section class="moc-card">
    <label>Scale <input class="moc-slider" type="range"></label>
    <span class="moc-tip" data-moc-interactive><button class="moc-button" aria-describedby="help">?</button><span role="tooltip" id="help" hidden>Adjust the preview scale.</span></span>
    <div class="moc-table"><table><tbody><tr><th>Scale</th><td>50%</td></tr></tbody></table></div>
  </section>
</main>
```

`data-moc-interactive` opts into keyboard/click selection or focus/hover/Escape tips. Omit it when handling events yourself. Use direct button children, one enabled selection, and unique panel IDs. Recommendation is a label underline, independent of selection. The terminal is only a display. Use inherited type, flexible widths and wrapping.

Native/adaptive load local Tailwind v4 by default and track `html[data-theme]`. For custom states, use `--accent-bg` (`bg-accent`) for selected fills, `--hover-bg` (`bg-surface-hover`) for hover, `--brand` (`text-brand`) for emphasis, `--muted-foreground` (`text-muted-foreground`) for secondary text. Legacy `--accent` means brand and `--muted` means secondary text, not backgrounds. Other tokens: `--card`, `--background`, `--foreground`, `--code-bg`, `--border-subtle`, `--chart-1` through `--chart-7`, `--font-sans`, `--font-mono`.

Adaptive chart:

```html
<section data-moc-design="adaptive"><label>Quota <meter value="0.7">70%</meter></label></section>
```

Branded dashboard following existing project visuals, even though it is a tool:

```html
<html data-moc-design="creative" class="dark retro" data-theme="synthwave">
<head><title>Orbit sales</title><style>:root{color-scheme:dark;--accent:#ff6fd8;font:18px Georgia}button[aria-pressed=true]{background:var(--accent);color:#191133}</style></head>
<body><button aria-pressed="true">Sales</button>
<div style="overflow-x:auto"><svg width="960" viewBox="0 0 960 80"><path stroke="var(--accent)" fill="none" d="M0 70L360 40L960 10"/></svg></div></body></html>
```
