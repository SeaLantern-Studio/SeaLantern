//! 到期的定时时间点怎么处理。
//!
//! 调度每秒检查一次。每个时间点按晚了多久分两种：
//!
//! - 晚不到 [`MISSED_AFTER`]：照常触发（照常受次数保护、运行中跳过或排队的限制）；
//! - 更晚：说明那段时间软件没在运行（关闭、卡住或电脑睡眠，都按软件未运行处理）。
//!   开了补跑就补最近几次，其余的合成一条“错过”记录。

use std::collections::VecDeque;

use chrono::{DateTime, Utc};
use sealantern_feature::server::automation::{MissedTimes, Schedule};

/// 晚了多久算错过。定成 1 分钟而不是更长：晚太久还当成准点照常执行，就不是用户设的时间了；
/// 更晚的按错过处理，要不要补跑由补跑设置决定。
pub(super) const MISSED_AFTER: chrono::Duration = chrono::Duration::minutes(1);

/// 一次最多处理多少个时间点。每秒触发的任务停了很久时分几次处理，避免一次算太久
/// （是在调度的锁里算的）；没处理完的下一秒接着处理。错过的时间点会跨几次累计起来，
/// 全部处理完才合成一条记录（一段错过一条记录）。
pub(super) const MAX_PER_PASS: usize = 10_000;

/// 一次处理的结果，时间点都从早到晚。
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct DueTimes {
    /// 记为错过的。
    pub missed: MissedTimes,
    /// 补跑的：错过的里面最近的几个。
    pub catch_up: Vec<DateTime<Utc>>,
    /// 晚不到一分钟，照常触发的。
    pub on_time: Vec<DateTime<Utc>>,
    /// 处理到了哪个时间点，下次从它之后接着算。
    pub until: DateTime<Utc>,
    /// 处理到了 `now`。没处理完时只有 `missed`（累计着，下次接着加），补跑和照常触发都在最后一次。
    pub complete: bool,
}

/// 从 `first`（第一个没处理的时间点）起，处理到 `now` 为止到期的时间点。
/// `catch_up` 为补跑最近几次，不补跑时为 0。
/// `earlier` 是之前几次没处理完时累计的错过时间点，接着往后加。
pub(super) fn collect(
    schedule: &Schedule,
    first: DateTime<Utc>,
    now: DateTime<Utc>,
    catch_up: u32,
    earlier: MissedTimes,
) -> DueTimes {
    collect_with(|after| schedule.next_after(after), first, now, catch_up, MAX_PER_PASS, earlier)
}

fn collect_with(
    next_after: impl Fn(DateTime<Utc>) -> Option<DateTime<Utc>>,
    first: DateTime<Utc>,
    now: DateTime<Utc>,
    catch_up: u32,
    max: usize,
    earlier: MissedTimes,
) -> DueTimes {
    let keep = catch_up as usize;
    let mut result = DueTimes {
        until: now,
        missed: earlier,
        complete: true,
        ..DueTimes::default()
    };
    // 错过的里面最近的几个，先留着当补跑
    let mut recent: VecDeque<DateTime<Utc>> = VecDeque::with_capacity(keep + 1);
    let mut cursor = Some(first);
    let mut handled = 0usize;
    while let Some(at) = cursor.filter(|at| *at <= now) {
        if now - at < MISSED_AFTER {
            result.on_time.push(at);
        } else {
            recent.push_back(at);
            if recent.len() > keep
                && let Some(oldest) = recent.pop_front()
            {
                result.missed.push(oldest);
            }
        }
        handled += 1;
        cursor = next_after(at);
        if handled >= max && cursor.is_some_and(|next| next <= now) {
            // 没处理完：这些不是最近的，不补跑
            for at in recent.drain(..) {
                result.missed.push(at);
            }
            result.until = at;
            result.complete = false;
            return result;
        }
    }
    result.catch_up = recent.into();
    result
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, TimeZone};

    use super::*;

    fn at(minutes: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 1, 2, 0, 0).unwrap() + Duration::minutes(minutes)
    }

    /// 每分钟一次。
    fn every_minute(after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let next = after + Duration::seconds(60 - after.timestamp().rem_euclid(60));
        Some(next)
    }

    #[test]
    fn a_slightly_late_point_runs_normally() {
        let now = at(10) + Duration::seconds(5);
        let due = collect_with(every_minute, at(10), now, 0, MAX_PER_PASS, MissedTimes::default());
        assert_eq!(due.on_time, vec![at(10)]);
        assert!(due.missed.is_empty() && due.catch_up.is_empty());
        assert_eq!(due.until, now);
    }

    #[test]
    fn points_late_by_a_minute_or_more_are_missed() {
        // 停了 3 分钟：10、11 晚了一分钟以上，12 晚不到一分钟
        let now = at(12) + Duration::seconds(30);
        let due = collect_with(every_minute, at(10), now, 0, MAX_PER_PASS, MissedTimes::default());
        assert_eq!(due.missed.count(), 2);
        assert_eq!((due.missed.first(), due.missed.last()), (Some(at(10)), Some(at(11))));
        assert_eq!(due.on_time, vec![at(12)]);
    }

    #[test]
    fn catch_up_takes_the_most_recent_missed_points() {
        // 关了一周：晚了一分钟以上的有 10,080 个，最近 2 个补跑，其余记错过；
        // 刚好到点的那个照常触发
        let now = at(10_080);
        let due = collect_with(every_minute, at(0), now, 2, 100_000, MissedTimes::default());
        assert_eq!(due.catch_up, vec![at(10_078), at(10_079)]);
        assert_eq!(due.missed.count(), 10_078);
        assert_eq!(due.missed.last(), Some(at(10_077)));
        assert_eq!(due.on_time, vec![at(10_080)]);
        assert_eq!(due.missed.into_segments().len(), 1);
    }

    #[test]
    fn catch_up_larger_than_missed_takes_them_all() {
        let now = at(3);
        let due = collect_with(every_minute, at(0), now, 5, MAX_PER_PASS, MissedTimes::default());
        assert_eq!(due.catch_up, vec![at(0), at(1), at(2)]);
        assert!(due.missed.is_empty());
    }

    #[test]
    fn long_gaps_are_handled_in_passes_and_only_the_last_pass_catches_up() {
        let now = at(100);
        let first = collect_with(every_minute, at(0), now, 2, 60, MissedTimes::default());
        assert_eq!(first.missed.count(), 60);
        assert!(first.catch_up.is_empty() && first.on_time.is_empty());
        assert_eq!(first.until, at(59));
        assert!(!first.complete);

        // 第二次接着累计：一段错过合成一条
        let second = collect_with(every_minute, at(60), now, 2, 60, first.missed);
        assert!(second.complete);
        assert_eq!(second.missed.count(), 98);
        assert_eq!(second.missed.into_segments().len(), 1);
        assert_eq!(second.catch_up, vec![at(98), at(99)]);
        assert_eq!(second.on_time, vec![at(100)]);
        assert_eq!(second.until, now);
    }

    #[test]
    fn nothing_due_yet() {
        let due = collect_with(every_minute, at(5), at(4), 2, MAX_PER_PASS, MissedTimes::default());
        assert_eq!(
            due,
            DueTimes {
                until: at(4),
                complete: true,
                ..DueTimes::default()
            }
        );
    }
}
