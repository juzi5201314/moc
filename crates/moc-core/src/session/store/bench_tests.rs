use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use moc_protocol::methods::{SessionEngine, SessionPermission};

use super::{SessionFile, SessionStore};
use crate::session::SessionTable;
use crate::session::entries::{Entry, EntryPayload, SessionOrigin};
use crate::session::lock::SessionLockGuard;

const SESSION_COUNT: usize = 200;
const ACTIVE_LOCK_COUNT: usize = 20;
const SEARCH_MATCH_COUNT: usize = 5;
const SEARCH_NEEDLE: &str = "benchmark_unique_needle_token";

struct BenchmarkFixture {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    _locks: Vec<SessionLockGuard>,
}

async fn build_fixture() -> BenchmarkFixture {
    let dir = tempfile::tempdir().expect("创建基准测试临时目录");
    let root = dir.path().to_path_buf();
    let store = SessionStore::new(&root);
    let mut locks = Vec::with_capacity(ACTIVE_LOCK_COUNT);

    for i in 0..SESSION_COUNT {
        let cwd_str = format!("/tmp/bench-workspace-{}", i % 4);
        let cwd = Path::new(&cwd_str);
        let id = format!("ses_bench_{i:06}");
        let created_at_ms = 1_728_000_000_000 + (i as u64) * 1000;
        let paths = store.paths_for_compressed(cwd, &id, created_at_ms);

        let header = Entry::header(
            id.clone(),
            cwd_str,
            "p/model".into(),
            SessionEngine::Standard,
            SessionPermission::Full,
            SessionOrigin::root(),
            format!("基准测试会话 #{i}"),
            created_at_ms,
        );
        let mut entries = Vec::with_capacity(11);
        entries.push(header);
        let mut parent = entries[0].id().to_owned();

        for msg_idx in 0..10u64 {
            let body = if i < SEARCH_MATCH_COUNT && msg_idx == 5 {
                format!(
                    "会话 {i} 第 {msg_idx} 条消息包含命中词 {SEARCH_NEEDLE} 以及一些用于模拟真实压缩体积的上下文文本 {}",
                    "上下文内容 ".repeat(24)
                )
            } else {
                format!(
                    "会话 {i} 第 {msg_idx} 条常规对话内容，模拟真实工作区交互与压缩帧大小 {}",
                    "常规消息内容 ".repeat(24)
                )
            };
            let message = if msg_idx % 2 == 0 {
                moc_llm::Message::user_text(body)
            } else {
                moc_llm::Message::assistant_text(body)
            };
            let entry = Entry::from_payload(
                EntryPayload::Message {
                    message,
                    tool: None,
                    finish_reason: None,
                    agent: None,
                    goal: None,
                },
                parent,
                created_at_ms + msg_idx + 1,
            );
            parent = entry.id().to_owned();
            entries.push(entry);
        }

        let file = SessionFile::create_with_header(&paths.transcript, &entries[0])
            .await
            .expect("创建压缩会话文件");
        file.rewrite(&entries).await.expect("写入压缩会话条目");

        if i < ACTIVE_LOCK_COUNT {
            let guard = SessionLockGuard::acquire(paths.lock_file(&id), "bench-external")
                .expect("获取基准测试活动锁");
            locks.push(guard);
        }
    }

    BenchmarkFixture {
        _dir: dir,
        root,
        _locks: locks,
    }
}

async fn measure_with_timer_jitter<F, T>(fut: F) -> (T, Duration, Duration)
where
    F: std::future::Future<Output = T>,
{
    let stop = Arc::new(AtomicBool::new(false));
    let max_jitter_us = Arc::new(AtomicU64::new(0));
    let stop_clone = Arc::clone(&stop);
    let max_jitter_clone = Arc::clone(&max_jitter_us);

    let tick = Duration::from_millis(2);
    let probe = tokio::spawn(async move {
        let mut expected = Instant::now() + tick;
        while !stop_clone.load(Ordering::Relaxed) {
            tokio::time::sleep_until(tokio::time::Instant::from_std(expected)).await;
            let now = Instant::now();
            let jitter = now.saturating_duration_since(expected);
            max_jitter_clone.fetch_max(jitter.as_micros() as u64, Ordering::Relaxed);
            expected = now + tick;
        }
    });

    let started = Instant::now();
    let output = fut.await;
    let elapsed = started.elapsed();

    stop.store(true, Ordering::Relaxed);
    let _ = probe.await;
    let max_jitter = Duration::from_micros(max_jitter_us.load(Ordering::Relaxed));
    (output, elapsed, max_jitter)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "手动运行的 200 会话扫描性能基准"]
