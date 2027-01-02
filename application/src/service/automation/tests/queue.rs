//! 重复触发、排队、限流和执行次数

use super::*;

#[tokio::test]
async fn manual_run_while_running_is_refused_when_the_task_skips_overlaps() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![wait("w", 1)]))
        .await
        .unwrap();
    assert_eq!(fixture.service.run_now(SERVER, &task.id).await.unwrap(), RunNowOutcome::Started);
    assert_eq!(
        fixture.service.run_now(SERVER, &task.id).await.unwrap_err(),
        AutomationServiceError::TaskRunning
    );
    let viewed = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert!(!viewed.can_enqueue);
    assert_eq!(viewed.running.unwrap().queued, 0);
    // 用户自己点的，不记未执行
    fixture.settle(&task.id).await;
    let skipped = fixture
        .service
        .skipped_triggers(SERVER, &task.id, None, 10)
        .await
        .unwrap();
    assert!(skipped.items.is_empty());
}

#[tokio::test]
async fn manual_runs_queue_behind_the_active_one_and_can_be_removed() {
    let fixture = Fixture::new(false).await;
    let mut queued = draft(vec![wait("w", 1)]);
    queued.settings.when_running = WhenRunning::Queue;
    queued.settings.queue_limit = 2;
    let task = fixture.service.create(queued).await.unwrap();
    assert!(task.can_enqueue);

    assert_eq!(fixture.service.run_now(SERVER, &task.id).await.unwrap(), RunNowOutcome::Started);
    assert_eq!(fixture.service.run_now(SERVER, &task.id).await.unwrap(), RunNowOutcome::Queued);
    assert_eq!(fixture.service.run_now(SERVER, &task.id).await.unwrap(), RunNowOutcome::Queued);
    // 和界面一致：排队满了不能再排
    assert_eq!(
        fixture.service.run_now(SERVER, &task.id).await.unwrap_err(),
        AutomationServiceError::QueueFull
    );

    let active = fixture.service.active_runs(SERVER, &task.id).await.unwrap();
    assert_eq!(active.len(), 3);
    assert_eq!(active[0].status, RunStatus::Running);
    assert_eq!(active[1].status, RunStatus::Queued);
    let viewed = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(viewed.running.unwrap().queued, 2);
    assert!(!viewed.can_enqueue);

    // 正在执行时不能删除
    assert_eq!(
        fixture
            .service
            .delete(SERVER, &task.id, None)
            .await
            .unwrap_err(),
        AutomationServiceError::TaskRunning
    );

    fixture
        .service
        .dequeue(SERVER, &task.id, DequeueTarget::Runs(vec![active[2].id.clone()]))
        .await
        .unwrap();
    fixture.settle(&task.id).await;

    let page = fixture
        .service
        .task_runs(SERVER, &task.id, None, 10)
        .await
        .unwrap();
    assert_eq!(page.runs.len(), 2, "the removed run leaves no record");
    assert!(
        page.runs
            .iter()
            .all(|run| run.status == RunStatus::Succeeded)
    );
    assert!(page.runs.iter().any(|run| run.queued_at.is_some()));
}

#[tokio::test]
async fn automatic_triggers_while_running_are_skipped_and_noticed_once() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![wait("w", 3600)]))
        .await
        .unwrap();
    let mut notices = fixture.notices();

    assert_eq!(
        fixture
            .service
            .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
            .await
            .unwrap(),
        Accepted::Started
    );
    assert_eq!(
        fixture
            .service
            .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
            .await
            .unwrap(),
        Accepted::Skipped
    );
    assert_eq!(
        fixture
            .service
            .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
            .await
            .unwrap(),
        Accepted::Skipped
    );

    let viewed = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(viewed.skipped_unseen, 2);
    assert_eq!(viewed.run_count, 1);
    let skips = fixture
        .service
        .skipped_triggers(SERVER, &task.id, None, 10)
        .await
        .unwrap();
    assert_eq!(skips.items.len(), 2);
    assert_eq!(skips.items[0].reason, SkipReason::Running);

    // 只在第一次没执行时提醒
    assert!(matches!(notices.try_recv(), Ok(AutomationNotice::Skipped { .. })));
    assert!(notices.try_recv().is_err());

    fixture
        .service
        .mark_skipped_seen(SERVER, &task.id)
        .await
        .unwrap();
    let viewed = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(viewed.skipped_unseen, 0);

    fixture.cancel_current(&task.id).await;
    fixture.settle(&task.id).await;
}

