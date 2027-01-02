//! 恢复备份期间的任务

use super::*;

/// 一台服务器正在恢复备份（或者恢复在等着开始）时，别的服务器的定时照常准点，调度不等它；
/// 这台服务器到期的先不处理，进度留着，恢复完再算。
#[tokio::test]
async fn a_restore_on_one_server_does_not_hold_up_other_servers() {
    const OTHER: &str = "other";
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    fixture
        .host()
        .running
        .lock()
        .unwrap()
        .insert(OTHER.into(), true);
    let other_dir = fixture.dir.parent().unwrap().join(OTHER);
    std::fs::create_dir_all(&other_dir).unwrap();
    InstanceService::create(fixture.service.instance.as_ref(), spec_for(OTHER, other_dir))
        .await
        .unwrap();
    let every_minute = |server: &str, text: &str| {
        let mut task = draft(vec![command("a1", text, WhenUnmet::Skip)]);
        task.server_id = server.into();
        task.trigger = AutomationTrigger::Schedule { cron_expression: "0 * * * * *".into() };
        task
    };
    let here = fixture
        .service
        .create(every_minute(SERVER, "say here"))
        .await
        .unwrap();
    let there = fixture
        .service
        .create(every_minute(OTHER, "say there"))
        .await
        .unwrap();
    let due_at = |task_id: &str| {
        let service = fixture.service.clone();
        let key = TaskKey::new(if task_id == here.id { SERVER } else { OTHER }, task_id);
        async move {
            service
                .runtime
                .lock()
                .await
                .tasks
                .get(&key)
                .unwrap()
                .next_due
                .unwrap()
        }
    };
    let first = due_at(&here.id).await.max(due_at(&there.id).await);
    let now = first + chrono::Duration::seconds(5);

    // 这台服务器的恢复已经开始（拿着门），调度到它时拿不到
    let gate = fixture.service.restore_gate(SERVER).write_owned().await;
    tokio::time::timeout(Duration::from_secs(2), fixture.service.fire_due(now))
        .await
        .expect("另一台服务器的恢复不该挡住调度");
    commands_reach(&fixture, 1).await;
    assert_eq!(fixture.host().commands(), vec!["say there"]);
    assert!(due_at(&here.id).await <= now, "进度留着，没有跳过");

    // 恢复完再处理（和调度一样每次检查都看一遍：两个任务建在整分钟两边时，这台的上一个
    // 时间点晚了一分钟以上，在后台推算，推完才轮到它）
    drop(gate);
    for _ in 0..100 {
        fixture.service.fire_due(now).await;
        fixture.due_settled().await;
        if fixture.host().commands().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    commands_reach(&fixture, 2).await;
    assert_eq!(fixture.host().commands(), vec!["say there", "say here"]);
}

/// 恢复备份前停下这台服务器的自动任务：正在执行的取消（记录写完、不再发后面的命令）、排队的
/// 移出，恢复期间不开始新的；别的服务器照常。用真的备份和恢复，恢复后的数据库里没有一直
/// 「执行中」的记录；恢复完重新读，照常执行。
#[tokio::test]
async fn restoring_a_backup_stops_this_servers_tasks_first() {
    use sealantern_contract::backup::{BackupFormat, CompressionLevel, CreateBackupRequest};
    const OTHER: &str = "other";
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let layout_root = fixture
        .dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("layout");
    std::fs::create_dir_all(&layout_root).unwrap();
    let layout = sealantern_infra::platform::AppLayout::new(&layout_root, None);
    std::fs::create_dir_all(fixture.dir.join("world")).unwrap();
    std::fs::write(fixture.dir.join("world/level.dat"), b"old").unwrap();
    let backup = sealantern_feature::backup::create_backup(
        CreateBackupRequest {
            server_id: SERVER.into(),
            contents: vec![BackupContentType::World],
            format: BackupFormat::Zip,
            compression_level: CompressionLevel::Low,
            name: None,
        },
        fixture.dir.clone(),
        layout.clone(),
        |_| true,
    )
    .await
    .unwrap();

    let other_dir = fixture.dir.parent().unwrap().join(OTHER);
    std::fs::create_dir_all(&other_dir).unwrap();
    InstanceService::create(fixture.service.instance.as_ref(), spec_for(OTHER, other_dir))
        .await
        .unwrap();
    let mut on_other = draft(vec![command("o", "say other", WhenUnmet::Skip)]);
    on_other.server_id = OTHER.into();
    let on_other = fixture.service.create(on_other).await.unwrap();

    let mut slow = draft(vec![say("a", "one"), wait("w", 30), say("b", "two")]);
    slow.settings.when_running = WhenRunning::Queue;
    let task = fixture.service.create(slow).await.unwrap();
    assert_eq!(fixture.service.run_now(SERVER, &task.id).await.unwrap(), RunNowOutcome::Started);
    fixture.first_step_started(&task.id).await;
    assert_eq!(fixture.service.run_now(SERVER, &task.id).await.unwrap(), RunNowOutcome::Queued);

    let asked = std::time::Instant::now();
    let pause = fixture.service.pause_for_restore(SERVER).await;
    // 不用等 30 秒的等待走完
    assert!(asked.elapsed() < Duration::from_secs(5), "{:?}", asked.elapsed());
    assert!(
        fixture
            .service
            .active_runs(SERVER, &task.id)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        fixture.service.run_now(SERVER, &task.id).await,
        Err(AutomationServiceError::ServerRestoring)
    );
    assert_eq!(
        fixture
            .service
            .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
            .await
            .unwrap(),
        Accepted::Ignored
    );
    // 别的服务器照常
    assert_eq!(
        fixture.service.run_now(OTHER, &on_other.id).await.unwrap(),
        RunNowOutcome::Started
    );

    let restored = sealantern_feature::backup::restore_backup(
        backup.id,
        SERVER.into(),
        fixture.dir.clone(),
        layout,
        |_| true,
    )
    .await;
    fixture.service.reload_after_restore(SERVER).await;
    drop(pause);
    restored.unwrap();
    assert_eq!(std::fs::read(fixture.dir.join("world/level.dat")).unwrap(), b"old");

    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Cancelled, "{run:?}");
    // 写明是因为恢复备份取消的，和手动取消区分
    assert_eq!(run.error.as_ref().unwrap().message.code, "cancelled_for_restore");
    assert_eq!(fixture.host().commands(), vec!["say one"]);

    // 恢复完照常执行
    assert_eq!(fixture.service.run_now(SERVER, &task.id).await.unwrap(), RunNowOutcome::Started);
    fixture.cancel_current(&task.id).await;
    fixture.settle(&task.id).await;
    let runs = fixture
        .service
        .task_runs(SERVER, &task.id, None, 10)
        .await
        .unwrap()
        .runs;
    assert_eq!(runs.len(), 2);
    assert!(runs.iter().all(|run| run.status != RunStatus::Running));
}

