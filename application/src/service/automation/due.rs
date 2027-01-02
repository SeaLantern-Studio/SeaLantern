//! 到期的定时时间点怎么处理。
//!
//! 调度每秒检查一次。每个时间点按晚了多久分两种：
//!
//! - 晚不到 [`MISSED_AFTER`]：照常触发（照常受次数保护、运行中跳过或排队的限制）；
//! - 更晚：说明那段时间软件没在运行（关闭、卡住或电脑睡眠，都按软件未运行处理）。
//!   开了补跑就补最近几次，其余的合成一条“错过”记录。
//!
//! 这里只是计算（从定时规则一个个推出时间点），不碰锁和文件：错过很多的时候调度器
//! 放到后台线程里算（见 `CoreAutomationService::fire_due`），算的时候不挡别的任务。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, Utc};
use sealantern_feature::server::automation::{MissedTimes, Schedule};

/// 晚了多久算错过。定成 1 分钟而不是更长：晚太久还当成准点照常执行，就不是用户设的时间了；
/// 更晚的按错过处理，要不要补跑由补跑设置决定。
pub(super) const MISSED_AFTER: chrono::Duration = chrono::Duration::minutes(1);

/// 错过的时间点最多逐个推多少个。超过（比如每秒执行的任务停了好几天）就不再逐个推，
/// 只记「从几点到几点，错过超过这么多次」：再推下去只是让这一个任务的结果晚出来很久。
/// 正好这么多次的照常逐个记。
pub(super) const MISSED_MAX: u32 = 100_000;

/// 每推多少个时间点看一次要不要停下（任务在推算期间被改了）。
const ABORT_CHECK_EVERY: u32 = 1024;

/// 一次处理的结果，时间点都从早到晚。
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct DueTimes {
    /// 记为错过的。超过 [`MISSED_MAX`] 时只有开头那些，见 `missed_over`。
    pub missed: MissedTimes,
    /// 错过的超过了 [`MISSED_MAX`]，没有逐个推：记下这一段的头尾，`missed` 不用。
    pub missed_over: Option<MissedRange>,
    /// 补跑的：错过的里面最近的几个。
    pub catch_up: Vec<DateTime<Utc>>,
    /// 晚不到一分钟，照常触发的。
    pub on_time: Vec<DateTime<Utc>>,
    /// 处理到了哪个时间点，下次从它之后接着算。
    pub until: DateTime<Utc>,
}

/// 没有逐个推的一大段错过：第一个和最后一个时间点。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct MissedRange {
    pub first: DateTime<Utc>,
    pub last: DateTime<Utc>,
}

/// 从 `first`（第一个没处理的时间点）起，处理到 `now` 为止到期的时间点。
/// `catch_up` 为补跑最近几次，不补跑时为 0。`abort` 变成真时（任务在推算期间被改了、
/// 删了）中途停下，返回空。
pub(super) fn collect(
    schedule: &Schedule,
    first: DateTime<Utc>,
    now: DateTime<Utc>,
    catch_up: u32,
    abort: &AtomicBool,
) -> Option<DueTimes> {
    collect_with(|after| schedule.next_after(after), first, now, catch_up, MISSED_MAX, abort)
}

fn collect_with(
    next_after: impl Fn(DateTime<Utc>) -> Option<DateTime<Utc>>,
    first: DateTime<Utc>,
    now: DateTime<Utc>,
    catch_up: u32,
    max: u32,
    abort: &AtomicBool,
) -> Option<DueTimes> {
    let keep = catch_up as usize;
    let mut result = DueTimes { until: now, ..DueTimes::default() };
    // 晚了一分钟以上的都在这条线之前
    let missed_before = now - MISSED_AFTER;
    // 错过的里面最近的几个，先留着当补跑
    let mut recent: VecDeque<DateTime<Utc>> = VecDeque::with_capacity(keep + 1);
    let mut cursor = Some(first);
    let mut handled = 0u32;
    while let Some(at) = cursor.filter(|at| *at <= now) {
        handled += 1;
        if handled.is_multiple_of(ABORT_CHECK_EVERY) && abort.load(Ordering::Relaxed) {
            return None;
        }
        if at > missed_before {
            result.on_time.push(at);
        } else {
            recent.push_back(at);
            if recent.len() > keep
                && let Some(oldest) = recent.pop_front()
            {
                result.missed.push(oldest);
            }
            if result.missed.count() > u64::from(max) {
                // 错过太多：不再逐个推，跳到最近的地方找补跑和照常触发的
                return skip_ahead(&next_after, result, recent, at, now, keep, abort);
            }
        }
        cursor = next_after(at);
    }
    result.catch_up = recent.into();
    Some(result)
}

