//! 错过的时间与补跑

use super::*;

#[tokio::test]
async fn changing_catch_up_drops_the_missed_times_being_computed() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    /// 标成后台正在推算错过的时间点，返回下次时间。
    async fn start_computing(
        fixture: &Fixture,
        task_id: &str,
        flag: &Arc<AtomicBool>,
    ) -> Option<chrono::DateTime<chrono::Utc>> {
        let mut runtime = fixture.service.runtime.lock().await;
        let slot = runtime.tasks.get_mut(&key(task_id)).unwrap();
        slot.computing = Some(flag.clone());
        slot.next_due
    }
    /// 还在推算吗，下次时间。
    async fn state(
        fixture: &Fixture,
        task_id: &str,
    ) -> (bool, Option<chrono::DateTime<chrono::Utc>>) {
        let runtime = fixture.service.runtime.lock().await;
        let slot = runtime.tasks.get(&key(task_id)).unwrap();
        (slot.computing.is_some(), slot.next_due)
    }

    // 只改名：推算照常用
    let flag = Arc::new(AtomicBool::new(false));
    let next_due = start_computing(&fixture, &task.id, &flag).await;
    let mut renamed = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    renamed.name = "新名字".into();
    fixture
        .service
        .update(SERVER, &task.id, renamed.clone(), None)
        .await
        .unwrap();
    assert!(!flag.load(Ordering::Relaxed));
    assert_eq!(state(&fixture, &task.id).await, (true, next_due));

    // 打开补跑、改补跑次数：按旧设置算的不用了，下次时间不动，下一秒从原来的地方重算
    let mut caught_up = renamed;
    caught_up.settings.catch_up = true;
    caught_up.settings.catch_up_limit = 3;
    fixture
        .service
        .update(SERVER, &task.id, caught_up.clone(), None)
        .await
        .unwrap();
    assert!(flag.load(Ordering::Relaxed));
    assert_eq!(state(&fixture, &task.id).await, (false, next_due));

    let flag = Arc::new(AtomicBool::new(false));
    start_computing(&fixture, &task.id, &flag).await;
    caught_up.settings.catch_up_limit = 5;
    fixture
        .service
        .update(SERVER, &task.id, caught_up, None)
        .await
        .unwrap();
    assert!(flag.load(Ordering::Relaxed));
    assert_eq!(state(&fixture, &task.id).await, (false, next_due));
}

/// 每秒执行的任务停了两天：错过的超过上限，不逐个列出，记成一段「超过这么多次」；
/// 补跑照样找得到最近的一次。
#[tokio::test]
async fn too_many_missed_times_become_one_unlisted_record() {
    let fixture = Fixture::new(false).await;
    let mut every_second = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    every_second.trigger = AutomationTrigger::Schedule { cron_expression: "* * * * * *".into() };
    every_second.settings.catch_up = true;
    every_second.settings.catch_up_limit = 1;
    let task = fixture.service.create(every_second).await.unwrap();
    let now = chrono::DateTime::from_timestamp(chrono::Utc::now().timestamp(), 0).unwrap();
    let base = now - chrono::Duration::days(2);
    let database = sealantern_feature::server::open_instance_database(&fixture.dir)
        .await
        .unwrap();
    sealantern_feature::server::automation::store::reset_progress(
        &database,
        &task.id,
        Some(base),
        &[],
    )
    .await
    .unwrap();
    fixture.service.runtime.lock().await.tasks.clear();
    fixture.service.reload_all().await.unwrap();

    fixture.service.fire_due(now).await;
    fixture.due_settled().await;
    fixture.settle(&task.id).await;
    let runs = fixture
        .service
        .task_runs(SERVER, &task.id, None, 500)
        .await
        .unwrap()
        .runs;
    let missed = runs
        .iter()
        .find(|run| run.status == RunStatus::Missed)
        .unwrap();
    assert!(missed.missed.is_empty());
    assert_eq!(missed.missed_over, Some(due::MISSED_MAX));
    assert_eq!(missed.started_at, base + chrono::Duration::seconds(1));
    assert!(missed.finished_at.unwrap() > now - chrono::Duration::minutes(2));
    // 补跑了最近的一次（服务器没开，那一步跳过），接着照常从现在往后算
    assert!(runs.iter().any(|run| run.trigger.scheduled_at.is_some()));
}

