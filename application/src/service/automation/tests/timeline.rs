//! 日程里的计划时间

use super::*;

fn schedule_draft(name: &str, cron_expression: &str) -> AutomationTaskDraft {
    let mut task = draft(vec![wait("a1", 1)]);
    task.name = name.into();
    task.trigger = AutomationTrigger::Schedule { cron_expression: cron_expression.into() };
    task
}

#[tokio::test]
async fn planned_times_follow_the_real_schedule() {
    let fixture = Fixture::new(false).await;
    // 自定义表达式（每天 3:30 和 15:30）也能算出来
    let custom = fixture
        .service
        .create(schedule_draft("自定义", "0 30 3,15 * * *"))
        .await
        .unwrap();
    let hourly = fixture
        .service
        .create(schedule_draft("每小时", "0 0 * * * *"))
        .await
        .unwrap();
    let mut disabled = schedule_draft("停用", "0 0 * * * *");
    disabled.enabled = false;
    fixture.service.create(disabled).await.unwrap();

    let now = chrono::Utc::now();
    let to = now + chrono::Duration::days(2);
    let planned = fixture
        .service
        .planned_between(SERVER, now - chrono::Duration::days(1), to)
        .await
        .unwrap();

    let times = |task_id: &str| -> Vec<chrono::DateTime<chrono::Utc>> {
        planned
            .iter()
            .filter(|p| p.task_id == task_id)
            .flat_map(|p| p.times.iter())
            .flat_map(|segment| {
                (0..segment.count).map(move |index| {
                    segment.start
                        + chrono::Duration::seconds(
                            i64::from(segment.step_seconds) * i64::from(index),
                        )
                })
            })
            .collect()
    };
    assert_eq!(times(&custom.id).len(), 4, "两天里每天两次");
    assert!(planned.iter().any(|p| p.task_name == "自定义"));
    let hourly_times = times(&hourly.id);
    assert!((47..=48).contains(&hourly_times.len()), "{}", hourly_times.len());
    // 每小时一次合成一段
    let hourly_segments = &planned
        .iter()
        .find(|p| p.task_id == hourly.id)
        .unwrap()
        .times;
    assert_eq!(hourly_segments.len(), 1);
    assert_eq!(planned.len(), 2, "停用的不算");
    // 从现在算起
    assert!(hourly_times.iter().all(|at| *at > now && *at < to));
}

/// 从将来某一刻开始的区间包含起点那一刻（R3）。
#[tokio::test]
async fn planned_times_include_the_start_of_a_future_range() {
    let fixture = Fixture::new(false).await;
    let hourly = fixture
        .service
        .create(schedule_draft("每小时", "0 0 * * * *"))
        .await
        .unwrap();
    let now = chrono::Utc::now();
    let from = (now + chrono::Duration::days(1))
        .with_minute(0)
        .and_then(|at| at.with_second(0))
        .and_then(|at| at.with_nanosecond(0))
        .unwrap();
    let planned = fixture
        .service
        .planned_between(SERVER, from, from + chrono::Duration::days(1))
        .await
        .unwrap();
    let segment = planned
        .iter()
        .find(|p| p.task_id == hourly.id)
        .unwrap()
        .times[0];
    assert_eq!(segment.start, from);
    assert_eq!(segment.count, 24);
}

#[tokio::test]
async fn planned_times_stop_at_the_remaining_run_count() {
    let fixture = Fixture::new(false).await;
    let mut limited = schedule_draft("限次", "0 0 * * * *");
    limited.settings.max_runs = Some(3);
    let task = fixture.service.create(limited).await.unwrap();
    fixture
        .service
        .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
        .await
        .unwrap();
    fixture.settle(&task.id).await;

    let now = chrono::Utc::now();
    let planned = fixture
        .service
        .planned_between(SERVER, now, now + chrono::Duration::days(1))
        .await
        .unwrap();
    let count: u32 = planned
        .iter()
        .flat_map(|p| p.times.iter())
        .map(|segment| segment.count)
        .sum();
    assert_eq!(count, 2, "总共 3 次，已经执行过 1 次");
    // 明天的日程：今天会用完的那几次不算到明天（剩余次数从现在数起）
    let tomorrow = now + chrono::Duration::days(1);
    let planned = fixture
        .service
        .planned_between(SERVER, tomorrow, tomorrow + chrono::Duration::days(1))
        .await
        .unwrap();
    assert!(planned.is_empty());
}
