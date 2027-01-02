//! 动态分段计划。
//!
//! 记录文件被切成了哪些段、每段写到了哪里。这里只有纯状态，不做网络和
//! 文件读写，由调度器（`scheduler.rs`）和连接（`connection.rs`）在同一把锁下调用。
//!
//! 每条连接请求的都是「从当前位置到文件末尾」的开放区间，所以一段的终点
//! 可以随时调整：
//! - 切分时缩短被切段的终点，原连接写到新终点就停；
//! - 新连接失败时把它的区间并回前一段，前一段的连接接着往下写即可。

use std::time::Instant;

use crate::download::status::DownloadSegment;

/// 段的编号，即它在 `SegmentPlan::segments` 中的下标。
pub(super) type SegmentId = usize;

/// 段当前的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SegmentState {
    /// 没有连接负责，等待调度器（在 `not_before` 之后）重新分配。
    Idle,
    /// 有连接负责；`connected` 表示服务器已按预期响应、开始传输数据。
    Running { connected: bool },
    /// 已写完，或区间已并入其他段。
    Done,
}

/// 文件中的一段连续区间。
#[derive(Debug, Clone)]
pub(super) struct Segment {
    /// 起点，创建后不再变化；`start..pos` 是这一段已写的部分。
    pub start: u64,
    /// 下一个要写入的字节位置（已被连接认领的字节都在它之前）。
    pub pos: u64,
    /// `start..flushed` 已确认落盘（连接退出前落盘成功后更新）。
    pub flushed: u64,
    /// 终点（含）。`pos > end` 表示这一段已经没有剩余字节。
    pub end: u64,
    pub state: SegmentState,
    /// 连续失败且没有任何进展的次数，用于判断是否放弃。
    pub failures: u32,
    /// `Idle` 段最早可以重新分配的时间（退避用）。
    pub not_before: Option<Instant>,
}

impl Segment {
    /// 剩余未写的字节数。
    pub fn remaining(&self) -> u64 {
        if self.pos > self.end {
            0
        } else {
            self.end - self.pos + 1
        }
    }
}

/// 一次 `claim` 的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Claim {
    /// 本次可以写入的字节数（可能小于收到的字节数）。
    pub allowed: u64,
    /// 写完这些字节后，这一段是否已经结束。
    pub finished: bool,
}

/// 连接释放一段时，区间的去向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Release {
    /// 没有剩余字节，这一段已经结束。
    Finished,
    /// 剩余区间并入了紧邻的前一段，由那条连接继续写。
    Merged { into: SegmentId },
    /// 剩余区间回到等待队列（连续失败次数记为调用方给的数）。
    Requeued,
}

/// 整个文件的分段计划。
#[derive(Debug)]
pub(super) struct SegmentPlan {
    pub segments: Vec<Segment>,
}

impl SegmentPlan {
    /// 新建计划：整个文件是一段，等待第一条连接。
    pub fn new(total_size: u64) -> Self {
        debug_assert!(total_size > 0);
        Self {
            segments: vec![Segment {
                start: 0,
                pos: 0,
                flushed: 0,
                end: total_size - 1,
                state: SegmentState::Idle,
                failures: 0,
                not_before: None,
            }],
        }
    }

    /// 把一个 `Idle` 段交给新连接，返回它的起始位置。
    pub fn start(&mut self, id: SegmentId) -> u64 {
        let seg = &mut self.segments[id];
        seg.state = SegmentState::Running { connected: false };
        seg.not_before = None;
        seg.pos
    }

    /// 标记连接已开始传输。
    pub fn mark_connected(&mut self, id: SegmentId) {
        if let SegmentState::Running { .. } = self.segments[id].state {
            self.segments[id].state = SegmentState::Running { connected: true };
        }
    }