#[tokio::test]
async fn queue_limit_and_rate_limit_apply_to_automatic_triggers() {
    let fixture = Fixture::new(false).await;
    let mut queued = draft(vec![wait("w", 3600)]);
    queued.settings.when_running = WhenRunning::Queue;
    queued.settings.queue_limit = 1;
    queued.settings.rate_limit_per_minute = 3;
    let task = fixture.service.create(queued).await.unwrap();

    let mut results = Vec::new();
    for _ in 0..4 {
        results.push(
            fixture
                .service
                .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
                .await
                .unwrap(),
        );
    }
    assert_eq!(
        results,
        vec![Accepted::Started, Accepted::Queued, Accepted::Skipped, Accepted::Skipped]
    );

    let skips = fixture
        .service
        .skipped_triggers(SERVER, &task.id, None, 10)
        .await
        .unwrap();
    let reasons: Vec<_> = skips
        .items
        .iter()
        .rev()
        .map(|skip| (skip.reason, skip.limit))
        .collect();
    // 第三次排队已满；第四次时 60 秒内已接受 2 次，没到 3 次，仍是排队已满
    assert_eq!(
        reasons,
        vec![(SkipReason::QueueFull, Some(1)), (SkipReason::QueueFull, Some(1))]
    );

    // 停用时排队的移出，正在执行的继续
    fixture
        .service
        .set_enabled(SERVER, &task.id, false)
        .await
        .unwrap();
    assert_eq!(
        fixture
            .service
            .active_runs(SERVER, &task.id)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        fixture
            .service
            .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
            .await
            .unwrap(),
        Accepted::Ignored
    );
    fixture.cancel_current(&task.id).await;
    fixture.settle(&task.id).await;
}

#[tokio::test]
async fn rate_limit_skips_triggers_beyond_the_per_minute_limit() {
    let fixture = Fixture::new(false).await;
    let mut quick = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    quick.settings.rate_limit_per_minute = 2;
    let task = fixture.service.create(quick).await.unwrap();

    for expected in [Accepted::Started, Accepted::Started, Accepted::Skipped] {
        assert_eq!(
            fixture
                .service
                .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
                .await
                .unwrap(),
            expected
        );
        fixture.settle(&task.id).await;
    }
    let skips = fixture
        .service
        .skipped_triggers(SERVER, &task.id, None, 10)
        .await
        .unwrap();
    assert_eq!(skips.items[0].reason, SkipReason::RateLimit);
    assert_eq!(skips.items[0].limit, Some(2));

    // 手动执行不受次数保护
    assert_eq!(fixture.service.run_now(SERVER, &task.id).await.unwrap(), RunNowOutcome::Started);
    fixture.settle(&task.id).await;
}

#[tokio::test]
async fn reaching_max_runs_disables_the_task() {
    let fixture = Fixture::new(false).await;
    let mut limited = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    limited.settings.max_runs = Some(2);
    let task = fixture.service.create(limited).await.unwrap();

    for _ in 0..2 {
        fixture
            .service
            .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
            .await
            .unwrap();
        fixture.settle(&task.id).await;
    }
    let viewed = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert!(!viewed.draft.enabled);
    assert_eq!(viewed.run_count, 2);
    assert!(viewed.next_run_at.is_none());
    assert!(!task_entries(&fixture.dir).await[0].enabled);

    // 重新启用后重新计数
    let viewed = fixture
        .service
        .set_enabled(SERVER, &task.id, true)
        .await
        .unwrap();
    assert_eq!(viewed.run_count, 0);
}

