//! 开始与移出、进度写入、最后几次的名额

use super::*;

/// 让数据库拒绝某类写入（模拟只有这一处写不进去）：服务和测试共用一个连接，在它上面建临时
/// 触发器。返回的连接要一直拿着（连接都放掉后临时触发器就没了），放回 [`allow`] 时去掉。
async fn refuse(
    fixture: &Fixture,
    name: &str,
    table: &str,
    when: &str,
) -> sealantern_feature::server::InstanceDatabase {
    let database = sealantern_feature::server::open_instance_database(&fixture.dir)
        .await
        .unwrap();
    database
        .execute(
            format!(
                "CREATE TEMP TRIGGER {name} BEFORE INSERT ON {table} WHEN {when} \
                 BEGIN SELECT RAISE(ABORT, 'refused by test'); END"
            ),
            Vec::<sealantern_infra::persistence::SqlValue>::new(),
        )
        .await
        .unwrap();
    database
}

async fn allow(database: sealantern_feature::server::InstanceDatabase, name: &str) {
    database
        .execute(
            format!("DROP TRIGGER {name}"),
            Vec::<sealantern_infra::persistence::SqlValue>::new(),
        )
        .await
        .unwrap();
}

async fn pending_rows(fixture: &Fixture, task_id: &str) -> Vec<chrono::DateTime<chrono::Utc>> {
    let database = sealantern_feature::server::open_instance_database(&fixture.dir)
        .await
        .unwrap();
    sealantern_feature::server::automation::store::saved_progress(&database, task_id)
        .await
        .unwrap()
        .map(|saved| saved.pending)
        .unwrap_or_default()
}

