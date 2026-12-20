//! 判断、循环、设置变量和表达式

use super::*;

#[tokio::test]
async fn if_runs_the_matching_branch_and_records_the_values() {
    let (fixture, run) = run_once(vec![
        set("s", "n", "5"),
        when(
            "if",
            condition("{n}", CompareOp::Gt, "3"),
            vec![say("t", "大")],
            vec![say("f", "小")],
        ),
        say("after", "完"),
    ])
    .await;

    assert_eq!(fixture.host().commands(), vec!["say 大", "say 完"]);
    assert_eq!(run.status, RunStatus::Succeeded, "{run:?}");
    // 不成立分支（第 4 步）没走
    let numbers: Vec<_> = run.steps.iter().map(|step| step.number).collect();
    assert_eq!(numbers, vec![1, 2, 3, 5]);
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "variable_set");
    let decided = &run.steps[1];
    assert_eq!(decided.message.as_ref().unwrap().code, "condition_met");
    assert_eq!(
        decided.checks,
        vec![ConditionCheck {
            left: "5".into(),
            op: CompareOp::Gt,
            right: "3".into(),
            met: true
        }]
    );
}

#[tokio::test]
async fn loops_count_rounds_and_set_variable_accumulates_outside() {
    let (fixture, run) = run_once(vec![
        set("s0", "sum", "0"),
        repeat(
            "loop",
            "3",
            None,
            vec![set("s1", "sum", "{= {sum} + {i}}"), set("s2", "inner", "x"), say("c", "{i}")],
            vec![],
        ),
        // 循环变量和循环里新建的变量出了循环就没了，命令里原样保留
        say("after", "{sum} {i} {inner}"),
    ])
    .await;

    assert_eq!(fixture.host().commands(), vec!["say 1", "say 2", "say 3", "say 6 {i} {inner}"]);
    assert_eq!(run.status, RunStatus::Succeeded, "{run:?}");
    let looped = &run.steps[1];
    assert_eq!(looped.number, 2);
    assert_eq!(looped.message.as_ref().unwrap().code, "loop_finished");
    // 循环体的步骤记下第几轮
    let body: Vec<_> = run
        .steps
        .iter()
        .filter(|step| step.number == 5)
        .map(|step| step.rounds.clone())
        .collect();
    assert_eq!(body, vec![vec![1], vec![2], vec![3]]);
    assert_eq!(run.steps.last().unwrap().number, 6);
    assert!(run.steps.last().unwrap().rounds.is_empty());
}

#[tokio::test]
async fn exit_conditions_are_checked_before_or_after_each_round() {
    let exit = |check| LoopExit {
        check,
        condition: condition("{i}", CompareOp::Ge, "2"),
    };
    let (fixture, run) = run_once(vec![repeat(
        "loop",
        "5",
        Some(exit(ExitCheck::BeforeRound)),
        vec![say("c", "{i}")],
        vec![say("never", "没满足")],
    )])
    .await;
    assert_eq!(fixture.host().commands(), vec!["say 1"]);
    let message = run.steps[0].message.clone().unwrap();
    assert_eq!(
        (message.code.as_str(), message.params["round"].as_str()),
        ("loop_exit_before", "2")
    );
    assert!(run.steps[0].checks[0].met);

    let (fixture, run) = run_once(vec![repeat(
        "loop",
        "5",
        Some(exit(ExitCheck::AfterRound)),
        vec![say("c", "{i}")],
        vec![],
    )])
    .await;
    assert_eq!(fixture.host().commands(), vec!["say 1", "say 2"]);
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "loop_exit_after");
}

#[tokio::test]
async fn exit_unmet_branch_runs_only_when_all_rounds_pass() {
    let never = LoopExit {
        check: ExitCheck::AfterRound,
        condition: condition("{i}", CompareOp::Gt, "10"),
    };
    let (fixture, run) = run_once(vec![repeat(
        "loop",
        "2",
        Some(never),
        vec![say("c", "{i}")],
        vec![say("unmet", "跑满了")],
    )])
    .await;
    assert_eq!(fixture.host().commands(), vec!["say 1", "say 2", "say 跑满了"]);
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "loop_exit_unmet");
    // 循环体 1 步（第 2 步），跑满分支从第 3 步开始
    assert_eq!(run.steps.last().unwrap().number, 3);
}

#[tokio::test]
async fn before_round_exit_is_only_checked_before_each_round() {
    // 「每轮开始前」只在开始前判断：最后一轮里才满足的，跑满后照样走「跑满仍未满足」
    let until_ok = LoopExit {
        check: ExitCheck::BeforeRound,
        condition: condition("{ok}", CompareOp::Eq, "1"),
    };
    let (fixture, run) = run_once(vec![
        set("init", "ok", "0"),
        repeat(
            "loop",
            "3",
            Some(until_ok),
            vec![when(
                "last",
                condition("{i}", CompareOp::Eq, "3"),
                vec![set("done", "ok", "1")],
                vec![],
            )],
            vec![say("unmet", "跑满了")],
        ),
    ])
    .await;
    assert_eq!(fixture.host().commands(), vec!["say 跑满了"]);
    assert_eq!(run.steps[1].message.as_ref().unwrap().code, "loop_exit_unmet");
}