#[tokio::test]
async fn re_enabling_the_file_while_the_app_is_closed_recounts() {
    let fixture = Fixture::new(false).await;
    let mut limited = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    limited.settings.max_runs = Some(1);
    let task = fixture.service.create(limited).await.unwrap();
    fixture
        .service
        .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
        .await
        .unwrap();
    fixture.settle(&task.id).await;
    assert!(!task_entries(&fixture.dir).await[0].enabled, "用完次数自动停用");

    // 软件关着时在外面改回启用，再打开软件
    fixture.forget(&task.id).await;
    fixture
        .edit_file(&task.id, |entry| entry.enabled = true)
        .await;
    fixture.reload().await;
    assert_eq!(fixture.run_count(&task.id).await, 0, "停用改成启用要重新计数");
    assert_eq!(
        fixture
            .service
            .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
            .await
            .unwrap(),
        Accepted::Started
    );
    fixture.settle(&task.id).await;

    // 关着时改了总执行次数：也重新计数
    fixture.forget(&task.id).await;
    fixture
        .edit_file(&task.id, |entry| {
            entry.enabled = true;
            entry.settings.max_runs = Some(3);
        })
        .await;
    fixture.reload().await;
    assert_eq!(fixture.run_count(&task.id).await, 0);
}

/// 用完次数到真正停用之间（这时没拿锁），任务可能已经被改过：清零过、或者磁盘上是外面刚改的
/// 新规则，就不再按旧的决定停用。
#[tokio::test]
async fn disabling_after_max_runs_respects_later_changes() {
    let fixture = Fixture::new(false).await;
    let mut limited = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    limited.settings.max_runs = Some(1);
    let task = fixture.service.create(limited.clone()).await.unwrap();
    let task_key = key(&task.id);
    let counter = fixture.service.run_counter(&task_key);

    // 在软件里把次数改大了（清零）
    let epoch = counter.epoch();
    let mut raised = limited;
    raised.settings.max_runs = Some(5);
    fixture
        .service
        .update(SERVER, &task.id, raised, None)
        .await
        .unwrap();
    fixture.service.auto_disable(&task_key, epoch).await;
    assert!(task_entries(&fixture.dir).await[0].enabled);

    // 外面改大了次数、还没读到：先读到（清零）再判断，不停用
    let epoch = counter.epoch();
    fixture
        .edit_file(&task.id, |entry| entry.settings.max_runs = Some(9))
        .await;
    fixture.service.auto_disable(&task_key, epoch).await;
    let entries = task_entries(&fixture.dir).await;
    assert!(entries[0].enabled);
    assert_eq!(entries[0].settings.max_runs, Some(9));

    // 外面只改了名字：读到以后规则没变、次数还是用完的，照样停用，名字留着
    let epoch = counter.epoch();
    fixture
        .edit_file(&task.id, |entry| entry.name = "外面改的".into())
        .await;
    fixture.service.auto_disable(&task_key, epoch).await;
    let entries = task_entries(&fixture.dir).await;
    assert!(!entries[0].enabled);
    assert_eq!(entries[0].name, "外面改的");
}

/// 按开始执行的方式记一次（执行记录和次数一起写，见 `commit_start`），`epoch` 是开始时的清零代号。
async fn count_started(
    fixture: &Fixture,
    task_id: &str,
    counter: &Arc<super::super::RunCounter>,
    epoch: u64,
) {
    let database = sealantern_feature::server::open_instance_database(&fixture.dir)
        .await
        .unwrap();
    let run = super::super::engine::new_run(
        task_id,
        "任务",
        schedule_trigger(),
        super::super::engine::record_time(),
        false,
    );
    let count = super::super::engine::CountTicket { counter: counter.clone(), epoch };
    assert_eq!(
        fixture
            .service
            .commit_start(&database, &run, Some(&count))
            .await,
        super::super::engine::StartOutcome::Started
    );
}