/// 用户移出（数据库里已经记成移出）和上一次执行结束、从队列里拿下一次同时发生：只有一方成功。
/// 拿出来的这次开始时被拒绝：不执行、不留记录、不计数，接着开始后面排着的。反过来，要移出的
/// 那次已经开始了，报「已经开始」，照常执行。
#[tokio::test]
async fn removing_and_starting_a_queued_run_never_both_succeed() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let settings = AutomationSettings {
        catch_up: true,
        catch_up_limit: 3,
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
    // 第 1–3 分钟补跑：第 1 分钟在执行，2、3 排队（第 4 分钟晚不到一分钟，也排上）
    fixture
        .service
        .fire_due(minute(3) + chrono::Duration::seconds(65))
        .await;
    fixture.due_settled().await;
    // 移出第 2 分钟：数据库里已经记成移出，还没从内存队列里拿掉的那一刻
    let database = sealantern_feature::server::open_instance_database(&fixture.dir)
        .await
        .unwrap();
    let started = sealantern_feature::server::automation::store::mark_removed(
        &database,
        &task_id,
        &[minute(2)],
    )
    .await
    .unwrap();
    assert!(started.is_empty());
    fixture.settle(&task_id).await;
    let sent = fixture.host().sent_per_planned();
    assert_eq!(sent.get(&(task_id.clone(), minute(2))), None, "{sent:?}");
    for m in [1, 3, 4] {
        assert_eq!(sent.get(&(task_id.clone(), minute(m))), Some(&1), "minute {m}: {sent:?}");
    }
    let runs = all_runs(&fixture, &task_id).await;
    assert!(
        runs.iter()
            .all(|run| run.trigger.planned_at != Some(minute(2))),
        "{runs:#?}"
    );
    assert_eq!(fixture.run_count(&task_id).await, 3);

    // 已经开始了的：移不出，照常执行
    let long = fixture
        .service
        .create(draft(vec![say("a", "long"), wait("w", 30)]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &long.id).await.unwrap();
    let active = fixture.service.active_runs(SERVER, &long.id).await.unwrap();
    assert_eq!(
        fixture
            .service
            .dequeue(SERVER, &long.id, DequeueTarget::Runs(vec![active[0].id.clone()]))
            .await,
        Err(AutomationServiceError::AlreadyStarted)
    );
    assert_eq!(
        fixture
            .service
            .active_runs(SERVER, &long.id)
            .await
            .unwrap()
            .len(),
        1
    );
    // 已经记成开始的定时计划时间：移不出，返回它（移出接口据此报「已经开始」）
    assert_eq!(
        sealantern_feature::server::automation::store::mark_removed(
            &database,
            &task_id,
            &[minute(3)]
        )
        .await
        .unwrap(),
        vec![minute(3)]
    );
    fixture.cancel_current(&long.id).await;
}

/// 新建、重新启用、改定时之后的第一轮就有定时进了队列：重设进度和这一轮的进度按先后写，
/// 重设不会把刚记下的「待开始」清掉；这时退出，重新启动后照样按规则处理。
#[tokio::test]
async fn a_reset_does_not_drop_a_queued_time_from_the_first_round() {
    for case in ["new", "re-enabled", "rescheduled"] {
        let root = temp_root("first-round");
        let _cleanup = TempRoot(root.clone());
        let first = Fixture::at(&root, true).await;
        first.host().set_running(true);
        // 先有一次手动执行在跑（等 30 秒），到期的定时只能排队
        let mut every_second = draft(vec![wait("w", 30)]);
        every_second.trigger = AutomationTrigger::Schedule {
            cron_expression: if case == "rescheduled" {
                "0 0 4 1 1 *".into()
            } else {
                "* * * * * *".into()
            },
        };
        every_second.settings.when_running = WhenRunning::Queue;
        every_second.settings.rate_limit_per_minute = 60;
        every_second.enabled = case != "re-enabled";
        let task = first.service.create(every_second.clone()).await.unwrap();
        match case {
            "re-enabled" => {
                first
                    .service
                    .set_enabled(SERVER, &task.id, true)
                    .await
                    .unwrap();
            }
            "rescheduled" => {
                let mut changed = every_second.clone();
                changed.trigger =
                    AutomationTrigger::Schedule { cron_expression: "* * * * * *".into() };
                first
                    .service
                    .update(SERVER, &task.id, changed, None)
                    .await
                    .unwrap();
            }
            _ => {}
        }
        first.service.run_now(SERVER, &task.id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1200)).await;
        first.service.fire_due(chrono::Utc::now()).await;
        let queued: Vec<_> = first
            .service
            .active_runs(SERVER, &task.id)
            .await
            .unwrap()
            .iter()
            .filter_map(|run| run.trigger.planned_at)
            .collect();
        assert!(!queued.is_empty(), "{case}: 应该有定时进了队列");
        assert_eq!(pending_rows(&first, &task.id).await, queued, "{case}");
        std::mem::forget(first);

        // 退出后马上重新启动：排着的照样处理（晚不到一分钟，照常触发）
        let second = restarted(&root).await;
        second.service.reload_all().await.unwrap();
        let carried = second
            .service
            .runtime
            .lock()
            .await
            .tasks
            .get(&key(&task.id))
            .unwrap()
            .carried
            .clone();
        assert_eq!(carried, queued, "{case}");
    }
}

/// 软件启动时读不出某个任务的历史（处理进度）：不当成没有历史，这个任务先不读进来，别的照常；
/// 读得出了再读进来，接着从记下的进度算（停机期间的照样补跑、记错过）。
#[tokio::test]
async fn a_task_whose_history_cannot_be_read_waits_instead_of_starting_over() {
    let root = temp_root("cold-read");
    let _cleanup = TempRoot(root.clone());
    let settings = AutomationSettings {
        catch_up: true,
        catch_up_limit: 1,
        ..AutomationSettings::default()
    };
    let (first, task_id, base) =
        exit_scenario(&root, settings, vec![command("a1", "say hi", WhenUnmet::Skip)]).await;
    let other = first
        .service
        .create(on_event(matcher(AutomationEventKind::ServerStarted), vec![say("o", "other")]))
        .await
        .unwrap();
    std::mem::forget(first);

    let second = Fixture::at(&root, false).await;
    sql(&second, "ALTER TABLE automation_planned RENAME TO automation_planned_away").await;
    second.service.reload_all().await.unwrap();
    {
        let runtime = second.service.runtime.lock().await;
        assert!(!runtime.tasks.contains_key(&key(&task_id)), "读不出历史的先不读进来");
        assert!(runtime.tasks.contains_key(&key(&other.id)), "别的任务照常");
    }
    sql(&second, "ALTER TABLE automation_planned_away RENAME TO automation_planned").await;
    second.service.reload_all().await.unwrap();
    let checked = second
        .service
        .runtime
        .lock()
        .await
        .tasks
        .get(&key(&task_id))
        .unwrap()
        .checked_until;
    assert_eq!(checked, base, "接着记下的进度算，不是从现在算");
}

