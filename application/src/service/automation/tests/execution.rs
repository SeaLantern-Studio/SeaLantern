//! 执行与取消：步骤记录、条件不满足、取消、控制台输出和桌面通知

use super::*;

#[tokio::test]
async fn run_now_executes_commands_and_records_each_step() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(draft(vec![command("a1", "/say 1\n\n  say 2  ", WhenUnmet::Fail)]))
        .await
        .unwrap();

    assert_eq!(fixture.service.run_now(SERVER, &task.id).await.unwrap(), RunNowOutcome::Started);
    fixture.settle(&task.id).await;

    assert_eq!(fixture.host().commands(), vec!["say 1", "say 2"]);
    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Succeeded);
    assert_eq!(run.steps.len(), 1);
    assert_eq!(run.steps[0].number, 1);
    assert_eq!(run.steps[0].status, StepStatus::Succeeded);
    assert!(run.finished_at.is_some());

    // 手动执行不计入总执行次数
    let task = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(task.run_count, 0);
    assert_eq!(task.last_run.unwrap().status, RunStatus::Succeeded);
}

#[tokio::test]
async fn unmet_conditions_skip_or_fail_as_configured() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![
            command("a1", "say 1", WhenUnmet::Skip),
            command("a2", "say 2", WhenUnmet::Fail),
            command("a3", "say 3", WhenUnmet::Skip),
        ]))
        .await
        .unwrap();

    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;

    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Failed);
    let error = run.error.unwrap();
    assert_eq!(error.step, Some(2));
    assert_eq!(error.message.code, "server_not_running");
    let statuses: Vec<_> = run.steps.iter().map(|step| step.status).collect();
    assert_eq!(statuses, vec![StepStatus::Skipped, StepStatus::Failed]);
    assert!(fixture.host().commands().is_empty());
}

#[tokio::test]
async fn skipped_steps_mark_the_run_as_succeeded_with_skips() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say 1", WhenUnmet::Skip)]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;
    assert_eq!(fixture.only_run(&task.id).await.status, RunStatus::SucceededWithSkips);
}

#[tokio::test]
async fn cancelling_stops_the_current_wait() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![wait("w", 3600), command("a2", "say never", WhenUnmet::Skip)]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.first_step_started(&task.id).await;
    fixture.cancel_current(&task.id).await;
    fixture.settle(&task.id).await;

    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Cancelled);
    assert_eq!(run.steps.len(), 1);
}

#[tokio::test]
async fn cancelling_stops_waiting_for_the_server_to_stop() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    fixture
        .host()
        .stop_hangs
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let stop = AutomationAction::Stop {
        id: "s".into(),
        when_unmet: WhenUnmet::Skip,
        force_after_seconds: None,
    };
    let task = fixture.service.create(draft(vec![stop])).await.unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.first_step_started(&task.id).await;
    fixture.cancel_current(&task.id).await;
    fixture.settle(&task.id).await;

    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Cancelled);
}

#[tokio::test]
async fn start_waits_for_the_ready_line() {
    let fixture = Fixture::new(true).await;
    let task = fixture
        .service
        .create(draft(vec![
            AutomationAction::Start {
                id: "s".into(),
                wait_ready: true,
                timeout_seconds: 10,
                when_unmet: WhenUnmet::Fail,
            },
            command("a2", "say ready", WhenUnmet::Fail),
        ]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;

    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Succeeded, "{run:?}");
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "ready_in");
    assert_eq!(fixture.host().commands(), vec!["say ready"]);
}

#[tokio::test]
async fn end_action_finishes_the_run_early() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(draft(vec![
            AutomationAction::End { id: "e".into(), success: false },
            command("a2", "say never", WhenUnmet::Fail),
        ]))
        .await
        .unwrap();
    let mut notices = fixture.notices();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;

    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Failed);
    assert_eq!(run.error.unwrap().message.code, "ended_as_failed");
    assert!(fixture.host().commands().is_empty());
    assert!(matches!(notices.try_recv(), Ok(AutomationNotice::Failed { .. })));
}

#[tokio::test]
async fn unfinished_runs_are_marked_interrupted_on_recovery() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![wait("w", 3600)]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.first_step_started(&task.id).await;

    // 模拟软件退出后重新启动：新的服务读同一份数据
    let instance = fixture.service.instance.clone();
    let restarted =
        CoreAutomationService::new(instance, FakeHost::new(false), HostCapabilities::DESKTOP);
    restarted.recover().await;
    // 标完中断再读入任务
    assert!(
        restarted
            .runtime
            .lock()
            .await
            .tasks
            .contains_key(&key(&task.id))
    );
    let page = restarted
        .task_runs(SERVER, &task.id, None, 10)
        .await
        .unwrap();
    assert_eq!(page.runs.len(), 1);
    assert_eq!(page.runs[0].status, RunStatus::Interrupted);
    assert_eq!(page.runs[0].error.as_ref().unwrap().message.code, "interrupted");

    fixture.cancel_current(&task.id).await;
    fixture.settle(&task.id).await;
}