/// 错过的超过上限以后：中间那一大段不再逐个推，只从离现在不远的地方往后推，
/// 找出补跑（错过的里面最近的几个）和照常触发的。`reached` 是已经推到的时间点，
/// `recent` 是推到那里时留着当补跑的几个（都不晚于 `reached`）：后面错过的不够补跑的
/// 个数时，补跑还要从它们里面出。
fn skip_ahead(
    next_after: &impl Fn(DateTime<Utc>) -> Option<DateTime<Utc>>,
    mut result: DueTimes,
    recent: VecDeque<DateTime<Utc>>,
    reached: DateTime<Utc>,
    now: DateTime<Utc>,
    keep: usize,
    abort: &AtomicBool,
) -> Option<DueTimes> {
    let missed_before = now - MISSED_AFTER;
    let first_missed = result.missed.first().unwrap_or(reached);
    // 逐个记下的最后一个：后面找到的错过的都拿去补跑时，这一段就到它为止
    let last_listed = result.missed.last();
    // 按已经推过的那段算平均间隔，从「错过线」往前退够补跑的个数再多留一些，不够再往前退
    let count = i64::try_from(result.missed.count())
        .unwrap_or(i64::MAX)
        .max(1);
    let average = ((reached - first_missed) / i32::try_from(count).unwrap_or(i32::MAX))
        .max(chrono::Duration::seconds(1));
    let mut back = average * (i32::try_from(keep).unwrap_or(0) + 2);
    let tail = loop {
        if abort.load(Ordering::Relaxed) {
            return None;
        }
        let start = (missed_before - back).max(reached);
        // 从推到的地方接着找时，留着的补跑候选也算进来（它们都不晚于 `reached`，
        // 接着找的从 `reached` 之后开始，不会重复）
        let mut points: Vec<DateTime<Utc>> = if start == reached {
            recent.iter().copied().collect()
        } else {
            Vec::new()
        };
        let mut cursor = next_after(start);
        while let Some(at) = cursor.filter(|at| *at <= now) {
            points.push(at);
            if points.len().is_multiple_of(ABORT_CHECK_EVERY as usize)
                && abort.load(Ordering::Relaxed)
            {
                return None;
            }
            cursor = next_after(at);
        }
        let missed_count = points.iter().filter(|at| **at <= missed_before).count();
        if missed_count > keep || start == reached {
            break points;
        }
        back = back * 4;
    };
    let (missed, on_time): (Vec<_>, Vec<_>) = tail.into_iter().partition(|at| *at <= missed_before);
    let split = missed.len().saturating_sub(keep);
    let last_missed = missed[..split]
        .last()
        .copied()
        .or(last_listed)
        .unwrap_or(first_missed);
    result.catch_up = missed[split..].to_vec();
    result.on_time = on_time;
    result.missed = MissedTimes::default();
    result.missed_over = Some(MissedRange { first: first_missed, last: last_missed });
    Some(result)
}