#[tokio::test]
async fn times_missed_while_not_running_become_one_record() {
    let fixture = Fixture::new(false).await;
    let (task_id, base) = restart_after_gap(&fixture, AutomationSettings::default()).await;
    // base 之后第 1–10 分钟到期；第 10 分钟只晚了 30 秒，照常执行
    let now = base + chrono::Duration::minutes(10) + chrono::Duration::seconds(30);
    fixture.service.fire_due(now).await;
    fixture.due_settled().await;
    fixture.settle(&task_id).await;

    let runs = fixture
        .service
        .task_runs(SERVER, &task_id, None, 10)
        .await
        .unwrap()
        .runs;
    assert_eq!(runs.len(), 2);
    let missed = runs
        .iter()
        .find(|run| run.status == RunStatus::Missed)
        .unwrap();
    assert_eq!(missed.started_at, base + chrono::Duration::minutes(1));
    assert_eq!(missed.finished_at, Some(base + chrono::Duration::minutes(9)));
    assert_eq!(missed.missed.len(), 1);
    assert_eq!((missed.missed[0].step_seconds, missed.missed[0].count), (60, 9));
    let on_time = runs
        .iter()
        .find(|run| run.status != RunStatus::Missed)
        .unwrap();
    assert_eq!(on_time.trigger.scheduled_at, None);

    // 处理到的时间点记下了，下次不会重复记
    let database = sealantern_feature::server::open_instance_database(&fixture.dir)
        .await
        .unwrap();
    assert_eq!(
        sealantern_feature::server::automation::store::checked_until(&database, &task_id)
            .await
            .unwrap(),
        Some(now)
    );
    // 错过不提醒，卡片上最近一次按执行的那次算
    assert_ne!(
        fixture
            .service
            .get(SERVER, &task_id)
            .await
            .unwrap()
            .unwrap()
            .last_run,
        None
    );
}

#[tokio::test]
async fn catch_up_runs_the_most_recent_missed_times() {
    let fixture = Fixture::new(false).await;
    let settings = AutomationSettings {
        catch_up: true,
        catch_up_limit: 2,
        when_running: WhenRunning::Queue,
        ..AutomationSettings::default()
    };
    let (task_id, base) = restart_after_gap(&fixture, settings).await;
    // 第 1–10 分钟晚了一分钟以上：补跑 9、10，其余记错过；第 11 分钟晚 30 秒，照常触发
    let now = base + chrono::Duration::minutes(10) + chrono::Duration::seconds(90);
    let mut notices = fixture.notices();
    fixture.service.fire_due(now).await;
    fixture.due_settled().await;
    fixture.settle(&task_id).await;

    let runs = fixture
        .service
        .task_runs(SERVER, &task_id, None, 10)
        .await
        .unwrap()
        .runs;
    let mut planned: Vec<_> = runs
        .iter()
        .filter_map(|run| run.trigger.scheduled_at)
        .collect();
    planned.sort();
    assert_eq!(
        planned,
        vec![base + chrono::Duration::minutes(9), base + chrono::Duration::minutes(10)]
    );
    let missed = runs
        .iter()
        .find(|run| run.status == RunStatus::Missed)
        .unwrap();
    assert_eq!(missed.missed[0].count, 8);
    assert_eq!(missed.finished_at, Some(base + chrono::Duration::minutes(8)));
    assert_eq!(runs.len(), 4);
    assert!(runs.iter().all(|run| run.status != RunStatus::Queued));
    let skips = fixture
        .service
        .skipped_triggers(SERVER, &task_id, None, 10)
        .await
        .unwrap()
        .items;
    assert!(skips.is_empty(), "{skips:?}");
    assert!(notices.try_recv().is_err());
}

#[tokio::test]
async fn new_and_re_enabled_tasks_do_not_count_earlier_times_as_missed() {
    let fixture = Fixture::new(false).await;
    let mut every_minute = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    every_minute.trigger = AutomationTrigger::Schedule { cron_expression: "0 * * * * *".into() };
    every_minute.enabled = false;
    let task = fixture.service.create(every_minute).await.unwrap();
    fixture
        .service
        .set_enabled(SERVER, &task.id, true)
        .await
        .unwrap();
    fixture.service.fire_due(chrono::Utc::now()).await;
    fixture.due_settled().await;
    let runs = fixture
        .service
        .task_runs(SERVER, &task.id, None, 10)
        .await
        .unwrap()
        .runs;
    assert!(runs.is_empty());
}

