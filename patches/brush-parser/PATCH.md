# `brush-parser 0.4.0` 本地精简补丁说明

本目录基于 crates.io 发布的 `brush-parser 0.4.0`（上游仓库 `https://github.com/reubeno/brush`）做最小化依赖裁剪，由工作区根 `Cargo.toml` 的 `[patch.crates-io]` 引入，不改动任何 `peg` 语法规则与解析语义。

## 差异清单（相对上游 `brush-parser 0.4.0`）

1. **`Cargo.toml`**：
   - 将仅用于单元测试的 `insta` 从 `[dependencies]` 移除，保留在 `[dev-dependencies]`，消除 `insta` / `pest_derive` / `pest_meta` / `pest_generator` 生产传递依赖。
   - 移除 `[dependencies.bon]` 与 `[dependencies.cached]`，消除 `bon-macros`、`prettyplease`、`cached_proc_macro` 与旧版 `darling 0.20.11`。
2. **`src/parser/mod.rs`**：
   - 移除 `#[bon]` 过程宏，保留 `Parser::new`，以零宏手写 `ParserBuilder` 与 `Parser::builder()` 保持公开 API 兼容。
3. **`src/cache.rs`、`src/arithmetic.rs`、`src/tokenizer.rs`、`src/word.rs`**：
   - 将三处 `#[cached::proc_macro::cached(size = 64, result = true)]` 替换为基于标准库 `std::sync::Mutex<VecDeque<_>>` 的线程安全 64 项有界 LRU 缓存 `BoundedCache`，仅缓存 `Ok` 结果。

## 上游跟踪与移除条件

- 跟踪上游：`https://github.com/reubeno/brush`（向上游提交 PR 移除 `brush-parser` 生产依赖中的 `insta`、`bon` 与 `cached`）。
- 移除条件：待上游 `reubeno/brush` 发布不再在 `[dependencies]` 中依赖 `insta`、`bon` 与 `cached` 的新版本 `brush-parser` 后，将根 `Cargo.toml` 中的 `brush-parser` 升级至该版本，并删除 `[patch.crates-io]` 条目与本目录。