/// 上次退出时还在排队、没开始的计划时间（`carried`，从早到晚，都比 `times` 里的早）按同样的
/// 规则并进这一段：晚不到一分钟的照常触发；更晚的和这一段错过的放在一起，最近的几个补跑
/// （补跑的总数还是不超过 `catch_up`），其余的记为错过。
pub(super) fn merge_carried(
    times: &mut DueTimes,
    carried: &[DateTime<Utc>],
    catch_up: u32,
    now: DateTime<Utc>,
) {
    if carried.is_empty() {
        return;
    }
    let missed_before = now - MISSED_AFTER;
    let (late, on_time): (Vec<DateTime<Utc>>, Vec<DateTime<Utc>>) =
        carried.iter().partition(|at| **at <= missed_before);
    if !on_time.is_empty() {
        let mut all = on_time;
        all.append(&mut times.on_time);
        times.on_time = all;
    }
    if late.is_empty() {
        return;
    }
    // 这一段里已经有错过的（比它们晚）：补跑轮不到它们
    let room = if times.missed.is_empty() && times.missed_over.is_none() {
        (catch_up as usize).saturating_sub(times.catch_up.len())
    } else {
        0
    };
    let split = late.len().saturating_sub(room);
    let (to_miss, to_catch) = late.split_at(split);
    if !to_catch.is_empty() {
        let mut all = to_catch.to_vec();
        all.append(&mut times.catch_up);
        times.catch_up = all;
    }
    if let Some(&earliest) = to_miss.first() {
        match times.missed_over.as_mut() {
            Some(range) => range.first = range.first.min(earliest),
            None => {
                let mut missed = MissedTimes::default();
                for at in to_miss.iter().copied().chain(times.missed.iter()) {
                    missed.push(at);
                }
                times.missed = missed;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, TimeZone};

    use super::*;

    fn at(minutes: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 1, 2, 0, 0).unwrap() + Duration::minutes(minutes)
    }

    /// 每分钟一次（整分）。
    fn every_minute(after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        Utc.timestamp_opt((after.timestamp().div_euclid(60) + 1) * 60, 0)
            .single()
    }

    fn go() -> AtomicBool {
        AtomicBool::new(false)
    }

    #[test]
    fn a_slightly_late_point_runs_normally() {
        let now = at(10) + Duration::seconds(5);
        let due = collect_with(every_minute, at(10), now, 0, MISSED_MAX, &go()).unwrap();
        assert_eq!(due.on_time, vec![at(10)]);
        assert!(due.missed.is_empty() && due.catch_up.is_empty());
        assert_eq!(due.until, now);
    }

    #[test]
    fn points_late_by_a_minute_or_more_are_missed() {
        // 停了 3 分钟：10、11 晚了一分钟以上，12 晚不到一分钟
        let now = at(12) + Duration::seconds(30);
        let due = collect_with(every_minute, at(10), now, 0, MISSED_MAX, &go()).unwrap();
        assert_eq!(due.missed.count(), 2);
        assert_eq!((due.missed.first(), due.missed.last()), (Some(at(10)), Some(at(11))));
        assert_eq!(due.on_time, vec![at(12)]);
    }

    #[test]
    fn catch_up_takes_the_most_recent_missed_points() {
        // 关了一周：晚了一分钟以上的有 10,080 个，最近 2 个补跑，其余记错过；
        // 刚好到点的那个照常触发
        let now = at(10_080);
        let due = collect_with(every_minute, at(0), now, 2, MISSED_MAX, &go()).unwrap();
        assert_eq!(due.catch_up, vec![at(10_078), at(10_079)]);
        assert_eq!(due.missed.count(), 10_078);
        assert_eq!(due.missed.last(), Some(at(10_077)));
        assert_eq!(due.on_time, vec![at(10_080)]);
        assert_eq!(due.missed.into_segments().len(), 1);
        assert!(due.missed_over.is_none());
    }

    #[test]
    fn catch_up_larger_than_missed_takes_them_all() {
        let now = at(3);
        let due = collect_with(every_minute, at(0), now, 5, MISSED_MAX, &go()).unwrap();
        assert_eq!(due.catch_up, vec![at(0), at(1), at(2)]);
        assert!(due.missed.is_empty());
    }

    #[test]
    fn too_many_missed_are_not_listed_one_by_one() {
        // 上限 100 个：停了 1000 分钟，只逐个推到上限，中间不推，补跑和照常触发照样找得到
        let now = at(1000);
        let due = collect_with(every_minute, at(0), now, 2, 100, &go()).unwrap();
        assert!(due.missed.is_empty());
        let range = due.missed_over.unwrap();
        assert_eq!(range.first, at(0));
        assert_eq!(range.last, at(997));
        assert_eq!(due.catch_up, vec![at(998), at(999)]);
        assert_eq!(due.on_time, vec![at(1000)]);
        assert_eq!(due.until, now);
    }

    #[test]
    fn exactly_the_limit_is_still_listed_one_by_one() {
        // 上限 100 个、补跑 2 次：错过 102 个（0～101），逐个记 100 个，最近 2 个补跑
        let now = at(102);
        let due = collect_with(every_minute, at(0), now, 2, 100, &go()).unwrap();
        assert!(due.missed_over.is_none());
        assert_eq!(due.missed.count(), 100);
        assert_eq!(due.missed.last(), Some(at(99)));
        assert_eq!(due.catch_up, vec![at(100), at(101)]);
        assert_eq!(due.on_time, vec![at(102)]);
    }

    #[test]
    fn catch_up_is_kept_just_over_the_limit() {
        // 错过 103 个（0～102）：刚超过上限，后面已经没有错过的了，补跑还是最近 2 个
        let due = collect_with(every_minute, at(0), at(103), 2, 100, &go()).unwrap();
        let range = due.missed_over.unwrap();
        assert_eq!((range.first, range.last), (at(0), at(100)));
        assert_eq!(due.catch_up, vec![at(101), at(102)]);
        assert_eq!(due.on_time, vec![at(103)]);
        // 错过 104 个（0～103）：后面只找到 1 个错过的，补跑一个来自留着的候选
        let due = collect_with(every_minute, at(0), at(104), 2, 100, &go()).unwrap();
        let range = due.missed_over.unwrap();
        assert_eq!((range.first, range.last), (at(0), at(101)));
        assert_eq!(due.catch_up, vec![at(102), at(103)]);
        assert_eq!(due.on_time, vec![at(104)]);
    }

    #[test]
    fn stops_when_the_task_changes_midway() {
        let stop = AtomicBool::new(true);
        assert!(collect_with(every_minute, at(0), at(100_000), 0, MISSED_MAX, &stop).is_none());
    }

    /// 上次退出时排队的：和这次错过的放在一起，最近的补跑，补跑总数不超过设置。
    #[test]
    fn carried_queue_joins_the_catch_up_rules() {
        // 没有新到期的：两个都晚了一分钟以上，补跑 1 次时只补最近的，另一个记错过
        let now = at(30);
        let mut due = DueTimes { until: now, ..DueTimes::default() };
        merge_carried(&mut due, &[at(10), at(11)], 1, now);
        assert_eq!(due.catch_up, vec![at(11)]);
        assert_eq!(due.missed.iter().collect::<Vec<_>>(), vec![at(10)]);

        // 新到期的已经占满补跑名额：排队的都记错过，排在这段错过的前面
        let mut due = collect_with(every_minute, at(20), at(25), 2, MISSED_MAX, &go()).unwrap();
        merge_carried(&mut due, &[at(10)], 2, at(25));
        assert_eq!(due.catch_up, vec![at(23), at(24)]);
        assert_eq!(due.missed.first(), Some(at(10)));
        assert_eq!(due.missed.count(), 4);

        // 新到期的不够补跑名额：排队的补上，顺序从早到晚
        let mut due = collect_with(every_minute, at(20), at(21), 3, MISSED_MAX, &go()).unwrap();
        merge_carried(&mut due, &[at(10), at(11)], 3, at(21));
        assert_eq!(due.catch_up, vec![at(10), at(11), at(20)]);
        assert!(due.missed.is_empty());
        assert_eq!(due.on_time, vec![at(21)]);

        // 刚退出又打开（晚不到一分钟）：照常触发
        let now = at(10) + Duration::seconds(20);
        let mut due = DueTimes { until: now, ..DueTimes::default() };
        merge_carried(&mut due, &[at(10)], 0, now);
        assert_eq!(due.on_time, vec![at(10)]);
        assert!(due.missed.is_empty() && due.catch_up.is_empty());

        // 错过太多没有逐个列出时：这一段从排队的那个开始算
        let mut due = collect_with(every_minute, at(20), at(1000), 1, 100, &go()).unwrap();
        merge_carried(&mut due, &[at(10)], 1, at(1000));
        assert_eq!(due.missed_over.unwrap().first, at(10));
        assert_eq!(due.catch_up, vec![at(999)]);
    }

    #[test]
    fn nothing_due_yet() {
        let due = collect_with(every_minute, at(5), at(4), 2, MISSED_MAX, &go()).unwrap();
        assert_eq!(due, DueTimes { until: at(4), ..DueTimes::default() });
    }
}
