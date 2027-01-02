//! 计划时间的状态：退出或数据库出错后不重复、不丢失

use super::*;

const PLANNED_AWAY: &str = "ALTER TABLE automation_planned RENAME TO automation_planned_away";

const PLANNED_BACK: &str = "ALTER TABLE automation_planned_away RENAME TO automation_planned";

/// 像软件重新启动那样：内存里的任务清掉，从任务文件和数据库重新读。
async fn reopen(fixture: &Fixture) {
    fixture.service.runtime.lock().await.tasks.clear();
    fixture.service.reload_all().await.unwrap();
}

/// 补跑用完总执行次数、自动停用：同一批错过的照样记下，检查到的时间点清掉。软件关着时在
/// 文件里重新启用（哪怕检查到的时间点还没来得及清掉），从那时算起：停用期间的不补跑、
/// 不记错过，次数重新算。
#[tokio::test]
async fn auto_disabling_during_catch_up_keeps_the_missed_and_starts_over_when_re_enabled() {
    let fixture = Fixture::new(false).await;
    let settings = AutomationSettings {
        catch_up: true,
        catch_up_limit: 1,
        max_runs: Some(1),
        ..AutomationSettings::default()
    };
    let (task_id, base) = restart_after_gap(&fixture, settings).await;
    let minute = |m: i64| base + chrono::Duration::minutes(m);
    // 第 1–5 分钟都晚了一分钟以上：补跑第 5 分钟（用完次数，停用），1–4 记错过
    fixture
        .service
        .fire_due(minute(5) + chrono::Duration::seconds(70))
        .await;
    fixture.due_settled().await;
    fixture.settle(&task_id).await;
    let runs = all_runs(&fixture, &task_id).await;
    let missed: Vec<_> = runs
        .iter()
        .filter(|run| run.status == RunStatus::Missed)
        .collect();
    assert_eq!(missed.len(), 1, "{runs:#?}");
    assert_eq!(missed_times(missed[0]), (1..=4).map(minute).collect::<Vec<_>>());
    let executed: Vec<_> = runs
        .iter()
        .filter_map(|run| (run.status != RunStatus::Missed).then_some(run.trigger.planned_at))
        .collect();
    assert_eq!(executed, vec![Some(minute(5))]);
    assert!(!task_entries(&fixture.dir).await[0].enabled);
    // 因次数用完停用（不是用户停用）：进度留着，已经占了名额、没开始的退出后还要处理
    assert_eq!(
        saved_checkpoint(&fixture, &task_id).await,
        Some(minute(5) + chrono::Duration::seconds(70))
    );

    // 关着软件时在文件里改回启用（检查到的时间点还在）
    fixture
        .edit_file(&task_id, |entry| entry.enabled = true)
        .await;
    reopen(&fixture).await;
    assert_eq!(fixture.run_count(&task_id).await, 0);
    fixture
        .service
        .fire_due(chrono::Utc::now() + chrono::Duration::seconds(2))
        .await;
    fixture.due_settled().await;
    fixture.settle(&task_id).await;
    let after = all_runs(&fixture, &task_id).await;
    assert_eq!(
        after
            .iter()
            .filter(|run| run.status == RunStatus::Missed)
            .count(),
        1,
        "停用期间的不记错过：{after:#?}"
    );
    assert!(
        after
            .iter()
            .all(|run| run.trigger.scheduled_at.is_none_or(|at| at == minute(5))),
        "停用期间的不补跑：{after:#?}"
    );
}

