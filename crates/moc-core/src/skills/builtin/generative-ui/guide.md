# generative-ui

Keep the full widget inline, including tall widgets. Use for interactive demos, exploration or UI comparisons, not plain code or static diagrams.

For custom styles, complex layouts, stateful interaction or iterative work, write or edit `artifact://widgets/<name>.html` (one safe ASCII filename). Include a clear `<title>` in the user's language. Embed with an empty top-level fence:

```widget src="artifact://widgets/<name>.html" title="..."
```

Check the successful tool receipt. Within existing permissions and call limits, fix confirmed widget errors together in one targeted edit and check its receipt. Don't loop on a finding or retry for hints. Never ask the user to debug or report a bug. For simple one-shot content, use a top-level fence directly (four backticks if needed):

```widget title="..." [height=N] [chrome=flush|card] [tailwind=true|false]
...HTML/CSS/JS...
```

Inline text has no tool receipt. Static checks don't render anything. Never claim to have inspected the live result.

Choose `data-moc-design` yourself on `<html>` or the fragment's first content element. User style, references and existing project visuals take precedence over content type:
- `creative`: original art direction, branded or project-specific visuals (including a branded dashboard). Own the palette, typography, controls and spacing. No host CSS or Tailwind by default. For standard Tailwind v4 add `data-moc-tailwind="true"` on that root.
- `native`: reproduce moc itself. Use the compact built-in controls and live tokens in `skill://generative-ui/references/controls.md`.
- `adaptive`: tools and charts without a specific visual direction. Follow the live theme; use built-ins where helpful. Read the same reference for examples.

In native/adaptive widgets, prefer `--card` over its legacy alias `--bg`. Use `--accent-bg` for selection, `--hover-bg` for hover, `--brand` for emphasis and `--muted-foreground` for secondary text.

Allow auto-height; avoid viewport-height roots. Wrap at 360px or scroll wide canvases locally. The default `flush` stage is padded; `card` adds a titled frame. Height hints are clamped to 120–900px.

The opaque sandbox has no cookies or local/session storage. Keep state in memory. Preview-only: `await window.moc.copy(text)`, `await window.moc.fillPrompt(text)` (draft only), `window.moc.isDark()` and `window.moc.getTokens()`. Handle `moc-theme-change` (`detail: {dark,tokens}`) for canvas redraws without resetting state. Guard bridge calls for export.
