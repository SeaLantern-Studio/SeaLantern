//! 定时触发的时间计算，全部按本机时区。
//!
//! 支持三种写法（编辑页由 `src/utils/cronSchedule.ts` 生成，任务文件里也可以手写）：
//!
//! - 5 段或 6 段 cron（5 段补秒位 `0`）；
//! - 带年份的 7 段 cron。日期时间都是固定数字、星期为 `*` 或 `?` 的（编辑页“单次”生成的
//!   就是这种）只会执行一次，算单次任务；其他带年份的只是限定年份，照常按规律执行。
//! - `@every Nm`：每天从 0:00 起每 N 分钟（N 不超过 1440），cron 表达不了的间隔用它。
//!
//! 写法和通用的 crontab（Linux 的定时任务，网上的例子几乎都是它）对齐：用户照着网上的例子
//! 写就能用，不用另外弄懂这里为什么不一样。用的 cron 库在下面两处和 crontab 不同，交给它之前
//! 先换算：
//!
//! - 日和星期都限定时，crontab 是满足其中一个就执行（每月 1 号或者每周一），cron 库是两个
//!   都要满足：拆成两条规则，取较早的那个时间；
//! - 数字星期 crontab 是 0 和 7 = 周日，1 = 周一 … 6 = 周六，cron 库沿用 Java Quartz 的写法
//!   （1 = 周日），作者说不会改（zslayton/cron #89、#113）：换成 SUN…SAT 英文缩写。
//!
//! 夏令时照 Linux cron（cronie 的 cron(8)）的规则：
//! - 固定时刻的任务（秒、分、时都是具体数字，如每天 2:30）：往回拨时重复的那段时间里只执行一次
//!   （第一次）；往前拨时被跳过的时刻在调钟后立刻补一次。
//! - 更频繁的任务（分或时写了 `*`、范围、步长，以及每 N 分钟）：跟着时钟走，重复的那段照常执行，
//!   跳过的那段就没有。

use std::str::FromStr;

use chrono::{
    DateTime, Duration, Local, LocalResult, NaiveDateTime, NaiveTime, Offset, TimeZone, Timelike,
    Utc,
};
use cron::Schedule as CronSchedule;

/// 定时按哪个时区算（后端本机的时区名，如 `Asia/Shanghai`）；取不到时为空。
/// 网页端的浏览器可能在别的时区，界面上要按它显示「每天 04:00」这类时间。
pub fn local_time_zone() -> Option<String> {
    std::env::var("TZ")
        .ok()
        .map(|zone| zone.trim_start_matches(':').to_owned())
        .filter(|zone| zone.contains('/'))
        .or_else(|| iana_time_zone::get_timezone().ok())
}

/// 间隔的上限：一天。
pub const INTERVAL_MAX_MINUTES: u32 = 1440;

/// 解析好的定时规则。
#[derive(Debug, Clone)]
pub enum Schedule {
    Cron {
        /// 一般一个；日和星期都限定了时是两个（按日、按星期各一个，取先到的），见 [`Schedule::parse`]。
        schedules: Vec<CronSchedule>,
        /// 单次任务（见 [`is_fixed_moment`]）：总执行次数锁为 1，时间过了不能启用。
        once: bool,
        /// 秒、分、时都是具体数字：夏令时按固定时刻处理（见模块说明）。
        fixed_time: bool,
    },
    Every {
        minutes: u32,
    },
}

/// 表达式写法不对。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidSchedule(pub String);

impl std::fmt::Display for InvalidSchedule {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "invalid schedule: {}", self.0)
    }
}

impl std::error::Error for InvalidSchedule {}

/// 7 段表达式只指向一个时刻：秒、分、时、日、月、年都是一个数字，星期为 `*` 或 `?`
/// （照 Quartz 习惯写的人会写 `?`）。
/// 不能只看段数：`0 0 4 * * * 2027` 是 2027 年每天 4 点，不是单次。
fn is_fixed_moment(expression: &str) -> bool {
    let fields: Vec<&str> = expression.split_whitespace().collect();
    let number = |field: &str| !field.is_empty() && field.bytes().all(|byte| byte.is_ascii_digit());
    fields.len() == 7
        && matches!(fields[5], "*" | "?")
        && fields
            .iter()
            .enumerate()
            .all(|(index, field)| index == 5 || number(field))
}