    /// 连接收到 `len` 字节后认领其中可写的部分。
    ///
    /// 认领在写文件之前完成：切分只会以 `pos` 为界，所以已认领的字节
    /// 永远不会再分给别的连接。认领后这一段若已写完，同时把它标记为 `Done`，
    /// 保证不会有区间并入一个即将退出的连接。
    ///
    /// 写到终点时，紧接着的那一段如果还在等服务器回应、一个字节都没写，
    /// 就把它的区间收回来接着写（同 Chrome：新连接真正开始写之前，前一条
    /// 连接不停）。这样新连接失败（比如落到版本不同的节点）时，前一条连接
    /// 还在，能接着把这一轮原有的版本读完；新连接回应后发现没东西可写，
    /// 直接结束。
    pub fn claim(&mut self, id: SegmentId, len: u64) -> Claim {
        if len >= self.segments[id].remaining() {
            self.absorb_unstarted_next(id);
        }
        let seg = &mut self.segments[id];
        let allowed = len.min(seg.remaining());
        seg.pos += allowed;
        let finished = seg.remaining() == 0;
        if finished {
            seg.state = SegmentState::Done;
        }
        Claim { allowed, finished }
    }

    /// 把紧接在 `id` 后面、还没开始传输的那一段的区间收归 `id`，那一段变成空的。
    fn absorb_unstarted_next(&mut self, id: SegmentId) {
        let end = self.segments[id].end;
        let next = self.segments.iter().position(|s| {
            s.start == end + 1
                && s.pos == s.start
                && s.state == SegmentState::Running { connected: false }
        });
        if let Some(next) = next {
            let next_end = self.segments[next].end;
            // 起点大于 0（切分出来的段），留下一个空区间。
            self.segments[next].end = self.segments[next].start - 1;
            self.segments[id].end = next_end;
        }
    }

    /// 连接落盘成功：`start..upto` 已写入文件。
    pub fn mark_flushed(&mut self, id: SegmentId, upto: u64) {
        let seg = &mut self.segments[id];
        seg.flushed = seg.flushed.max(upto);
    }

    /// 剩余最多的已连接段，以及它的剩余字节数。
    fn largest_connected(&self) -> Option<(SegmentId, u64)> {
        self.segments
            .iter()
            .enumerate()
            .filter(|(_, s)| s.state == SegmentState::Running { connected: true })
            .map(|(i, s)| (i, s.remaining()))
            .max_by_key(|(_, r)| *r)
    }

    /// 能切出一条新连接的那一段：剩余最多的已连接段，切开后两半都不小于
    /// `min_segment_size`。返回它的编号和剩余字节数。
    fn splittable(&self, min_segment_size: u64) -> Option<(SegmentId, u64)> {
        let min = min_segment_size.max(1);
        self.largest_connected()
            .filter(|(_, remaining)| *remaining >= min.saturating_mul(2))
    }

    /// 现在能不能切出一条新连接（见 [`Self::split_largest`]）。
    pub fn can_split(&self, min_segment_size: u64) -> bool {
        self.splittable(min_segment_size).is_some()
    }

    /// 从剩余最多的已连接段中切出后半段，交给一条新连接。
    ///
    /// 只有两半都不小于 `min_segment_size` 时才切。返回新段编号和起点。
    pub fn split_largest(&mut self, min_segment_size: u64) -> Option<(SegmentId, u64)> {
        let (donor, remaining) = self.splittable(min_segment_size)?;

        let donor_seg = &mut self.segments[donor];
        let mid = donor_seg.pos + remaining / 2;
        let end = donor_seg.end;
        donor_seg.end = mid - 1;

        self.segments.push(Segment {
            start: mid,
            pos: mid,
            flushed: mid,
            end,
            state: SegmentState::Running { connected: false },
            failures: 0,
            not_before: None,
        });
        Some((self.segments.len() - 1, mid))
    }

    /// 连接因失败退出时释放它的段。
    ///
    /// 剩余区间优先并入紧邻的前一段（那条连接请求的是开放区间，可以直接
    /// 写下去）；否则回到等待队列，在 `not_before` 之后重新分配，失败计数
    /// 记为 `failures`（由调度器算好：写入过数据时从 1 重新开始，等等）。
    pub fn release(&mut self, id: SegmentId, failures: u32, not_before: Instant) -> Release {
        if self.segments[id].remaining() == 0 {
            self.segments[id].state = SegmentState::Done;
            return Release::Finished;
        }

        let (pos, end) = (self.segments[id].pos, self.segments[id].end);
        let predecessor = self.segments.iter().position(|s| {
            matches!(s.state, SegmentState::Running { connected: true }) && s.end + 1 == pos
        });
        if let Some(into) = predecessor {
            self.segments[into].end = end;
            // 这一段只保留已写的部分（通常为空），剩余区间归前一段。
            let seg = &mut self.segments[id];
            seg.end = pos - 1;
            seg.state = SegmentState::Done;
            return Release::Merged { into };
        }

        let seg = &mut self.segments[id];
        seg.failures = failures;
        seg.state = SegmentState::Idle;
        seg.not_before = Some(not_before);
        Release::Requeued
    }

