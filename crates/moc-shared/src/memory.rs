//! 只读文件代码页与空闲分配器页的回收；不释放业务对象，也不修改可写数据、栈或 RELRO 页。
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

static RECLAIM_HOOK: AtomicUsize = AtomicUsize::new(0);

/// 注册空闲回收期附带执行的分配器整理钩子（例如 `mi_collect(true)`）。
pub fn register_reclaim_hook(hook: fn()) {
    RECLAIM_HOOK.store(hook as usize, Ordering::Release);
}

fn has_reclaim_hook() -> bool {
    RECLAIM_HOOK.load(Ordering::Acquire) != 0
}

fn run_reclaim_hook() {
    let ptr = RECLAIM_HOOK.load(Ordering::Acquire);
    if ptr != 0 {
        // SAFETY: `ptr` 仅由 `register_reclaim_hook` 写入合法的 `fn()` 函数指针。
        let hook: fn() = unsafe { std::mem::transmute(ptr) };
        hook();
    }
}

/// 每段空闲只执行一次，交互后至少等 30 秒，两次回收至少相隔 60 秒。
/// 启动后首次静置 2 秒可回收初始化路径；持续任务期间由前端暂停。
pub struct IdleReclaim {
    deadline: Option<Instant>,
    last: Option<Instant>,
}

impl IdleReclaim {
    pub fn new(now: Instant) -> Self {
        Self {
            deadline: Some(now + Duration::from_secs(2)),
            last: None,
        }
    }

    pub fn activity(&mut self, now: Instant) {
        let delay = if self.last.is_some() { 30 } else { 2 };
        let deadline = now + Duration::from_secs(delay);
        self.deadline = Some(self.last.map_or(deadline, |last| {
            deadline.max(last + Duration::from_secs(60))
        }));
    }

    pub fn deadline(&self) -> Option<Instant> {
        if cfg!(target_os = "linux") || has_reclaim_hook() {
            self.deadline
        } else {
            None
        }
    }

    fn take_due(&mut self, now: Instant) -> bool {
        if !self.deadline.is_some_and(|deadline| now >= deadline) {
            return false;
        }
        self.deadline = None;
        self.last = Some(now);
        true
    }

