//! 错过的时间点合成一条记录时的存法：按等间隔分段，每段是起点、间隔、个数。
//!
//! 定时任务的时间点基本等间隔，每分钟一次的任务错过一周也只有一段；
//! 有间断的（比如工作日 9–17 点）每个连续区间一段。

use chrono::{DateTime, Utc};
use sealantern_contract::automation::TimeSegment;

/// 按时间顺序收集错过的时间点。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MissedTimes {
    segments: Vec<TimeSegment>,
    count: u64,
}

impl MissedTimes {
    /// 加一个时间点，必须比之前加的都晚。
    pub fn push(&mut self, at: DateTime<Utc>) {
        self.count += 1;
        if let Some(last) = self.segments.last_mut() {
            let gap = (at - last.last()).num_seconds();
            let step = u32::try_from(gap).ok().filter(|step| *step > 0);
            match step {
                // 第二个点决定这一段的间隔
                Some(step) if last.count == 1 => {
                    last.step_seconds = step;
                    last.count = 2;
                    return;
                }
                Some(step) if step == last.step_seconds && last.count < u32::MAX => {
                    last.count += 1;
                    return;
                }
                _ => {}
            }
        }
        self.segments
            .push(TimeSegment { start: at, step_seconds: 0, count: 1 });
    }

    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    /// 一共几个时间点。
    pub fn count(&self) -> u64 {
        self.count
    }

    pub fn first(&self) -> Option<DateTime<Utc>> {
        self.segments.first().map(|segment| segment.start)
    }

    pub fn last(&self) -> Option<DateTime<Utc>> {
        self.segments.last().map(TimeSegment::last)
    }

    pub fn into_segments(self) -> Vec<TimeSegment> {
        self.segments
    }

    /// 每一个时间点，从早到晚。
    pub fn iter(&self) -> impl Iterator<Item = DateTime<Utc>> + '_ {
        self.segments.iter().flat_map(|segment| {
            (0..segment.count).map(move |index| {
                segment.start
                    + chrono::Duration::seconds(i64::from(segment.step_seconds) * i64::from(index))
            })
        })
    }

    /// 去掉 `skip` 里的时间点（已经执行过的）。
    pub fn without(&self, skip: &std::collections::HashSet<DateTime<Utc>>) -> Self {
        let mut kept = Self::default();
        for at in self.iter().filter(|at| !skip.contains(at)) {
            kept.push(at);
        }
        kept
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, TimeZone};

    use super::*;

    fn at(minutes: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 1, 2, 0, 0).unwrap() + Duration::minutes(minutes)
    }

    #[test]
    fn evenly_spaced_points_make_one_segment() {
        let mut times = MissedTimes::default();
        for minute in 0..10_078 {
            times.push(at(minute));
        }
        assert_eq!(times.count(), 10_078);
        assert_eq!(times.first(), Some(at(0)));
        assert_eq!(times.last(), Some(at(10_077)));
        assert_eq!(
            times.into_segments(),
            vec![TimeSegment {
                start: at(0),
                step_seconds: 60,
                count: 10_078
            }]
        );
    }

    #[test]
    fn gaps_start_new_segments() {
        let mut times = MissedTimes::default();
        // 每天 9:00–9:02 每分钟一次，连续两天
        for day in 0..2 {
            for minute in 0..3 {
                times.push(at(day * 1440 + 7 * 60 + minute));
            }
        }
        let segments = times.into_segments();
        assert_eq!(segments.len(), 2);
        assert_eq!(
            segments[1],
            TimeSegment {
                start: at(1440 + 420),
                step_seconds: 60,
                count: 3
            }
        );
    }

    #[test]
    fn a_single_point_has_no_step() {
        let mut times = MissedTimes::default();
        times.push(at(5));
        assert_eq!(times.last(), Some(at(5)));
        assert_eq!(
            times.into_segments(),
            vec![TimeSegment { start: at(5), step_seconds: 0, count: 1 }]
        );
    }

    #[test]
    fn a_lone_point_after_a_segment_starts_its_own() {
        let mut times = MissedTimes::default();
        for minute in [0, 7, 14, 18] {
            times.push(at(minute));
        }
        let segments = times.into_segments();
        assert_eq!(
            segments,
            vec![
                TimeSegment {
                    start: at(0),
                    step_seconds: 420,
                    count: 3
                },
                TimeSegment { start: at(18), step_seconds: 0, count: 1 },
            ]
        );
    }
}
