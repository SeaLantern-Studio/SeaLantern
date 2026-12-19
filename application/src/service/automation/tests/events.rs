//! 事件触发、监听、启动完成的判断和日志格式

use super::*;

#[tokio::test]
async fn log_events_trigger_tasks_with_variables() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let mut join = matcher(AutomationEventKind::PlayerJoin);
    join.players = vec!["steve".into()];
    let task = fixture
        .service
        .create(on_event(join, vec![command("a1", "say 欢迎 {player}", WhenUnmet::Fail)]))
        .await
        .unwrap();
    let _stop = fixture.dispatch().await;

    fixture
        .host()
        .print("\x1b[0m[20:14:02 INFO]: Alex joined the game");
    fixture
        .host()
        .print("[20:14:03 INFO]: <Alex> Steve joined the game");
    // 测试服是 paper，原版格式的行前缀对不上，不算
    fixture
        .host()
        .print("[20:14:04] [Server thread/INFO]: Alex joined the game");
    fixture
        .host()
        .print("[20:14:05 INFO]: Steve joined the game");

    let runs = fixture.runs(&task.id, 1).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].trigger.kind, RunTriggerKind::Event);
    assert_eq!(runs[0].trigger.event, Some(AutomationEventKind::PlayerJoin));
    assert_eq!(runs[0].trigger.variables["player"], "Steve");
    assert_eq!(fixture.host().commands(), vec!["say 欢迎 Steve"]);
}

#[tokio::test]
async fn state_events_trigger_tasks() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(on_event(
            matcher(AutomationEventKind::ServerCrashed),
            vec![AutomationAction::Start {
                id: "s".into(),
                wait_ready: false,
                timeout_seconds: 60,
                when_unmet: WhenUnmet::Skip,
            }],
        ))
        .await
        .unwrap();
    let _stop = fixture.dispatch().await;

    fixture.host().change(ServerLifecycleKind::Stopped);
    fixture
        .host()
        .change(ServerLifecycleKind::Crashed { exit_code: Some(1) });

    let runs = fixture.runs(&task.id, 1).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].trigger.event, Some(AutomationEventKind::ServerCrashed));
    assert_eq!(runs[0].trigger.variables["exit_code"], "1");
    assert_eq!(fixture.host().calls(), vec!["start"]);
}

#[tokio::test]
async fn listen_after_a_command_catches_the_immediate_reply() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    fixture
        .host()
        .reply("list", "[12:00:00 INFO]: There are 3 of a max of 20 players online: a, b, c");
    let task = fixture
        .service
        .create(draft(vec![
            command("a1", "list", WhenUnmet::Fail),
            listen(
                custom(r"^There are (?<count>\d+) of"),
                5,
                vec![command("m1", "say 在线 {count}", WhenUnmet::Fail)],
                vec![command("t1", "say 超时", WhenUnmet::Fail)],
            ),
            command("a3", "say 结束 {count}", WhenUnmet::Fail),
        ]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;

    // 分支里的变量出了分支就不能用
    assert_eq!(fixture.host().commands(), vec!["list", "say 在线 3", "say 结束 {count}"]);
    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Succeeded, "{run:?}");
    // 从上往下连续编号：超时分支（第 4 步）没走，监听之后的那一步是第 5 步
    let numbers: Vec<_> = run.steps.iter().map(|step| step.number).collect();
    assert_eq!(numbers, vec![1, 2, 3, 5]);
    assert_eq!(run.steps[1].message.as_ref().unwrap().code, "listen_matched");
}

#[tokio::test]
async fn listen_timeout_runs_the_timeout_branch() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(draft(vec![listen(
            matcher(AutomationEventKind::ServerStopped),
            1,
            vec![command("m1", "say 停了", WhenUnmet::Fail)],
            vec![AutomationAction::End { id: "e".into(), success: false }],
        )]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;

    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Failed);
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "listen_timeout");
    // 监听第 1 步，成功分支第 2 步，超时分支的「结束」是第 3 步
    assert_eq!(run.error.unwrap().step, Some(3));
    assert!(fixture.host().commands().is_empty());
}