/// 只保留最近 1 条记录：排队补跑的都执行完、记录被裁掉，在下一次到期前重新启动，已经执行过的
/// 计划时间不会再执行（逐个计划时间核对实际发出的命令）。
#[tokio::test]
async fn trimmed_history_does_not_bring_back_finished_queue_runs() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let settings = AutomationSettings {
        catch_up: true,
        catch_up_limit: 3,
        when_running: WhenRunning::Queue,
        keep_runs: Some(1),
        ..AutomationSettings::default()
    };
    let (task_id, base) = restart_after_gap_with(
        &fixture,
        settings,
        vec![command("a1", "say hi", WhenUnmet::Skip), wait("w", 1)],
    )
    .await;
    let minute = |m: i64| base + chrono::Duration::minutes(m);
    let now = minute(3) + chrono::Duration::seconds(70);
    fixture.service.fire_due(now).await;
    fixture.due_settled().await;
    fixture.settle(&task_id).await;
    assert_eq!(all_runs(&fixture, &task_id).await.len(), 1);
    // 第 1–3 分钟补跑，第 4 分钟晚 10 秒照常触发，都排在第一次后面
    let sent = fixture.host().sent_per_planned();
    for m in 1..=4 {
        assert_eq!(sent.get(&(task_id.clone(), minute(m))), Some(&1), "minute {m}: {sent:?}");
    }

    reopen(&fixture).await;
    fixture
        .service
        .fire_due(now + chrono::Duration::seconds(10))
        .await;
    fixture.due_settled().await;
    fixture.settle(&task_id).await;
    assert_eq!(fixture.host().sent_per_planned(), sent);
    assert_eq!(fixture.host().commands().len(), 4);
}