async fn benchmark_200_compressed_sessions_with_20_locks() {
    let fixture = build_fixture().await;

    // 1. 冷扫描列表（无 .session-list-v7.json）
    let cold_table = Arc::new(SessionTable::new(&fixture.root, true));
    let (cold_list, cold_elapsed, cold_jitter) = measure_with_timer_jitter(cold_table.list()).await;
    let cold_list = cold_list.expect("冷列表成功");
    assert_eq!(cold_list.len(), SESSION_COUNT);
    assert_eq!(
        cold_list.iter().filter(|s| s.lock.is_some()).count(),
        ACTIVE_LOCK_COUNT
    );

    // 2. 热缓存列表（5 次取均值）
    let (warm_runs, warm_total, warm_jitter) = measure_with_timer_jitter(async {
        let mut count = 0usize;
        for _ in 0..5 {
            let listed = cold_table.list().await.expect("热列表成功");
            assert_eq!(listed.len(), SESSION_COUNT);
            assert_eq!(
                listed.iter().filter(|s| s.lock.is_some()).count(),
                ACTIVE_LOCK_COUNT
            );
            count += 1;
        }
        count
    })
    .await;
    let warm_avg = warm_total / warm_runs as u32;

    // 3. 并发 session_list + session_search（冷缓存）
    let _ = std::fs::remove_file(fixture.root.join(super::LISTING_CACHE));
    let concurrent_table = Arc::new(SessionTable::new(&fixture.root, true));
    let ((lists, searches), concurrent_cold_elapsed, concurrent_cold_jitter) =
        measure_with_timer_jitter(async {
            let list_futs = (0..4).map(|_| {
                let table = Arc::clone(&concurrent_table);
                async move { table.list().await.expect("并发冷列表成功") }
            });
            let search_futs = (0..4).map(|_| {
                let table = Arc::clone(&concurrent_table);
                async move {
                    table
                        .search(SEARCH_NEEDLE, None, SEARCH_MATCH_COUNT)
                        .await
                        .expect("并发冷搜索成功")
                }
            });
            tokio::join!(
                futures_util::future::join_all(list_futs),
                futures_util::future::join_all(search_futs),
            )
        })
        .await;
    for listed in &lists {
        assert_eq!(listed.len(), SESSION_COUNT);
        assert_eq!(
            listed.iter().filter(|s| s.lock.is_some()).count(),
            ACTIVE_LOCK_COUNT
        );
    }
    for (hits, _truncated) in &searches {
        assert_eq!(hits.len(), SEARCH_MATCH_COUNT);
        assert!(
            hits.iter().all(|hit| hit.session.lock.is_some()),
            "命中的前 5 条会话均持有外部锁"
        );
    }

    // 4. 并发 session_list + session_search（热缓存）
    let (_, concurrent_warm_elapsed, concurrent_warm_jitter) = measure_with_timer_jitter(async {
        let list_futs = (0..4).map(|_| {
            let table = Arc::clone(&concurrent_table);
            async move { table.list().await.expect("并发热列表成功") }
        });
        let search_futs = (0..4).map(|_| {
            let table = Arc::clone(&concurrent_table);
            async move {
                table
                    .search(SEARCH_NEEDLE, None, SEARCH_MATCH_COUNT)
                    .await
                    .expect("并发热搜索成功")
            }
        });
        tokio::join!(
            futures_util::future::join_all(list_futs),
            futures_util::future::join_all(search_futs),
        )
    })
    .await;

    eprintln!(
        "\n=== SessionStore Benchmark (200 .jsonl.zst, 20 active .lock) ===\n\
         cold_list:            {:>8.2} ms  (max timer jitter: {:>6.2} ms)\n\
         warm_list (avg x5):   {:>8.2} ms  (max timer jitter: {:>6.2} ms)\n\
         concurrent_cold 4+4:  {:>8.2} ms  (max timer jitter: {:>6.2} ms)\n\
         concurrent_warm 4+4:  {:>8.2} ms  (max timer jitter: {:>6.2} ms)\n",
        cold_elapsed.as_secs_f64() * 1000.0,
        cold_jitter.as_secs_f64() * 1000.0,
        warm_avg.as_secs_f64() * 1000.0,
        warm_jitter.as_secs_f64() * 1000.0,
        concurrent_cold_elapsed.as_secs_f64() * 1000.0,
        concurrent_cold_jitter.as_secs_f64() * 1000.0,
        concurrent_warm_elapsed.as_secs_f64() * 1000.0,
        concurrent_warm_jitter.as_secs_f64() * 1000.0,
    );
}

