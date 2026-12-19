---
name: swarm-pane
description: Design an actionable first roster and maintain the native board overview.
disable-slash-command: true
---
# Plan the board before adding members
Set a short goal-oriented title (4–8 words) and one-line summary (≤12 words) with swarm(action="title", title=..., summary=...). Pass a concise task summary (or summaries array for sharded tasks) on swarm(action="add") so Overview and Members read cleanly without truncating full briefs. Use a stable deliverable-oriented group for each thread. Create channels for parallel threads. Each brief must state the expected result, exact write paths (empty for review), dependencies and interface contracts, and verifiable acceptance criteria. Assign single writers for overlapping files and sequence shared changes explicitly. Use n for identical copies or tasks for different shards, not both. Name the receiving reviewer in the author's brief and vice versa. Do not bury private context in a public brief.

For UI work ask the responsible member to attach a screenshot from its own session artifact to a post with a concise caption. Refer to evidence by #seq. Keep blockers, risks, user decisions and handoffs on the board. Use [blocked], [risk], [user], [review], [done] as applicable. The native board renders the goal, groups and evidence.