    pub fn reclaim(&mut self, now: Instant) {
        if self.take_due(now) {
            run_reclaim_hook();
            #[cfg(target_os = "linux")]
            linux::reclaim();
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::ops::Range;

    #[cfg(target_pointer_width = "64")]
    type ElfPhdr = libc::Elf64_Phdr;
    #[cfg(target_pointer_width = "32")]
    type ElfPhdr = libc::Elf32_Phdr;

    // 只选加载时就不可写的 PT_LOAD。RELRO 即使当前只读也必须排除，
    // 因其加载段带 PF_W，包含不能由原文件恢复的重定位数据。
    fn file_pages(base: usize, address: usize, bytes: usize, page: usize) -> Option<Range<usize>> {
        let start = base.checked_add(address)?.checked_add(page - 1)? / page * page;
        let end = base.checked_add(address)?.checked_add(bytes)? / page * page;
        (start < end).then_some(start..end)
    }

    fn reclaim_phdrs(base: usize, headers: &[ElfPhdr], page: usize) {
        for header in headers {
            if header.p_type != libc::PT_LOAD || header.p_flags & libc::PF_W != 0 {
                continue;
            }
            if let Some(range) = file_pages(
                base,
                header.p_vaddr as usize,
                header.p_filesz as usize,
                page,
            ) {
                // SAFETY: 完整页均在不可写、文件支撑的主程序 PT_LOAD 内；
                // DONTNEED 保留映射，随后执行/读取由内核重新缺页映射原文件内容。
                // 不触碰匿名尾部、可写加载段或 RELRO。失败仅表示内核未回收。
                unsafe {
                    libc::madvise(
                        range.start as *mut libc::c_void,
                        range.len(),
                        libc::MADV_DONTNEED,
                    );
                }
            }
        }
    }

    /// 优先通过内核 ELF 辅助向量（`AT_PHDR`/`AT_PHNUM`）定位主程序只读段：
    /// 静态链接 / static-pie 的 musl 二进制没有动态链接器，`dl_iterate_phdr` 会直接返回 0，
    /// 而内核辅助向量在静态、static-pie 与动态链接二进制上均始终有效。
    fn reclaim_from_auxv() -> bool {
        let phdr_addr = unsafe { libc::getauxval(libc::AT_PHDR) } as usize;
        let phent = unsafe { libc::getauxval(libc::AT_PHENT) } as usize;
        let phnum = unsafe { libc::getauxval(libc::AT_PHNUM) } as usize;
        if phdr_addr == 0 || phnum == 0 || phent != std::mem::size_of::<ElfPhdr>() {
            return false;
        }
        // SAFETY: 内核在进程启动时提供的主程序程序头表在整个进程生命周期内保持只读有效。
        let headers = unsafe { std::slice::from_raw_parts(phdr_addr as *const ElfPhdr, phnum) };
        let Some(load_bias) = headers
            .iter()
            .find(|h| h.p_type == libc::PT_PHDR)
            .and_then(|h| phdr_addr.checked_sub(h.p_vaddr as usize))
        else {
            return false;
        };
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if page <= 0 {
            return false;
        }
        reclaim_phdrs(load_bias, headers, page as usize);
        true
    }

    pub(super) fn reclaim() {
        // ptrace 调试器可绕过只读保护写入断点；此时不能丢弃其 COW 页面。
        let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
            return;
        };
        if !status.lines().any(|line| {
            line.strip_prefix("TracerPid:")
                .is_some_and(|pid| pid.trim() == "0")
        }) {
            return;
        }
        if reclaim_from_auxv() {
            return;
        }
        // SAFETY: 回调只在 dl_iterate_phdr 调用期间访问加载器拥有的头部，
        // 不保存其指针，不加载/卸载动态库；主可执行映射在进程生命周期内保持有效。
        unsafe {
            libc::dl_iterate_phdr(Some(visit), std::ptr::null_mut());
        }
    }

    unsafe extern "C" fn visit(
        info: *mut libc::dl_phdr_info,
        _size: libc::size_t,
        _data: *mut libc::c_void,
    ) -> libc::c_int {
        // SAFETY: 加载器保证 info、dlpi_name 和 phdr 数组在回调期间有效。
        let info = unsafe { &*info };
        if !info.dlpi_name.is_null() && unsafe { *info.dlpi_name } != 0 {
            return 0;
        }
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if page <= 0 {
            return 1;
        }
        let headers = unsafe { std::slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum.into()) };
        reclaim_phdrs(info.dlpi_addr as usize, headers, page as usize);
        1
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn excludes_partial_pages_and_overflow() {
            assert_eq!(file_pages(0x10000, 100, 9000, 4096), Some(0x11000..0x12000));
            assert_eq!(file_pages(0x10000, 100, 4000, 4096), None);
            assert_eq!(file_pages(usize::MAX, 1, 4096, 4096), None);
            assert_eq!(file_pages(0x10000, 0, 4096, 4096), Some(0x10000..0x11000));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn idle_period_is_one_shot_and_activity_respects_cooldown() {
        let now = Instant::now();
        let mut idle = IdleReclaim::new(now);
        assert_eq!(idle.deadline, Some(now + Duration::from_secs(2)));
        idle.activity(now + Duration::from_secs(1));
        assert_eq!(idle.deadline, Some(now + Duration::from_secs(3)));
        assert!(!idle.take_due(now + Duration::from_secs(2)));
        assert!(idle.take_due(now + Duration::from_secs(3)));
        assert!(!idle.take_due(now + Duration::from_secs(4)));
        assert_eq!(idle.deadline, None);
        idle.activity(now + Duration::from_secs(4));
        assert_eq!(idle.deadline, Some(now + Duration::from_secs(63)));
        idle.activity(now + Duration::from_secs(90));
        assert_eq!(idle.deadline, Some(now + Duration::from_secs(120)));
    }
}