/// 只有「记成待开始」写不进去（别的都正常）：这次不排队，这一段的进度不越过它；好了以后
/// 下一次处理时照常排上、执行一次。
#[tokio::test]
async fn a_queued_time_that_cannot_be_marked_pending_is_retried_not_skipped() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let settings = AutomationSettings {
        when_running: WhenRunning::Queue,
        ..AutomationSettings::default()
    };
    let (task_id, base) = restart_after_gap_with(
        &fixture,
        settings,
        vec![command("a1", "say hi", WhenUnmet::Skip), wait("w", 2)],
    )
    .await;
    let minute = |m: i64| base + chrono::Duration::minutes(m);
    // 第 1 分钟准点开始
    fixture
        .service
        .fire_due(minute(1) + chrono::Duration::seconds(5))
        .await;
    let refusing =
        refuse(&fixture, "no_pending", "automation_planned", "NEW.state = 'pending'").await;
    // 第 2 分钟到期时第 1 分钟还在执行：要排队，但记不下「待开始」
    let at = minute(2) + chrono::Duration::seconds(1);
    fixture.service.fire_due(at).await;
    assert!(saved_checkpoint(&fixture, &task_id).await.unwrap() < minute(2), "进度不越过它");
    assert_eq!(
        fixture
            .service
            .active_runs(SERVER, &task_id)
            .await
            .unwrap()
            .len(),
        1
    );
    allow(refusing, "no_pending").await;
    fixture.service.fire_due(at).await;
    fixture.settle(&task_id).await;
    let sent = fixture.host().sent_per_planned();
    assert_eq!(sent.get(&(task_id.clone(), minute(2))), Some(&1), "{sent:?}");
    assert!(saved_checkpoint(&fixture, &task_id).await.unwrap() >= minute(2));
}

/// 写下执行记录是执行的一部分：手动、事件、定时都一样，写不下就一步都不做。手动立即执行
/// 等写入结果再回答，写不下明确报错，不说「已开始」；排得进队的照样返回「已排队」。
#[tokio::test]
async fn every_run_is_recorded_before_it_does_anything() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let mut manual = draft(vec![say("a", "manual"), wait("w", 2)]);
    manual.settings.when_running = WhenRunning::Queue;
    let manual = fixture.service.create(manual).await.unwrap();
    let event = fixture
        .service
        .create(on_event(matcher(AutomationEventKind::ServerStarted), vec![say("e", "event")]))
        .await
        .unwrap();

    let refusing = refuse(&fixture, "no_runs", "automation_runs", "NEW.status = 'running'").await;
    assert_eq!(
        fixture.service.run_now(SERVER, &manual.id).await,
        Err(AutomationServiceError::RecordFailed)
    );
    assert_eq!(
        fixture
            .service
            .trigger(
                &key(&event.id),
                super::super::engine::event_trigger(
                    AutomationEventKind::ServerStarted,
                    Default::default()
                ),
                TriggerMode::Auto,
                None
            )
            .await,
        Err(AutomationServiceError::RecordFailed)
    );
    fixture.settle(&manual.id).await;
    fixture.settle(&event.id).await;
    assert!(fixture.host().commands().is_empty(), "写不下就不执行");
    assert_eq!(fixture.run_count(&event.id).await, 0);
    allow(refusing, "no_runs").await;

    // 写得下：开始了才回答「已开始」；在执行时再点，排上队回答「已排队」
    assert_eq!(
        fixture.service.run_now(SERVER, &manual.id).await.unwrap(),
        RunNowOutcome::Started
    );
    assert_eq!(fixture.host().commands(), vec!["say manual"]);
    assert_eq!(
        fixture.service.run_now(SERVER, &manual.id).await.unwrap(),
        RunNowOutcome::Queued
    );
    fixture.settle(&manual.id).await;
}

