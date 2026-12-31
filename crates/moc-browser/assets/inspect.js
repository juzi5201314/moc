// 两种隔离世界共享的纯 DOM 描述，不注册监听或修改节点。
function inspectElement(el, role, name, text, locator) {
  const rect = el.getBoundingClientRect();
  const round = n => Math.round(n * 10) / 10;
  return {
    found: true, tag: el.tagName.toLowerCase(), role, name, text, locator,
    rect: {x: round(rect.left), y: round(rect.top), width: round(rect.width), height: round(rect.height)},
  };
}
function testLocator(el) {
  const id = el.getAttribute('data-testid') || el.getAttribute('data-test-id');
  return id && `page.getByTestId(${JSON.stringify(id)})`;
}