/// 「先停服务器、备份、再启动」正在备份时要恢复这台服务器的备份：备份照常写完，但不再把服务器
/// 启动回来（恢复优先，不然恢复会因为服务器在运行而做不成）；这次记成因恢复备份取消。
/// 手动取消的照旧只是「已取消」，不带原因。
#[tokio::test]
async fn a_restore_waits_for_an_ongoing_backup_but_the_server_is_not_started_again() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    fixture
        .host()
        .backup_waits
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let task = fixture
        .service
        .create(draft(vec![backup(BackupWhenRunning::StopAndResume)]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    wait_cancellable(&fixture, &task.id, false).await;
    assert_eq!(fixture.host().calls(), vec!["stop"]);

    let service = fixture.service.clone();
    let pausing = tokio::spawn(async move { service.pause_for_restore(SERVER).await });
    while !fixture.service.is_restoring(SERVER) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // 恢复在等这次执行结束；备份写完
    fixture.host().backup_release.notify_one();
    let pause = tokio::time::timeout(Duration::from_secs(5), pausing)
        .await
        .expect("恢复等到备份写完就能开始")
        .unwrap();
    assert_eq!(fixture.host().calls(), vec!["stop", "backup"]);
    assert!(!fixture.host().is_running(SERVER).await.unwrap(), "不再启动服务器");
    fixture.service.reload_after_restore(SERVER).await;
    drop(pause);

    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Cancelled, "{run:?}");
    assert_eq!(run.error.as_ref().unwrap().message.code, "cancelled_for_restore");
    let step = &run.steps[0];
    assert_eq!(step.status, StepStatus::Succeeded);
    assert_eq!(step.message.as_ref().unwrap().code, "backup_done_not_resumed");
    assert!(fixture.host().commands().is_empty());

    // 手动取消：还是只有「已取消」
    fixture
        .host()
        .backup_waits
        .store(false, std::sync::atomic::Ordering::Relaxed);
    let waiting = fixture
        .service
        .create(draft(vec![wait("w", 30)]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &waiting.id).await.unwrap();
    fixture.first_step_started(&waiting.id).await;
    fixture.cancel_current(&waiting.id).await;
    fixture.settle(&waiting.id).await;
    let cancelled = fixture.only_run(&waiting.id).await;
    assert_eq!(cancelled.status, RunStatus::Cancelled);
    assert_eq!(cancelled.error, None);
}

/// 收到恢复请求、还在检查和解出备份时，「停服务器、备份、再启动」备份写完了：先不开服，等
/// 检查结果。检查通过（恢复开始）就不开服，这次记成因恢复备份取消；检查不通过（坏包）照常开服，
/// 任务不受影响。检查先完成、备份后写完时也一样不开服。都不会互相等住。
#[tokio::test]
async fn automatic_starts_wait_for_a_pending_restore_check() {
    async fn backing_up(fixture: &Fixture) -> String {
        fixture.host().set_running(true);
        fixture
            .host()
            .backup_waits
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let task = fixture
            .service
            .create(draft(vec![backup(BackupWhenRunning::StopAndResume)]))
            .await
            .unwrap();
        fixture.service.run_now(SERVER, &task.id).await.unwrap();
        wait_cancellable(fixture, &task.id, false).await;
        task.id
    }
    let step_message = |run: &AutomationRun| run.steps[0].message.as_ref().unwrap().code.clone();

    // 备份先写完，检查后通过
    let fixture = Fixture::new(false).await;
    let task = backing_up(&fixture).await;
    let request = fixture.service.request_restore(SERVER).await;
    fixture.host().backup_release.notify_one();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.host().calls(), vec!["stop", "backup"], "等检查结果，先不开服");
    let pause =
        tokio::time::timeout(Duration::from_secs(5), fixture.service.pause_for_restore(SERVER))
            .await
            .expect("不会互相等住");
    assert_eq!(fixture.host().calls(), vec!["stop", "backup"]);
    let run = fixture.only_run(&task).await;
    assert_eq!(run.error.as_ref().unwrap().message.code, "cancelled_for_restore");
    assert_eq!(step_message(&run), "backup_done_not_resumed");
    fixture.service.reload_after_restore(SERVER).await;
    drop(pause);
    drop(request);

    // 检查先通过（停任务），备份后写完
    let fixture = Fixture::new(false).await;
    let task = backing_up(&fixture).await;
    let request = fixture.service.request_restore(SERVER).await;
    let service = fixture.service.clone();
    let pausing = tokio::spawn(async move { service.pause_for_restore(SERVER).await });
    while !fixture.service.is_restoring(SERVER) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    fixture.host().backup_release.notify_one();
    let pause = tokio::time::timeout(Duration::from_secs(5), pausing)
        .await
        .expect("不会互相等住")
        .unwrap();
    assert_eq!(fixture.host().calls(), vec!["stop", "backup"]);
    assert_eq!(step_message(&fixture.only_run(&task).await), "backup_done_not_resumed");
    drop(pause);
    drop(request);

    // 坏包：检查不通过，放掉请求后照常开服，执行照常成功
    let fixture = Fixture::new(false).await;
    let task = backing_up(&fixture).await;
    let request = fixture.service.request_restore(SERVER).await;
    fixture.host().backup_release.notify_one();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.host().calls(), vec!["stop", "backup"]);
    drop(request);
    fixture.settle(&task).await;
    assert_eq!(fixture.host().calls(), vec!["stop", "backup", "start"]);
    let run = fixture.only_run(&task).await;
    assert_eq!(run.status, RunStatus::Succeeded);
    assert_eq!(step_message(&run), "backup_done_resumed");

    // 「启动服务器」在等检查结果时可以取消，取消了不开服
    let fixture = Fixture::new(false).await;
    let start = fixture
        .service
        .create(draft(vec![AutomationAction::Start {
            id: "s".into(),
            wait_ready: false,
            timeout_seconds: 30,
            when_unmet: WhenUnmet::Fail,
        }]))
        .await
        .unwrap();
    let request = fixture.service.request_restore(SERVER).await;
    fixture.service.run_now(SERVER, &start.id).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    fixture.cancel_current(&start.id).await;
    fixture.settle(&start.id).await;
    assert!(fixture.host().calls().is_empty());
    let run = fixture.only_run(&start.id).await;
    assert_eq!((run.status, run.error), (RunStatus::Cancelled, None));
    drop(request);
}

/// 恢复失败也要放开，之后照常执行。
#[tokio::test]
async fn a_failed_restore_still_lets_tasks_run_again() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(draft(vec![say("a", "one")]))
        .await
        .unwrap();
    {
        let _pause = fixture.service.pause_for_restore(SERVER).await;
        assert_eq!(
            fixture.service.run_now(SERVER, &task.id).await,
            Err(AutomationServiceError::ServerRestoring)
        );
        // 恢复期间不能改这台服务器的任务（文件所在的目录马上要被换掉）
        assert_eq!(
            fixture
                .service
                .set_enabled(SERVER, &task.id, false)
                .await
                .map(|_| ()),
            Err(AutomationServiceError::ServerRestoring)
        );
        // 恢复失败：照样重新读，再放开
        fixture.service.reload_after_restore(SERVER).await;
    }
    assert_eq!(fixture.service.run_now(SERVER, &task.id).await.unwrap(), RunNowOutcome::Started);
    fixture.settle(&task.id).await;
    assert_eq!(fixture.host().commands(), vec!["say one"]);
}
