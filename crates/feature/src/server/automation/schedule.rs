//! 定时触发的时间计算，全部按本机时区。
//!
//! 支持三种写法（前端 `src/utils/cronSchedule.ts` 生成）：
//!
//! - 5 段或 6 段 cron（5 段补秒位 `0`）；
//! - 带年份的 7 段 cron。日期时间都是固定数字、星期为 `*` 的（编辑页“单次”生成的就是这种）
//!   只会执行一次，算单次任务；其他带年份的只是限定年份，照常按规律执行。
//! - `@every Nm`：每天从 0:00 起每 N 分钟（N 不超过 1440），cron 表达不了的间隔用它。

use std::str::FromStr;

use chrono::{DateTime, Duration, Local, NaiveTime, TimeZone, Utc};
use cron::Schedule as CronSchedule;

/// 间隔的上限：一天。
pub const INTERVAL_MAX_MINUTES: u32 = 1440;

/// 解析好的定时规则。
#[derive(Debug, Clone)]
pub enum Schedule {
    Cron {
        schedule: Box<CronSchedule>,
        /// 单次任务（见 [`is_fixed_moment`]）：总执行次数锁为 1，时间过了不能启用。
        once: bool,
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

/// 7 段表达式只指向一个时刻：秒、分、时、日、月、年都是一个数字，星期为 `*`。
/// 不能只看段数：`0 0 4 * * * 2027` 是 2027 年每天 4 点，不是单次。
fn is_fixed_moment(expression: &str) -> bool {
    let fields: Vec<&str> = expression.split_whitespace().collect();
    let number = |field: &str| !field.is_empty() && field.bytes().all(|byte| byte.is_ascii_digit());
    fields.len() == 7
        && fields[5] == "*"
        && fields
            .iter()
            .enumerate()
            .all(|(index, field)| index == 5 || number(field))
}

impl Schedule {
    pub fn parse(expression: &str) -> Result<Self, InvalidSchedule> {
        let trimmed = expression.trim();
        if let Some(rest) = trimmed.strip_prefix("@every ") {
            let minutes = rest
                .strip_suffix('m')
                .and_then(|value| value.parse::<u32>().ok())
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
        let schedule = CronSchedule::from_str(&normalized)
            .map_err(|error| InvalidSchedule(error.to_string()))?;
        Ok(Self::Cron {
            schedule: Box::new(schedule),
            once: is_fixed_moment(trimmed),
        })
    }

    /// 单次执行（带年份）。
    pub fn is_once(&self) -> bool {
        matches!(self, Self::Cron { once: true, .. })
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
        let local = after.with_timezone(zone);
        match self {
            Self::Cron { schedule, .. } => schedule
                .after(&local)
                .next()
                .map(|next| next.with_timezone(&Utc)),
            Self::Every { minutes } => next_every(zone, &local, *minutes),
        }
    }
}

/// 每天从 0:00 起每 `minutes` 分钟的下一次：当天剩下的点里找，找不到就是第二天 0:00。
fn next_every<Tz: TimeZone>(
    zone: &Tz,
    after: &DateTime<Tz>,
    minutes: u32,
) -> Option<DateTime<Utc>> {
    let step = Duration::minutes(i64::from(minutes));
    let mut date = after.date_naive();
    // 夏令时切换的那天可能有某个整点不存在，多看两天足够找到下一个。
    for _ in 0..3 {
        let midnight = date.and_time(NaiveTime::MIN);
        let mut slot = midnight;
        while slot.date() == date {
            if let Some(candidate) = zone.from_local_datetime(&slot).earliest()
                && candidate > *after
            {
                return Some(candidate.with_timezone(&Utc));
            }
            slot += step;
        }
        date = date.succ_opt()?;
    }
    None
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

    #[test]
    fn rejects_bad_expressions() {
        for bad in ["", "0 4 *", "@every 0m", "@every 1441m", "@every 5", "0 0 99 * * *"] {
            assert!(Schedule::parse(bad).is_err(), "{bad}");
        }
    }
}
