---
name: swarm-pane
description: Design an actionable first roster and maintain the native board overview.
disable-slash-command: true
---
# Plan the board before adding members

The native board builds Overview and Members directly from your roster fields and board posts:

- **Title & goal line:** Call `swarm(action="title", title=..., summary=...)` with a short goal-oriented `title` (4–8 words) and one-line `summary` (≤12 words).
- **Clean member summaries:** Pass a concise `summary` (or `summaries` array matching `tasks`) on `swarm(action="add")` so Overview and Members read cleanly without truncating full briefs.
- **Deliverable groups & channels:** Set `group` to a stable deliverable-oriented thread name (not an agent name). Create channels (`swarm(action="channel", op="create", ...)`) before assigning members when running parallel independent work areas.
- **Disjoint write scopes:** Keep parallel authors on disjoint leaf modules and give shared entry/wiring files (e.g. `main`, `index`, router, shared styles) to one integrator after exports land, or sequence shared changes explicitly. Omit `writes` (or pass `[]`) for read-only roles.
- **Lean assignments:** Keep `task` short and concrete (what it owns, must not touch, pointers to files/`#seq`, and done-criteria). Omit `dependencies` unless there is a genuine ordering dependency; omit `acceptance` when done-criteria are already clear in `task`. Use `n` for identical copies or `tasks` for distinct shards, never both.
- **Explicit handoffs:** Name the receiving verifier/reviewer in the author's brief and vice versa. Do not bury private context in a public brief.
- **UI screenshots:** For visible UI changes, ask the responsible member to attach a screenshot from its own session artifact (`artifact://artifacts/...` or `artifact://browser/...`) via `post_message(screenshot=..., text=...)` with a concise caption.
- **Evidence tags:** Lead posts (after `@mentions`) with `[done]`, `[review]`, `[risk]`, `[blocked]`, or `[user]` as applicable so the native board highlights decisions and progress cleanly.