#[tokio::test]
async fn recordings_copy_console_output_into_the_run() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    fixture
        .host()
        .reply("list", "[12:00:00 INFO]: There are 0 of a max of 20 players online:");
    fixture.host().reply("tps", "[12:00:01 INFO]: TPS: 20.0");
    let task = fixture
        .service
        .create(draft(vec![
            AutomationAction::RecordStop { id: "r0".into() },
            AutomationAction::RecordStart { id: "r1".into() },
            AutomationAction::RecordStart { id: "r1b".into() },
            command("a1", "list", WhenUnmet::Fail),
            AutomationAction::RecordStop { id: "r2".into() },
            command("a2", "say 不记录", WhenUnmet::Fail),
            AutomationAction::RecordStart { id: "r3".into() },
            command("a3", "tps", WhenUnmet::Fail),
        ]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;

    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Succeeded, "{run:?}");
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "record_not_active");
    // 已经在记录时再「开始记录」不做任何事，不会多出一段
    assert_eq!(run.steps[2].message.as_ref().unwrap().code, "record_already_active");
    // 和控制台一样全记：服务器的输出和软件的说明行（发送命令的那一行）都在
    assert_eq!(run.recordings.len(), 2, "{:?}", run.recordings);
    for (recording, command, reply) in [
        (
            &run.recordings[0],
            "list",
            "[12:00:00 INFO]: There are 0 of a max of 20 players online:",
        ),
        (&run.recordings[1], "tps", "[12:00:01 INFO]: TPS: 20.0"),
    ] {
        assert!(recording.iter().any(|line| line == reply), "{recording:?}");
        assert!(
            recording
                .iter()
                .any(|line| line != reply && line.contains(command)),
            "{recording:?}"
        );
        assert!(!recording.iter().any(|line| line.contains("不记录")), "{recording:?}");
    }
}

/// 「停止服务器」后面紧跟着等「服务器已停止」：监听只算上一步结束之后的事，但「服务器停止」
/// 是状态，开始监听时已经停了就直接算满足。
#[tokio::test]
async fn a_listen_for_a_state_the_server_is_already_in_passes_at_once() {
    let stopped = AutomationAction::Listen {
        id: "l".into(),
        matcher: matcher(AutomationEventKind::ServerStopped),
        timeout_seconds: 2,
        on_match: vec![set("ok", "x", "1")],
        on_timeout: vec![],
    };
    let stop = AutomationAction::Stop {
        id: "s".into(),
        force_after_seconds: None,
        when_unmet: WhenUnmet::Fail,
    };
    // 监听只算上一步结束之后的事；「服务器停止」是状态，停止那一步做完时已经停了，直接通过
    let (_fixture, run) = run_once(vec![stop, stopped]).await;
    assert_eq!(run.status, RunStatus::Succeeded);
    assert_eq!(run.steps[1].message.as_ref().unwrap().code, "listen_already");
}

#[tokio::test]
async fn a_listen_for_server_ready_passes_when_this_start_was_already_ready() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let _stop = fixture.dispatch().await;
    fixture
        .host()
        .print("[12:00:00 INFO]: Done (2.5s)! For help, type \"help\"");
    for _ in 0..200 {
        if fixture.service.ready_state(SERVER).is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let ready = AutomationAction::Listen {
        id: "l".into(),
        matcher: matcher(AutomationEventKind::ServerReady),
        timeout_seconds: 2,
        on_match: vec![say("ok", "{seconds}")],
        on_timeout: vec![],
    };
    let task = fixture.service.create(draft(vec![ready])).await.unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;
    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "listen_already");
    assert_eq!(fixture.host().commands(), vec!["say 2.5"]);
}