/// 开始执行时内存里先加，数据库里的 +1 后到：中间清零过的话，这一次算清零之前的，不加到
/// 清零之后（不然重启后次数多一次，少跑一次）。
#[tokio::test]
async fn a_count_from_before_a_reset_is_not_added_after_it() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    let counter = fixture.service.run_counter(&key(&task.id));
    let started_at = counter.epoch();

    let mut limited = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    limited.settings.max_runs = Some(3);
    fixture
        .service
        .update(SERVER, &task.id, limited, None)
        .await
        .unwrap();
    count_started(&fixture, &task.id, &counter, started_at).await;
    assert_eq!(fixture.run_count(&task.id).await, 0);

    // 清零之后开始的照常算
    count_started(&fixture, &task.id, &counter, counter.epoch()).await;
    assert_eq!(fixture.run_count(&task.id).await, 1);
}

/// 在软件里删除后，万一还有没写进数据库的 +1，也不会把删掉的计数重新建出来；
/// 这个任务的计数器也收掉，不会越删越多。
#[tokio::test]
async fn a_late_count_does_not_bring_back_a_deleted_task() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    fixture
        .service
        .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
        .await
        .unwrap();
    // 触发返回时这一次已经记上了
    assert_eq!(fixture.run_count(&task.id).await, 1);
    fixture.settle(&task.id).await;

    let counter = fixture.service.run_counter(&key(&task.id));
    let started_at = counter.epoch();
    fixture
        .service
        .delete(SERVER, &task.id, None)
        .await
        .unwrap();
    assert!(
        !fixture
            .service
            .run_counters
            .lock()
            .unwrap()
            .contains_key(&key(&task.id))
    );
    count_started(&fixture, &task.id, &counter, started_at).await;
    let database = sealantern_feature::server::open_instance_database(&fixture.dir)
        .await
        .unwrap();
    assert_eq!(
        sealantern_feature::server::automation::store::counters(&database, &task.id)
            .await
            .unwrap(),
        sealantern_feature::server::automation::TaskCounters::default()
    );
}

#[tokio::test]
async fn a_task_file_put_back_keeps_its_count_unless_it_was_re_enabled() {
    let fixture = Fixture::new(false).await;
    let mut limited = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    limited.settings.max_runs = Some(5);
    let task = fixture.service.create(limited).await.unwrap();
    fixture
        .service
        .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
        .await
        .unwrap();
    fixture.settle(&task.id).await;
    fixture.reload().await;
    assert_eq!(fixture.run_count(&task.id).await, 1);

    let path = fixture
        .service
        .runtime
        .lock()
        .await
        .tasks
        .get(&key(&task.id))
        .unwrap()
        .file
        .path
        .clone();
    /// 把任务文件移走（读一次，任务不见了），再放回 `text`（再读一次）。
    async fn move_away_and_back(fixture: &Fixture, task_id: &str, path: &Path, text: String) {
        std::fs::remove_file(path).unwrap();
        fixture.reload().await;
        assert_eq!(fixture.service.get(SERVER, task_id).await.unwrap(), None);
        std::fs::write(path, text).unwrap();
        fixture.reload().await;
    }

    // 启用着移走又放回：同一个任务，次数接着算
    let text = std::fs::read_to_string(&path).unwrap();
    move_away_and_back(&fixture, &task.id, &path, text).await;
    assert_eq!(fixture.run_count(&task.id).await, 1);

    // 停用着移走、放回来的是停用的：也不清零
    fixture
        .service
        .set_enabled(SERVER, &task.id, false)
        .await
        .unwrap();
    let disabled = std::fs::read_to_string(&path).unwrap();
    move_away_and_back(&fixture, &task.id, &path, disabled.clone()).await;
    assert_eq!(fixture.run_count(&task.id).await, 1);

    // 停用着移走、放回来时改成了启用：和在软件里重新启用一样清零
    let enabled = disabled.replace("enabled: false\n", "");
    assert_ne!(enabled, disabled);
    move_away_and_back(&fixture, &task.id, &path, enabled).await;
    assert!(
        fixture
            .service
            .get(SERVER, &task.id)
            .await
            .unwrap()
            .unwrap()
            .draft
            .enabled
    );
    assert_eq!(fixture.run_count(&task.id).await, 0);
}

