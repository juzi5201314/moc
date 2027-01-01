//! 先按文件分页。首个文件本身放不下时才按命中分页，文件内 offset 和目录 skip 各自推进。
use super::{Delivery, PageGrant, Row, SearchOutput, push_notice, render_group};
use crate::tools::output::Page;
use serde_json::Value;

pub(super) struct Group {
    pub path: String,
    pub use_paths: bool,
    pub rows: Vec<Row>,
    pub grant: Option<PageGrant>,
    pub more: bool,
    pub after: usize,
}

impl Group {
    pub fn file(path: String) -> Self {
        Self {
            path,
            use_paths: false,
            rows: Vec::new(),
            grant: None,
            more: false,
            after: 0,
        }
    }

    fn continuation(&self, last: u64, more: bool, output: &mut String) {
        if more || self.more {
            let next = super::next_match(&self.path, last + 1, self.use_paths);
            push_notice(
                output,
                &format!("[More matches; continue with {next} using the same pattern and options]"),
            );
        }
    }

    fn render(&self, rows: &[Row], reads: &[Value], more: bool) -> String {
        if rows.is_empty() {
            return self.path.clone();
        }
        let tag = self
            .grant
            .as_ref()
            .map(|g| format!("[{}#{}]", self.path, g.tag()));
        let mut text = render_group(tag.as_deref().unwrap_or(&self.path), rows);
        let last = rows
            .iter()
            .rfind(|row| row.matched)
            .expect("分组包含命中")
            .number;
        let count = reads.partition_point(|r| r["offset"].as_u64().unwrap() <= last);
        if count > 0 {
            let args = serde_json::to_string(&reads[..count]).expect("定位符可序列化");
            push_notice(&mut text, &format!("[Read matches: {args}]"));
        }
        self.continuation(last, more, &mut text);
        text
    }

    /// 只在首组溢出时二分命中边界。不能把上下文单独当作命中，也不能从半行恢复权限。
    fn first_page(&mut self, reads: &[Value], fits: impl Fn(&str) -> bool) -> String {
        let hits: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, row)| row.matched.then_some(i))
            .collect();
        if hits.is_empty() {
            return self.path.clone();
        }
        let mut kept = None;
        let mut lo = 1;
        let mut hi = hits.len();
        while lo < hi {
            let n = (lo + hi) / 2;
            // 下一命中的前置上下文可能与当前组相距很远；只交付本组覆盖的行。
            let last = self.rows[hits[n - 1]]
                .number
                .saturating_add(self.after as u64);
            let end = self.rows[..hits[n]].partition_point(|row| row.number <= last);
            let candidate = self.render(&self.rows[..end], reads, true);
            if fits(&candidate) {
                kept = Some((candidate, self.rows[end - 1].number));
                lo = n + 1;
            } else {
                hi = n;
            }
        }
        if let Some((text, last)) = kept {
            if let Some(grant) = &mut self.grant {
                grant.windows.retain_mut(|window| {
                    window.end = window.end.min(last as usize);
                    window.start < window.end
                });
            }
            return text;
        }
        let hit = &self.rows[hits[0]];
        let more = hits.len() > 1;
        let mut text = self.render(std::slice::from_ref(hit), reads, more);
        if hits.len() < self.rows.len() {
            push_notice(
                &mut text,
                "[Context omitted; read the surrounding lines before editing.]",
            );
        }
        if fits(&text) {
            if let Some(grant) = &mut self.grant {
                let line = hit.number as usize - 1;
                grant.windows.retain_mut(|window| {
                    if !window.contains(&line) {
                        return false;
                    }
                    *window = line..line + 1;
                    true
                });
            }
            return text;
        }
        self.grant = None;
        let read = reads
            .first()
            .filter(|r| r["offset"] == hit.number)
            .cloned()
            .unwrap_or_else(|| {
                super::read_match(&self.path, hit.number, hit.hit_byte.unwrap_or(0))
            });
        let mut text = format!("[Match shortened (read-only); read {read}]");
        if reads.get(1).is_some_and(|r| r["offset"] == hit.number) {
            push_notice(
                &mut text,
                "[Only the first position on this line is shown.]",
            );
        }
        self.continuation(hit.number, more, &mut text);
        text
    }
}

impl SearchOutput {
    pub(super) fn stage_page(&mut self, delivery: &Delivery, skip: usize, cap: usize) {
        let budget = delivery.budget;
        let groups = std::mem::take(&mut self.groups);
        if groups.is_empty() || budget.fits(&self.content) {
            delivery.stage(Page {
                visible: None,
                grants: groups.into_iter().filter_map(|g| g.grant).collect(),
            });
            return;
        }
        let mut notes = String::new();
        if self.incomplete {
            notes
                .push_str("\n[Scan incomplete; a miss does not prove absence. Narrow the search.]");
        }
        if self.positions_limited {
            notes.push_str("\n[Match positions capped; narrow the pattern or increase limit.]");
        }
        let files = groups.len();
        let more_files = self.next.iter().any(|next| next.get("offset").is_none());
        let mut remaining = budget.tokens.saturating_sub(budget.counter.count(&notes));
        let mut grants = Vec::new();
        let mut output = String::new();
        let mut reads = self.reads.as_slice();
        let mut footer = String::new();
        for (i, mut group) in groups.into_iter().enumerate() {
            let count = reads.iter().take_while(|r| r["path"] == group.path).count();
            let (positions, rest) = reads.split_at(count);
            reads = rest;
            let next = if i + 1 < files || more_files {
                format!(
                    "\n[More matching files; continue with skip={}]",
                    skip + i + 1
                )
            } else {
                String::new()
            };
            let byte_room =
                cap.saturating_sub(output.len() + next.len() + notes.len() + usize::from(i > 0));
            let room = remaining.saturating_sub(budget.counter.count(&next) + u64::from(i > 0));
            let mut text = group.render(&group.rows, positions, false);
            let cost = budget.counter.count(&text);
            let whole = cost <= room && text.len() <= byte_room;
            if !whole {
                if i > 0 {
                    break;
                }
                text = group.first_page(positions, |s| {
                    s.len() <= byte_room && budget.counter.count(s) <= room
                });
            }
            push_notice(&mut output, &text);
            if let Some(grant) = group.grant {
                grants.push(grant);
            }
            footer = next;
            if !whole {
                break;
            }
            remaining = remaining.saturating_sub(cost + u64::from(i > 0));
        }
        output.push_str(&footer);
        output.push_str(&notes);
        delivery.stage(Page {
            visible: Some(output),
            grants,
        });
    }
}