/// `@every Nm` 里的 N（不管范围）；不是这种写法时为空。超出范围时编辑页说清楚上限用。
pub fn every_minutes(expression: &str) -> Option<u64> {
    expression
        .trim()
        .strip_prefix("@every ")?
        .strip_suffix('m')?
        .parse()
        .ok()
}

impl Schedule {
    pub fn parse(expression: &str) -> Result<Self, InvalidSchedule> {
        let trimmed = expression.trim();
        if trimmed.starts_with("@every ") {
            let minutes = every_minutes(trimmed)
                .and_then(|minutes| u32::try_from(minutes).ok())
                .filter(|minutes| (1..=INTERVAL_MAX_MINUTES).contains(minutes))
                .ok_or_else(|| InvalidSchedule(format!("bad interval `{trimmed}`")))?;
            return Ok(Self::Every { minutes });
        }
        let fields = trimmed.split_whitespace().count();
        let normalized = match fields {
            5 => format!("0 {trimmed}"),
            6 | 7 => trimmed.to_owned(),
            _ => return Err(InvalidSchedule(format!("expected 5 to 7 fields, got {fields}"))),
        };
        let mut parts: Vec<String> = normalized.split_whitespace().map(str::to_owned).collect();
        parts[5] = crontab_weekdays(&parts[5])?;
        let fixed_time = parts[..3]
            .iter()
            .all(|field| field.split(',').all(|value| value.parse::<u32>().is_ok()));
        let compile = |parts: &[String]| {
            CronSchedule::from_str(&parts.join(" "))
                .map_err(|error| InvalidSchedule(error.to_string()))
        };
        // crontab 里日和星期都限定了（`0 4 1 * MON`）是「每月 1 号或者每周一」，cron 库却要
        // 两个都满足（只在恰好是周一的 1 号）。拆成按日、按星期两个，哪个先到用哪个
        let any = |field: &str| matches!(field, "*" | "?");
        let schedules = if !any(&parts[3]) && !any(&parts[5]) {
            let mut by_day = parts.clone();
            by_day[5] = "*".into();
            let mut by_weekday = parts.clone();
            by_weekday[3] = "*".into();
            vec![compile(&by_day)?, compile(&by_weekday)?]
        } else {
            vec![compile(&parts)?]
        };
        Ok(Self::Cron {
            schedules,
            once: is_fixed_moment(trimmed),
            fixed_time,
        })
    }

    /// 单次执行（带年份）。
    pub fn is_once(&self) -> bool {
        matches!(self, Self::Cron { once: true, .. })
    }

    /// 单次执行、而且时间已经过了（不会再执行，不能启用）。
    pub fn once_passed(&self, now: DateTime<Utc>) -> bool {
        self.is_once() && self.next_after(now).is_none()
    }

    /// `after` 之后（不含）的下一次触发时间；以后不会再触发时为空。
    pub fn next_after(&self, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.next_after_in(&Local, after)
    }

    /// 按指定时区计算，测试用。
    pub fn next_after_in<Tz: TimeZone>(
        &self,
        zone: &Tz,
        after: DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        match self {
            Self::Cron { schedules, fixed_time, .. } => schedules
                .iter()
                .filter_map(|schedule| {
                    let next_local = |local: NaiveDateTime| {
                        schedule
                            .after(&Utc.from_utc_datetime(&local))
                            .next()
                            .map(|at| at.naive_utc())
                    };
                    if *fixed_time {
                        let naive = schedule
                            .after(&Utc.from_utc_datetime(&start_naive(zone, after)))
                            .map(|at| at.naive_utc());
                        earliest_after(zone, after, naive)
                    } else {
                        follow_clock(zone, after, next_local)
                    }
                })
                .min(),
            Self::Every { minutes } => {
                let step = Duration::minutes(i64::from(*minutes));
                follow_clock(zone, after, |local| {
                    // 每天从 0:00 起数，跨天时回到 0:00
                    let midnight = local.date().and_time(NaiveTime::MIN);
                    let passed = (local - midnight).num_milliseconds() / step.num_milliseconds();
                    let next = midnight + step * (passed as i32 + 1);
                    Some(if next.date() == local.date() {
                        next
                    } else {
                        (local.date() + Duration::days(1)).and_time(NaiveTime::MIN)
                    })
                })
            }
        }
    }
}