/// 上次处理一段错过的时间到一半退出了：已经开始执行过的计划时间（记录里有，恢复时记成
/// 中断）不再执行、也不再记成错过；还没开始的照常补跑（用户定：中断的不自动重来）。
#[tokio::test]
async fn times_already_started_before_an_exit_are_not_repeated_or_counted_missed() {
    let fixture = Fixture::new(false).await;
    let settings = AutomationSettings {
        catch_up: true,
        catch_up_limit: 2,
        when_running: WhenRunning::Queue,
        ..AutomationSettings::default()
    };
    let (task_id, base) = restart_after_gap(&fixture, settings).await;
    let minute = |m: i64| base + chrono::Duration::minutes(m);
    // 退出前第 9 分钟的补跑已经开始了（和开始时一样记下），没执行完
    let mut started = super::super::engine::new_run(
        &task_id,
        "每日公告",
        super::super::engine::catch_up_trigger(minute(9)),
        minute(10) + chrono::Duration::seconds(80),
        false,
    );
    started.status = RunStatus::Interrupted;
    let database = sealantern_feature::server::open_instance_database(&fixture.dir)
        .await
        .unwrap();
    sealantern_feature::server::automation::store::start_run(&database, &started, true)
        .await
        .unwrap();

    let now = minute(10) + chrono::Duration::seconds(90);
    fixture.service.fire_due(now).await;
    fixture.due_settled().await;
    fixture.settle(&task_id).await;

    let runs = fixture
        .service
        .task_runs(SERVER, &task_id, None, 50)
        .await
        .unwrap()
        .runs;
    let mut planned: Vec<_> = runs
        .iter()
        .filter_map(|run| run.trigger.planned_at)
        .collect();
    planned.sort();
    // 第 9 分钟只有原来那一次，第 10 分钟补跑了，第 11 分钟准点
    assert_eq!(planned, vec![minute(9), minute(10), minute(11)]);
    let missed = runs
        .iter()
        .find(|run| run.status == RunStatus::Missed)
        .unwrap();
    assert_eq!(missed.started_at, minute(1));
    assert_eq!(missed.finished_at, Some(minute(8)));
    assert_eq!(
        missed
            .missed
            .iter()
            .map(|segment| segment.count)
            .sum::<u32>(),
        8
    );
    assert_eq!(fixture.host().commands().len(), 0, "服务器没开，命令都跳过");
}