/// 用完次数自动停用后，在文件里改回启用：和在软件里重新启用一样重新计数，触发照常执行。
#[tokio::test]
async fn re_enabling_in_the_file_restarts_the_count() {
    let fixture = Fixture::new(false).await;
    let mut once = draft(vec![wait("w", 1)]);
    once.settings.max_runs = Some(1);
    let task = fixture.service.create(once).await.unwrap();
    let task_key = key(&task.id);
    let auto = || {
        fixture
            .service
            .trigger(&task_key, schedule_trigger(), TriggerMode::Auto, None)
    };
    assert_eq!(auto().await.unwrap(), Accepted::Started);
    fixture.settle(&task.id).await;
    let path = task_store::tasks_dir(&fixture.dir).join("每日公告.yaml");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("enabled: false"), "{text}");

    std::fs::write(&path, text.replace("enabled: false\n", "")).unwrap();
    fixture.service.reload_all().await.unwrap();
    let viewed = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert!(viewed.draft.enabled);
    assert_eq!(viewed.run_count, 0);
    assert_eq!(auto().await.unwrap(), Accepted::Started);
}

/// 总执行次数只记开始执行的；排队的占名额，移出队列后名额空出来，实际执行次数等于设定（问题 8）。
#[tokio::test]
async fn queued_runs_hold_quota_until_they_start_or_leave() {
    let fixture = Fixture::new(false).await;
    let mut limited = draft(vec![wait("w", 3600)]);
    limited.settings.max_runs = Some(3);
    limited.settings.when_running = WhenRunning::Queue;
    let task = fixture.service.create(limited).await.unwrap();
    let task_key = key(&task.id);
    let auto = || {
        fixture
            .service
            .trigger(&task_key, schedule_trigger(), TriggerMode::Auto, None)
    };

    assert_eq!(auto().await.unwrap(), Accepted::Started);
    fixture.first_step_started(&task.id).await;
    assert_eq!(auto().await.unwrap(), Accepted::Queued);
    // 排队的移出：名额空出来，任务还是启用的
    fixture
        .service
        .dequeue(SERVER, &task.id, DequeueTarget::All)
        .await
        .unwrap();
    assert_eq!(auto().await.unwrap(), Accepted::Queued);
    let viewed = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert!(viewed.draft.enabled);
    assert_eq!(viewed.run_count, 1, "排队的不计数");
    // 第三个名额：接受后自动停用，排队的照样执行
    assert_eq!(auto().await.unwrap(), Accepted::Queued);
    let viewed = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert!(!viewed.draft.enabled);
    assert_eq!(auto().await.unwrap(), Accepted::Ignored);

    // 正在执行的一个个取消，排队的随后开始；不按固定间隔取消，机器忙时也不会漏掉
    for _ in 0..500 {
        let active = fixture.service.active_runs(SERVER, &task.id).await.unwrap();
        if active.is_empty() {
            break;
        }
        if let Some(run) = active.iter().find(|run| run.status == RunStatus::Running) {
            let _ = fixture.service.cancel(SERVER, &task.id, &run.id).await;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    fixture.settle(&task.id).await;
    let page = fixture
        .service
        .task_runs(SERVER, &task.id, None, 10)
        .await
        .unwrap();
    assert_eq!(page.runs.len(), 3, "实际执行次数等于设定");
    let viewed = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(viewed.run_count, 3);
}