#[tokio::test]
async fn exit_unmet_branch_is_kept_but_never_runs_without_an_exit_condition() {
    // 编辑页关掉退出条件时分支里的步骤留着（灰显），执行时不会走到
    let (fixture, run) = run_once(vec![
        repeat("loop", "2", None, vec![say("c", "{i}")], vec![say("unmet", "跑满了")]),
        say("after", "完"),
    ])
    .await;
    assert_eq!(fixture.host().commands(), vec!["say 1", "say 2", "say 完"]);
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "loop_finished");
    assert_eq!(run.status, RunStatus::Succeeded);
}

#[tokio::test]
async fn break_and_continue_affect_the_innermost_loop() {
    let (fixture, run) = run_once(vec![repeat(
        "loop",
        "5",
        None,
        vec![
            when(
                "skip",
                condition("{i}", CompareOp::Eq, "2"),
                vec![AutomationAction::Continue { id: "c".into() }],
                vec![],
            ),
            when(
                "stop",
                condition("{i}", CompareOp::Eq, "4"),
                vec![AutomationAction::Break { id: "b".into() }],
                vec![],
            ),
            say("say", "{i}"),
        ],
        vec![],
    )])
    .await;
    assert_eq!(fixture.host().commands(), vec!["say 1", "say 3"]);
    let message = run.steps[0].message.clone().unwrap();
    assert_eq!((message.code.as_str(), message.params["round"].as_str()), ("loop_broken", "4"));
    assert_eq!(run.status, RunStatus::Succeeded);
}

#[tokio::test]
async fn expression_errors_fail_the_step() {
    let (fixture, run) = run_once(vec![set("s", "name", "abc"), say("c", "{= 2 * {name}}")]).await;
    assert!(fixture.host().commands().is_empty());
    assert_eq!(run.status, RunStatus::Failed);
    let error = run.error.unwrap();
    assert_eq!(error.step, Some(2));
    assert_eq!(error.message.code, "variable_not_number");
    assert_eq!(error.message.params["value"], "abc");

    let (_, run) = run_once(vec![
        set("s", "n", "300"),
        repeat("loop", "{n}", None, vec![say("c", "x")], vec![]),
    ])
    .await;
    let error = run.error.unwrap();
    assert_eq!((error.step, error.message.code.as_str()), (Some(2), "loop_times_invalid"));

    let (_, run) =
        run_once(vec![when("if", condition("{missing}", CompareOp::Eq, "x"), vec![], vec![])])
            .await;
    assert_eq!(run.error.unwrap().message.code, "variable_missing");
}

#[tokio::test]
async fn progress_shows_the_innermost_round() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(draft(vec![repeat("loop", "3", None, vec![wait("w", 60)], vec![])]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    for _ in 0..50 {
        let task = fixture
            .service
            .get(SERVER, &task.id)
            .await
            .unwrap()
            .unwrap();
        if let Some(running) = task.running.filter(|running| running.step == 2) {
            assert_eq!(running.total, 2);
            assert_eq!(running.round, Some(LoopRound { current: 1, total: 3 }));
            fixture.cancel_current(&task.id).await;
            fixture.settle(&task.id).await;
            let run = fixture.only_run(&task.id).await;
            assert_eq!(run.status, RunStatus::Cancelled);
            assert_eq!(run.steps[0].message.as_ref().unwrap().code, "cancelled");
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("loop never reached the wait step");
}

#[tokio::test]
async fn inspect_draft_reports_problems_and_preview() {
    let fixture = Fixture::new(false).await;
    let mut task = draft(vec![
        command("c", "list", WhenUnmet::Fail),
        listen(custom("^There are"), 5, vec![], vec![]),
        when(
            "if",
            condition("{x}", CompareOp::Eq, "1"),
            vec![command("c2", "list", WhenUnmet::Fail), {
                let mut inner = listen(custom("x"), 5, vec![], vec![]);
                if let AutomationAction::Listen { id, .. } = &mut inner {
                    *id = "l2".into();
                }
                inner
            }],
            vec![],
        ),
    ]);
    task.name = " ".into();
    let inspection = fixture.service.inspect_draft(&task);
    // 问题和保存时的检查一样：这里只有名字是空的
    let codes: Vec<_> = inspection
        .issues
        .iter()
        .map(|issue| (issue.action_id.clone(), issue.message.code.as_str()))
        .collect();
    assert_eq!(codes, vec![(None, "name_required")]);
    // 每天 4 点：下次执行在未来
    assert!(
        inspection
            .next_run_at
            .is_some_and(|at| at > chrono::Utc::now())
    );
}