/// 跟着时钟走的任务（不是固定时刻的）：晚于 `after` 的第一个实际时刻，本地时间符合规则的
/// 都算，回拨时重复的那段照常执行，往前拨跳过的那段就没有。
///
/// 不逐个换算本地时间（每秒执行的任务在调钟附近要换算几万个），而是一段一段算：同一段里
/// 时差不变，本地时间和实际时刻一一对应，用 `next_local`（晚于给定本地时间的下一个）直接
/// 找到；算出来的时刻在调钟之后的，就从调钟那一刻按新的时差接着找。
fn follow_clock<Tz: TimeZone>(
    zone: &Tz,
    after: DateTime<Utc>,
    next_local: impl Fn(NaiveDateTime) -> Option<NaiveDateTime>,
) -> Option<DateTime<Utc>> {
    let offset_at = |at: DateTime<Utc>| {
        Duration::seconds(i64::from(
            zone.offset_from_utc_datetime(&at.naive_utc())
                .fix()
                .local_minus_utc(),
        ))
    };
    let mut from = after;
    // 从调钟那一刻接着找时，那一刻本身也算
    let mut inclusive = false;
    // 每一轮跨过一次调钟，直到找到或者表达式没有下一次（带年份的到头了）。远的（比如限定在
    // 十几年后的某一年）要跨几十次调钟，不能按轮数截断。每一轮都往后推进，不会原地打转；
    // 时区数据异常（调钟没有往后推进）时停下
    loop {
        let offset = offset_at(from);
        let local = from.naive_utc() + offset;
        let probe = if inclusive {
            local - Duration::milliseconds(1)
        } else {
            local
        };
        let candidate = Utc.from_utc_datetime(&(next_local(probe)? - offset));
        match offset_change(&offset_at, from, candidate, offset) {
            None => return Some(candidate),
            Some(change) if change > from => {
                from = change;
                inclusive = true;
            }
            Some(_) => return None,
        }
    }
}

/// `from` 之后、`to`（含）之前时差第一次和 `offset` 不同的时刻；没变过为空。
/// 两次调钟至少隔几周：按周往后看，看到变了再二分到秒（调钟都在整秒）。
fn offset_change(
    offset_at: &impl Fn(DateTime<Utc>) -> Duration,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    offset: Duration,
) -> Option<DateTime<Utc>> {
    let mut low = from;
    while low < to {
        let high = (low + Duration::days(7)).min(to);
        if offset_at(high) != offset {
            let (mut same, mut changed) = (low, high);
            while changed - same > Duration::seconds(1) {
                let middle = same + (changed - same) / 2;
                if offset_at(middle) == offset {
                    same = middle;
                } else {
                    changed = middle;
                }
            }
            // 调钟在 (same, changed] 里的整秒上
            let whole = same.with_nanosecond(0)? + Duration::seconds(1);
            return Some(if whole <= changed && offset_at(whole) != offset {
                whole
            } else {
                changed
            });
        }
        low = high;
    }
    None
}

/// 夏令时最多把钟拨动的时长（留足余量）：本地时间里往回这么多开始找。
const SHIFT_MARGIN: Duration = Duration::hours(3);

/// 从哪个本地时间开始找。附近有调钟（前后几小时的时差不一样）时往回 [`SHIFT_MARGIN`]：
/// 回拨时重复的那段本地时间比 `after` 的本地时间早，但实际时刻可能更晚。
fn start_naive<Tz: TimeZone>(zone: &Tz, after: DateTime<Utc>) -> NaiveDateTime {
    let local = after.with_timezone(zone).naive_local();
    let offset = |at: DateTime<Utc>| zone.offset_from_utc_datetime(&at.naive_utc()).fix();
    if offset(after - SHIFT_MARGIN) == offset(after + SHIFT_MARGIN) {
        local
    } else {
        local - SHIFT_MARGIN
    }
}

