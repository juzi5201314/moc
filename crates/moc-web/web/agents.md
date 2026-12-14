# WebUI 开发规范 (agents.md)

- **状态与视图解耦**：UI 组件只负责渲染与事件分发，状态同步通过 Zustand store 与 WebSocket RPC 完成。
- **深浅主题适配**：遵循 shadcn CSS variables，自动适配 Dark / Light 主题。
- **视觉语言**：配色、阴影、字号阶梯、组件外观与交互规范以 [`DESIGN.md`](./DESIGN.md) 为准，修改界面前先读。