    /// 不支持 Range 的服务器只能从头重下：把段退回起点，返回丢弃的字节数。
    pub fn rewind(&mut self, id: SegmentId) -> u64 {
        let seg = &mut self.segments[id];
        let discarded = seg.pos;
        seg.pos = 0;
        seg.flushed = 0;
        discarded
    }

    /// 已确认落盘的区间 `[start, end)`，按起点排序。
    pub fn flushed_ranges(&self) -> Vec<(u64, u64)> {
        let mut ranges: Vec<(u64, u64)> = self
            .segments
            .iter()
            .filter(|s| s.flushed > s.start)
            .map(|s| (s.start, s.flushed))
            .collect();
        ranges.sort_unstable();
        ranges
    }

    /// 已经可以重新分配的 `Idle` 段（按起点排序，最靠前的先下）。
    pub fn ready_idle(&self, now: Instant) -> Option<SegmentId> {
        self.segments
            .iter()
            .enumerate()
            .filter(|(_, s)| s.state == SegmentState::Idle)
            .filter(|(_, s)| s.not_before.is_none_or(|t| t <= now))
            .min_by_key(|(_, s)| s.pos)
            .map(|(i, _)| i)
    }

    /// 最早一个 `Idle` 段可以重新分配的时间。
    pub fn next_idle_time(&self) -> Option<Instant> {
        self.segments
            .iter()
            .filter(|s| s.state == SegmentState::Idle)
            .map(|s| s.not_before.unwrap_or_else(Instant::now))
            .min()
    }

    pub fn has_idle(&self) -> bool {
        self.segments.iter().any(|s| s.state == SegmentState::Idle)
    }

    pub fn connected(&self) -> usize {
        self.segments
            .iter()
            .filter(|s| s.state == SegmentState::Running { connected: true })
            .count()
    }

    pub fn connecting(&self) -> usize {
        self.segments
            .iter()
            .filter(|s| s.state == SegmentState::Running { connected: false })
            .count()
    }

    /// 每一段已写的部分，按起点排序，用于分段展示进度。
    ///
    /// 每段从自己的起点往后长，写完后 `done`；相邻两段接上也不合并，
    /// 这样展示时每段的身份（起点）始终不变。正由已连上的连接写入的段
    /// 标记为 `active`。认领发生在写文件之前，所以可能比实际落盘的进度略超前。
    pub fn progress(&self) -> Vec<DownloadSegment> {
        let mut segments: Vec<DownloadSegment> = self
            .segments
            .iter()
            .filter(|s| s.pos > s.start)
            .map(|s| DownloadSegment {
                start: s.start,
                end: s.pos.min(s.end + 1),
                done: s.state == SegmentState::Done && s.remaining() == 0,
                active: s.state == SegmentState::Running { connected: true },
            })
            .filter(|seg| seg.end > seg.start)
            .collect();
        segments.sort_unstable_by_key(|seg| seg.start);
        segments
    }