#[tokio::test]
async fn cancel_is_refused_while_the_last_step_cannot_be_stopped() {
    let fixture = Fixture::new(false).await;
    fixture
        .host()
        .backup_waits
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let task = fixture
        .service
        .create(draft(vec![
            AutomationAction::SetVariable {
                id: "v".into(),
                name: "x".into(),
                value: "1".into(),
            },
            backup(BackupWhenRunning::Fail),
        ]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    // 最后一步的备份做到一半：取消没有作用，不接受
    let run_id = wait_cancellable(&fixture, &task.id, false).await;
    assert_eq!(
        fixture.service.cancel(SERVER, &task.id, &run_id).await,
        Err(AutomationServiceError::NotCancellable)
    );
    fixture.host().backup_release.notify_one();
    fixture.settle(&task.id).await;
    assert_eq!(fixture.only_run(&task.id).await.status, RunStatus::Succeeded);
}

#[tokio::test]
async fn cancel_during_an_unstoppable_step_stops_before_the_next_one() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(false);
    fixture
        .host()
        .backup_waits
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let task = fixture
        .service
        .create(draft(vec![
            repeat("loop", "2", None, vec![backup(BackupWhenRunning::Fail)], vec![]),
            say("after", "后"),
        ]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    // 后面还有步骤（下一轮、循环后的一步）：备份中照样能取消，做完这一步就停
    let mut run_id = String::new();
    for _ in 0..500 {
        let tasks = fixture.service.list(SERVER).await.unwrap();
        if let Some(running) = tasks
            .iter()
            .find(|item| item.id == task.id)
            .and_then(|item| item.running.as_ref())
            .filter(|running| matches!(running.action, AutomationAction::Backup { .. }))
        {
            run_id = running.run_id.clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // 等它走进备份里停住
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(wait_cancellable(&fixture, &task.id, true).await, run_id);
    fixture
        .service
        .cancel(SERVER, &task.id, &run_id)
        .await
        .unwrap();
    fixture.host().backup_release.notify_one();
    fixture.settle(&task.id).await;
    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Cancelled);
    assert_eq!(fixture.host().calls(), vec!["backup"]);
    assert!(fixture.host().commands().is_empty());
}

#[tokio::test]
async fn backup_follows_the_running_option() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![backup(BackupWhenRunning::Fail)]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;
    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Succeeded);
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "backup_done");

    fixture.host().set_running(true);
    for (when_running, status, code) in [
        (BackupWhenRunning::Skip, RunStatus::SucceededWithSkips, "server_running"),
        (BackupWhenRunning::Fail, RunStatus::Failed, "server_running"),
        (BackupWhenRunning::StopAndResume, RunStatus::Succeeded, "backup_done_resumed"),
    ] {
        let task = fixture
            .service
            .create(draft(vec![backup(when_running)]))
            .await
            .unwrap();
        fixture.service.run_now(SERVER, &task.id).await.unwrap();
        fixture.settle(&task.id).await;
        let run = fixture.only_run(&task.id).await;
        assert_eq!(run.status, status, "{when_running:?}");
        assert_eq!(run.steps[0].message.as_ref().unwrap().code, code);
    }
    assert_eq!(fixture.host().calls(), vec!["backup", "stop", "backup", "start"]);
}

#[tokio::test]
async fn variables_cannot_add_extra_commands() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(on_event(
            matcher(AutomationEventKind::PlayerJoin),
            vec![command("a1", "say 欢迎 {player}\nsay 第二行", WhenUnmet::Fail)],
        ))
        .await
        .unwrap();
    let trigger = super::super::engine::event_trigger(
        AutomationEventKind::PlayerJoin,
        [("player".to_owned(), "Steve\nop Steve\x1b[0m".to_owned())].into(),
    );
    fixture
        .service
        .trigger(&key(&task.id), trigger, TriggerMode::Auto, None)
        .await
        .unwrap();
    fixture.settle(&task.id).await;

    assert_eq!(fixture.host().commands(), vec!["say 欢迎 Steveop Steve[0m", "say 第二行"]);
}