/// 认得出格式（Paper）时：服务器改过 log4j 前缀、套不上格式的行也认得出启动完成；
/// 同一次启动只触发一次。
#[tokio::test]
async fn server_ready_fires_once_per_start_even_with_a_changed_prefix() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(on_event(
            matcher(AutomationEventKind::ServerReady),
            vec![command("a1", "say ready {seconds}", WhenUnmet::Fail)],
        ))
        .await
        .unwrap();
    let _stop = fixture.dispatch().await;
    fixture
        .host()
        .print("2026-12-16 12:00:00 | Done (4.0s)! For help, type \"help\"");
    for _ in 0..200 {
        if !fixture.host().commands().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    fixture.settle(&task.id).await;
    fixture
        .host()
        .print("2026-12-16 12:00:05 | Done (4.0s)! For help, type \"help\"");
    tokio::time::sleep(Duration::from_millis(100)).await;
    fixture.settle(&task.id).await;
    assert_eq!(fixture.host().commands(), vec!["say ready 4.0"]);
}

/// 启动得快：这次的启动完成先于「已启动」处理到（两条广播，先后不一定）。启动完成照样算
/// 这次的：「已启动」晚到不清掉它，之后的监听马上满足，同一次启动再出现 Done 也不再触发。
#[tokio::test]
async fn a_ready_line_before_the_started_event_still_counts_for_this_start() {
    for gap in [0, 30] {
        let fixture = Fixture::new(false).await;
        fixture
            .service
            .create(on_event(
                matcher(AutomationEventKind::ServerReady),
                vec![say("r", "ready {seconds}")],
            ))
            .await
            .unwrap();
        let _stop = fixture.dispatch().await;
        fixture.host().set_running(true);
        fixture
            .host()
            .print("[12:00:00 INFO]: Done (1.5s)! For help, type \"help\"");
        tokio::time::sleep(Duration::from_millis(gap)).await;
        fixture.host().change(ServerLifecycleKind::Started);
        for _ in 0..200 {
            if !fixture.host().commands().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(fixture.service.ready_state(SERVER).as_deref(), Some("1.5"));

        let ready = AutomationAction::Listen {
            id: "l".into(),
            matcher: matcher(AutomationEventKind::ServerReady),
            timeout_seconds: 1,
            on_match: vec![],
            on_timeout: vec![],
        };
        let task = fixture.service.create(draft(vec![ready])).await.unwrap();
        fixture.service.run_now(SERVER, &task.id).await.unwrap();
        fixture.settle(&task.id).await;
        let run = fixture.only_run(&task.id).await;
        assert_eq!(run.steps[0].message.as_ref().unwrap().code, "listen_already");

        fixture
            .host()
            .print("[12:00:09 INFO]: Done (1.5s)! For help, type \"help\"");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(fixture.host().commands(), vec!["say ready 1.5"], "gap {gap}");
    }
}

/// 重启时旧进程的输出晚到（停止事件之后、新进程的启动事件前后）：不算新进程启动完成，
/// 新进程自己的启动完成照常触发一次。
#[tokio::test]
async fn output_of_the_previous_process_is_not_this_start() {
    let fixture = Fixture::new(false).await;
    fixture
        .service
        .create(on_event(
            matcher(AutomationEventKind::ServerReady),
            vec![say("r", "ready {seconds}")],
        ))
        .await
        .unwrap();
    let _stop = fixture.dispatch().await;
    fixture.host().set_running(true);
    fixture.host().change(ServerLifecycleKind::Started);
    fixture
        .host()
        .print("[12:00:00 INFO]: Done (1.5s)! For help, type \"help\"");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let old = fixture.host().last_run();

    // 旧进程停了，它的 Done 晚到
    fixture.host().set_running(false);
    fixture.host().change(ServerLifecycleKind::Stopped);
    fixture
        .host()
        .print_from(old, "[12:05:00 INFO]: Done (9.9s)! For help, type \"help\"");
    // 新进程起来了，旧进程又晚到一行
    fixture.host().set_running(true);
    fixture.host().change(ServerLifecycleKind::Started);
    fixture
        .host()
        .print_from(old, "[12:05:01 INFO]: Done (9.9s)! For help, type \"help\"");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(fixture.service.ready_state(SERVER), None);
    assert_eq!(fixture.host().commands(), vec!["say ready 1.5"]);

    fixture
        .host()
        .print("[12:06:00 INFO]: Done (3.0s)! For help, type \"help\"");
    for _ in 0..200 {
        if fixture.host().commands().len() > 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(fixture.host().commands(), vec!["say ready 1.5", "say ready 3.0"]);
    assert_eq!(fixture.service.ready_state(SERVER).as_deref(), Some("3.0"));
}

/// 连着启动两次、事件处理积压：新进程的启动完成先处理到，前一次启动的「已启动」后处理到，
/// 不清掉新进程的启动完成（不会让监听超时，也不会让新进程的第二行 Done 再触发一次）。
#[tokio::test]
async fn a_late_started_event_of_an_earlier_launch_keeps_the_new_ready_state() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let earlier = fixture.host().last_run();
    let newer = fixture.host().new_run(SERVER);
    assert!(
        fixture
            .service
            .note_ready(SERVER, newer, "2.0".into())
            .await
    );
    // 积压的：前一次启动的「已启动」现在才处理
    fixture.service.note_lifecycle(SERVER, earlier, true);
    assert_eq!(fixture.service.ready_state(SERVER).as_deref(), Some("2.0"));
    // 新进程又输出一行 Done：不算新的启动完成
    assert!(
        !fixture
            .service
            .note_ready(SERVER, newer, "2.0".into())
            .await
    );
    // 这一次自己的「已启动」晚到也不清
    fixture.service.note_lifecycle(SERVER, newer, true);
    assert_eq!(fixture.service.ready_state(SERVER).as_deref(), Some("2.0"));
    // 之后又启动了一次：清掉
    let third = fixture.host().new_run(SERVER);
    fixture.service.note_lifecycle(SERVER, third, true);
    assert_eq!(fixture.service.ready_state(SERVER), None);
}

/// 「启动并等待启动完成」等的期间进程被换掉（停了又被别的地方启动）：等的那个进程晚到的
/// Done 不算，这一步失败，后面的命令不发给新进程。
#[tokio::test]
async fn waiting_for_startup_fails_when_the_process_is_replaced() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![
            AutomationAction::Start {
                id: "s".into(),
                wait_ready: true,
                timeout_seconds: 30,
                when_unmet: WhenUnmet::Fail,
            },
            say("a", "after"),
        ]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    while !fixture.host().calls().contains(&"start") {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let waited = fixture.host().last_run();
    // 换了进程，原来那个的 Done 晚到
    fixture.host().new_run(SERVER);
    fixture
        .host()
        .print_from(waited, "[12:00:00 INFO]: Done (1.0s)! For help, type \"help\"");
    let started = std::time::Instant::now();
    fixture.settle(&task.id).await;
    assert!(started.elapsed() < Duration::from_secs(5));
    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Failed, "{run:?}");
    assert_eq!(run.error.as_ref().unwrap().message.code, "server_exited");
    assert!(fixture.host().commands().is_empty());
}

