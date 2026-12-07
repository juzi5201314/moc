// Markdown 表格列宽下限估算：
// 防止表内出现长标识/多列时，中文等可逐字折行的列被压成单字竖排，
// 同时让短表头与短标签列保持紧凑、不被多余留白拉散。

/** 采样行数上限：大表格下保证布局计算严格 O(cols) 有界，不阻塞主线程。 */
const MAX_SAMPLE_ROWS = 64;

/** 视觉宽度不超过该阈值的短列（约 ≤5 个汉字或 ≤10 个 ASCII 字符）完整保底单行。 */
const SHORT_COL_MAX_UNITS = 10;

/** 长文本列保底宽度上限（约 8 个汉字），既杜绝单字竖排，又给浏览器留足按内容比例分配的弹性空间。 */
const LONG_COL_CAP_UNITS = 15;

/** 表头字号下单个视觉单位对应的 em 系数（1 汉字 = 2 units ≈ 1.12em）。 */
const EM_PER_UNIT = 0.56;

const WIDE_CHAR_RE = /[\u2E80-\u9FFF\uF900-\uFAFF\uFE30-\uFE6F\uFF00-\uFFEF\u3000-\u303F]/;

/** 估算字符串单行视觉宽度单位（CJK/全角记 2，其余记 1，连续空白折叠为 1）。 */
export function visualTextUnits(raw: string): number {
  const normalized = raw.replace(/\s+/g, " ").trim();
  let units = 0;
  for (const ch of normalized) {
    units += WIDE_CHAR_RE.test(ch) ? 2 : 1;
  }
  return units;
}

/** 按列最大视觉宽度换算可读最小宽度（单位：em）。 */
export function columnMinEm(maxUnits: number): number {
  if (maxUnits <= 0) return 0;
  const minUnits =
    maxUnits <= SHORT_COL_MAX_UNITS
      ? maxUnits
      : Math.min(LONG_COL_CAP_UNITS, SHORT_COL_MAX_UNITS + (maxUnits - SHORT_COL_MAX_UNITS) * 0.25);
  return Number((minUnits * EM_PER_UNIT).toFixed(2));
}

/**
 * 扫描表格首行与数据行文本，将每列的最小可读内容宽度写入表头单元格的 `--moc-col-min`。
 * 只读取 `textContent` 不触发几何测量，避免 forced reflow。
 */
export function applyTableColumnMinWidths(table: HTMLTableElement): void {
  const headerRow = table.tHead?.rows[0] ?? table.rows[0];
  if (!headerRow) return;
  const colCount = headerRow.cells.length;
  if (colCount === 0) return;

  const maxUnits = new Array<number>(colCount).fill(0);
  const rowLimit = Math.min(table.rows.length, MAX_SAMPLE_ROWS);
  for (let r = 0; r < rowLimit; r += 1) {
    const cells = table.rows[r].cells;
    for (let c = 0; c < cells.length && c < colCount; c += 1) {
      const cell = cells[c];
      if (cell.colSpan > 1) continue;
      const units = visualTextUnits(cell.textContent ?? "");
      if (units > maxUnits[c]) maxUnits[c] = units;
    }
  }

  for (let c = 0; c < colCount; c += 1) {
    const cell = headerRow.cells[c];
    const em = columnMinEm(maxUnits[c]);
    if (em > 0) {
      cell.style.setProperty("--moc-col-min", `${em}em`);
    } else {
      cell.style.removeProperty("--moc-col-min");
    }
  }
}