/// 补跑处理到一半时软件退出（整个运行时直接停掉，停在不同的地方），重新启动后再到期一次：
/// 每个计划时间都有着落（执行过、中断或记成错过），而且只有一次；按任务和计划时间逐个核对
/// 实际发出的命令：每个计划时间最多发一次，执行成功的正好一次。
#[test]
fn exiting_in_the_middle_of_catch_up_neither_repeats_nor_loses_times() {
    for iteration in 0..16u64 {
        let root = std::env::temp_dir()
            .join(format!("sealantern-automation-exit-{}-{iteration}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // 断言失败时也删掉
        let _cleanup = TempRoot(root.clone());
        let first = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (ids, base, now, service) = first.block_on(async {
            let fixture = Fixture::at(&root, true).await;
            fixture.host().set_running(true);
            let mut ids = Vec::new();
            for index in 0..3 {
                let mut every_minute =
                    draft(vec![command("a1", &format!("say t{index}"), WhenUnmet::Skip)]);
                every_minute.name = format!("t{index}");
                every_minute.trigger =
                    AutomationTrigger::Schedule { cron_expression: "0 * * * * *".into() };
                every_minute.settings = AutomationSettings {
                    catch_up: true,
                    catch_up_limit: 2,
                    when_running: WhenRunning::Queue,
                    ..AutomationSettings::default()
                };
                ids.push(fixture.service.create(every_minute).await.unwrap().id);
            }
            let now = chrono::Utc::now().timestamp();
            let base = chrono::DateTime::from_timestamp(now - now.rem_euclid(60), 0).unwrap()
                - chrono::Duration::minutes(20);
            let database = sealantern_feature::server::open_instance_database(&fixture.dir)
                .await
                .unwrap();
            for id in &ids {
                sealantern_feature::server::automation::store::reset_progress(
                    &database,
                    id,
                    Some(base),
                    &[],
                )
                .await
                .unwrap();
            }
            drop(database);
            fixture.service.runtime.lock().await.tasks.clear();
            fixture.service.reload_all().await.unwrap();
            let now = base + chrono::Duration::minutes(10) + chrono::Duration::seconds(90);
            let service = fixture.service.clone();
            tokio::spawn(async move { service.fire_due(now).await });
            // 在不同的地方「退出」
            tokio::time::sleep(Duration::from_micros(iteration * 700)).await;
            let service = fixture.service.clone();
            std::mem::forget(fixture);
            (ids, base, now, service)
        });
        first.shutdown_timeout(Duration::from_millis(0));
        let sent_before = service.host.sent_per_planned();
        std::mem::forget(service);

        let second = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        second.block_on(async {
            let fixture = Fixture::at(&root, false).await;
            fixture.host().set_running(true);
            fixture.service.reload_all().await.unwrap();
            fixture.service.recover().await;
            let later = now + chrono::Duration::seconds(30);
            fixture.service.fire_due(later).await;
            fixture.due_settled().await;
            for id in &ids {
                fixture.settle(id).await;
            }
            let mut sent = sent_before.clone();
            for (key, count) in fixture.host().sent_per_planned() {
                *sent.entry(key).or_default() += count;
            }
            for id in &ids {
                let runs = fixture
                    .service
                    .task_runs(SERVER, id, None, 500)
                    .await
                    .unwrap()
                    .runs;
                let mut seen: HashMap<chrono::DateTime<chrono::Utc>, usize> = HashMap::new();
                for run in &runs {
                    if run.status == RunStatus::Missed {
                        for segment in &run.missed {
                            for index in 0..segment.count {
                                let at = segment.start
                                    + chrono::Duration::seconds(
                                        i64::from(segment.step_seconds) * i64::from(index),
                                    );
                                *seen.entry(at).or_default() += 1;
                            }
                        }
                    } else {
                        let at = run
                            .trigger
                            .planned_at
                            .expect("scheduled runs know their time");
                        *seen.entry(at).or_default() += 1;
                        let commands = sent.get(&(id.clone(), at)).copied().unwrap_or(0);
                        if run.status == RunStatus::Succeeded {
                            assert_eq!(commands, 1, "iteration {iteration}, {id} at {at}");
                        }
                    }
                }
                // 空档里的 10 个、第一次到期时准点的第 11 分钟、重启后到期的第 12 分钟
                for minute in 1..=12 {
                    let at = base + chrono::Duration::minutes(minute);
                    assert_eq!(
                        seen.get(&at).copied(),
                        Some(1),
                        "iteration {iteration}, task {id}, minute {minute}: {runs:#?}"
                    );
                }
                assert_eq!(seen.len(), 12, "iteration {iteration}: {seen:?}");
            }
            // 同一个计划时间的命令不会发两遍
            for ((id, at), count) in &sent {
                assert_eq!(*count, 1, "iteration {iteration}: {id} at {at} sent {count} times");
            }
        });
        second.shutdown_timeout(Duration::from_millis(100));
    }
}

/// 停用时把「检查到的时间点」清掉：之后（哪怕是软件关着时在文件里）重新启用，
/// 停用期间的时间点不算错过、不补跑。
#[tokio::test]
async fn disabling_clears_the_schedule_checkpoint() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![wait("w", 1)]))
        .await
        .unwrap();
    let database = sealantern_feature::server::open_instance_database(&fixture.dir)
        .await
        .unwrap();
    let checkpoint =
        || sealantern_feature::server::automation::store::checked_until(&database, &task.id);
    fixture.service.write_resets(None).await;
    assert!(checkpoint().await.unwrap().is_some());

    fixture
        .service
        .set_enabled(SERVER, &task.id, false)
        .await
        .unwrap();
    fixture.service.write_resets(None).await;
    assert_eq!(checkpoint().await.unwrap(), None);
}