/// 「重启并等待启动完成」：旧进程关闭前输出的 Done 不算，等到新进程自己的才往下执行。
#[tokio::test]
async fn restart_and_wait_ignores_the_previous_process() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let old = fixture.host().last_run();
    let task = fixture
        .service
        .create(draft(vec![
            AutomationAction::Restart {
                id: "r".into(),
                wait_ready: true,
                timeout_seconds: 10,
            },
            say("a", "after"),
        ]))
        .await
        .unwrap();
    let service = fixture.service.clone();
    let checked = tokio::spawn(async move {
        // 已经订阅了日志（写出了「正在重启」的说明行），旧进程还在关
        while service.host.notes().is_empty() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        service
            .host
            .print_from(old, "[12:00:00 INFO]: Done (9.9s)! For help, type \"help\"");
        while !service.host.calls().contains(&"start") {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        // 新进程还没说启动完成：后面的命令不能已经发了
        let before = service.host.commands();
        service
            .host
            .print("[12:00:05 INFO]: Done (0.3s)! For help, type \"help\"");
        before
    });
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;
    assert!(checked.await.unwrap().is_empty());
    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Succeeded, "{run:?}");
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "ready_in");
    assert_eq!(fixture.host().commands(), vec!["say after"]);
}

/// 认不出日志格式时，「启动完成」来得比校准早：这次启动后第一次看到 `Done (…)!` 照样触发。
#[tokio::test]
async fn server_ready_fires_even_without_a_known_log_format() {
    let fixture = Fixture::with_core(false, "").await;
    fixture.host().set_running(true);
    let format = fixture.service.log_format(SERVER).await.unwrap();
    assert_eq!(format.status, LogFormatStatus::Unknown);
    let task = fixture
        .service
        .create(on_event(
            matcher(AutomationEventKind::ServerReady),
            vec![command("a1", "say 启动用了 {seconds} 秒", WhenUnmet::Fail)],
        ))
        .await
        .unwrap();
    let _stop = fixture.dispatch().await;
    fixture
        .host()
        .print("[12:00:00] [Server thread/INFO]: Done (3.25s)! For help, type \"help\"");
    for _ in 0..200 {
        if !fixture.host().commands().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    fixture.settle(&task.id).await;
    assert!(
        fixture
            .host()
            .commands()
            .contains(&"say 启动用了 3.25 秒".to_owned())
    );
    // 第二次（聊天里伪造的）不算
    fixture
        .host()
        .print("[12:01:00] [Server thread/INFO]: <Steve> Done (1s)!");
    tokio::time::sleep(Duration::from_millis(100)).await;
    fixture.settle(&task.id).await;
    let runs = fixture
        .service
        .task_runs(SERVER, &task.id, None, 10)
        .await
        .unwrap();
    assert_eq!(runs.runs.len(), 1);
}

#[tokio::test]
async fn log_format_is_calibrated_with_list_after_startup() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    fixture.host().reply(
        "list",
        "[12:00:00] [Server thread/INFO]: There are 0 of a max of 20 players online:",
    );
    let format = fixture.service.log_format(SERVER).await.unwrap();
    assert_eq!(format.status, LogFormatStatus::Core);

    // 没有用到日志的任务时不发 list
    let _stop = fixture.dispatch().await;
    fixture
        .host()
        .print("[12:00:00 INFO]: Done (1.2s)! For help, type \"help\"");
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(10)).await;
        fixture.service.calibrate_pending().await;
    }
    assert!(fixture.host().commands().is_empty());

    // 有了玩家加入的任务，下一次检查时校准
    let task = fixture
        .service
        .create(on_event(
            matcher(AutomationEventKind::PlayerJoin),
            vec![command("a1", "say 欢迎 {player}", WhenUnmet::Fail)],
        ))
        .await
        .unwrap();
    fixture.service.calibrate_pending().await;
    for _ in 0..200 {
        if fixture.service.log_format(SERVER).await.unwrap().status == LogFormatStatus::Calibrated {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let format = fixture.service.log_format(SERVER).await.unwrap();
    assert_eq!(format.status, LogFormatStatus::Calibrated);
    assert_eq!(fixture.host().commands(), vec!["list"]);
    assert_eq!(fixture.host().notes().len(), 1, "a note before calibrating");

    // 校准后按这台服务器实际的格式识别
    fixture
        .host()
        .print("[20:14:04] [Server thread/INFO]: Steve joined the game");
    let runs = fixture.runs(&task.id, 1).await;
    assert_eq!(runs[0].trigger.variables["player"], "Steve");

    // 服务器重新启动（新的进程）后作废，回到核心类型的格式
    fixture.host().set_running(false);
    fixture.host().set_running(true);
    fixture.host().change(ServerLifecycleKind::Started);
    for _ in 0..200 {
        if fixture.service.log_format(SERVER).await.unwrap().status == LogFormatStatus::Core {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(fixture.service.log_format(SERVER).await.unwrap().status, LogFormatStatus::Core);
}

/// 等到校准检查跑过几轮（校准在后台进行）。
async fn run_calibration_checks(fixture: &Fixture) {
    for _ in 0..50 {
        fixture.service.calibrate_pending().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn a_log_listen_inside_a_loop_still_calibrates() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let inner = listen(custom("hello"), 5, Vec::new(), Vec::new());
    fixture
        .service
        .create(draft(vec![repeat("r", "2", None, vec![inner], Vec::new())]))
        .await
        .unwrap();
    let _stop = fixture.dispatch().await;
    fixture
        .host()
        .print("[12:00:00 INFO]: Done (1.2s)! For help, type \"help\"");
    run_calibration_checks(&fixture).await;
    assert_eq!(fixture.host().commands(), vec!["list"]);
}

#[tokio::test]
async fn a_manual_log_prefix_replaces_detection() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let manual = r"^\[\d+:\d+:\d+\] \[[^\]]*\]: ";
    assert_eq!(
        fixture
            .service
            .set_log_prefix(SERVER, Some("[".into()))
            .await
            .unwrap_err(),
        AutomationServiceError::InvalidInput
    );
    let format = fixture
        .service
        .set_log_prefix(SERVER, Some(manual.into()))
        .await
        .unwrap();
    assert_eq!(format.status, LogFormatStatus::Manual);
    assert_eq!(format.prefix.as_deref(), Some(manual));
    // 切回自动识别会用什么：手动填了时不校准，是核心类型的内置格式
    assert_eq!(format.auto_status, LogFormatStatus::Core);
    assert!(format.auto_prefix.is_some());

    // 填了前缀就不再发 list，内置事件按它识别
    let task = fixture
        .service
        .create(on_event(
            matcher(AutomationEventKind::PlayerJoin),
            vec![command("a1", "say 欢迎 {player}", WhenUnmet::Fail)],
        ))
        .await
        .unwrap();
    let _stop = fixture.dispatch().await;
    fixture
        .host()
        .print("[20:14:00] [Server thread/INFO]: Done (1.2s)! For help, type \"help\"");
    run_calibration_checks(&fixture).await;
    fixture
        .host()
        .print("[20:14:04] [Server thread/INFO]: Steve joined the game");
    let runs = fixture.runs(&task.id, 1).await;
    assert_eq!(runs[0].trigger.variables["player"], "Steve");
    assert!(!fixture.host().commands().contains(&"list".to_owned()));

    // 存在设置文件里，服务器重新启动后照样用
    fixture.host().change(ServerLifecycleKind::Started);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        fixture.service.log_format(SERVER).await.unwrap().status,
        LogFormatStatus::Manual
    );

    // 清空改回自动识别
    let format = fixture
        .service
        .set_log_prefix(SERVER, Some("  ".into()))
        .await
        .unwrap();
    assert_eq!(format.status, LogFormatStatus::Core);
}

#[tokio::test]
async fn a_log_prefix_test_marks_lines_without_the_prefix() {
    let fixture = Fixture::new(false).await;
    let lines = vec!["[12:00:00 INFO]: hello".to_owned(), "at java.lang.Thread".to_owned()];
    let result = fixture.service.test_log_prefix(r"^\[[^\]]*\]: ", lines);
    assert_eq!(result.error, None);
    assert_eq!(result.lines[0].segments[0].kind, PatternSegmentKind::Prefix);
    assert_eq!(result.lines[0].segments[0].text, "[12:00:00 INFO]: ");
    assert_eq!(result.lines[1].segments.len(), 1);
    assert_eq!(result.lines[1].segments[0].kind, PatternSegmentKind::Text);
    assert!(
        fixture
            .service
            .test_log_prefix("(", Vec::new())
            .error
            .is_some()
    );
}

#[tokio::test]
async fn pattern_test_uses_the_server_log_format() {
    let fixture = Fixture::new(false).await;
    let result = fixture
        .service
        .test_pattern(
            SERVER,
            LogPart::Body,
            r"^(?<player>\w+) joined",
            vec![
                "[20:14:05 INFO]: Steve joined the game".into(),
                "[20:14:05 INFO]: <Alex> Steve joined the game".into(),
            ],
        )
        .await
        .unwrap();
    assert_eq!(result.error, None);
    assert_eq!(result.lines[0].variables.as_ref().unwrap()["player"], "Steve");
    assert_eq!(result.lines[1].variables, None);
    assert_eq!(
        fixture
            .service
            .test_pattern("missing", LogPart::Body, "x", Vec::new())
            .await
            .unwrap_err(),
        AutomationServiceError::ServerNotFound
    );
}

#[tokio::test]
async fn a_prefix_pattern_only_looks_at_the_prefix() {
    let fixture = Fixture::new(false).await;
    let lines = vec![
        "[20:14:05 ERROR]: Something broke".to_owned(),
        // 聊天里打的 ERROR 在正文里，匹配前缀的正则看不到
        "[20:14:05 INFO]: <Alex> [ERROR]: fake".to_owned(),
        "[20:14:05 INFO] [Essentials]: Steve paid 5".to_owned(),
        // 认不出前缀的行没有前缀
        "at java.lang.Thread.run(ERROR)".to_owned(),
    ];
    let result = fixture
        .service
        .test_pattern(SERVER, LogPart::Prefix, r"(?<level>ERROR)", lines)
        .await
        .unwrap();
    let matched: Vec<bool> = result
        .lines
        .iter()
        .map(|line| line.variables.is_some())
        .collect();
    assert_eq!(matched, vec![true, false, false, false]);
    assert_eq!(result.lines[0].variables.as_ref().unwrap()["level"], "ERROR");
    assert_eq!(result.lines[0].segments[1].kind, PatternSegmentKind::Group);

    let result = fixture
        .service
        .test_pattern(SERVER, LogPart::Prefix, "[", Vec::new())
        .await
        .unwrap();
    assert!(result.error.is_some());
}

#[tokio::test]
async fn prefix_and_body_patterns_must_both_match() {
    let fixture = Fixture::new(false).await;
    let matcher = EventMatcher {
        prefix_pattern: r"\[(?<plugin>\w+)\]: $".into(),
        ..custom(r"^(?<player>\w+) paid")
    };
    let task = fixture
        .service
        .create(on_event(matcher, vec![command("a1", "say {player} {plugin}", WhenUnmet::Skip)]))
        .await
        .unwrap();
    let _stop = fixture.dispatch().await;
    // 前缀里没有插件名：不算
    fixture.host().print("[20:14:04 INFO]: Alex paid 3");
    fixture
        .host()
        .print("[20:14:05 INFO] [Essentials]: Steve paid 5");
    let runs = fixture.runs(&task.id, 1).await;
    assert_eq!(runs.len(), 1);
    let variables = &runs[0].trigger.variables;
    assert_eq!(variables["plugin"], "Essentials");
    assert_eq!(variables["player"], "Steve");
}

#[tokio::test]
async fn plugin_output_does_not_trigger_built_in_events() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(on_event(
            matcher(AutomationEventKind::PlayerJoin),
            vec![command("a1", "say 欢迎 {player}", WhenUnmet::Skip)],
        ))
        .await
        .unwrap();
    let _stop = fixture.dispatch().await;
    // 插件把加入消息转发出来再打印一遍：不算
    fixture
        .host()
        .print("[20:14:04 INFO] [DiscordSRV]: Alex joined the game");
    fixture
        .host()
        .print("[20:14:05 INFO]: Steve joined the game");
    let runs = fixture.runs(&task.id, 1).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].trigger.variables["player"], "Steve");
}
