//! 原始页仍供插件、循环判定和前端使用。并发读取只在提交时合并实际送达的行，
//! 不在共享锚点表上做先授权再回滚，避免误撤销同批另一个调用已展示的行。
use crate::compact::TokenCounter;
use crate::hashline::{AnchorStore, SnapshotId, tag_of, tag_text};
use parking_lot::Mutex;
use std::{ops::Range, path::PathBuf};

#[derive(Clone, Copy)]
pub(crate) struct CallBudget {
    pub counter: TokenCounter,
    /// 包含最小回执，不含消息帧。
    pub tokens: u64,
}

impl CallBudget {
    pub fn fits(self, text: &str) -> bool {
        self.counter.count(text) <= self.tokens
    }
}

pub(crate) struct PageGrant {
    pub path: PathBuf,
    pub epoch: SnapshotId,
    pub lines: usize,
    pub digest: u64,
    pub windows: Vec<Range<usize>>,
}

impl PageGrant {
    pub fn tag(&self) -> String {
        tag_text(tag_of(self.digest))
    }

    pub fn commit(self, store: &AnchorStore) {
        store.record_page(
            self.path,
            self.epoch,
            self.lines,
            || self.digest,
            &self.windows,
            None,
        );
    }
}

#[derive(Default)]
pub(crate) struct Page {
    /// 未缩减时复用原始输出。
    pub visible: Option<String>,
    pub grants: Vec<PageGrant>,
}

/// 每次外层调用独占；阻塞读线程生成页面，宿主在钩子之后取走。子调用不继承。
pub(crate) struct Delivery {
    pub budget: CallBudget,
    page: Mutex<Option<Page>>,
}

impl Delivery {
    pub fn new(budget: CallBudget) -> Self {
        Self {
            budget,
            page: Mutex::default(),
        }
    }

    pub fn stage(&self, page: Page) {
        let previous = self.page.lock().replace(page);
        debug_assert!(previous.is_none(), "一次调用只交付一页");
    }

    pub fn take(&self) -> Option<Page> {
        self.page.lock().take()
    }
}