/// 最后一个名额是排队占的（排上就因次数用完自动停用）：退出后重新启动，已经占了名额、
/// 没开始的定时项照样按原计划时间处理，和普通排队一样——晚不到一分钟照常触发，晚了一分钟
/// 以上按补跑开关和次数补，其余记错过。任务保持停用，不接受新的自动触发，不重新计数；
/// 用户移出的不再补，已经开始的中断后不再执行。用户自己停用的不算。
#[tokio::test]
async fn queued_runs_holding_the_last_runs_survive_a_restart() {
    // (重启时距最后一个排队的计划时间多久, 补跑次数, 总次数, 移出第几个排队的) → 期望执行的分钟
    struct Case {
        restart_after: i64,
        catch_up: Option<u32>,
        max_runs: u32,
        remove: Option<i64>,
        user_stop: bool,
        run: Vec<i64>,
        missed: Vec<i64>,
    }
    let cases = [
        // 晚不到一分钟：照常触发，即使没开补跑
        Case {
            restart_after: 30,
            catch_up: None,
            max_runs: 2,
            remove: None,
            user_stop: false,
            run: vec![2],
            missed: vec![],
        },
        // 晚了一分钟以上、没开补跑：记错过
        Case {
            restart_after: 90,
            catch_up: None,
            max_runs: 2,
            remove: None,
            user_stop: false,
            run: vec![],
            missed: vec![2],
        },
        // 两个排着、补跑 1 次：补最近的，另一个记错过
        Case {
            restart_after: 90,
            catch_up: Some(1),
            max_runs: 3,
            remove: None,
            user_stop: false,
            run: vec![3],
            missed: vec![2],
        },
        // 停用后用户只改了补跑次数（3 改成 1，不是启停、次数）：照旧算因次数用完停用，
        // 按新的补跑次数处理
        Case {
            restart_after: 90,
            catch_up: Some(3),
            max_runs: 3,
            remove: None,
            user_stop: false,
            run: vec![3],
            missed: vec![2],
        },
        // 用户移出了一个：只处理另一个
        Case {
            restart_after: 30,
            catch_up: Some(3),
            max_runs: 3,
            remove: Some(2),
            user_stop: false,
            run: vec![3],
            missed: vec![],
        },
        // 用户自己停用：排着的都不处理
        Case {
            restart_after: 30,
            catch_up: Some(3),
            max_runs: 3,
            remove: None,
            user_stop: true,
            run: vec![],
            missed: vec![],
        },
    ];
    for (index, case) in cases.iter().enumerate() {
        let root = temp_root("last-quota");
        let _cleanup = TempRoot(root.clone());
        let settings = AutomationSettings {
            when_running: WhenRunning::Queue,
            queue_limit: 5,
            catch_up: case.catch_up.is_some(),
            catch_up_limit: case.catch_up.unwrap_or(1),
            max_runs: Some(case.max_runs),
            ..AutomationSettings::default()
        };
        let actions = vec![command("a1", "say hi", WhenUnmet::Skip), wait("w", 30)];
        let (first, task_id, base) = exit_scenario(&root, settings, actions).await;
        let minute = |m: i64| base + chrono::Duration::minutes(m);
        for m in 1..i64::from(case.max_runs) + 1 {
            first
                .service
                .fire_due(minute(m) + chrono::Duration::seconds(1))
                .await;
        }
        let last = i64::from(case.max_runs);
        // 最后一个名额排上了：因次数用完自动停用
        assert!(!task_entries(&first.dir).await[0].enabled, "case {index}");
        if let Some(m) = case.remove {
            let id = first
                .service
                .active_runs(SERVER, &task_id)
                .await
                .unwrap()
                .into_iter()
                .find(|run| run.trigger.planned_at == Some(minute(m)))
                .unwrap()
                .id;
            first
                .service
                .dequeue(SERVER, &task_id, DequeueTarget::Runs(vec![id]))
                .await
                .unwrap();
        }
        if case.user_stop {
            first
                .service
                .set_enabled(SERVER, &task_id, false)
                .await
                .unwrap();
        }
        if index == 3 {
            let mut edited = first
                .service
                .get(SERVER, &task_id)
                .await
                .unwrap()
                .unwrap()
                .draft;
            edited.settings.catch_up_limit = 1;
            first
                .service
                .update(SERVER, &task_id, edited, None)
                .await
                .unwrap();
        }
        let sent_before = first.host().sent_per_planned();
        std::mem::forget(first);

        let second = restarted(&root).await;
        second.service.reload_all().await.unwrap();
        let now = minute(last) + chrono::Duration::seconds(case.restart_after);
        second.service.fire_due(now).await;
        second.due_settled().await;
        commands_reach(&second, case.run.len()).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        // 之后到期的不再处理（保持停用，不接受新的自动触发）
        second
            .service
            .fire_due(now + chrono::Duration::minutes(2))
            .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let sent = second.host().sent_per_planned();
        let ran: Vec<i64> = (1..=last + 3)
            .filter(|m| sent.contains_key(&(task_id.clone(), minute(*m))))
            .collect();
        assert_eq!(ran, case.run, "case {index}: {sent:?}");
        assert!(sent.values().all(|count| *count == 1), "case {index}");
        assert_eq!(sent_before.get(&(task_id.clone(), minute(1))), Some(&1));
        let runs = all_runs(&second, &task_id).await;
        let missed: Vec<_> = runs
            .iter()
            .filter(|run| run.status == RunStatus::Missed)
            .flat_map(missed_times)
            .collect();
        assert_eq!(
            missed,
            case.missed.iter().map(|m| minute(*m)).collect::<Vec<_>>(),
            "case {index}"
        );
        let view = second.service.get(SERVER, &task_id).await.unwrap().unwrap();
        assert!(!view.draft.enabled, "case {index}: 保持停用");
        assert_eq!(view.run_count, 1 + case.run.len() as u32, "case {index}: 不重新计数");
        let active = second.service.active_runs(SERVER, &task_id).await.unwrap();
        if let Some(run) = active.first() {
            second.service.cancel(SERVER, &task_id, &run.id).await.ok();
        }
    }
}