/// 固定时刻的任务：本地时间的候选（按顺序）换成实际时刻，取晚于 `after` 的最早一个。
/// 一个本地时间可能对应两个时刻（回拨）或没有（往前拨），按模块说明的规则处理。
/// 固定时刻一天只有几个，逐个换算不费事。
fn earliest_after<Tz: TimeZone>(
    zone: &Tz,
    after: DateTime<Utc>,
    candidates: impl Iterator<Item = NaiveDateTime>,
) -> Option<DateTime<Utc>> {
    let mut best: Option<(DateTime<Utc>, NaiveDateTime)> = None;
    // 找到一个以后，附近没有调钟就不用再往后看：本地时间越晚，实际时刻也越晚，第一个就是
    // 最早的。只有附近调钟时才要多看几个（回拨时后面的本地时间可能对应更早的时刻）
    let mut settled = false;
    // 只看有限个候选：表达式永远不会触发时（2 月 31 日）cron 库自己会停
    for naive in candidates.take(100_000) {
        if settled {
            break;
        }
        if let Some((_, found)) = best
            && naive > found + SHIFT_MARGIN * 2
        {
            break;
        }
        let instants: Vec<DateTime<Utc>> = match zone.from_local_datetime(&naive) {
            LocalResult::Single(at) => vec![at.with_timezone(&Utc)],
            // 只在第一次执行，第二次不算（避免重复）。两个时刻的先后要比实际时间：
            // 不同的时区实现排的顺序不一样（Linux 的本机时区把较晚的排在前面）
            LocalResult::Ambiguous(first, second) => {
                vec![first.with_timezone(&Utc).min(second.with_timezone(&Utc))]
            }
            // 往前拨跳过了：调钟后立刻补一次
            LocalResult::None => gap_end(zone, naive).into_iter().collect(),
        };
        for at in instants.into_iter().filter(|at| *at > after) {
            if best.is_none_or(|(current, _)| at < current) {
                best = Some((at, naive));
            }
        }
        if let Some((at, _)) = best
            && !settled
        {
            let offset = |at: DateTime<Utc>| zone.offset_from_utc_datetime(&at.naive_utc()).fix();
            settled = offset(at - SHIFT_MARGIN * 2) == offset(at + SHIFT_MARGIN * 2)
                && offset(after - SHIFT_MARGIN * 2) == offset(after + SHIFT_MARGIN * 2);
        }
    }
    best.map(|(at, _)| at)
}

/// 往前拨时被跳过的本地时间：调钟后的第一刻（跳过的那段结束的地方）。
fn gap_end<Tz: TimeZone>(zone: &Tz, naive: NaiveDateTime) -> Option<DateTime<Utc>> {
    let mut probe = naive;
    for _ in 0..(4 * 60) {
        probe += Duration::minutes(1);
        let probe_start = probe.with_second(0)?;
        let instants = match zone.from_local_datetime(&probe_start) {
            LocalResult::Single(at) => vec![at.with_timezone(&Utc)],
            LocalResult::Ambiguous(first, second) => {
                vec![first.with_timezone(&Utc), second.with_timezone(&Utc)]
            }
            LocalResult::None => Vec::new(),
        };
        if let Some(at) = instants.into_iter().min() {
            return Some(at);
        }
    }
    None
}

