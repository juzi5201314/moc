//! TUI 端到端集成测试：覆盖核心功能、边界条件、特性组合与综合场景。

use crate::e2e;

#[test]
fn test_harness_initialization() {
    let (_app, _rx, terminal) = e2e::common::create_test_terminal(80, 24);
    assert_eq!(terminal.backend().buffer().area().width, 80);
    assert_eq!(terminal.backend().buffer().area().height, 24);
}