async fn write_simple_session(
    store: &SessionStore,
    cwd: &Path,
    id: &str,
    created_at_ms: u64,
    title: &str,
    body: &str,
) -> (super::SessionPaths, SessionFile, String) {
    let paths = store.paths_for_compressed(cwd, id, created_at_ms);
    let header = Entry::header(
        id.into(),
        cwd.to_string_lossy().into_owned(),
        "p/model".into(),
        SessionEngine::Standard,
        SessionPermission::Full,
        SessionOrigin::root(),
        title.into(),
        created_at_ms,
    );
    let file = SessionFile::create_with_header(&paths.transcript, &header)
        .await
        .expect("创建会话文件");
    let message = Entry::from_payload(
        EntryPayload::Message {
            message: moc_llm::Message::user_text(body),
            tool: None,
            finish_reason: None,
            agent: None,
            goal: None,
        },
        header.id().into(),
        created_at_ms + 1,
    );
    let msg_id = message.id().to_owned();
    file.append(&message, None).await.expect("追加消息");
    (paths, file, msg_id)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn singleflight_coalesces_concurrent_list_and_search_into_one_scan() {
    let dir = tempfile::tempdir().expect("临时目录");
    let store = SessionStore::new(dir.path());
    let cwd = Path::new("/tmp/singleflight-ws");
    for i in 0..8u64 {
        let body = if i < 2 {
            "包含 singleflight_hit_token 的消息"
        } else {
            "普通会话消息"
        };
        write_simple_session(
            &store,
            cwd,
            &format!("ses_sf_{i:06}"),
            1_728_000_000_000 + i * 1000,
            &format!("会话 {i}"),
            body,
        )
        .await;
    }

    let table = Arc::new(SessionTable::new(dir.path(), true));
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *table.store_test_hooks().scan_gate.lock() = Some((Arc::clone(&started), Arc::clone(&release)));

    let list_handles: Vec<_> = (0..3)
        .map(|_| {
            let table = Arc::clone(&table);
            tokio::spawn(async move { table.list().await.expect("并发列表成功") })
        })
        .collect();
    let search_handles: Vec<_> = (0..3)
        .map(|_| {
            let table = Arc::clone(&table);
            tokio::spawn(async move {
                table
                    .search("singleflight_hit_token", None, 5)
                    .await
                    .expect("并发搜索成功")
            })
        })
        .collect();

    started.notified().await;
    // 等待其他并发调用者挂载到同一在途扫描槽位。
    tokio::time::sleep(Duration::from_millis(25)).await;
    release.notify_one();

    for handle in list_handles {
        assert_eq!(handle.await.unwrap().len(), 8);
    }
    for handle in search_handles {
        let (hits, truncated) = handle.await.unwrap();
        assert_eq!(hits.len(), 2);
        assert!(!truncated);
    }
    assert_eq!(
        table.store_test_hooks().scan_count.load(Ordering::SeqCst),
        1,
        "并发 session_list 与 session_search 必须合并为单次扫描"
    );
}

#[tokio::test]
async fn search_skips_externally_owned_sessions_and_probes_only_matched_hits() {
    let dir = tempfile::tempdir().expect("临时目录");
    let store = SessionStore::new(dir.path());
    let cwd = Path::new("/tmp/search-lock-ws");
    let mut external_guards = Vec::new();

    for i in 0..12u64 {
        let id = format!("ses_srch_{i:04}");
        let is_match = i >= 6; // 6 条命中，其中 3 条由外部 Core 独占。
        let body = if is_match {
            "这里包含 on_demand_probe_needle 关键字"
        } else {
            "无关内容"
        };
        let (paths, _file, _msg_id) = write_simple_session(
            &store,
            cwd,
            &id,
            1_728_000_000_000 + i * 1000,
            &format!("搜索会话 {i}"),
            body,
        )
        .await;
        if i % 2 == 0 {
            external_guards.push(
                SessionLockGuard::acquire(paths.lock_file(&id), "other-tui").expect("获取外部锁"),
            );
        }
    }

    let table = SessionTable::new(dir.path(), true);

    // 1. 零命中搜索：候选列举阶段不得触发任何 .lock 探测。
    table
        .store_test_hooks()
        .lock_probe_count
        .store(0, Ordering::SeqCst);
    let (empty_hits, truncated) = table
        .search("nonexistent_needle_xyz", None, 10)
        .await
        .expect("空结果搜索成功");
    assert!(empty_hits.is_empty());
    assert!(!truncated);
    assert_eq!(
        table
            .store_test_hooks()
            .lock_probe_count
            .load(Ordering::SeqCst),
        0,
        "无命中时不得执行任何 .lock 文件探测"
    );

    // 2. limit=2 的命中搜索：只探测最终命中的 2 条会话，而不是全部 12 条。
    table
        .store_test_hooks()
        .lock_probe_count
        .store(0, Ordering::SeqCst);
    let (hits, truncated) = table
        .search("on_demand_probe_needle", None, 2)
        .await
        .expect("限流搜索成功");
    assert_eq!(hits.len(), 2);
    assert!(truncated);
    assert_eq!(
        table
            .store_test_hooks()
            .lock_probe_count
            .load(Ordering::SeqCst),
        2,
        "搜索只应对最终命中（不超过 limit）探测 .lock"
    );
    assert_eq!(hits[0].session.id, "ses_srch_0011");
    assert_eq!(hits[1].session.id, "ses_srch_0009");
    assert!(hits.iter().all(|hit| hit.session.lock.is_none()));
    drop(external_guards);
    let (hits, _) = table
        .search("on_demand_probe_needle", None, 2)
        .await
        .unwrap();
    assert_eq!(hits[1].session.id, "ses_srch_0010");
}

#[tokio::test]
async fn local_write_lease_short_circuits_disk_lock_probes_while_external_locks_report() {
    let dir = tempfile::tempdir().expect("临时目录");
    let table = SessionTable::new(dir.path(), true);
    let cwd = "/tmp/local-lease-ws";

    let mut ids = Vec::new();
    for i in 0..4 {
        let info = table
            .create(
                cwd,
                "p/model",
                SessionEngine::Standard,
                SessionPermission::Full,
                None,
                SessionOrigin::root(),
                true,
            )
            .await
            .expect("创建会话");
        table
            .append_message(
                &info.id,
                moc_llm::Message::user_text(format!("消息 {i}")),
                None,
                None,
            )
            .await
            .expect("写入消息");
        ids.push(info.id);
    }

    // 前两条持有本实例写租约。
    for id in &ids[0..2] {
        let record = table.get(id).await.expect("获取会话记录");
        table
            .ensure_write_lease(id, &record, "local-tui")
            .await
            .expect("取得本实例写租约");
    }

    // 后两条卸载，其中第 3 条由外部进程锁持有，第 4 条无锁。
    for id in &ids[2..4] {
        table.unload(id).await.expect("卸载会话");
    }
    let ext_paths = SessionStore::new(dir.path())
        .find(&ids[2])
        .await
        .expect("查找路径")
        .expect("会话存在");
    let _ext_guard =
        SessionLockGuard::acquire(ext_paths.lock_file(&ids[2]), "external-webui").expect("外部锁");

    // 1. session_list 路径：跳过 2 条本实例持锁会话的磁盘探测，只探测其余 2 条。
    table
        .store_test_hooks()
        .lock_probe_count
        .store(0, Ordering::SeqCst);
    let listed = table.list().await.expect("列出会话");
    assert_eq!(listed.len(), 4);
    assert_eq!(
        table
            .store_test_hooks()
            .lock_probe_count
            .load(Ordering::SeqCst),
        2,
        "本实例持有的写租约必须从内存短路，不触发磁盘 .lock 探测"
    );
    for info in &listed {
        if info.id == ids[2] {
            assert_eq!(
                info.lock.as_ref().map(|lock| lock.frontend.as_str()),
                Some("external-webui"),
                "跨进程外部锁必须准确上报"
            );
        } else {
            assert!(info.lock.is_none(), "本实例持锁或未锁会话不得上报外部锁");
        }
    }

    // 2. maintenance 路径：同样跳过内存已加载/持锁的 2 条会话，只探测其余 2 条并正确保护 3 条会话。
    table
        .store_test_hooks()
        .lock_probe_count
        .store(0, Ordering::SeqCst);
    let policy = crate::config::RetentionConfig {
        enabled: true,
        artifacts_days: 0,
        logs_days: 0,
    };
    let report = table.maintenance(&policy, false).await.expect("维护预览");
    assert_eq!(
        table
            .store_test_hooks()
            .lock_probe_count
            .load(Ordering::SeqCst),
        2,
        "maintenance 只应探测未在内存中持有的会话锁"
    );
    assert_eq!(
        report.protected, 3,
        "2 条本实例会话 + 1 条外部持锁会话受保护"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_cache_writer_is_non_blocking_serialized_and_monotonic() {
    let dir = tempfile::tempdir().expect("临时目录");
    let store = SessionStore::new(dir.path());
    let cwd = Path::new("/tmp/bg-cache-ws");
    let (paths, file, mut parent_id) = write_simple_session(
        &store,
        cwd,
        "ses_bgcache0001",
        1_728_000_000_000,
        "初始标题_v1",
        "第一条消息",
    )
    .await;

    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *store.test_hooks().cache_write_gate.lock() =
        Some((Arc::clone(&started), Arc::clone(&release)));

    // 第一次扫描在后台写回被门闸暂停时也应立即返回。
    let first = tokio::time::timeout(Duration::from_secs(2), store.list())
        .await
        .expect("list 不得阻塞在后台缓存写回上")
        .expect("首次列表成功");
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].title, "初始标题_v1");

    // 确认后台写回确实已启动并正停留在门闸处。
    started.notified().await;

    // 在第 1 次写回未完成期间连续修改标题并触发新扫描，队列中应只保留最新快照。
    for (idx, title) in [(2u64, "更新标题_v2"), (3u64, "最新标题_v3")] {
        let change = Entry::from_payload(
            EntryPayload::TitleChange {
                title: title.into(),
                provisional: false,
                automatic: false,
            },
            parent_id,
            1_728_000_000_000 + idx * 10,
        );
        parent_id = change.id().to_owned();
        file.append(&change, None).await.expect("追加标题变更");
        let listed = store.list().await.expect("后续列表成功");
        assert_eq!(listed[0].title, title);
    }

    // 放行第 1 次写回并等待后台队列排空。
    release.notify_one();
    store.flush_listing_cache().await;

    assert_eq!(
        store
            .test_hooks()
            .max_concurrent_cache_writes
            .load(Ordering::SeqCst),
        1,
        "后台缓存写回必须严格串行执行"
    );
    let persisted = super::read_listing_cache(&dir.path().join(super::LISTING_CACHE));
    let (_, cached_entry) = persisted
        .get(&paths.transcript)
        .expect("缓存中应存在该会话");
    assert_eq!(
        cached_entry.as_ref().expect("缓存条目存在").info.title,
        "最新标题_v3",
        "落盘缓存必须是最新快照，绝不可被旧扫描覆盖"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn singleflight_reruns_after_mutation_epoch_advances() {
    let dir = tempfile::tempdir().expect("临时目录");
    let store = Arc::new(SessionStore::new(dir.path()));
    let cwd = Path::new("/tmp/epoch-ws");
    let (paths, file, parent_id) = write_simple_session(
        &store,
        cwd,
        "ses_epoch00001",
        1_728_000_000_000,
        "初始标题_v1",
        "第一条消息",
    )
    .await;

    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *store.test_hooks().scan_gate.lock() = Some((Arc::clone(&started), Arc::clone(&release)));

    // 1. 先启动旧扫描（采样 epoch = 0）并停在门闸处。
    let first_store = Arc::clone(&store);
    let first = tokio::spawn(async move { first_store.list().await.expect("首次扫描成功") });
    started.notified().await;

    // 2. 在途期间追加新标题并写入列表缓存，推动 mutation_epoch 前进。
    let change = Entry::from_payload(
        EntryPayload::TitleChange {
            title: "最新标题_v2".into(),
            provisional: false,
            automatic: false,
        },
        parent_id,
        1_728_000_000_050,
    );
    file.append(&change, None).await.expect("追加标题变更");
    let revision = crate::hashline::SnapshotId::from_metadata(
        &std::fs::metadata(&paths.transcript).expect("读取 transcript 元数据"),
    );
    let (mut listing, _) = super::read_session_info_sync(&paths.transcript)
        .expect("读取会话摘要")
        .expect("摘要存在");
    assert_eq!(listing.info.title, "最新标题_v2");
    listing.agent_message = None;
    store.cache_listing(&paths.transcript, revision, Some(listing));

    // 3. 写后发起的扫描不得直接挂载到 epoch 落后的旧扫描，也应等待旧扫描收尾后再启动第二轮。
    let second_store = Arc::clone(&store);
    let second = tokio::spawn(async move { second_store.list().await.expect("写后扫描成功") });
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert_eq!(
        store.test_hooks().scan_count.load(Ordering::SeqCst),
        1,
        "等待旧扫描收尾期间不得并发叠加第二轮扫描"
    );

    release.notify_one();
    let _ = first.await.unwrap();
    let second_list = second.await.unwrap();
    assert_eq!(second_list.len(), 1);
    assert_eq!(second_list[0].title, "最新标题_v2");
    assert_eq!(
        store.test_hooks().scan_count.load(Ordering::SeqCst),
        2,
        "写后读必须在旧扫描收尾后补跑一轮新扫描"
    );
}