/// 数字星期按 crontab 写法（0/7 = 周日）换成英文缩写交给 cron 库；名字原样保留。
fn crontab_weekdays(field: &str) -> Result<String, InvalidSchedule> {
    const NAMES: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
    let bad = || InvalidSchedule(format!("bad day of week `{field}`"));
    let day = |text: &str| -> Result<Option<usize>, InvalidSchedule> {
        match text.parse::<usize>() {
            Ok(number) if number <= 7 => Ok(Some(number % 7)),
            Ok(_) => Err(bad()),
            Err(_) => Ok(None),
        }
    };
    if field == "*" || field == "?" {
        return Ok(field.to_owned());
    }
    let mut out = Vec::new();
    for part in field.split(',') {
        let (range, step) = match part.split_once('/') {
            // 步长 0 没有意义（cron 库对其他字段也报错），不悄悄当成 1
            Some((range, step)) => match step.parse::<usize>() {
                Ok(step) if step > 0 => (range, Some(step)),
                _ => return Err(bad()),
            },
            None => (part, None),
        };
        // 不含数字的（MON、MON-FRI、*）原样交给 cron 库
        let numbers = range.chars().any(|c| c.is_ascii_digit());
        if !numbers {
            out.push(part.to_owned());
            continue;
        }
        let (from_text, to_text, ranged) = match range.split_once('-') {
            Some((from, to)) => (from, to, true),
            None if step.is_some() => (range, "6", false),
            None => (range, range, false),
        };
        let (Some(from), Some(to)) = (day(from_text)?, day(to_text)?) else {
            return Err(bad());
        };
        // 0-7、5-7 这类范围：末尾的 7 是周日，放到最后（0-7 是整周）。单写 7、7-7 只是周日
        let to = if ranged && to_text == "7" && from_text != "7" {
            7
        } else {
            to
        };
        let days: Vec<usize> = if from <= to {
            (from..=to).collect()
        } else {
            // 跨过周日（5-1 = 周五、六、日、一）
            (from..7).chain(0..=to).collect()
        };
        let step = step.unwrap_or(1);
        out.extend(
            days.into_iter()
                .step_by(step)
                .map(|day| NAMES[day % 7].to_owned()),
        );
    }
    // 去掉重复的（0-7 展开后周日出现两次），保留先后顺序
    let mut seen = std::collections::HashSet::new();
    out.retain(|day| seen.insert(day.clone()));
    Ok(out.join(","))
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;

    use super::*;

    fn shanghai() -> FixedOffset {
        FixedOffset::east_opt(8 * 3600).unwrap()
    }

    fn at(zone: &FixedOffset, text: &str) -> DateTime<Utc> {
        zone.from_local_datetime(
            &chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S").unwrap(),
        )
        .unwrap()
        .with_timezone(&Utc)
    }

    #[test]
    fn daily_time_is_local_time() {
        let zone = shanghai();
        let schedule = Schedule::parse("0 0 4 * * *").unwrap();
        let next = schedule
            .next_after_in(&zone, at(&zone, "2026-12-07 03:30:00"))
            .unwrap();
        assert_eq!(next, at(&zone, "2026-12-07 04:00:00"));
        let next = schedule.next_after_in(&zone, next).unwrap();
        assert_eq!(next, at(&zone, "2026-12-08 04:00:00"));
    }

    #[test]
    fn five_fields_get_a_seconds_field() {
        let zone = shanghai();
        let schedule = Schedule::parse("30 4 * * MON").unwrap();
        // 2026-12-07 是周一
        let next = schedule
            .next_after_in(&zone, at(&zone, "2026-12-07 05:00:00"))
            .unwrap();
        assert_eq!(next, at(&zone, "2026-12-14 04:30:00"));
    }

    #[test]
    fn once_runs_a_single_time() {
        let zone = shanghai();
        let schedule = Schedule::parse("0 0 4 1 1 * 2027").unwrap();
        assert!(schedule.is_once());
        let next = schedule
            .next_after_in(&zone, at(&zone, "2026-12-07 00:00:00"))
            .unwrap();
        assert_eq!(next, at(&zone, "2027-01-01 04:00:00"));
        assert!(schedule.next_after_in(&zone, next).is_none());
    }

    #[test]
    fn only_a_fixed_moment_is_once() {
        let zone = shanghai();
        let schedule = Schedule::parse("0 0 4 * * * 2027").unwrap();
        assert!(!schedule.is_once());
        let next = schedule
            .next_after_in(&zone, at(&zone, "2027-03-01 05:00:00"))
            .unwrap();
        assert_eq!(next, at(&zone, "2027-03-02 04:00:00"));
        for not_once in ["0 0 4 1 1 MON 2027", "0 0 4 1 1-3 * 2027", "0 0 4 1 1 * 2027-2028"] {
            assert!(!Schedule::parse(not_once).unwrap().is_once(), "{not_once}");
        }
    }

    #[test]
    fn every_counts_from_midnight_and_restarts_each_day() {
        let zone = shanghai();
        let schedule = Schedule::parse("@every 90m").unwrap();
        let next = schedule
            .next_after_in(&zone, at(&zone, "2026-12-07 23:10:00"))
            .unwrap();
        // 22:30 之后当天没有了，第二天从 0:00 重新数
        assert_eq!(next, at(&zone, "2026-12-08 00:00:00"));
        let next = schedule
            .next_after_in(&zone, at(&zone, "2026-12-07 01:00:00"))
            .unwrap();
        assert_eq!(next, at(&zone, "2026-12-07 01:30:00"));
    }

    /// 柏林：2026-03-29 02:00 拨到 03:00，2026-10-25 03:00 回到 02:00。
    fn berlin(text: &str) -> DateTime<Utc> {
        chrono_tz::Europe::Berlin
            .from_local_datetime(
                &chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S").unwrap(),
            )
            .earliest()
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn falling_back_runs_fixed_times_once_and_frequent_ones_on_the_clock() {
        let zone = chrono_tz::Europe::Berlin;
        let first = berlin("2026-10-25 02:30:00");
        let second = first + Duration::hours(1);
        // 固定时刻：只在第一次 2:30 执行，第二次 2:30 不再执行
        let daily = Schedule::parse("0 30 2 * * *").unwrap();
        assert_eq!(daily.next_after_in(&zone, first - Duration::minutes(1)), Some(first));
        assert_eq!(daily.next_after_in(&zone, first), Some(berlin("2026-10-26 02:30:00")));
        // 在第二个 2:30 启动（V3）：下一次不能是已经过去的时间
        let next = daily.next_after_in(&zone, second).unwrap();
        assert!(next > second);
        // 每分钟一次：重复的那一小时照常执行，结果一定晚于 after
        let minutely = Schedule::parse("0 * * * * *").unwrap();
        assert_eq!(minutely.next_after_in(&zone, second), Some(second + Duration::minutes(1)));
        let before_fall = berlin("2026-10-25 02:59:00");
        assert_eq!(
            minutely.next_after_in(&zone, before_fall),
            Some(before_fall + Duration::minutes(1))
        );
    }

    #[test]
    fn springing_forward_runs_skipped_fixed_times_right_after() {
        let zone = chrono_tz::Europe::Berlin;
        // 2:30 不存在：调钟后（3:00）立刻补一次
        let daily = Schedule::parse("0 30 2 * * *").unwrap();
        let before = berlin("2026-03-29 01:00:00");
        assert_eq!(daily.next_after_in(&zone, before), Some(berlin("2026-03-29 03:00:00")));
        // 每 10 分钟：跳过的那段就没有
        let frequent = Schedule::parse("0 */10 * * * *").unwrap();
        assert_eq!(
            frequent.next_after_in(&zone, berlin("2026-03-29 01:55:00")),
            Some(berlin("2026-03-29 03:00:00"))
        );
        let every = Schedule::parse("@every 30m").unwrap();
        assert_eq!(
            every.next_after_in(&zone, berlin("2026-03-29 01:45:00")),
            Some(berlin("2026-03-29 03:00:00"))
        );
    }

    /// 和柏林一样调钟，但回拨时重复的本地时间把较晚的时刻排在前面（Linux 上 `chrono::Local`
    /// 就是这样，`chrono_tz` 相反）。
    #[derive(Debug, Clone, Copy)]
    struct LinuxLikeBerlin;

    impl TimeZone for LinuxLikeBerlin {
        type Offset = FixedOffset;

        fn from_offset(_: &FixedOffset) -> Self {
            LinuxLikeBerlin
        }

        fn offset_from_local_date(&self, local: &chrono::NaiveDate) -> LocalResult<FixedOffset> {
            self.offset_from_local_datetime(&local.and_time(NaiveTime::MIN))
        }

        fn offset_from_local_datetime(&self, local: &NaiveDateTime) -> LocalResult<FixedOffset> {
            match chrono_tz::Europe::Berlin.offset_from_local_datetime(local) {
                LocalResult::Single(offset) => LocalResult::Single(offset.fix()),
                LocalResult::Ambiguous(earlier, later) => {
                    LocalResult::Ambiguous(later.fix(), earlier.fix())
                }
                LocalResult::None => LocalResult::None,
            }
        }

        fn offset_from_utc_date(&self, utc: &chrono::NaiveDate) -> FixedOffset {
            self.offset_from_utc_datetime(&utc.and_time(NaiveTime::MIN))
        }

        fn offset_from_utc_datetime(&self, utc: &NaiveDateTime) -> FixedOffset {
            chrono_tz::Europe::Berlin
                .offset_from_utc_datetime(utc)
                .fix()
        }
    }

    #[test]
    fn falling_back_runs_fixed_times_at_the_earlier_moment_whatever_the_zone_order() {
        let first = berlin("2026-10-25 02:30:00");
        let daily = Schedule::parse("0 30 2 * * *").unwrap();
        let from = berlin("2026-10-25 01:00:00");
        assert_eq!(daily.next_after_in(&LinuxLikeBerlin, from), Some(first));
        assert_eq!(daily.next_after_in(&chrono_tz::Europe::Berlin, from), Some(first));
        // 第一次执行过以后，重复的第二个 2:30 不再执行
        assert_eq!(
            daily.next_after_in(&LinuxLikeBerlin, first),
            Some(berlin("2026-10-26 02:30:00"))
        );
    }

    /// 逐秒检查：窗口里本地时间符合规则的实际时刻（不是固定时刻的任务都跟着时钟走）。
    fn brute_force<Tz: TimeZone>(
        zone: &Tz,
        schedule: &Schedule,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Vec<DateTime<Utc>> {
        let matches = |local: NaiveDateTime| match schedule {
            Schedule::Cron { schedules, .. } => schedules
                .iter()
                .any(|cron| cron.includes(Utc.from_utc_datetime(&local))),
            Schedule::Every { minutes } => {
                let since_midnight = (local - local.date().and_time(NaiveTime::MIN)).num_seconds();
                since_midnight % (i64::from(*minutes) * 60) == 0
            }
        };
        let mut out = Vec::new();
        let mut at = from + Duration::seconds(1);
        while at < to {
            if matches(at.with_timezone(zone).naive_local()) {
                out.push(at);
            }
            at += Duration::seconds(1);
        }
        out
    }

    fn walk<Tz: TimeZone>(
        zone: &Tz,
        schedule: &Schedule,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Vec<DateTime<Utc>> {
        let mut out = Vec::new();
        let mut after = from;
        while let Some(next) = schedule.next_after_in(zone, after).filter(|at| *at < to) {
            out.push(next);
            after = next;
        }
        out
    }

    #[test]
    fn frequent_tasks_around_clock_changes_match_a_second_by_second_check() {
        for change in ["2026-03-29T01:00:00Z", "2026-10-25T01:00:00Z"] {
            let change = DateTime::parse_from_rfc3339(change)
                .unwrap()
                .with_timezone(&Utc);
            let (from, to) = (change - Duration::hours(3), change + Duration::hours(3));
            for expression in [
                "* * * * * *",
                "*/7 * * * * *",
                "0 */10 * * * *",
                "0 * 2 * * *",
                "30 0-59/20 1-3 * * *",
                "@every 25m",
            ] {
                let schedule = Schedule::parse(expression).unwrap();
                // 春跳那天没有 2 点，`0 * 2 * * *` 一次都没有，也要对得上
                let expected = brute_force(&chrono_tz::Europe::Berlin, &schedule, from, to);
                assert_eq!(
                    walk(&chrono_tz::Europe::Berlin, &schedule, from, to),
                    expected,
                    "{expression} at {change}"
                );
                assert_eq!(
                    walk(&LinuxLikeBerlin, &schedule, from, to),
                    expected,
                    "{expression} at {change} (linux order)"
                );
            }
        }
    }

    /// 调钟那天每秒执行的任务，一整天逐个往后算（日程就是这样算的）：以前每算一次要换算
    /// 几万个本地时间，这一天要算一个多小时。
    #[test]
    fn a_whole_clock_change_day_of_an_every_second_task_is_quick() {
        let schedule = Schedule::parse("* * * * * *").unwrap();
        let day = |text: &str| {
            DateTime::parse_from_rfc3339(text)
                .unwrap()
                .with_timezone(&Utc)
        };
        // 柏林时间 10-25 整天是 25 小时，03-29 整天是 23 小时
        for (from, to, seconds) in [
            ("2026-10-24T22:00:00Z", "2026-10-25T23:00:00Z", 25 * 3600),
            ("2026-03-28T23:00:00Z", "2026-03-29T22:00:00Z", 23 * 3600),
        ] {
            let started = std::time::Instant::now();
            let times = walk(&LinuxLikeBerlin, &schedule, day(from), day(to));
            assert_eq!(times.len(), seconds - 1);
            assert!(
                started.elapsed() < std::time::Duration::from_secs(30),
                "{:?}",
                started.elapsed()
            );
        }
    }

    #[test]
    fn numeric_weekdays_follow_crontab() {
        let zone = shanghai();
        // 2026-12-06 是周日
        let sunday = at(&zone, "2026-12-06 08:00:00");
        let next = |expression: &str| {
            Schedule::parse(expression)
                .unwrap()
                .next_after_in(&zone, sunday)
                .unwrap()
        };
        assert_eq!(next("0 9 * * 1-5"), at(&zone, "2026-12-07 09:00:00"));
        assert_eq!(next("0 9 * * 0"), at(&zone, "2026-12-06 09:00:00"));
        assert_eq!(next("0 9 * * 7"), at(&zone, "2026-12-06 09:00:00"));
        assert_eq!(next("0 9 * * 6"), at(&zone, "2026-12-12 09:00:00"));
        assert_eq!(next("0 9 * * MON"), at(&zone, "2026-12-07 09:00:00"));
        assert_eq!(next("0 9 * * 5-1"), at(&zone, "2026-12-06 09:00:00"));
        // 从周一看：单写 7 只是周日，不是每天
        let monday = at(&zone, "2026-12-07 08:00:00");
        let next_from_monday = |expression: &str| {
            Schedule::parse(expression)
                .unwrap()
                .next_after_in(&zone, monday)
                .unwrap()
        };
        assert_eq!(next_from_monday("0 9 * * 7"), at(&zone, "2026-12-13 09:00:00"));
        assert_eq!(next_from_monday("0 9 * * 0"), at(&zone, "2026-12-13 09:00:00"));
        assert_eq!(next_from_monday("0 9 * * 7-7"), at(&zone, "2026-12-13 09:00:00"));
        assert_eq!(next_from_monday("0 9 * * 0-7"), at(&zone, "2026-12-07 09:00:00"));
        assert_eq!(crontab_weekdays("7").unwrap(), "SUN");
        assert_eq!(crontab_weekdays("7-7").unwrap(), "SUN");
        assert_eq!(crontab_weekdays("0-7").unwrap(), "SUN,MON,TUE,WED,THU,FRI,SAT");
        assert_eq!(crontab_weekdays("7-1").unwrap(), "SUN,MON");
        assert_eq!(crontab_weekdays("1-5").unwrap(), "MON,TUE,WED,THU,FRI");
        assert_eq!(crontab_weekdays("5-7").unwrap(), "FRI,SAT,SUN");
        assert_eq!(crontab_weekdays("*/2").unwrap(), "*/2");
        assert_eq!(crontab_weekdays("1-5/2").unwrap(), "MON,WED,FRI");
        assert!(crontab_weekdays("8").is_err());
        assert!(crontab_weekdays("1-5/0").is_err());
        assert!(crontab_weekdays("0/0").is_err());
    }

    #[test]
    fn day_and_weekday_together_mean_either_like_crontab() {
        let zone = shanghai();
        // 每月 1 号或者每周一的 4 点；2026-12-01 是周二
        let schedule = Schedule::parse("0 4 1 * 1").unwrap();
        let first = schedule
            .next_after_in(&zone, at(&zone, "2026-11-29 12:00:00"))
            .unwrap();
        assert_eq!(first, at(&zone, "2026-11-30 04:00:00"), "周一");
        let second = schedule.next_after_in(&zone, first).unwrap();
        assert_eq!(second, at(&zone, "2026-12-01 04:00:00"), "1 号");
        let third = schedule.next_after_in(&zone, second).unwrap();
        assert_eq!(third, at(&zone, "2026-12-07 04:00:00"), "下一个周一");
    }

    /// 限定在十几年后某一年的、跟着时钟走的计划：中间要跨几十次调钟，照样找得到第一次，
    /// 那一年的调钟前后也照常；那一年过完就没有下一次了。
    #[test]
    fn far_future_years_across_many_clock_changes_are_found() {
        let every_five = Schedule::parse("0 */5 * * * * 2040").unwrap();
        let from = berlin("2026-01-15 12:00:00");
        let started = std::time::Instant::now();
        let first = every_five.next_after_in(&LinuxLikeBerlin, from);
        assert_eq!(first, Some(berlin("2040-01-01 00:00:00")));
        // 2040 年春天往前拨：01:55 之后是 03:00
        let spring = every_five.next_after_in(&LinuxLikeBerlin, berlin("2040-03-25 01:55:00"));
        assert_eq!(spring, Some(berlin("2040-03-25 03:00:00")));
        let last = berlin("2040-12-31 23:55:00");
        assert_eq!(every_five.next_after_in(&LinuxLikeBerlin, last), None);
        // 不为了这个逐个换算：几十次调钟也只是毫秒级
        assert!(started.elapsed() < std::time::Duration::from_secs(1), "{:?}", started.elapsed());

        let hourly = Schedule::parse("0 0 * * * * 2045").unwrap();
        assert_eq!(
            hourly.next_after_in(&LinuxLikeBerlin, from),
            Some(berlin("2045-01-01 00:00:00"))
        );
        let every = Schedule::parse("@every 30m").unwrap();
        assert!(every.next_after_in(&LinuxLikeBerlin, from).is_some());
    }

    #[test]
    fn question_mark_weekday_is_still_a_one_time_run() {
        assert!(Schedule::parse("0 0 4 1 1 ? 2027").unwrap().is_once());
    }

    #[test]
    fn rejects_bad_expressions() {
        for bad in ["", "0 4 *", "@every 0m", "@every 1441m", "@every 5", "0 0 99 * * *"] {
            assert!(Schedule::parse(bad).is_err(), "{bad}");
        }
    }
}