/// 队列满时没执行的（已经记了未执行）：前面还有排队的时候软件退出，重新启动后它不会再执行、
/// 也不会再记一次；退出时还在排队、没开始的按规则重算（这里不补跑，记成错过）。
#[tokio::test]
async fn a_skipped_time_is_not_redone_when_an_earlier_one_was_still_queued() {
    let root = temp_root("queue-full");
    let _cleanup = TempRoot(root.clone());
    let settings = AutomationSettings {
        when_running: WhenRunning::Queue,
        queue_limit: 1,
        ..AutomationSettings::default()
    };
    let actions = vec![command("a1", "say hi", WhenUnmet::Skip), wait("w", 30)];
    let (first, task_id, base) = exit_scenario(&root, settings, actions).await;
    let minute = |m: i64| base + chrono::Duration::minutes(m);
    let five = chrono::Duration::seconds(5);
    first.service.fire_due(minute(1) + five).await;
    first.service.fire_due(minute(2) + five).await;
    first.service.fire_due(minute(3) + five).await;
    let skips = first
        .service
        .skipped_triggers(SERVER, &task_id, None, 10)
        .await
        .unwrap()
        .items;
    assert_eq!(skips.len(), 1);
    assert_eq!(skips[0].reason, SkipReason::QueueFull);
    assert_eq!(skips[0].trigger.planned_at, Some(minute(3)));
    // 突然退出：第 1 分钟还在执行，第 2 分钟在排队
    let first_sent = first.host().sent_per_planned();
    std::mem::forget(first);

    // 第 4 分钟之前重新启动：第 2 分钟晚了一分钟以上
    let second = restarted(&root).await;
    second
        .service
        .fire_due(minute(3) + chrono::Duration::seconds(30))
        .await;
    second.due_settled().await;
    second.settle(&task_id).await;
    assert!(second.host().commands().is_empty());
    assert_eq!(first_sent.get(&(task_id.clone(), minute(1))), Some(&1));
    let runs = all_runs(&second, &task_id).await;
    let missed: Vec<_> = runs
        .iter()
        .filter(|run| run.status == RunStatus::Missed)
        .collect();
    assert_eq!(missed.len(), 1, "{runs:#?}");
    assert_eq!(missed_times(missed[0]), vec![minute(2)]);
    assert!(
        runs.iter()
            .all(|run| run.trigger.planned_at != Some(minute(3)))
    );
    assert_eq!(
        second
            .service
            .skipped_triggers(SERVER, &task_id, None, 10)
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    let database = sealantern_feature::server::open_instance_database(&second.dir)
        .await
        .unwrap();
    assert!(
        sealantern_feature::server::automation::store::saved_progress(&database, &task_id)
            .await
            .unwrap()
            .is_none_or(|saved| saved.pending.is_empty())
    );
}

/// 用户从队列里移出的：永久取消，移出后马上退出、重新启动也不会再执行；没被移出、随退出丢掉
/// 的排队按规则重算（这里补跑）。
#[tokio::test]
async fn a_removed_queue_run_stays_removed_after_a_restart() {
    let root = temp_root("dequeue");
    let _cleanup = TempRoot(root.clone());
    let settings = AutomationSettings {
        when_running: WhenRunning::Queue,
        queue_limit: 5,
        catch_up: true,
        catch_up_limit: 5,
        ..AutomationSettings::default()
    };
    let actions = vec![command("a1", "say hi", WhenUnmet::Skip), wait("w", 30)];
    let (first, task_id, base) = exit_scenario(&root, settings, actions).await;
    let minute = |m: i64| base + chrono::Duration::minutes(m);
    let five = chrono::Duration::seconds(5);
    for m in 1..=3 {
        first.service.fire_due(minute(m) + five).await;
    }
    let queued = first.service.active_runs(SERVER, &task_id).await.unwrap();
    assert_eq!(queued.len(), 3);
    let second_minute = queued
        .iter()
        .find(|run| run.trigger.planned_at == Some(minute(2)))
        .unwrap()
        .id
        .clone();
    first
        .service
        .dequeue(SERVER, &task_id, DequeueTarget::Runs(vec![second_minute]))
        .await
        .unwrap();
    let first_sent = first.host().sent_per_planned();
    std::mem::forget(first);

    // 第 4 分钟之前重新启动：第 3 分钟晚不到一分钟，照常触发
    let second = restarted(&root).await;
    second
        .service
        .fire_due(minute(3) + chrono::Duration::seconds(30))
        .await;
    second.due_settled().await;
    commands_reach(&second, 1).await;
    second.cancel_current(&task_id).await;
    second.settle(&task_id).await;
    let sent = second.host().sent_per_planned();
    assert_eq!(first_sent.get(&(task_id.clone(), minute(1))), Some(&1));
    assert_eq!(sent.get(&(task_id.clone(), minute(3))), Some(&1), "{sent:?}");
    assert_eq!(sent.get(&(task_id.clone(), minute(2))), None, "{sent:?}");
    assert_eq!(second.host().commands().len(), 1);
    let runs = all_runs(&second, &task_id).await;
    assert!(runs.iter().all(|run| run.status != RunStatus::Missed), "{runs:#?}");
}

/// 总执行次数 1 次：开始执行时执行记录、次数、计划时间一起记下，记下之后才发命令。发命令前后
/// 软件退出（处理进度还没写）：重新启动后这次记成中断、次数已经用了，不会再发（用户定：结果
/// 不确定的不重来），也不会当成错过。
#[tokio::test]
async fn a_start_is_recorded_before_its_command_and_is_not_redone() {
    let root = temp_root("start-window");
    let _cleanup = TempRoot(root.clone());
    let settings = AutomationSettings {
        catch_up: true,
        catch_up_limit: 1,
        max_runs: Some(1),
        ..AutomationSettings::default()
    };
    let (first, task_id, base) =
        exit_scenario(&root, settings, vec![command("a1", "say hi", WhenUnmet::Skip)]).await;
    let minute = |m: i64| base + chrono::Duration::minutes(m);
    first
        .host()
        .command_hangs
        .store(true, std::sync::atomic::Ordering::Relaxed);
    // 拿着 `sync_lock`：用完次数后的自动停用、处理进度都卡在后面，像在这时退出
    let hold = first.service.sync_lock.lock().await;
    let service = first.service.clone();
    let at = minute(1) + chrono::Duration::seconds(5);
    let due = tokio::spawn(async move { service.fire_due(at).await });
    commands_reach(&first, 1).await;
    let database = sealantern_feature::server::open_instance_database(&first.dir)
        .await
        .unwrap();
    let started = all_runs(&first, &task_id).await;
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].trigger.planned_at, Some(minute(1)));
    assert_eq!(
        sealantern_feature::server::automation::store::counters(&database, &task_id)
            .await
            .unwrap()
            .run_count,
        1
    );
    assert_eq!(saved_checkpoint(&first, &task_id).await, Some(base));
    due.abort();
    drop(hold);
    std::mem::forget(first);

    let second = restarted(&root).await;
    second
        .service
        .fire_due(minute(2) + chrono::Duration::seconds(70))
        .await;
    second.due_settled().await;
    second.settle(&task_id).await;
    assert!(second.host().commands().is_empty());
    let runs = all_runs(&second, &task_id).await;
    let interrupted: Vec<_> = runs
        .iter()
        .filter(|run| run.status == RunStatus::Interrupted)
        .collect();
    assert_eq!(interrupted.len(), 1, "{runs:#?}");
    assert_eq!(interrupted[0].trigger.planned_at, Some(minute(1)));
    // 第 1 分钟开始过：不算错过；第 2 分钟次数已经用完，补不了，记错过
    let missed: Vec<_> = runs
        .iter()
        .filter(|run| run.status == RunStatus::Missed)
        .collect();
    assert_eq!(missed.len(), 1, "{runs:#?}");
    assert_eq!(missed_times(missed[0]), vec![minute(2)]);
    assert_eq!(second.run_count(&task_id).await, 1);
}