/// 最后的名额刚排上、自动停用已经写下（任务文件停用、标上因次数用完停用），这一段的进度却没
/// 写下（突然退出、写失败）：库里检查到的时间点还在这些计划时间之前。重新启动后，已经入队、
/// 没移出、没开始的照样处理（多个也一样），各一次；保持停用、不重新计数、没有新的自动触发。
#[tokio::test]
async fn last_runs_queued_after_the_saved_checkpoint_survive_a_restart() {
    for max_runs in [2u32, 3] {
        let root = temp_root("quota-gap");
        let _cleanup = TempRoot(root.clone());
        let settings = AutomationSettings {
            when_running: WhenRunning::Queue,
            queue_limit: 5,
            catch_up: true,
            catch_up_limit: 5,
            max_runs: Some(max_runs),
            ..AutomationSettings::default()
        };
        let actions = vec![command("a1", "say hi", WhenUnmet::Skip), wait("w", 30)];
        let (first, task_id, base) = exit_scenario(&root, settings, actions).await;
        let minute = |m: i64| base + chrono::Duration::minutes(m);
        let last = i64::from(max_runs);
        first
            .service
            .fire_due(minute(1) + chrono::Duration::seconds(1))
            .await;
        let saved = saved_checkpoint(&first, &task_id).await.unwrap();
        assert!(saved < minute(2));
        // 之后的进度都写不下（检查到的时间点不变），别的照常写
        let database = sealantern_feature::server::open_instance_database(&first.dir)
            .await
            .unwrap();
        database
            .execute(
                "CREATE TEMP TRIGGER no_progress BEFORE UPDATE OF checked_until \
                 ON automation_task_state BEGIN SELECT RAISE(ABORT, 'refused by test'); END",
                Vec::<sealantern_infra::persistence::SqlValue>::new(),
            )
            .await
            .unwrap();
        for m in 2..=last {
            first
                .service
                .fire_due(minute(m) + chrono::Duration::seconds(1))
                .await;
            first.due_settled().await;
        }
        // 最后的名额都排上了，自动停用写下了，进度没写下
        assert!(!task_entries(&first.dir).await[0].enabled);
        assert_eq!(saved_checkpoint(&first, &task_id).await, Some(saved));
        let queued: Vec<_> = (2..=last).map(minute).collect();
        let pending: Vec<_> = database
            .query(
                "SELECT planned_at FROM automation_planned WHERE state = 'pending' ORDER BY planned_at",
                Vec::<sealantern_infra::persistence::SqlValue>::new(),
                |row| row.get::<_, i64>(0),
            )
            .await
            .unwrap();
        assert_eq!(
            pending,
            queued
                .iter()
                .map(|at| at.timestamp_millis())
                .collect::<Vec<_>>()
        );
        // 退出（同一个进程里测试共用数据库连接：拒绝写进度的临时触发器去掉，像重新打开一样）
        database
            .execute(
                "DROP TRIGGER no_progress",
                Vec::<sealantern_infra::persistence::SqlValue>::new(),
            )
            .await
            .unwrap();
        drop(database);
        std::mem::forget(first);

        let second = restarted(&root).await;
        second.service.reload_all().await.unwrap();
        let now = minute(last) + chrono::Duration::seconds(30);
        second.service.fire_due(now).await;
        second.due_settled().await;
        commands_reach(&second, 1).await;
        // 一个一个执行完（每次等 30 秒太久：发了命令就取消，接着下一个）
        let mut cancelled = std::collections::HashSet::new();
        for _ in 0..1000 {
            let active = second.service.active_runs(SERVER, &task_id).await.unwrap();
            if active.is_empty() {
                break;
            }
            let sent = second.host().sent_per_planned();
            for run in active.iter().filter(|run| run.status == RunStatus::Running) {
                let at = run.trigger.planned_at.unwrap();
                if sent.contains_key(&(task_id.clone(), at)) && cancelled.insert(run.id.clone()) {
                    second
                        .service
                        .cancel(SERVER, &task_id, &run.id)
                        .await
                        .unwrap();
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        second.settle(&task_id).await;
        // 再到期几次：不会再执行
        second
            .service
            .fire_due(now + chrono::Duration::minutes(3))
            .await;
        second.settle(&task_id).await;
        let sent = second.host().sent_per_planned();
        for at in &queued {
            assert_eq!(sent.get(&(task_id.clone(), *at)), Some(&1), "max {max_runs}: {sent:?}");
        }
        assert_eq!(sent.len(), queued.len(), "max {max_runs}: {sent:?}");
        let view = second.service.get(SERVER, &task_id).await.unwrap().unwrap();
        assert!(!view.draft.enabled);
        assert_eq!(view.run_count, max_runs, "不多不少，用的是原来占的名额");
    }
}

/// 「因次数用完停用」的标记写不进去：不改任务文件、不停用（和文件写不进去一样，次数已满，
/// 自动触发照样被忽略）。不会出现文件停用了、库里却当成用户停用的样子；退出后重新启动，
/// 占了名额的照样处理，只执行一次。
#[tokio::test]
async fn an_auto_disable_whose_mark_cannot_be_written_leaves_the_task_enabled() {
    let root = temp_root("quota-mark");
    let _cleanup = TempRoot(root.clone());
    let settings = AutomationSettings {
        when_running: WhenRunning::Queue,
        queue_limit: 5,
        catch_up: true,
        catch_up_limit: 5,
        max_runs: Some(2),
        ..AutomationSettings::default()
    };
    let actions = vec![command("a1", "say hi", WhenUnmet::Skip), wait("w", 30)];
    let (first, task_id, base) = exit_scenario(&root, settings, actions).await;
    let minute = |m: i64| base + chrono::Duration::minutes(m);
    first
        .service
        .fire_due(minute(1) + chrono::Duration::seconds(1))
        .await;
    let database = sealantern_feature::server::open_instance_database(&first.dir)
        .await
        .unwrap();
    database
        .execute(
            "CREATE TEMP TRIGGER no_mark BEFORE UPDATE OF quota_stopped ON automation_task_state \
             WHEN NEW.quota_stopped = 1 BEGIN SELECT RAISE(ABORT, 'refused by test'); END",
            Vec::<sealantern_infra::persistence::SqlValue>::new(),
        )
        .await
        .unwrap();
    first
        .service
        .fire_due(minute(2) + chrono::Duration::seconds(1))
        .await;
    first.due_settled().await;
    assert!(task_entries(&first.dir).await[0].enabled, "标不上就不停用");
    database
        .execute("DROP TRIGGER no_mark", Vec::<sealantern_infra::persistence::SqlValue>::new())
        .await
        .unwrap();
    drop(database);
    std::mem::forget(first);

    let second = restarted(&root).await;
    second.service.reload_all().await.unwrap();
    second
        .service
        .fire_due(minute(2) + chrono::Duration::seconds(30))
        .await;
    second.due_settled().await;
    commands_reach(&second, 1).await;
    let sent = second.host().sent_per_planned();
    assert_eq!(sent.get(&(task_id.clone(), minute(2))), Some(&1), "{sent:?}");
    assert_eq!(sent.len(), 1, "{sent:?}");
    if let Some(run) = second
        .service
        .active_runs(SERVER, &task_id)
        .await
        .unwrap()
        .first()
    {
        second.service.cancel(SERVER, &task_id, &run.id).await.ok();
    }
    second.settle(&task_id).await;
    // 用完了名额：这次照常自动停用
    assert!(!task_entries(&second.dir).await[0].enabled);
    assert_eq!(second.run_count(&task_id).await, 2);
}

/// 自动停用先标上「因次数用完停用」，再改任务文件，最后记下看到的停用。中途退出的各个样子，
/// 重新启动后都不丢已经占了名额的；而用户在软件关着时自己停用的，排着的照旧不处理。
#[tokio::test]
async fn every_step_of_an_auto_disable_survives_an_exit_but_a_user_stop_does_not() {
    // (标记, 任务文件启用着, 上次看到启用着, 期望执行)
    let cases = [
        // 标记写了、文件也改成停用，还没记下看到的停用
        (true, false, true, true),
        // 只写了标记，文件还是启用：照普通启用的任务算
        (true, true, true, true),
        // 用户在软件关着时自己停用（没有标记）：不处理
        (false, false, true, false),
    ];
    for (index, (marked, file_enabled, seen_enabled, runs)) in cases.into_iter().enumerate() {
        let root = temp_root("quota-steps");
        let _cleanup = TempRoot(root.clone());
        let settings = AutomationSettings {
            when_running: WhenRunning::Queue,
            queue_limit: 5,
            catch_up: true,
            catch_up_limit: 5,
            max_runs: Some(2),
            ..AutomationSettings::default()
        };
        let actions = vec![command("a1", "say hi", WhenUnmet::Skip), wait("w", 30)];
        let (first, task_id, base) = exit_scenario(&root, settings, actions).await;
        let minute = |m: i64| base + chrono::Duration::minutes(m);
        first
            .service
            .fire_due(minute(1) + chrono::Duration::seconds(1))
            .await;
        first
            .service
            .fire_due(minute(2) + chrono::Duration::seconds(1))
            .await;
        assert!(!task_entries(&first.dir).await[0].enabled);
        // 退回到中途退出时的样子
        sql(
            &first,
            &format!(
                "UPDATE automation_task_state SET quota_stopped = {}, seen_enabled = {}",
                i64::from(marked),
                i64::from(seen_enabled)
            ),
        )
        .await;
        if file_enabled {
            first
                .edit_file(&task_id, |entry| entry.enabled = true)
                .await;
        }
        std::mem::forget(first);

        let second = restarted(&root).await;
        second.service.reload_all().await.unwrap();
        second
            .service
            .fire_due(minute(2) + chrono::Duration::seconds(30))
            .await;
        second.due_settled().await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let sent = second.host().sent_per_planned();
        assert_eq!(
            sent.get(&(task_id.clone(), minute(2))).copied(),
            runs.then_some(1),
            "case {index}: {sent:?}"
        );
        assert_eq!(sent.len(), usize::from(runs), "case {index}: {sent:?}");
        if let Some(run) = second
            .service
            .active_runs(SERVER, &task_id)
            .await
            .unwrap()
            .first()
        {
            second.service.cancel(SERVER, &task_id, &run.id).await.ok();
        }
        second.settle(&task_id).await;
        assert!(
            !second
                .service
                .get(SERVER, &task_id)
                .await
                .unwrap()
                .unwrap()
                .draft
                .enabled
        );
    }
}
