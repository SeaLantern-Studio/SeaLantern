/**
 * 错过记录按天拆开：同一段时间里错过的时间点合成一条记录，按等间隔分段存
 * （起点、间隔、个数），这里按分段直接算每天的部分，不逐个展开时间点。
 * 不依赖翻译，单独测试。
 */
import type { AutomationRun, MissedSegment } from "@api/automation";

/** 错过记录的分段；没有分段时（只有一个时间点）当作一段。 */
export function missedSegments(run: AutomationRun): MissedSegment[] {
  if (run.missed && run.missed.length > 0) return run.missed;
  return [{ start: run.started_at, step_seconds: 0, count: 1 }];
}

/** 一共错过了几次。 */
export function missedCount(run: AutomationRun): number {
  return missedSegments(run).reduce((sum, segment) => sum + segment.count, 0);
}

/** 一天里的那部分：第一个、最后一个时间点和个数。 */
export interface MissedDay {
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

/**
 * 落在 [from, to) 里的时间点按本机日期分开，每天一份，从早到晚。
 * 按分段直接算，不逐个展开时间点。
 */
export function missedByDay(run: AutomationRun, from: Date, to: Date): MissedDay[] {
  const days = new Map<number, MissedDay>();
  const add = (first: number, last: number, count: number) => {
    const key = startOfDay(first);
    const day = days.get(key);
    if (!day) {
      days.set(key, { first: new Date(first), last: new Date(last), count });
      return;
    }
    if (first < day.first.getTime()) day.first = new Date(first);
    if (last > day.last.getTime()) day.last = new Date(last);
    day.count += count;
  };
  for (const segment of missedSegments(run)) {
    const start = new Date(segment.start).getTime();
    const step = segment.step_seconds * 1000;
    const end = start + step * (segment.count - 1);
    const low = Math.max(start, from.getTime());
    const high = Math.min(end, to.getTime() - 1);
    if (low > high) continue;
    if (step === 0) {
      add(start, start, 1);
      continue;
    }
    for (let day = startOfDay(low); day <= high; day = startOfNextDay(day)) {
      const a = Math.max(low, day);
      const b = Math.min(high, startOfNextDay(day) - 1);
      const firstIndex = Math.ceil((a - start) / step);
      const lastIndex = Math.floor((b - start) / step);
      if (lastIndex >= firstIndex) {
        add(start + firstIndex * step, start + lastIndex * step, lastIndex - firstIndex + 1);
      }
    }
  }
  return [...days.values()].toSorted((a, b) => a.first.getTime() - b.first.getTime());
}

/**
 * 一串从早到晚的时间点合成等间隔的分段（和后端存错过的时间点用同一种分法），
 * 日程里合并的计划中用它写成时间段。
 */
export function toSegments(times: Date[]): MissedSegment[] {
  const segments: MissedSegment[] = [];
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