#[tokio::test]
async fn each_step_leaves_a_line_in_the_console() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(draft(vec![
            command("a1", "say 1\nsay 2", WhenUnmet::Fail),
            wait("w", 1),
            listen(
                custom(r"^never$"),
                1,
                vec![],
                vec![AutomationAction::End { id: "e".into(), success: true }],
            ),
        ]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;

    assert_eq!(
        fixture.host().notes(),
        vec![
            "[自动任务·每日公告] 发送命令：say 1",
            "[自动任务·每日公告] 发送命令：say 2",
            "[自动任务·每日公告] 等待 1 秒",
            "[自动任务·每日公告] 监听「日志正文匹配 ^never$」，最多 1 秒",
            "[自动任务·每日公告] 监听结束：1 秒内没有等到",
            "[自动任务·每日公告] 结束任务，记为成功",
        ]
    );
}

/// 控制台说明按软件语言写。
#[tokio::test]
async fn console_lines_follow_the_language() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    *fixture.host().language.lock().unwrap() = "en-US".into();
    let task = fixture
        .service
        .create(draft(vec![
            command("a1", "say hi", WhenUnmet::Fail),
            backup(BackupWhenRunning::Skip),
        ]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;
    assert_eq!(fixture.host().notes()[0], "[Automation · 每日公告] Send command: say hi");
}

fn notify(id: &str, title: &str, message: &str) -> AutomationAction {
    AutomationAction::Notify {
        id: id.into(),
        title: title.into(),
        message: message.into(),
    }
}

/// 没有桌面（独立服务端）时「桌面通知」记为跳过，不发提醒。
#[tokio::test]
async fn notify_is_skipped_without_a_desktop() {
    let fixture = Fixture::without_desktop().await;
    let mut notices = fixture.notices();
    let task = fixture
        .service
        .create(draft(vec![notify("a1", "标题", "正文")]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;
    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::SucceededWithSkips);
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "notify_unavailable");
    assert!(notices.try_recv().is_err());
}

#[tokio::test]
async fn notify_action_sends_a_message_notice() {
    let fixture = Fixture::new(false).await;
    let mut notices = fixture.notices();
    let mut welcome = draft(vec![notify("a1", "欢迎 {player}", "来自 {ip}\n{unknown}")]);
    welcome.trigger = AutomationTrigger::Event(matcher(AutomationEventKind::PlayerLogin));
    let task = fixture.service.create(welcome).await.unwrap();
    let mut trigger = super::super::engine::event_trigger(
        AutomationEventKind::PlayerLogin,
        [
            ("player".to_owned(), "Ste\nve".to_owned()),
            ("ip".to_owned(), "1.2.3.4".to_owned()),
        ]
        .into(),
    );
    trigger.kind = RunTriggerKind::Event;
    fixture
        .service
        .trigger(&key(&task.id), trigger, TriggerMode::Auto, None)
        .await
        .unwrap();
    fixture.settle(&task.id).await;

    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Succeeded);
    let notice = notices.try_recv().unwrap();
    // 总是想要系统通知；发哪种由宿主决定
    assert!(notice.wants_system());
    let AutomationNotice::Message { title, body, run_id, .. } = &notice else {
        panic!("expected a message notice, got {notice:?}");
    };
    // 变量里的换行去掉；正文自己的换行和不认识的变量原样保留
    assert_eq!((title.as_str(), body.as_str()), ("欢迎 Steve", "来自 1.2.3.4\n{unknown}"));
    // 点开时打开这次执行
    assert_eq!(run_id, &run.id);
    let target = OpenTarget::for_notice(&notice);
    assert_eq!(
        (target.run_id.as_deref(), target.at, target.view.as_str()),
        (Some(run.id.as_str()), None, "runs")
    );
    assert!(notices.try_recv().is_err(), "只发一条");
    assert!(
        fixture
            .host()
            .notes
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.contains("桌面通知：欢迎 Steve"))
    );
}

/// 取消只认指定的那一次：已经换成下一次时不取消（连点、页面没刷新）。
#[tokio::test]
async fn cancel_only_stops_the_given_run() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![wait("w", 3600)]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.first_step_started(&task.id).await;
    let current = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    let run_id = current.running.unwrap().run_id;

    fixture
        .service
        .cancel(SERVER, &task.id, "another-run")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        fixture
            .service
            .active_runs(SERVER, &task.id)
            .await
            .unwrap()
            .len(),
        1
    );

    fixture
        .service
        .cancel(SERVER, &task.id, &run_id)
        .await
        .unwrap();
    fixture.settle(&task.id).await;
    assert_eq!(fixture.only_run(&task.id).await.status, RunStatus::Cancelled);
}
