/**
 * 错过记录按天拆开：同一段时间里错过的时间点合成一条记录，按等间隔分段存
 * （起点、间隔、个数），这里按分段直接算每天的部分，不逐个展开时间点。
 * 不依赖翻译，单独测试。
 */
import type { AutomationRun, TimeSegment } from "@api/automation";

/** 错过记录的分段；没有分段时（只有一个时间点）当作一段。 */
export function missedSegments(run: AutomationRun): TimeSegment[] {
  if (run.missed && run.missed.length > 0) return run.missed;
  return [{ start: run.started_at, step_seconds: 0, count: 1 }];
}

/** 错过的太多、没有逐个列出时，至少错过了几次（后端给的上限）；其他的为空。 */
export function missedOver(run: AutomationRun): number | null {
  return run.missed_over ?? null;
}

/** 一共错过了几次；没有逐个列出的，是「至少」的那个数。 */
export function missedCount(run: AutomationRun): number {
  return missedOver(run) ?? missedSegments(run).reduce((sum, segment) => sum + segment.count, 0);
}

/** 一天里的那部分：第一个、最后一个时间点和个数。 */
interface MissedDay {
  first: Date;
  last: Date;
  count: number;
}

function startOfDay(ms: number): number {
  const date = new Date(ms);
  return new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
}

function startOfNextDay(ms: number): number {
  const date = new Date(ms);
  return new Date(date.getFullYear(), date.getMonth(), date.getDate() + 1).getTime();
}

/** 一天里的那部分，连同这一天里的分段（日程里计划中的详情按它列时间）。 */
export interface DayPart extends MissedDay {
  segments: TimeSegment[];
}

/**
 * 一组分段里落在 [from, to) 的时间点按本机日期分开，每天一份，从早到晚。
 * 按分段直接算，不逐个展开时间点。错过的记录和日程里计划中的时间都用它。
 */
export function segmentsByDay(segments: TimeSegment[], from: Date, to: Date): DayPart[] {
  const days = new Map<number, DayPart>();
  const add = (first: number, last: number, count: number, step: number) => {
    const key = startOfDay(first);
    const segment: TimeSegment = {
      start: new Date(first).toISOString(),
      step_seconds: count > 1 ? step / 1000 : 0,
      count,
    };
    const day = days.get(key);
    if (!day) {
      days.set(key, { first: new Date(first), last: new Date(last), count, segments: [segment] });
      return;
    }
    if (first < day.first.getTime()) day.first = new Date(first);
    if (last > day.last.getTime()) day.last = new Date(last);
    day.count += count;
    day.segments.push(segment);
  };
  for (const segment of segments) {
    const start = new Date(segment.start).getTime();
    const step = segment.step_seconds * 1000;
    const end = start + step * (segment.count - 1);
    const low = Math.max(start, from.getTime());
    const high = Math.min(end, to.getTime() - 1);
    if (low > high) continue;
    if (step === 0) {
      add(start, start, 1, 0);
      continue;
    }
    for (let day = startOfDay(low); day <= high; day = startOfNextDay(day)) {
      const a = Math.max(low, day);
      const b = Math.min(high, startOfNextDay(day) - 1);
      const firstIndex = Math.ceil((a - start) / step);
      const lastIndex = Math.floor((b - start) / step);
      if (lastIndex >= firstIndex) {
        add(start + firstIndex * step, start + lastIndex * step, lastIndex - firstIndex + 1, step);
      }
    }
  }
  const sorted = [...days.values()].toSorted((a, b) => a.first.getTime() - b.first.getTime());
  for (const day of sorted) {
    day.segments.sort((a, b) => new Date(a.start).getTime() - new Date(b.start).getTime());
  }
  return sorted;
}

/**
 * 错过记录里落在 [from, to) 的时间点按本机日期分开，每天一份，从早到晚。
 * 没有逐个列出的（`missed_over`），每天只有起止，个数为 0（不知道当天几次）。
 */
export function missedByDay(run: AutomationRun, from: Date, to: Date): MissedDay[] {
  if (missedOver(run) !== null) return spanByDay(run, from, to);
  return segmentsByDay(missedSegments(run), from, to).map(({ first, last, count }) => ({
    first,
    last,
    count,
  }));
}

/** 分段里的每一个时间点（只用于个数不多的：日程里一天不超过几次的计划各占一行）。 */
export function segmentTimes(segments: TimeSegment[]): Date[] {
  return segments.flatMap((segment) => {
    const start = new Date(segment.start).getTime();
    return Array.from(
      { length: segment.count },
      (_, index) => new Date(start + index * segment.step_seconds * 1000),
    );
  });
}

/**
 * 一串从早到晚的时间点合成等间隔的分段（和后端存错过的时间点用同一种分法），
 * 日程里合并的计划中用它写成时间段。
 */
export function toSegments(times: Date[]): TimeSegment[] {
  const segments: TimeSegment[] = [];
  for (const time of times) {
    const last = segments.at(-1);
    if (last) {
      const lastTime = new Date(last.start).getTime() + last.step_seconds * 1000 * (last.count - 1);
      const step = Math.round((time.getTime() - lastTime) / 1000);
      if (step > 0 && (last.count === 1 || step === last.step_seconds)) {
        last.step_seconds = step;
        last.count += 1;
        continue;
      }
    }
    segments.push({ start: time.toISOString(), step_seconds: 0, count: 1 });
  }
  return segments;
}

/** 没有逐个列出的一段错过：started_at 到 finished_at 落在 [from, to) 的部分，每天一份。 */
function spanByDay(run: AutomationRun, from: Date, to: Date): MissedDay[] {
  const low = Math.max(new Date(run.started_at).getTime(), from.getTime());
  const high = Math.min(new Date(run.finished_at ?? run.started_at).getTime(), to.getTime() - 1);
  const days: MissedDay[] = [];
  for (let day = startOfDay(low); day <= high; day = startOfNextDay(day)) {
    const first = Math.max(low, day);
    const last = Math.min(high, startOfNextDay(day) - 1);
    if (first <= last) days.push({ first: new Date(first), last: new Date(last), count: 0 });
  }
  return days;
}
