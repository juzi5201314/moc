//! 进程级 HTTP(S) 字节计数：`moc monitor` 的网络面板以此为准。
//!
//! 实际计数器定义于 `moc-llm-types::traffic`，此处保持公开重导出以兼容现有调用方。

pub use moc_llm_types::traffic::{HTTP_RX_BYTES, HTTP_TX_BYTES, record_rx, record_tx};
