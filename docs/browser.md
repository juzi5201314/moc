# 浏览器协作与侧栏

内置浏览器由 `browser` 子代理驱动。侧栏与子代理共用根会话的浏览器实例、页签、输入状态和观测日志；子代理完成任务后默认保留页面，仅在明确要求时关闭。

## 使用侧栏

- **启动与导航**：尚未打开浏览器时，输入网址并点击 **Open browser**（`localhost:端口` 默认 HTTP，普通域名默认 HTTPS）。顶部常驻多页签条展示站点图标、加载态与 AI 归属标记；地址栏左侧安全图标支持按站点清除 Cookie 与存储数据，输入时提供本地历史补全。
- **直接操作与接管**：AI 空闲时可直接点击、拖拽、滚动、输入网址，支持鼠标侧键前进/后退、右键菜单与 `Cmd/Ctrl+F` 页内查找。AI 执行操作时，画布展示伴随光标、意图提示与底部 `Take over` / `Stop` 控制条（`Take over` 暂停移交，`Stop` 停止子代理并附带 `[BROWSER_USER_TAKEOVER]` 通知父代理）；请求人工介入时，侧栏与主输入框上方都会显示等待横幅。
- **工具栏与弹窗桥接**：右侧工具栏提供下载进度与保存、元素拾取（将稳定定位器与局部截图插入草稿）及画面截图入草稿。无头模式下页面触发的 `alert`/`confirm`/`prompt` 与 `<input type="file">` 由侧栏内置弹窗和文件上传桥接处理。
- **视口与输入**：默认使用配置中的桌面视口，底栏与更多菜单支持切换桌面（1280 × 800）、手机（390 × 844）或适应面板，按设备 DPR（最高 2x）推流与静态补帧。点击输入框即可使用中文输入法；剪贴板粘贴/复制遵循网页权限。
- **观测日志**：底部 **Actions / Console / Network** 提供可按级别或类型筛选的有界日志。Network 记录脱敏后的请求、状态、耗时与可展开请求/响应头，重连后恢复已有记录。

关闭侧栏后浏览器继续在后台运行；空闲回收仅清理已无活跃会话的浏览器实例。

## 跨域 iframe

`page.frameLocator(selector)` 与页签定位器共用交互方法，支持嵌套、`first()` / `last()` / `nth()`、语义定位、填写、点击与文件上传。例如：

```js
await page.frameLocator('#login').getByLabel('邮箱').fill('user@example.com');
await page.frameLocator('iframe').nth(1).getByRole('button', { name: '继续' }).click();
await page.frameLocator('#outer').frameLocator('#inner').getByLabel('验证码').fill('123456');
```

宿主按 CDP 的 frame ID 关联子 target，同地址的多个 iframe 可分别操作。ARIA 快照递归合并帧内容，帧内引用（如 `f1.e2`、`f1.f2.e3`）可直接用于 `page.ref(...)` 及快照、截图的 `selector`；仍在加载或已脱离的帧会在快照中显式标明不可用。

跨帧树最多递归八层，并与主文档共享字符预算；超出部分标记截断。

## 快照差异

`browser_run` 和 `browser_snapshot` 接受 `snapshot_mode`：

| 模式 | 行为 |
| --- | --- |
| `auto`（默认） | 首次、导航后输出完整快照；否则选择较短的行级差异或全量；无变化时只返回未变化标记 |
| `full` | 输出完整快照并更新该页签的基线 |
| `diff` | 有同页基线时输出行级差异，否则输出全量 |

基线按页签隔离，采用多块行级 Myers 差异；指定 `selector` 的局部快照始终完整输出并保持整页基线不变。`page.snapshot()` 始终返回完整快照结构，元素引用绑定至当前 URL 路径以避免跨路由误点。

浏览器子代理多步执行时，请求视图仅保留最近两步的完整 ARIA 快照与内联截图，更早步骤折叠为 `artifact://browser/...` 引用（磁盘历史完整保留）；单次脚本返回值超过 16 KiB 时自动保存为会话文件并返回预览与 URI。子代理交付时，宿主通过 `wait_agent` 附加不可伪造的 `[BROWSER_HOST_FACTS]` 客观摘要。

引用在同一 DOM 节点上保持稳定；导航后重新建立引用与快照基线。连续交互可用默认增量模式，需要重新查看全页时显式请求 `snapshot_mode: "full"`。

## 截图回传

子代理报告中引用 `artifact://browser/shot_….png` 后，父代理的 `wait_agent` 会自动附上对应图片（按报告顺序去重，最多四张、总读取预算 8 MiB），无需再次 `read`；父模型不支持图片输入时仅接收文字和链接。自动读取仅限会话共享的浏览器目录。

## 执行语义

- `goto` / `reload` 支持 `waitUntil: "commit" | "domcontentloaded" | "load" | "networkidle"`，导航命令和加载等待共享超时预算，超时显式报错并停止加载。
- `waitForURL` 执行真实 JavaScript 正则表达式；字符串也支持 `*` 与 `**`。
- `keyboard.press` 支持组合键（含 `ControlOrMeta`/`CmdOrCtrl` 跨平台别名），例如 `Control+a`、`Shift+Enter`；滚轮默认使用最近鼠标位置；`page.on` / `page.waitForEvent` 支持 `dialog`、`download`、`popup`、`filechooser` 事件，`locator` 支持 `and`/`or`/`filter({has, hasNot})`/`dragTo`/`allTextContents` 与虚拟文件上传。
- DOM 静默等待默认只观察结构变化，避免动画属性和实时文本刷新拖慢每一步交互。
- `evaluate` 超时或取消时会中止当前执行并保留原页面；页面内已安排的异步副作用可能继续执行，长等待应改用可取消的定位器等待 API。
- 主文档、子资源、重定向和子 target 的全部请求均经过 URL 守卫校验，并阻断公网页面向本机回环或 RFC1918 内网地址的跨边界 SSRF 请求；AI 运行期间自动拦截高风险可执行文件下载。

## 验证

单元测试与前端校验：

```sh
cargo test -p moc-browser -p moc-protocol --locked
cargo test -p moc-core --locked browser
pnpm --dir crates/moc-web/web lint && pnpm --dir crates/moc-web/web test && pnpm --dir crates/moc-web/web build
```

真实 Chromium 回归（使用独立临时 Profile 访问本地回环页面，覆盖同 URL 多 OOPIF、嵌套帧、中文输入、组合键、跨帧增量快照、网络/控制台日志、页签切换与超时现场保留）：

```sh
MOC_TEST_CHROMIUM=/path/to/chromium cargo test -p moc-browser --locked \
  local_browser_frames_input_stream_and_navigation -- --ignored
```