    /// 所有段都已写完。
    pub fn is_complete(&self) -> bool {
        self.segments
            .iter()
            .all(|s| s.state == SegmentState::Done && s.remaining() == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected_plan(total: u64) -> SegmentPlan {
        let mut plan = SegmentPlan::new(total);
        assert_eq!(plan.start(0), 0);
        plan.mark_connected(0);
        plan
    }

    /// 尚未写的区间互不重叠，且都落在文件内。
    fn assert_disjoint(plan: &SegmentPlan, total: u64) {
        let mut ranges: Vec<(u64, u64)> = plan
            .segments
            .iter()
            .filter(|s| s.remaining() > 0)
            .map(|s| (s.pos, s.end))
            .collect();
        ranges.sort();
        for pair in ranges.windows(2) {
            assert!(pair[0].1 < pair[1].0, "区间重叠: {:?}", pair);
        }
        assert!(ranges.last().is_none_or(|r| r.1 < total));
    }

    #[test]
    fn claim_truncates_at_segment_end_and_finishes() {
        let mut plan = connected_plan(10);
        assert_eq!(plan.claim(0, 4), Claim { allowed: 4, finished: false });
        assert_eq!(plan.claim(0, 100), Claim { allowed: 6, finished: true });
        assert_eq!(plan.segments[0].state, SegmentState::Done);
        assert!(plan.is_complete());
    }

    #[test]
    fn split_takes_back_half_of_largest_connected_segment() {
        let mut plan = connected_plan(100);
        plan.claim(0, 20);
        let (id, start) = plan.split_largest(10).unwrap();
        assert_eq!((id, start), (1, 60));
        assert_eq!(plan.segments[0].end, 59);
        assert_eq!(plan.segments[1].end, 99);
        // 新段尚未连接，不能再被切
        assert_eq!(plan.connecting(), 1);
        let (_, start) = plan.split_largest(10).unwrap();
        assert_eq!(start, 40, "只切已连接的段 0（剩余 40）");
        assert_disjoint(&plan, 100);
    }

    #[test]
    fn split_respects_minimum_segment_size() {
        let mut plan = connected_plan(100);
        assert!(!plan.can_split(51));
        assert!(plan.split_largest(51).is_none());
        assert!(plan.can_split(50));
        assert!(plan.split_largest(50).is_some());
    }

    #[test]
    fn unconnected_segments_are_never_split() {
        let mut plan = SegmentPlan::new(100);
        plan.start(0);
        assert!(plan.split_largest(1).is_none());
    }

    #[test]
    fn failed_new_connection_merges_back_into_donor() {
        let mut plan = connected_plan(100);
        plan.claim(0, 10);
        let (id, _) = plan.split_largest(10).unwrap();
        let release = plan.release(id, 1, Instant::now());
        assert_eq!(release, Release::Merged { into: 0 });
        assert_eq!(plan.segments[0].end, 99);
        assert_eq!(plan.segments[id].state, SegmentState::Done);
        // 段 0 继续写完整个文件
        assert_eq!(plan.claim(0, 1000), Claim { allowed: 90, finished: true });
        assert!(plan.is_complete());
    }

    #[test]
    fn no_merge_into_finished_donor() {
        let mut plan = connected_plan(100);
        let (id, _) = plan.split_largest(10).unwrap();
        plan.mark_connected(id);
        // 段 0 先写完自己的前半段（新段已经连上，不收回）
        assert!(plan.claim(0, 50).finished);
        assert_eq!(plan.segments[0].end, 49);
        let release = plan.release(id, 1, Instant::now());
        assert_eq!(release, Release::Requeued);
        assert_eq!(plan.ready_idle(Instant::now()), Some(id));
    }

    #[test]
    fn donor_keeps_writing_while_the_new_segment_has_not_started() {
        let mut plan = connected_plan(100);
        let (id, start) = plan.split_largest(10).unwrap();
        assert_eq!(start, 50);
        // 段 0 写到 50 时新段还没回应：段 0 接着写，新段变成空的。
        assert_eq!(plan.claim(0, 60), Claim { allowed: 60, finished: false });
        assert_eq!(plan.segments[0].end, 99);
        assert_eq!(plan.segments[id].remaining(), 0);
        // 新段之后回应或失败，都没有东西要写。
        plan.mark_connected(id);
        assert_eq!(plan.claim(id, 10), Claim { allowed: 0, finished: true });
        assert_eq!(plan.claim(0, 1000), Claim { allowed: 40, finished: true });
        assert!(plan.is_complete());
        assert_disjoint(&plan, 100);
    }

    #[test]
    fn reaching_the_end_exactly_also_takes_back_an_unstarted_segment() {
        let mut plan = connected_plan(100);
        let (id, _) = plan.split_largest(10).unwrap();
        assert_eq!(plan.claim(0, 50), Claim { allowed: 50, finished: false });
        assert_eq!(plan.segments[id].remaining(), 0);
    }

    #[test]
    fn a_new_segment_that_started_writing_is_not_taken_back() {
        let mut plan = connected_plan(100);
        let (id, _) = plan.split_largest(10).unwrap();
        plan.mark_connected(id);
        plan.claim(id, 1);
        assert_eq!(plan.claim(0, 60), Claim { allowed: 50, finished: true });
        assert_eq!(plan.segments[id].end, 99);
    }

    #[test]
    fn requeued_segment_keeps_the_given_failure_count() {
        let mut plan = connected_plan(100);
        let now = Instant::now();
        assert_eq!(plan.release(0, 1, now), Release::Requeued);
        assert_eq!(plan.segments[0].failures, 1);
        plan.start(0);
        assert_eq!(plan.release(0, 2, now), Release::Requeued);
        assert_eq!(plan.segments[0].failures, 2);
        plan.start(0);
        plan.mark_connected(0);
        plan.claim(0, 5);
        assert_eq!(plan.release(0, 1, now), Release::Requeued);
        assert_eq!(plan.segments[0].failures, 1);
        assert_eq!(plan.segments[0].pos, 5, "从断点续传");
    }

    #[test]
    fn idle_segments_wait_for_backoff() {
        let mut plan = connected_plan(100);
        let later = Instant::now() + std::time::Duration::from_secs(60);
        plan.release(0, 1, later);
        assert_eq!(plan.ready_idle(Instant::now()), None);
        assert_eq!(plan.next_idle_time(), Some(later));
        assert_eq!(plan.ready_idle(later), Some(0));
    }

    #[test]
    fn rewind_returns_discarded_bytes() {
        let mut plan = connected_plan(100);
        plan.claim(0, 30);
        assert_eq!(plan.rewind(0), 30);
        assert_eq!(plan.segments[0].pos, 0);
    }

    #[test]
    fn flushed_ranges_only_cover_what_reached_the_disk() {
        let mut plan = connected_plan(10 * 1024 * 1024);
        let (second, mid) = plan.split_largest(1024 * 1024).unwrap();
        plan.mark_connected(second);
        plan.claim(0, 100);
        plan.claim(second, 50);
        // 认领了但还没落盘的不算。
        assert!(plan.flushed_ranges().is_empty());
        plan.mark_flushed(second, mid + 50);
        plan.mark_flushed(0, 100);
        assert_eq!(plan.flushed_ranges(), vec![(0, 100), (mid, mid + 50)]);
        plan.rewind(0);
        assert_eq!(plan.flushed_ranges(), vec![(mid, mid + 50)]);
    }

    fn seg(start: u64, end: u64, done: bool, active: bool) -> DownloadSegment {
        DownloadSegment { start, end, done, active }
    }

    #[test]
    fn progress_keeps_each_segment_separate() {
        let mut plan = connected_plan(100);
        assert_eq!(plan.progress(), vec![]);

        plan.claim(0, 10);
        assert_eq!(plan.progress(), vec![seg(0, 10, false, true)]);

        // 剩余 90 字节对半切，新段从 55 开始，连上并写入 5 字节。
        let (new, start) = plan.split_largest(1).unwrap();
        assert_eq!(start, 55);
        assert_eq!(plan.progress(), vec![seg(0, 10, false, true)]);
        plan.mark_connected(new);
        plan.claim(new, 5);
        assert_eq!(plan.progress(), vec![seg(0, 10, false, true), seg(55, 60, false, true)]);

        // 前一段写到新段起点即完成，两段仍分开显示。
        assert!(plan.claim(0, 1000).finished);
        assert_eq!(plan.progress(), vec![seg(0, 55, true, false), seg(55, 60, false, true)]);

        plan.claim(new, 1000);
        assert_eq!(plan.progress(), vec![seg(0, 55, true, false), seg(55, 100, true, false)]);
    }

    #[test]
    fn progress_of_a_waiting_segment_is_inactive() {
        let mut plan = connected_plan(100);
        plan.claim(0, 30);
        plan.release(0, 1, Instant::now());
        assert_eq!(plan.progress(), vec![seg(0, 30, false, false)]);
        plan.rewind(0);
        assert_eq!(plan.progress(), vec![]);
    }

    #[test]
    fn merged_segment_shows_nothing_and_donor_keeps_growing() {
        let mut plan = connected_plan(100);
        plan.claim(0, 10);
        let (id, _) = plan.split_largest(10).unwrap();
        plan.release(id, 1, Instant::now());
        assert_eq!(plan.progress(), vec![seg(0, 10, false, true)]);
        plan.claim(0, 1000);
        assert_eq!(plan.progress(), vec![seg(0, 100, true, false)]);
    }
}
