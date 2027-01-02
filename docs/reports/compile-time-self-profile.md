# `moc` 全量 Workspace 编译时间 `-Zself-profile` 深度分析报告

> 测量基线：`master` @ `050897e`（`v0.2.0-beta.4`）

## 1. 测量环境与方法论

| 项目 | 实测配置 |
| --- | --- |
| 工具链 | `rustc 1.103.0-nightly (528ecff3e 2026-12-30)`（钉住于 [rust-toolchain.toml](../../rust-toolchain.toml)） |
| 硬件环境 | Linux x86_64，4 vCPU，15 GiB RAM |
| 测量范围 | 全部 **22 个** `moc-*` workspace crates，共 **27 个** Rust 编译单元（22 个 `lib` + 1 个 `moc` `bin` + 4 个 `build.rs`），合计约 **473.8 kLOC** Rust 源码 |
| 采样手段 | 自定义 `RUSTC_WRAPPER` 仅对 `CARGO_PKG_NAME=moc-*` 注入 `-Zself-profile`，配合 [measureme](https://github.com/rust-lang/measureme) `v12.0.3`（`summarize` + 基于 `analyzeme` 的线程/区间分析器）与 `cargo --timings` |
| 覆盖维度 | ① 全量 4 核并发 `--timings` 基线（`dev` / `release`）<br>② 全部 27 单元 **4 核独占无采样纯净基准**（0% profiler 开销）<br>③ 全部 27 单元 **4 核独占** 与 **`-j 1` 单核隔离** `dev` `-Zself-profile=default`<br>④ Top 重型 crate（19 个单元，覆盖 97%+ 总耗时）**`default,args`** 函数/模块/宏/CGU 下钻<br>⑤ 全部 27 单元 **`release`（`opt-level="s"` + `ThinLTO`）** `-Zself-profile=default` |

> [!IMPORTANT]
> **两个容易误导 `-Zself-profile` 读数的测量口径差异（本报告均已标定并剥离）**
> 1. **Profiler 自身采样开销**：全量 27 单元在 4 核独占下，开启 `-Zself-profile-events=default` 平均增加 **+30.9%** 挂钟耗时（`197.11s → 258.10s`，单 `moc-protocol` 标定为无采样 `19.60s` → `default` `30.14s` → `default,args` `38.74s`，其中 `args` 额外耗时几乎全在退出时的 `self_profile_alloc_query_strings`）。本报告**以无采样纯净挂钟作真实时间基准**，以 `-Zself-profile` 作比例与热点定位依据。
> 2. **跨线程同步等待被计入 `self_time`**：`summarize` 默认会把 coordinator / 主线程等待 worker 或 jobserver token 的阻塞区间（`LLVM_passes`、`LLVM_thinlto`、`finish_ongoing_codegen`、多核竞争时的 `codegen_crate` 以及并发管线中的 `generate_crate_metadata`）直接计入 `total_cpu_time`。本报告单独剥离等待区间，给出**严格闭合的纯计算 CPU 分布**。

---

## 2. 执行摘要

1. **端到端全量冷构建基线（4 核）**：
   - **`dev` 全量冷构建**：`529.48s`（694 个编译单元；外部 663 单元累计 `1,470.5s`、`moc-*` 31 单元累计 `445.5s`，含首次 `moc-web` `pnpm install + vite build` `42.66s`）。
   - **全部 22 个 `moc-*` crate 4 核独占无采样纯净墙钟总和**：**`197.11s`**（其中 **`moc-core` 占 36.3% / 71.46s**，Top 4 `moc-core` + `moc-tui` + `moc-protocol` + `moc-web` 合计 `129.84s` 占 **65.9%**，Top 12 占 **97.7%**）。
   - **`release` 全部 22 个 `moc-*` crate 纯计算工作量**：**`~1,691s` CPU**（扣除等待事件），其中 **`moc` 最终二进制一个步骤的 503 模块跨 crate ThinLTO 独占 `233.12s` 墙钟 / `912.79s` CPU（占 `moc-*` release 总 CPU 的 46.8%）**，最终二进制 strip 后为 `81 MB`。
2. **`dev` 与 `release` 的瓶颈结构差异**：
   - **`dev` 模式**（纯计算 CPU `444.96s`）：**前端分析与后端代码生成大致各占一半** —— 前端（`typeck/traits` 20.2% + `borrowck/MIR` 18.9% + `mono` 4.7% + `HIR/parse/lints` 3.8%）合计 **47.6%**，后端（`LLVM emit_obj/opt` 25.1% + `rustc codegen` 15.6% + `linking` 0.9% + `moc-tok` ThinLTO 0.4%）合计 **42.0%**，增量缓存编码/哈希与元数据编解码占 **8.0%**（但磁盘产物高达 **`dep_graph 889 MB + query_cache 423 MB = 1.31 GB`**）。
   - **`release` 模式**（纯计算 CPU `~1,691s`）：**LLVM 优化与 ThinLTO 占主导** —— `LLVM_module_optimize + emit_obj`（48.6%）+ `ThinLTO`（28.0%）+ `rustc codegen`（6.8%）合计 **83.4%**，前端 `typeck + borrowck/MIR` 仅占 **10.9%**。
3. **核心问题与实测结论**：
   - **并行前端配置缺口**：[.cargo/config.toml](../../.cargo/config.toml#L11-L15) 仅为 `dev` 下的 `moc-core` 和 `moc-protocol` 启用 `--jobs-frontend=4`（使其有效核利用率升至 **3.35x / 3.33x**），遗漏了 `dev` 排名第 2 的 `moc-tui`（22.41s）、第 4 的 `moc-web`（14.52s），以及 `release` 下的 `moc-core`（前端单核约 100s）和 `moc-protocol`。本机实测为 `moc-tui` 开启 `--jobs-frontend=4` 后，纯净 4 核耗时从 **`22.41s` 降至 `16.66s`（-25.7%）**。
   - **[`moc-workspace-hack`](../../crates/moc-workspace-hack/Cargo.toml) 存在 feature 漂移**：漏统一了 `serde_json`（`preserve_order`/`float_roundtrip`）、`tokio-util`（`codec`/`libc`）、`syn v2/v3`、`flate2`、`smallvec`、`indexmap` 等 feature，导致切换 `cargo build/test -p <crate>` 与 `--workspace` 时频繁级联重编 `moc-protocol`、`moc-shared`、`moc-browser` 等上游库。
   - **三大源码级编译热点**：
     1. **`moc-core` 深层未 `Box::pin` 隔断的 `async fn` Future 树**（`type_of_opaque` 985 个、累计 inclusive `40.08s`）：单个函数 [`swarm::tools::invoke`](../../crates/moc-core/src/swarm/tools.rs#L388) 前端编译 **3.21s**，13 行的 [`service::session_api::session_plan_approve`](../../crates/moc-core/src/service/session_api.rs#L1615-L1628) 因高阶泛型 `run_admitted_operation` 传入未擦除大 Future 耗时 **1.89s**，[`agents::lifecycle::launch::commit`](../../crates/moc-core/src/agents/lifecycle/launch.rs#L380) `mir_borrowck` 达 **1.84s**。
     2. **[`moc-acp::agent::serve_with`](../../crates/moc-acp/src/agent.rs#L69-L160) 类型级 Builder 嵌套**：12+ 次链式 `.on_receive_request(...)` 构造出单个长度达 **27,424 字节**的 Trait Goal，使仅 2.87 kLOC 的 `moc-acp` 编译密度飙至 **1.94 s/kLOC**（全库最高，为 `moc-tui` 的 8.4 倍），单函数前端耗 **1.55s**，带 `args` 的 `.mm_profdata` 膨胀至 **2.3 GB**。
     3. **`moc-protocol` 巨量 `serde` derive 与 `moc-web` 静态资源嵌入 rmeta**：`moc-protocol` 仅 25 kLOC 却经 `1,067` 次 proc-macro 展开出 **10,509 个函数**、`21.91 MB` 元数据和 2.0s 长尾 CGU（编译密度 **0.86 s/kLOC**）；`moc-web` 将 `web_assets.bin` 直接 `include_bytes!` 进库内导致 `crate_metadata` 膨胀至 **28.91 MB (dev) / 17.97 MB (release)**，且 [build.rs](../../crates/moc-web/build.rs) 依赖 `brotli` 导致 `release` 下仅编译 build script 就消耗 **12.97s**。
   - **`release` 分层 CGU 盲区与 ThinLTO 尾延迟**：[Cargo.toml](../../Cargo.toml#L156-L169) 未为 `moc-cli`（24.6s）、`moc-mcp`（26.9s）、`moc-acp`（15.4s）设置 `codegen-units > 1`；同时 `moc` 最终 ThinLTO 的 503 个模块中，前 8 个（对应 `moc-core` 的 8 个 CGU）单个长达 **30.4s–41.5s**，在高核 CI 机器上成为 Amdahl 下限。

---

## 3. 全量 22 个 `moc-*` Crates 编译耗时总览（27 个编译单元）

### 3.1 `dev` 模式完整基准表（按 4 核独占无采样纯净时间降序）

> 说明：`Clean 4c` = 无采样 4 核独占真实挂钟；`Prof 4c` / `Prof 1c` = `-Zself-profile=default` 在 4 核独占 / `-j 1` 单核下的挂钟；`4c加速` = `Prof 1c / Prof 4c`；`effPar` = `WorkCPU / wall_span`（剔除 coordinator/profiler 等待）；`s/kLOC` = `Clean 4c / 代码千行数`。

| # | Package | Target | 文件数 | LOC | Clean 4c | 占比 | s/kLOC | Prof 4c | 采样开销 | Prof 1c | 4c 加速 | effPar | `fj` | Dev rmeta | Dev obj | Dev dep_graph |
| ---: | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :---: | ---: | ---: | ---: |
| 1 | `moc-core` | `moc_core` | 458 | 218,320 | **71.46s** | 36.3% | 0.33 | 97.57s | +36.5% | 204.17s | **2.09x** | **3.35x** | 4 | 42.36 MB | 219.02 MB | 333.35 MB |
| 2 | `moc-tui` | `moc_tui` | 199 | 99,355 | **22.41s** | 11.4% | 0.23 | 29.30s | +30.8% | 41.53s | 1.42x | 2.13x | - | 6.50 MB | 58.88 MB | 87.47 MB |
| 3 | `moc-protocol` | `moc_protocol` | 55 | 24,964 | **21.45s** | 10.9% | **0.86** | 30.65s | +42.9% | 60.09s | **1.96x** | **3.33x** | 4 | **21.91 MB** | 58.76 MB | 137.71 MB |
| 4 | `moc-web` | `moc_web` | 39 | 16,422 | **14.52s** | 7.4% | **0.88** | 17.43s | +20.0% | 26.97s | 1.55x | 2.17x | - | **28.91 MB** | 67.14 MB | 62.60 MB |
| 5 | `moc-browser` | `moc_browser` | 19 | 16,965 | **11.26s** | 5.7% | 0.66 | 16.59s | +47.3% | 20.97s | 1.26x | 2.15x | - | 5.34 MB | 37.31 MB | 47.51 MB |
| 6 | `moc-cli` | `moc_cli` (lib) | 20 | 7,365 | **9.66s** | 4.9% | **1.31** | 10.89s | +12.8% | 16.05s | 1.47x | 2.16x | - | 2.36 MB | 26.63 MB | 40.17 MB |
| 7 | `moc-llm` | `moc_llm` | 63 | 26,554 | **7.31s** | 3.7% | 0.28 | 9.55s | +30.7% | 13.88s | 1.45x | 2.09x | - | 3.32 MB | 15.77 MB | 35.65 MB |
| 8 | `moc-mcp` | `moc_mcp` | 9 | 4,494 | **6.65s** | 3.4% | **1.48** | 7.59s | +14.0% | 11.19s | 1.47x | 2.21x | - | 1.24 MB | 27.55 MB | 26.55 MB |
| 9 | `moc-bash-guard` | `moc_bash_guard` | 26 | 31,755 | **6.57s** | 3.3% | 0.21 | 7.98s | +21.4% | 11.58s | 1.45x | 2.14x | - | 1.05 MB | 15.51 MB | 26.92 MB |
| 10 | `moc-acp` | `moc_acp` | 5 | 2,866 | **5.56s** | 2.8% | **1.94** | 7.13s | +28.2% | 9.65s | 1.35x | 2.28x | - | 0.80 MB | 21.62 MB | 19.68 MB |
| 11 | `moc-cli` | `moc` (bin) | — | — | **4.47s** | 2.3% | — | 4.60s | +2.9% | 4.85s | 1.06x | 1.39x | - | — | 1.10 MB | 5.52 MB |
| 12 | `moc-shared` | `moc_shared` | 30 | 7,104 | **3.37s** | 1.7% | 0.47 | 4.08s | +21.2% | 5.25s | 1.29x | 2.10x | - | 0.69 MB | 6.72 MB | 12.88 MB |
| 13 | `moc-plugin` | `moc_plugin` | 25 | 6,858 | **3.33s** | 1.7% | 0.49 | 4.04s | +21.2% | 6.70s | 1.66x | 2.19x | - | 0.98 MB | 9.72 MB | 15.12 MB |
| 14 | `moc-tok` | `moc_tok` (`-O2`) | 14 | 3,392 | **2.54s** | 1.3% | 0.75 | 3.01s | +18.3% | 7.38s | **2.45x** | **3.15x** | - | 3.54 MB | 5.82 MB | 6.32 MB |
| 15 | `moc-ptc-worker` | `moc_ptc_worker` | 2 | 796 | **1.35s** | 0.7% | 1.70 | 1.47s | +8.2% | 2.18s | 1.49x | 2.32x | - | 0.12 MB | 3.81 MB | 4.70 MB |
| 16 | `moc-network` | `moc_network` | 4 | 844 | **1.19s** | 0.6% | 1.41 | 1.02s | -14.8% | 1.45s | 1.43x | 2.10x | - | 0.06 MB | 2.02 MB | 3.80 MB |
| 17 | `moc-llm-types` | `moc_llm_types` | 9 | 1,604 | **1.16s** | 0.6% | 0.72 | 1.70s | +46.6% | 2.61s | 1.53x | 1.98x | - | 0.87 MB | 2.18 MB | 6.10 MB |
| 18 | `moc-chart` | `moc_chart` | 9 | 3,315 | **0.71s** | 0.4% | 0.21 | 0.91s | +28.2% | 1.48s | 1.62x | 2.10x | - | 0.18 MB | 1.17 MB | 2.90 MB |
| 19 | `moc-web-host` | `moc_web_host` | 3 | 293 | **0.42s** | 0.2% | 1.43 | 0.61s | +44.6% | 0.47s | 0.78x | 1.88x | - | 0.05 MB | 0.34 MB | 1.55 MB |
| 20 | `moc-web` | `build_script` (`-O2`) | — | 354 | **0.38s** | 0.2% | — | 0.38s | 0.0% | 0.32s | 0.85x | 1.15x | - | — | 0.14 MB | 0.30 MB |
| 21 | `moc-ptc-protocol` | `moc_ptc_protocol` | 2 | 132 | **0.37s** | 0.2% | 2.80 | 0.47s | +26.3% | 0.87s | 1.85x | 1.76x | - | 0.51 MB | 0.11 MB | 1.55 MB |
| 22 | `moc-env-types` | `moc_env_types` | 2 | 167 | **0.27s** | 0.1% | 1.62 | 0.30s | +13.9% | 0.38s | 1.26x | 2.12x | - | 0.04 MB | 0.34 MB | 0.55 MB |
| 23 | `moc-i18n` | `moc_i18n` | 1 | 210 | **0.26s** | 0.1% | 1.24 | 0.32s | +24.5% | 0.41s | 1.26x | 2.09x | - | 0.49 MB | 0.42 MB | 0.60 MB |
| 24 | `moc-i18n` | `build_script` (`-O2`) | — | — | **0.16s** | 0.1% | — | 0.20s | +22.7% | 0.16s | 0.79x | 1.21x | - | — | 0.06 MB | 0.12 MB |
| 25 | `moc-cli` | `build_script` (`-O2`) | — | — | **0.13s** | 0.1% | — | 0.15s | +14.2% | 0.13s | 0.84x | 1.16x | - | — | 0.03 MB | 0.08 MB |
| 26 | `moc-workspace-hack` | `build_script` (`-O2`) | — | — | **0.10s** | 0.1% | — | 0.11s | +15.7% | 0.09s | 0.75x | 1.06x | - | — | 0.01 MB | 0.02 MB |
| 27 | `moc-workspace-hack` | `moc_workspace_hack` | 1 | 1 | **0.04s** | 0.0% | — | 0.05s | +29.9% | 0.04s | 0.87x | 1.11x | - | 0.00 MB | 0.00 MB | 0.01 MB |
| **合计** | **22 crates** | **27 单元** | **995** | **473,826** | **197.11s** | **100%** | **0.42** | **258.10s** | **+30.9%** | **450.83s** | **1.75x** | — | — | **121.3 MB** | **581.0 MB** | **888.6 MB** |

*(注：`dev` 模式下最终产物 `moc` 二进制 `linked_artifact = 430.78 MB`，全部 27 单元的 `query_cache` 另占 **422.5 MB**，仅 `moc-*` 增量缓存即读写 **1.31 GB**。)*

### 3.2 `release` 模式完整基准表（`opt-level="s"` + `lto="thin"`，按 WorkCPU 降序）

> 说明：开启 ThinLTO 后，22 个 `lib` 目标仅做 `LLVM_module_optimize` 生成 `llvm_bitcode`（`LLVMobj = 0.00s`），全部 503 个模块的跨模块 ThinLTO 优化与 `.o` 发射统一推迟到最后的 `moc` 二进制步骤完成。`RelClean` 为 4 核并发全量 release 构建实测挂钟（其中 `moc` bin 为独占 4 核）。

| # | Package | Target | `opt` | `cgu` | `lto` | RelClean 挂钟 | RelProf 挂钟 | WorkCPU | LLVM opt/LTO | LLVM obj | Typeck | Borrow/MIR | rmeta | Bitcode/Obj |
| ---: | --- | --- | :---: | :---: | :---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | `moc-cli` | `moc` (bin) | `s` | 1 | `thin` | **233.12s** | 233.12s | **912.79s** | **396.17s** | **389.43s** | 0.27s | 0.26s | — | 218.36 MB (obj) |
| 2 | `moc-core` | `moc_core` | `s` | **8** | - | **157.95s** | 197.44s | **451.67s** | **191.34s** | 0.00s | 45.07s | 45.13s | 44.74 MB | 113.70 MB (bc) |
| 3 | `moc-protocol` | `moc_protocol` | `s` | **4** | - | **75.13s** | 75.54s | **110.46s** | 32.87s | 0.00s | 10.28s | 15.61s | 22.62 MB | 27.46 MB (bc) |
| 4 | `moc-tui` | `moc_tui` | `s` | **8** | - | **62.19s** | 49.38s | **97.08s** | 47.94s | 0.00s | 8.26s | 8.97s | 6.30 MB | 30.75 MB (bc) |
| 5 | `moc-web` | `moc_web` | `s` | **4** | - | **48.00s** | 46.78s | **71.63s** | 27.54s | 0.00s | 5.42s | 4.71s | 17.97 MB | 34.40 MB (bc) |
| 6 | `moc-cli` | `moc_cli` (lib) | `s` | **1** | - | **24.60s** | 32.49s | **60.27s** | 16.23s | 0.00s | 5.28s | 4.13s | 2.32 MB | 12.91 MB (bc) |
| 7 | `moc-browser` | `moc_browser` | `s` | **4** | - | **46.88s** | 34.72s | **55.53s** | 19.52s | 0.00s | 3.53s | 3.70s | 5.64 MB | 16.43 MB (bc) |
| 8 | `moc-llm` | `moc_llm` | `s` | **4** | - | **22.98s** | 24.14s | **38.15s** | 13.34s | 0.00s | 2.77s | 3.09s | 3.41 MB | 7.96 MB (bc) |
| 9 | `moc-bash-guard` | `moc_bash_guard` | `s` | **4** | - | **34.63s** | 23.36s | **36.83s** | 12.95s | 0.00s | 2.91s | 3.32s | 0.94 MB | 6.75 MB (bc) |
| 10 | `moc-mcp` | `moc_mcp` | `s` | **1** | - | **26.87s** | 17.62s | **28.98s** | 10.69s | 0.00s | 1.26s | 1.02s | 1.06 MB | 11.08 MB (bc) |
| 11 | `moc-acp` | `moc_acp` | `s` | **1** | - | **15.40s** | 15.89s | **25.30s** | 8.90s | 0.00s | 1.76s | 0.86s | 0.68 MB | 7.96 MB (bc) |
| 12 | `moc-web` | `build_script` | `2` | 4 | - | **12.97s** | 10.38s | **14.12s** | 6.00s | 3.05s | 0.15s | 0.15s | — | 1.08 MB (obj) |
| 13 | `moc-plugin` | `moc_plugin` | `s` | 1 | - | **9.76s** | 8.47s | **13.53s** | 4.72s | 0.00s | 0.76s | 0.90s | 0.97 MB | 3.48 MB (bc) |
| 14 | `moc-shared` | `moc_shared` | `s` | 1 | - | **7.18s** | 6.66s | **10.09s** | 3.35s | 0.00s | 0.77s | 0.82s | 0.67 MB | 2.46 MB (bc) |
| 15 | `moc-tok` | `moc_tok` | `3` | 1 | - | **3.87s** | 3.92s | **6.31s** | 2.36s | 0.00s | 0.32s | 0.47s | 3.54 MB | 3.93 MB (bc) |
| 16 | `moc-ptc-worker` | `moc_ptc_worker` | `s` | 1 | - | **3.47s** | 3.44s | **5.85s** | 2.30s | 0.00s | 0.17s | 0.11s | 0.12 MB | 1.78 MB (bc) |
| 17 | `moc-llm-types` | `moc_llm_types` | `s` | 1 | - | **2.53s** | 2.56s | **3.49s** | 0.93s | 0.00s | 0.46s | 0.50s | 0.86 MB | 0.80 MB (bc) |
| 18 | `moc-chart` | `moc_chart` | `s` | 1 | - | **2.11s** | 1.96s | **3.17s** | 1.24s | 0.00s | 0.18s | 0.18s | 0.18 MB | 0.43 MB (bc) |
| 19 | `moc-network` | `moc_network` | `s` | 1 | - | **1.72s** | 1.77s | **2.76s** | 0.99s | 0.00s | 0.17s | 0.13s | 0.05 MB | 0.49 MB (bc) |
| 20–27 | 其余 8 个轻单元 | `i18n`/`env-types`/`web-host`/`ptc-proto`/`hack`+3 `build.rs` | `s`/`2` | 1 | - | **3.94s** | 3.88s | **4.43s** | 1.22s | 0.39s | 0.39s | 0.46s | 1.06 MB | 0.87 MB |
| **合计** | **22 crates** | **27 单元** | — | — | — | — | — | **1,952.44s** | **797.57s** | **392.87s** | **90.21s** | **94.50s** | **113.1 MB** | **283.4 MB bc + 219.6 MB obj** |

---

## 4. 全 Workspace 编译阶段分解（剥离同步等待）

### 4.1 `dev` vs `release` 纯计算 CPU 阶段分布对比

```mermaid
xychart-beta
    title "moc-* 纯计算 CPU 占比对比 (%): dev (445s) vs release (1,691s)"
    x-axis ["LLVM Backend", "ThinLTO", "Rustc Codegen", "Typeck/Traits", "Borrowck/MIR", "Mono", "Incr/Meta", "Parse/HIR/Lint"]
    y-axis "CPU 占比 (%)" 0 --> 55
    bar [25.1, 0.4, 15.6, 20.2, 18.9, 4.7, 8.0, 3.8]
    bar [48.6, 28.0, 6.8, 5.3, 5.6, 1.6, 0.6, 1.0]
```

| 编译阶段 | `dev` 纯计算 CPU（`-j 1` 无混淆基准） | `dev` 占比 | `release` 纯计算 CPU（全部 27 单元） | `release` 占比 | 核心代表 Query |
| --- | ---: | ---: | ---: | ---: | --- |
| **LLVM Backend** | 111.60s | **25.1%** | 822.06s | **48.6%** | `LLVM_module_codegen_emit_obj`（`104.9s` dev / `389.4s` rel），`LLVM_module_optimize`（`6.2s` dev / `429.9s` rel） |
| **ThinLTO 跨模块优化** | 1.58s | 0.4% | 473.49s | **28.0%** | `LLVM_lto_optimize`（`396.2s` rel），`LLVM_thin_lto_import`（`74.5s` rel）；dev 仅 `moc-tok`（`-O2`）触发 |
| **Typeck & Trait 求解** | 90.05s | **20.2%** | 90.21s | 5.3% | `typeck_root`（`48.8s`），`evaluate_root_goal_for_proof_tree_raw`（`11.5s`），`type_op_prove_predicate`（`6.5s`），`try_normalize_*`（`4.9s`） |
| **Borrowck & MIR & Layout** | 83.96s | **18.9%** | 94.50s | 5.6% | `mir_borrowck`（`23.5s`），`mir_built`（`8.5s`），`optimized_mir`（`6.4s`），`layout_of`（`5.2s`），`check_coroutine_obligations`（`2.6s`） |
| **Rustc Codegen (MIR→IR)** | 69.58s | **15.6%** | 115.05s | 6.8% | `codegen_module`（`45.1s` dev / `50.0s` rel），`codegen_module_perform_lto`（`45.1s` rel），`symbol_name`（`9.1s`），`fn_abi_*`（`7.5s`） |
| **增量编译缓存编码** | 21.34s | **4.8%** | 0.00s | 0.0% | `incr_comp_encode_dep_graph`（`14.77M` 次事件 / `4.6s`），`incr_result_hashing`（`16.2s`） |
| **单态化收集与分片** | 20.75s | **4.7%** | 26.70s | 1.6% | `items_of_instance`（`13.5s` / `346k` 次），`check_mono_item`（`2.3s`），`monomorphization_collector_graph_walk`（`2.2s`） |
| **元数据编解码 (rmeta)** | 14.13s | **3.2%** | ~10.7s | 0.6% | `encode_query_results_for`（`3.4s`），`generate_crate_metadata`（`2.5s`），`metadata_decode_entry_*`（`3.9s`） |
| **名称解析 & HIR 降级** | 8.01s | 1.8% | 8.72s | 0.5% | `lower_to_hir`（`3.1s`），`late_resolve_crate`（`1.8s`），`check_mod_privacy`（`1.2s`） |
| **词法解析 & 宏展开** | 5.33s | 1.2% | 5.77s | 0.3% | `expand_crate`（`3.5s`），`expand_proc_macro`（`1.4s` / `2,316` 次，生成代码主导后续 typeck/codegen） |
| **链接器 (`ld`) & rlib 归档** | 3.99s | 0.9% | 3.25s | 0.2% | `run_linker`（`2.76s` dev `moc` bin / `0.77s` rel `moc` bin），`link_rlib`（`0.94s`） |
| **Lints & 其他** | 13.20s | 3.0% | 21.32s | 1.2% | `lint_mod`（`2.7s`），`fn_abi_of_instance_raw`，`is_unpin_raw` 等 |
| **纯计算总计** | **443.5s** | **100%** | **~1,691s** | **100%** | *(已剥离 `LLVM_passes`/`LLVM_thinlto`/`codegen_crate` 等阻塞等待)* |

### 4.2 `dev` 并发构建关键路径与依赖拓扑

```mermaid
flowchart LR
    EXT["外部 663 单元 (4核并行 ~207s 前置)<br/>zstd-sys 73.7s / bon-macros 62.5s / syn 42.8s"] --> L1["moc-llm-types 1.2s<br/>moc-i18n 0.3s"]
    L1 --> PROTO["关键瓶颈 #1: moc-protocol<br/>Clean 21.5s / 并发 56.2s<br/>21.9 MB rmeta"]
    PROTO --> SHARED["moc-shared 3.4s"]
    PROTO --> CORE["关键瓶颈 #2: moc-core<br/>Clean 71.5s / 并发 107.1s<br/>42.4 MB rmeta"]
    SHARED --> TUI["moc-tui 22.4s (并发 43.7s)<br/>并行于 moc-core"]
    SHARED --> WEB["moc-web 14.5s + build.rs 42.7s<br/>并行于 moc-core"]
    SHARED --> ACP["moc-acp 5.6s"]
    CORE --> CLI["moc-cli lib 9.7s → moc bin 4.5s<br/>(release: moc_cli 24.6s → ThinLTO 233.1s)"]
    TUI --> CLI
    WEB --> CLI
    ACP --> CLI
```

- **架构拆分已见成效**：通过 `moc-shared` 与 `moc-web-host` 打破了前端与 `moc-core` 的串行依赖，`moc-tui`、`moc-web`、`moc-acp` 均已能与 `moc-core` 并行编译。
- **决定端到端关键路径的串行链**：
  - `dev` 模式：`moc-protocol`（阻塞全部中上层 crate）→ `moc-core`（71.5s 独占最重）→ `moc-cli`（9.7s + 4.5s）。
  - `release` 模式：`moc-protocol`（75.1s）→ `moc-core`（158.0s）→ `moc-cli` lib（24.6s）→ **`moc` ThinLTO（233.1s）**。

---

## 5. 重型 Crate 深度热点剖析（`default,args` 下钻）

### 5.1 `moc-core`（218.3 kLOC | `dev` 71.5s | `release` 158.0s）

`moc-core` 占全部 `moc-*` `dev` 纯净时间的 **36.3%**、`dev` CPU 的 **46.4%**。

- **结构性症结 —— 深层未擦除 `async fn` Future 级联展开**：
  - `type_of_opaque`（985 个 `async fn` / `impl Trait`）inclusive 耗时 **`40.08s`**，`layout_of`（593,859 次）inclusive 耗时 **`42.60s`**，`mir_borrowck`（10,161 个体）inclusive 耗时 **`55.04s`**。
  - 外层 `async fn` 的 `mir_borrowck` `self_time` 仅 15–30ms，但 `inclusive_time` 达 **1,500–1,840ms**：`tokio::spawn` / `spawn_result` / 泛型高阶闭包要求证明整个嵌套状态机的 `Send` 与 coroutine witness layout，触发递归级联求值。
- **Top 8 最耗时子模块（`typeck + borrowck + mir_opt + mir_built` 累计）**：

| 模块 | 累计前端耗时 | `typeck` | `borrowck` | `mir_opt` | 函数数 | 均单函数耗时 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `moc_core::service::prompt` | **14,483 ms** | 3,384 ms | 6,835 ms | 1,036 ms | 1,740 | 8.3 ms |
| `moc_core::service::session_api` | **6,317 ms** | 1,381 ms | 3,336 ms | 115 ms | **50** | **126.3 ms** |
| `moc_core::swarm::tools` | **4,924 ms** | 1,569 ms | 1,729 ms | 62 ms | **36** | **136.8 ms** |
| `moc_core::agents::lifecycle` | **3,243 ms** | 340 ms | 2,393 ms | 101 ms | 140 | 23.2 ms |
| `moc_core::worktree::swarm` | **3,109 ms** | 867 ms | 1,267 ms | 244 ms | 456 | 6.8 ms |
| `moc_core::tools::ptc` | **2,809 ms** | 625 ms | 1,315 ms | 163 ms | 348 | 8.1 ms |
| `moc_core::session::entries` | **2,667 ms** | 867 ms | 1,274 ms | 174 ms | 1,386 | 1.9 ms |
| `moc_core::session::store` | **2,492 ms** | 669 ms | 1,007 ms | 154 ms | 478 | 5.2 ms |

- **Top 6 最慢单个函数**：
  1. [`moc_core::swarm::tools::invoke`](../../crates/moc-core/src/swarm/tools.rs#L388)：`typeck_root = 1,525.9 ms` + `mir_borrowck = 1,682.5 ms`（单函数 **3.21s**；380 行大型 `async fn`，含多个嵌套 `.await` 分支与 `spawn_result`）。
  2. [`moc_core::service::session_api::session_plan_approve`](../../crates/moc-core/src/service/session_api.rs#L1615-L1628)：`typeck_root = 919.3 ms` + `mir_borrowck = 973.0 ms`（仅 **13 行**；因向泛型 `run_admitted_operation` 传入未 `Box::pin` 的大型 `mode::run_plan_approve` Future）。
  3. [`moc_core::agents::lifecycle::launch::commit`](../../crates/moc-core/src/agents/lifecycle/launch.rs#L380)：`mir_borrowck = 1,840.9 ms`（`self = 21.4ms`）。
  4. [`moc_core::service::session_api::session_reask`](../../crates/moc-core/src/service/session_api.rs#L991)：`mir_borrowck = 1,538.5 ms`（`self = 14.8ms`）。
  5. `moc_core::turbo::command::deliver`：`mir_borrowck = 894.8 ms`。
  6. `moc_core::service::prompt::execution::run_prepared`：`typeck_root = 220.3 ms` + `mir_borrowck = 425.9 ms`（含 `self = 399.8ms` 的纯借用检查热体）。
- **后端 CGU 长尾**：256 个 `dev` CGU 中最慢单 CGU 达 **2,186.8 ms**（Top 4 均超 1s）；在 `release` ThinLTO 阶段，其 8 个 CGU 每个耗 **30.4s–41.5s**。

### 5.2 `moc-protocol`（25.0 kLOC | `dev` 21.5s | `release` 75.1s）

位于依赖图最底层的上游瓶颈 —— 2.5 万行代码生成了与 21.8 万行 `moc-core` 同量级的函数体：

- **宏展开膨胀**：
  - `expand_proc_macro` 调用 **1,067 次**（几乎全为 `serde::Serialize`/`Deserialize`），展开出 **`10,509` 个 `typeck_root` 函数**（`moc-core` 为 11,099 个）、**`9,308` 个 `mir_borrowck` 函数**、**`51,081` 次 `lower_to_hir`** 和 **`40,658` 个 `items_of_instance`**。
  - 产出 `crate_metadata = 21.91 MB`（`moc-tui` 10 万行仅 6.50 MB）、`object_file = 58.76 MB`、`dep_graph = 137.71 MB`。
- **热点模块与宏**：
  - `moc_protocol::methods::session`：**4,655 ms**（**3,758 个函数**），其次为 `connection`（2,434 ms）、`methods::lifecycle`（2,171 ms / 1,272 fns）、`methods::worktree`（1,466 ms / 1,098 fns）、`methods::plan_review`（1,412 ms / 844 fns）、`server::routing`（1,387 ms）、`methods::swarm`（1,349 ms）。
  - [`moc_protocol::methods::update::SessionUpdate`](../../crates/moc-protocol/src/methods/update.rs#L164-L167)（大型 `#[serde(tag = "type")]` 内部标记枚举）：仅单个 `#[derive(Serialize)]` + `__deserialize_tagged` 的 `typeck_root` 耗时 **`188.1ms + 126.8ms = 315ms`**。
  - **256 CGU 长尾**：最慢单 CGU `0cfu9xw205i1y7midr7u2h4sn` 耗时 **1,996 ms**（占整个 4 核 LLVM 阶段 5.33s 的 37.5%）。

### 5.3 `moc-acp`（2.87 kLOC | `dev` 5.56s | `release` 15.40s）—— 单位代码最重异常值

- **编译密度高达 `1.94 s/kLOC`（全库第 1）**，仅 123 个 `typeck_root` 函数却单态化出 **9,647 个 `items_of_instance`** 和 **21.62 MB** `.o` 文件。
- **直接诱因**：[`crates/moc-acp/src/agent.rs::serve_with`](../../crates/moc-acp/src/agent.rs#L69-L160) 连续链式调用 12+ 个 `agent_client_protocol` 的 `.on_receive_request(...)` / `.on_receive_notification(...)`（类型级 Cons-List 嵌套 + 泛型 `B: Backend` 未动态擦除）：
  - 单函数 `typeck_root = 563.4 ms`、`mir_borrowck = 988.3 ms`；
  - 单个 `evaluate_root_goal_for_proof_tree_raw` 的规范化类型 Goal 字符串长达 **27,424 字节**（第 2 名 **25,681 字节**），导致开启 `args` 时该 2.8 kLOC crate 写出 **2.31 GB** `.mm_profdata`。

### 5.4 `moc-tui`（99.4 kLOC | `dev` 22.41s | `release` 62.19s）

- **结构最健康的大型 crate**（仅 `0.23 s/kLOC`），无异常宏或 trait 爆炸，热点分布均匀：`render::modal`（1,171 ms）、`render::scrollback`（1,119 ms）、`event`（610 ms，其中 `event_loop` `typeck=117ms` + `borrowck=241ms`）、`event::swarm`（589 ms）、`settings::render`（548 ms）。
- **主要短板为配置遗漏**：未在 [.cargo/config.toml](../../.cargo/config.toml) 中开启 `--jobs-frontend=4`，4 核利用率仅 **2.13x**。**实测开启后从 `22.41s` 降至 `16.66s`（-25.7%）**。

### 5.5 `moc-web`（16.4 kLOC | `dev` 14.52s + build.rs | `release` 48.00s + build.rs 12.97s）

- **三大独立瓶颈**：
  1. **静态资源 `web_assets.bin` 膨胀 rmeta & bitcode**：[assets.rs](../../crates/moc-web/src/assets.rs#L15) 通过 `include_bytes!` 将完整前端包编进 `moc-web` 主库，使其 `crate_metadata` 达 **`28.91 MB` (`dev`) / `17.97 MB` (`release`)**、`object_file = 67.14 MB` (`dev`)、`llvm_bitcode = 34.40 MB` (`release`)，每次修改 Rust 路由代码都要重写该元数据与对象文件。
  2. **`build.rs` 编译成本高**：[crates/moc-web/Cargo.toml](../../crates/moc-web/Cargo.toml#L56-L58) 的 `[build-dependencies]` 引入 `brotli` + `serde_json` 并开启 `opt-level = 2`，`release` 下仅编译 `build_script_build` 耗 **12.97s**（即使 CI 使用 `MOC_WEB_PREBUILT_ASSETS` 跳过执行，仍须编译 `brotli` 与 `build.rs`）；首次冷启动运行 `pnpm install + vite build` 另耗 **42.66s**。
  3. **Axum / WebSocket 路由函数热点**：`browser_ws`（2,064 ms，其中 `attach` borrowck 498ms、`serve` typeck 139ms + borrowck 360ms、`personal` typeck 151ms + borrowck 172ms）与 `image_playground::routes`（1,982 ms，其中 `generate` typeck 101ms + borrowck 192ms）。

### 5.6 其余中重型 Crates 速览

| Crate | `dev` / `release` | 编译密度 (`dev`) | 核心瓶颈实证 |
| --- | --- | ---: | --- |
| `moc-browser` | 11.26s / 46.88s | 0.66 s/kLOC | `page_session` 占前端 `4.36s`（`dispatch_dom_input_op` borrowck 267ms、`dispatch_nav_wait_op` borrowck 238ms）；25,464 个泛型实例 + `object_file 37.3 MB`；3 个 CGU 超 625ms |
| `moc-cli` (`lib` + `bin`) | (9.66+4.47)s / (24.6+233.1)s | 1.31 s/kLOC | `moc_cli`: `repl` (1.88s)、`shared::host` (1.87s，`serve` borrowck 586ms)、`repl::commands::run_command` (typeck 205ms + borrowck 362ms)，且 `release` 未开多 CGU (`cgu=1`, 单核 LLVM 优化 14.5s)。`moc` bin: `dev` 下 `run_linker` 2.76s（链接 431 MB 二进制）；`release` 下 ThinLTO **233.12s** |
| `moc-mcp` | 6.65s / 26.87s | **1.48 s/kLOC** | 4.5 kLOC 因 `rmcp` + `reqwest` + `serde` 产生 **16,185 个泛型实例**与 **27.55 MB** `.o`；`release` 下 **`cgu=1`** 单核优化拖至 26.9s；热点集中在 `manager::supervise`（217ms）与 `manager::call_once`（164ms） |
| `moc-llm` | 7.31s / 22.98s | 0.28 s/kLOC | 整体均衡；热点在 `client::websocket`（1,004 ms，含 `handshake` 180ms）与 `client`（890 ms），`image_gen`（534 ms） |
| `moc-bash-guard` | 6.57s / 34.63s | **0.21 s/kLOC** | 前端干净（`guard::posix` 2.64s，无单函数超 26ms），但 **`dev` 存在 1 个 `1,072.7 ms` 单 CGU 长尾**（其余 255 个均 `<265ms`） |
| `moc-plugin` | 3.33s / 9.76s | 0.49 s/kLOC | `rquickjs` 绑定单态化占主导（LLVM+codegen 占 ~60%）；热点 `host::invocation::invoke_context_inner`（173ms）与 `host::activation::start_inner`（111ms） |
| `moc-tok` | 2.54s / 3.87s | 0.75 s/kLOC | `[profile.dev.package.moc-tok] opt-level = 2` 触发 65 个 CGU 的 crate-local ThinLTO（LLVM 优化与发射占 CPU 75%+），4 核并发度 3.15x，墙钟仅 2.54s |

---

## 6. `moc` Release 最终二进制 ThinLTO 剖析（233.12s）

`target/release/moc`（最终 `81 MB`）是整个 `release` 流水线中**单个最长的串行阻塞步骤（233.12s，占 `moc-*` 全库纯计算 CPU 的 46.8%）**：

- **总模块数**：`503` 个 ThinLTO 模块（含全部第三方依赖 + 22 个 `moc-*` crates），生成 `218.36 MB` 中间 `.o` 文件。
- **阶段明细**：
  - `LLVM_lto_optimize`：`394.17s CPU`（43.2%）
  - `LLVM_module_codegen_emit_obj`：`389.43s CPU`（42.7%）
  - `LLVM_thin_lto_import`：`74.50s CPU`（8.2%）
  - `codegen_module_perform_lto` 框架：`45.09s CPU`（4.9%）
  - `LLVM_thin_lto_global_analysis`：`1.21s`
  - `run_linker`：`0.77s`
- **4 核并行度与高核 CI 尾延迟**：
  - 4 核机上有效并行度 **3.92x（98% 满核）**；
  - 503 个模块中，**Top 8 最慢模块每个独占 `30.44s–41.52s`**（与 `moc-core` 的 `codegen-units = 8` 对应），Top 9–15 为 `13.5s–24.9s`：
    - `#1: 41.52s`、`#2: 41.39s`、`#3: 39.14s`、`#4: 38.58s`、`#5: 36.31s`、`#6: 35.62s`、`#7: 32.80s`、`#8: 30.44s`
  - 在 16 核 / 32 核 CI 机器上，单个 `moc-core` CGU 将使 ThinLTO 挂钟耗时存在 `≥ 42s` 的硬下限。

---

## 7. `moc-workspace-hack` Feature 漂移审计

按包执行 `cargo build -p <pkg>` 时发现切换 `-p` 与 `--workspace` 会触发 `moc-protocol` / `moc-shared` / `moc-browser` 大面积级联重编。通过 `cargo tree -e normal -f "{p} | {f}"` 比对确认 [crates/moc-workspace-hack/Cargo.toml](../../crates/moc-workspace-hack/Cargo.toml) 存在以下 **10 处漂移**：

| 依赖 | `--workspace` 实际启用 features | `-p moc-protocol` / `-p moc-tui` / `-p moc-web` 缺失 | 影响范围 |
| --- | --- | --- | --- |
| `serde_json v1.0.151` | `alloc, default, float_roundtrip, indexmap, preserve_order, raw_value, std` | 缺 `float_roundtrip, indexmap, preserve_order` | 波及全部 `moc-*` 重编 |
| `tokio-util v0.7.19` | `codec, default, io, libc` | 缺 `codec, libc` | 波及 `moc-protocol` → `moc-shared` → `moc-tui`/`moc-core` 全链重编 |
| `syn v2.0.119` | 含 `fold` | 缺 `fold` | 触发 `syn v2` proc-macro 重编 |
| `syn v3.0.6` | 含 `visit-mut` | 缺 `visit-mut` | 触发 `syn v3` 宏重编 |
| `flate2 v1.1.10` | 含 `any_zlib, zlib-rs` | 缺 `any_zlib, zlib-rs` | 波及 `moc-tui` 等 |
| `smallvec v1.16.1` | 含 `serde, union` | 缺 `serde, union` | 波及 `moc-tui` / `moc-web` |
| `indexmap v2.15.0` | 含 `serde` | 缺 `serde` | 波及 `moc-web` |
| `percent-encoding` / `slab` / `simdutf8` | 含 `default` / `std` | 缺 `default` / `std` | 波及网络/协议栈 |

*(注：此外 `moc-bash-guard` 与 `moc-llm-types` 当前产生 `cargo::unused_dependencies` 警告。)*

---

## 8. 编译加速优化建议（按 ROI 排序）

### P0：配置层（零代码改动）

1. **扩展 [.cargo/config.toml](../../.cargo/config.toml#L11-L15) 的 `--jobs-frontend` 覆盖面**：
   - `dev` 模式补充 **`moc-tui`**（实测纯净 4 核 `22.41s → 16.66s`，**-25.7%**）与 **`moc-web`**（预计节省 3–4s）。
   - `release` 模式为 **`moc-core`**（当前前端单核约 100s）、**`moc-protocol`**（前端约 26s）、**`moc-tui`** 开启 `--jobs-frontend=4`，预计单 `moc-core` release 可减少 40–55s。
2. **修复 [`moc-workspace-hack/Cargo.toml`](../../crates/moc-workspace-hack/Cargo.toml) 的 10 处 feature 漂移**：
   - 补齐 `serde_json`（`preserve_order, float_roundtrip`）、`tokio-util`（`codec`）、`flate2`、`smallvec`、`indexmap`、`syn` 等特性，消除切换 `cargo test/build -p <crate>` 与 `--workspace` 之间 30–75s 的级联重编。
3. **补齐 `[profile.release]` 分层 CGU 盲区，压平高核 CI ThinLTO 尾延迟**：
   - 在 [Cargo.toml](../../Cargo.toml#L156-L169) 为 **`moc-cli`（24.6s）、`moc-mcp`（26.9s）、`moc-acp`（15.4s）** 增设 `codegen-units = 4`（预计各提速 35%–50%）。
   - 将 **`moc-core` 的 `codegen-units` 从 `8` 提高至 `16`**，将高核 CI 上 ThinLTO 最慢单模块尾延迟从 `41.5s` 压至约 `20–25s`。
4. **链接器与 CI 增量开关**：
   - Linux 开发机可按需选用 `lld` / `mold` 压缩 `dev` 下 `moc` 二进制 `2.76s` 链接耗时；
   - CI 一次性冷构建任务设置 `CARGO_INCREMENTAL=0`，避免 `dev` 默认 `256` CGU 碎片化与 `1.31 GB` 增量缓存写入（省去 `21.3s` 编码/哈希 CPU）。

### P1：源码层（小范围重构）

5. **打断 `moc-core` 关键热点的未擦除 `async fn` Future 树**：
   - 优先在 [`moc_core::service::session_api`](../../crates/moc-core/src/service/session_api.rs#L1615-L1628) 的 `run_admitted_operation` 边界（或 `mode::run_plan_approve` / `session_reask`）、[`moc_core::swarm::tools::invoke`](../../crates/moc-core/src/swarm/tools.rs#L388) 主要子分支与 [`agents::lifecycle::launch::commit`](../../crates/moc-core/src/agents/lifecycle/launch.rs#L380) 内部使用 `Box::pin(...)`（或非泛型 `Pin<Box<dyn Future + Send>>` 分发），阻断 `type_of_opaque`（40s inclusive）与 `layout_of`（42.6s inclusive）级联传播。
6. **擦除 [`moc_acp::agent::serve_with`](../../crates/moc-acp/src/agent.rs#L69-L160) 的泛型与链式类型嵌套**：
   - 将 `Bridge<B: Backend>` 改为 `Arc<dyn Backend>` 或在 `serve_with` 入口做类型擦除，并在 `agent-client-protocol` 允许的边界做 handler 分组/装箱，消除 27 KB 级 trait goal 与近万个重复泛型实例（预计可压缩 `moc-acp` 40%–60% 编译耗时）。
7. **将 `moc-web` 的嵌入式前端产物拆为独立微 crate（如 `moc-web-assets`）**：
   - 将 [assets.rs](../../crates/moc-web/src/assets.rs) 与 [build.rs](../../crates/moc-web/build.rs) 剥离到极简 crate `moc-web-assets`，并在使用 `MOC_WEB_PREBUILT_ASSETS` 时使 `brotli` 成为可选构建依赖。
   - 消除每次改 `moc-web` Rust 代码重写 `28.9 MB (dev) / 18.0 MB (release)` `crate_metadata` 的开销，并在四平台 CI 上省去重复编译 `brotli` + `build.rs`（`13s` × 4 平台）。

### P2：架构层（中长期）

8. **拆分 `moc-protocol` 的 DTO 与传输/连接层，瘦身 `SessionUpdate`**：
   - 将稳定的核心传输/连接/错误层与高频演进的业务方法 DTO（`methods::session` 等）按领域拆分，并对 [`SessionUpdate`](../../crates/moc-protocol/src/methods/update.rs#L164-L167)（单类型 `typeck` 315ms）内大结构体变体做 `Box<...>` 瘦身，降低协议改动引发的下游级联重编。
9. **排查 `moc-bash-guard` 与 `moc-core` 的单 CGU 长尾**：
   - `moc-bash-guard` 单个 CGU 占 `1.07s`（其余 255 个均 `<0.27s`），拆分集中静态规则表或巨型匹配函数可进一步压平尾部并发。

---

## 9. P0 配置层优化实施与实测对照

基于第 8 节 P0 建议，已完成全部配置层优化（不改动任何源码与 CI/发布流程）：

### 9.1 已落地改动

1. **[`.cargo/config.toml`](../../.cargo/config.toml)**：为全部 **22 个 `moc-*` crate** 在 `dev`（`test` 自动继承）与 `release` 下统一启用 `-Zunstable-options --jobs-frontend=4`（已验证与 `CARGO_TARGET_*_RUSTFLAGS` 叠加共存，不影响 CI 的 `mold` 及发布构建的 Linux musl / Windows 静态 CRT）。
2. **[`Cargo.toml`](../../Cargo.toml#L154-L171)**：`[profile.release]` 为 `moc-cli`、`moc-mcp`、`moc-acp` 补齐 `codegen-units = 4`；**`moc-core` 保持 `codegen-units = 8`** 以优先控制最终二进制体积（详见下方 `cgu=8` vs `cgu=16` 实测对照）。
3. **[`crates/moc-workspace-hack/Cargo.toml`](../../crates/moc-workspace-hack/Cargo.toml) 与 [`Cargo.lock`](../../Cargo.lock)**：对齐全部跨成员生产共享特征（补齐 `serde_json`、`tokio-util`、`syn` v2/v3、`flate2`、`smallvec`、`indexmap`、`ahash`、`getrandom`、`sync_wrapper`、`tower`、`hyper`/`hyper-util`、`rustls`/`rustls-webpki`、`tokio`、`tracing` 等），**0 新增外部包、0 额外生产特性泄漏**（`--workspace` 生产 feature 集合前后完全一致）。
4. **CI 核对**：[`.github/workflows/ci.yml`](../../.github/workflows/ci.yml) 与 [`.github/workflows/release.yml`](../../.github/workflows/release.yml) 已原生配置 `CARGO_INCREMENTAL=0` 与 `mold` / `lld-link`，无需额外改动。

### 9.2 跨包切换 `-p` 零重编验收

执行 `cargo build --workspace --locked` 后，依次对全部 **14 个**接入 `moc-workspace-hack` 的 crate 执行 `cargo build -p <pkg> --locked`，实测 **14 / 14 全部 `compiled=0`（瞬时 Fresh）**，彻底消除切换 `-p` 与 `--workspace` 的上游级联重编。

### 9.3 `dev` 模式实测对照（4 核独占无采样纯净基准，全部 27 单元）

全部 27 个编译单元纯净挂钟总和由 **`197.11s` 降至 `157.29s`（-39.82s / -20.2%）**，新补 `--jobs-frontend=4` 的中大型 crate 普遍提速 **25%–44%**：

| Package | Target | 优化前 (`fj`) | 优化后 (`fj=4`) | 耗时变化 | 降幅 |
| --- | --- | ---: | ---: | ---: | ---: |
| `moc-core` | `moc_core` | 71.46s (`4`) | **64.03s** | -7.43s | -10.4% |
| `moc-tui` | `moc_tui` | 22.41s (`-`) | **14.42s** | -7.99s | **-35.6%** |
| `moc-protocol` | `moc_protocol` | 21.45s (`4`) | **18.34s** | -3.11s | -14.5% |
| `moc-web` | `moc_web` | 14.52s (`-`) | **10.92s** | -3.60s | **-24.8%** |
| `moc-browser` | `moc_browser` | 11.26s (`-`) | **7.21s** | -4.05s | **-36.0%** |
| `moc-cli` | `moc_cli` (lib) | 9.66s (`-`) | **6.90s** | -2.75s | **-28.5%** |
| `moc-llm` | `moc_llm` | 7.31s (`-`) | **5.26s** | -2.04s | **-28.0%** |
| `moc-mcp` | `moc_mcp` | 6.65s (`-`) | **4.79s** | -1.86s | **-28.0%** |
| `moc-bash-guard` | `moc_bash_guard` | 6.57s (`-`) | **4.54s** | -2.03s | **-30.9%** |
| `moc-acp` | `moc_acp` | 5.56s (`-`) | **4.46s** | -1.10s | **-19.8%** |
| `moc-cli` | `moc` (bin) | 4.47s (`-`) | **4.07s** | -0.40s | -8.9% |
| `moc-shared` | `moc_shared` | 3.37s (`-`) | **1.88s** | -1.49s | **-44.3%** |
| `moc-plugin` | `moc_plugin` | 3.33s (`-`) | **2.69s** | -0.64s | **-19.2%** |
| `moc-tok` | `moc_tok` | 2.54s (`-`) | **2.34s** | -0.21s | -8.2% |
| 其余 13 个轻单元 | — | 6.56s (`-`) | **5.44s** | -1.12s | -17.1% |
| **合计（27 单元）** | — | **197.11s** | **157.29s** | **-39.82s** | **-20.2%** |

### 9.4 `release` 模式实测对照与 `moc-core` CGU 权衡（4 核）

在 4 核环境下对 `moc-core` 的 `codegen-units = 16` 与 `codegen-units = 8` 做了实测对比（均配合全 22 crate `fj=4` 及 `moc-cli`/`moc-mcp`/`moc-acp` `cgu=4`）：

| 方案 | `moc-core` | `moc` 最终 ThinLTO | `target/release/moc` 精确体积 | 相对原基线 (`84.47 MB`) |
| --- | ---: | ---: | ---: | ---: |
| 改造前基线（`moc-core cgu=8`, 无 `fj=4`） | 157.95s | 233.12s | `84.47 MB` | 基准 |
| 试测方案（`moc-core cgu=16`, 全量 `fj=4`） | 138.95s | 223.61s | `86.67 MB` (`86,669,800 B`) | +2.20 MB (+2.6%) |
| **最终落盘（`moc-core cgu=8`, 全量 `fj=4`）** | **120.50s**\* | **222.12s** | **`85.64 MB` (`85,639,848 B`)** | **+1.17 MB (+1.4%)** |

*\*注：`moc-core` `120.50s` 为仅重编 `moc-core` + `moc-cli` 时的近独占 4 核实测；全量并发下全部 27 单元（含 `moc-core cgu=16` 时）累计墙钟亦由 `795.29s` 降至 `673.78s`（-121.51s / -15.3%），各重型库均大幅提速（`moc-protocol` `75.13s → 58.04s` -22.7%、`moc-tui` `62.19s → 50.27s` -19.2%、`moc-web` `48.00s → 40.83s` -14.9%、`moc-browser` `46.88s → 28.66s` -38.9%、`moc-bash-guard` `34.63s → 17.96s` -48.1%、`moc-mcp` `26.87s → 15.26s` -43.2%）。因此最终保留 `moc-core` `codegen-units = 8`，兼顾 4 核构建速度与产物体积控制。*

