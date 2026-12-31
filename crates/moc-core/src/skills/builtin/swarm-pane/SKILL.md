---
name: swarm-pane
description: Design an actionable first roster and maintain the native board overview.
disable-slash-command: true
---
# Keep the native board clean

The native board builds Overview and Members directly from your roster fields and board posts (both during planning and after launch):

- **Title & goal line:** Call `swarm(action="title", title=..., summary=..., group_summaries={...})` with a short goal-oriented `title` (4–8 words), one-line `summary` (≤12 words), and optional per-group one-line summaries.
- **Clean member titles (`summary`):** Always pass a concise 4–10 word action phrase in `summary` (or `summaries` matching `tasks`) on every `swarm(action="add")` call — e.g. `"Implement embark map generator"` or `"Verify parity benchmarks"`. Never omit `summary`, copy raw `task` prose into it, or start it with the member's name or file-scope disclaimers (`"Only write ..."`).
- **Deliverable groups & channels:** Set `group` to a stable deliverable-oriented thread name (not an agent name), and pass an optional one-line `group_summary` (≤12 words) on the first member in that group so Overview Thread cards show a crisp thread goal. Create channels (`swarm(action="channel", op="create", ...)`) before assigning members when running parallel independent work areas.
- **Disjoint write scopes:** Put owned paths in `writes` instead of repeating `"Only write ..."` at the start of `task`. Keep parallel authors on disjoint leaf modules and give shared entry/wiring files (e.g. `main`, `index`, router, shared styles) to one integrator after exports land, or sequence shared changes explicitly. Omit `writes` (or pass `[]`) for read-only roles.
- **Lean, natural assignments:** Keep `task` short, direct, and focused on the deliverable, pointers to files/`#seq`, and done-criteria. Keep one coherent role per member — add a matching worker for genuinely parallel slices or when an unblocked new role or unrelated domain starts (do not pre-add blocked serial cards or repurpose a finished card for unrelated work) so Overview titles, groups, and `writes` stay truthful. Omit `dependencies` unless there is a genuine ordering dependency; omit `acceptance` when done-criteria are already clear in `task`. Use `n` for identical copies or `tasks` for distinct shards, never both.
- **Explicit handoffs:** Name the receiving verifier/reviewer in the author's brief and vice versa. Do not bury private context in a public brief.
- **UI screenshots:** For visible UI changes, ask the responsible member to attach a screenshot from its own session artifact (`artifact://artifacts/...` or `artifact://browser/...`) via `post_message(screenshot=..., text=...)` with a concise caption.
- **Intermediate captures:** Use inline previews or a temporary directory cleaned up by the test. Retain only the selected final screenshots and evidence explicitly requested by the user; do not archive every retry.
- **Evidence tags:** Lead posts (after `@mentions`) with `[done]`, `[review]`, `[risk]`, `[blocked]`, or `[user]` as applicable so the native board highlights decisions and progress cleanly.