/// 数据库出错时：读不出哪些计划时间处理过，这一段先不处理（不当成都没处理过），进度留着，
/// 好了以后接着处理；开始执行记不进数据库的不执行（不发命令），记成失败；排队的转成执行时
/// 记不下，仍算没开始，重新启动后按规则重算，只发一次。
#[tokio::test]
async fn database_failures_neither_repeat_nor_lose_planned_times() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let settings = AutomationSettings {
        catch_up: true,
        catch_up_limit: 2,
        when_running: WhenRunning::Queue,
        ..AutomationSettings::default()
    };
    let (task_id, base) = restart_after_gap_with(
        &fixture,
        settings,
        vec![command("a1", "say hi", WhenUnmet::Skip), wait("w", 1)],
    )
    .await;
    let minute = |m: i64| base + chrono::Duration::minutes(m);
    let now = minute(2) + chrono::Duration::seconds(70);

    // 读不出处理过哪些：不处理，进度退回去
    sql(&fixture, PLANNED_AWAY).await;
    fixture.service.fire_due(now).await;
    fixture.due_settled().await;
    assert!(fixture.host().commands().is_empty());
    assert!(all_runs(&fixture, &task_id).await.is_empty());
    assert_eq!(
        fixture
            .service
            .runtime
            .lock()
            .await
            .tasks
            .get(&key(&task_id))
            .unwrap()
            .next_due,
        Some(minute(1))
    );
    assert_eq!(saved_checkpoint(&fixture, &task_id).await, Some(base));

    // 好了以后接着处理：第 1 分钟开始，第 2 分钟排队；排队的转成执行时又记不下
    sql(&fixture, PLANNED_BACK).await;
    fixture.service.fire_due(now).await;
    fixture.due_settled().await;
    sql(&fixture, PLANNED_AWAY).await;
    fixture.settle(&task_id).await;
    let sent = fixture.host().sent_per_planned();
    assert_eq!(sent.get(&(task_id.clone(), minute(1))), Some(&1));
    assert_eq!(sent.get(&(task_id.clone(), minute(2))), None, "记不下的不执行：{sent:?}");
    let runs = all_runs(&fixture, &task_id).await;
    let failed = runs
        .iter()
        .find(|run| run.trigger.planned_at == Some(minute(2)))
        .unwrap();
    assert_eq!(failed.status, RunStatus::Failed);
    assert_eq!(failed.error.as_ref().unwrap().message.code, "record_failed");
    assert!(failed.steps.is_empty());
    assert_eq!(fixture.run_count(&task_id).await, 1);

    // 准点触发时记不下：返回出错，不发命令
    assert_eq!(
        fixture
            .service
            .trigger(
                &key(&task_id),
                super::super::engine::planned_trigger(minute(3)),
                TriggerMode::Auto,
                None
            )
            .await,
        Err(AutomationServiceError::RecordFailed)
    );
    fixture.settle(&task_id).await;
    assert_eq!(fixture.host().commands().len(), 1);

    // 重新启动：第 2、3 分钟（第 3 分钟在第一次处理时晚 10 秒、照常排队）还记着「待开始」，
    // 按规则补跑、照常触发，各只发这一次
    sql(&fixture, PLANNED_BACK).await;
    reopen(&fixture).await;
    fixture
        .service
        .fire_due(now + chrono::Duration::seconds(5))
        .await;
    fixture.due_settled().await;
    fixture.settle(&task_id).await;
    let sent = fixture.host().sent_per_planned();
    assert_eq!(sent.get(&(task_id.clone(), minute(1))), Some(&1), "{sent:?}");
    assert_eq!(sent.get(&(task_id.clone(), minute(2))), Some(&1), "{sent:?}");
    assert_eq!(sent.get(&(task_id.clone(), minute(3))), Some(&1), "{sent:?}");
    assert_eq!(fixture.host().commands().len(), 3);
}
