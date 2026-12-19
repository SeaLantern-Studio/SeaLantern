<script setup lang="ts">
/**
 * 日程视图：按天列出区间内已经执行的（执行记录）、触发了但没执行的（未执行记录）
 * 和计划中的（定时任务推算）任务。任务删除后它的执行和未执行记录仍然列出。
 * 合并：同一天里次数很多的任务合并成一行；同一任务、同一结果连续出现的也合并成一行。
 * 合并行点开再看每一次；点某一条记录打开详情抽屉。
 * 错过：一段错过本来就是一条记录，每天各一行（当天的起止和次数），不和别的合并、不展开，
 * 点开直接看详情。合并的计划中也不展开（每一次只有时间），点开直接看详情，里面按时间段列出。
 */
import { computed, ref, watch, type Component } from "vue";
import { ChevronRight, CircleAlert } from "lucide-vue-next";
import { i18n } from "@language";
import type {
  AutomationPlannedRun,
  AutomationRun,
  AutomationTask,
  SkippedTrigger,
  TimeSegment,
} from "@api/automation";
import {
  RUN_STATUS_ICONS as STATUS_ICONS,
  SKIP_REASON_ICONS,
  clock,
  dayDate as formatDayDate,
  dayName as formatDayName,
  describeRun,
  describeSkip,
  type EntryStatus,
  type PlannedRun,
  type RunRecord,
} from "../runText";
import { missedByDay, segmentTimes, segmentsByDay, toSegments } from "./missedTimes";

const props = defineProps<{
  tasks: AutomationTask[];
  runs: AutomationRun[];
  skipped: SkippedTrigger[];
  /** 计划中的时间点，后端算好的。 */
  planned: AutomationPlannedRun[];
  from: Date;
  to: Date;
  now: number;
  filters: Record<string, string[]>;
  search: string;
  /** 详情抽屉里正在看的那次执行或未执行，对应的行高亮。 */
  selectedId: string | null;
}>();

const emit = defineEmits<{ open: [record: RunRecord] }>();

interface Entry {
  key: string;
  at: Date;
  /** 错过的记录在这一天的最后一个时间点和次数；其他记录为空和 1。 */
  until: Date | null;
  count: number;
  taskId: string;
  taskName: string;
  deleted: boolean;
  status: EntryStatus;
  detail: string;
  run: AutomationRun | null;
  skip: SkippedTrigger | null;
  planned: PlannedRun | null;
}

interface Row {
  key: string;
  /** 合并行的第一次和最后一次时间；单条时两者相同（错过的为当天的起止）。 */
  first: Date;
  last: Date;
  /** 一共几次，合并行和错过的行显示。 */
  count: number;
  taskName: string;
  deleted: boolean;
  status: EntryStatus;
  detail: string;
  entries: Entry[];
}

interface DayGroup {
  key: string;
  date: Date;
  rows: Row[];
  /** 「现在」分隔线插在第几行之前（仅今天）。 */
  nowIndex: number | null;
  hasFailure: boolean;
}

const MERGE_THRESHOLD = 6;

const entries = computed<Entry[]>(() => {
  const list: Entry[] = props.runs.flatMap((run): Entry[] => {
    const common = {
      taskId: run.task_id,
      taskName: run.task_name,
      deleted: run.task_deleted,
      status: run.status,
      detail: describeRun(run),
      run,
      skip: null,
      planned: null,
    };
    if (run.status !== "missed") {
      return [{ ...common, key: run.id, at: new Date(run.started_at), until: null, count: 1 }];
    }
    // 一段错过可能跨好几天：每天一条，只算范围内当天的部分
    return missedByDay(run, props.from, props.to).map((day) => ({
      ...common,
      key: `${run.id}@${day.first.getTime()}`,
      at: day.first,
      until: day.last,
      count: day.count,
    }));
  });

  for (const skip of props.skipped) {
    list.push({
      key: skip.id,
      at: new Date(skip.at),
      taskId: skip.task_id,
      taskName: skip.task_name,
      deleted: skip.task_deleted,
      status: "skipped",
      detail: describeSkip(skip),
      run: null,
      skip,
      planned: null,
      until: null,
      count: 1,
    });
  }

  const tasksById = new Map(props.tasks.map((task) => [task.id, task]));
  for (const item of props.planned) {
    const task = tasksById.get(item.task_id);
    if (!task) continue;
    // 后端按时间段给；取到之后时间又往前走了，已经过去的不再算计划中
    const from = new Date(Math.max(props.from.getTime(), props.now + 1));
    const entry = (key: string, first: Date, last: Date, count: number, times: TimeSegment[]) =>
      list.push({
        key,
        at: first,
        taskId: task.id,
        taskName: item.task_name,
        deleted: false,
        status: "planned",
        detail: "",
        run: null,
        skip: null,
        planned: {
          planned: true,
          id: key,
          task_id: task.id,
          task_name: item.task_name,
          at: first.toISOString(),
          times,
          actions: task.actions,
        },
        until: count > 1 ? last : null,
        count,
      });
    for (const day of segmentsByDay(item.times, from, props.to)) {
      if (day.count > MERGE_THRESHOLD) {
        // 一天里次数多：整天一行（和已经执行的一样的规则）。按日期，不按第一个时间：
        // 时间往前走、第一个点过去后，选中和打开的详情不会失效
        entry(
          `${task.id}@planned@${dayKey(day.first)}`,
          day.first,
          day.last,
          day.count,
          day.segments,
        );
        continue;
      }
      // 次数不多：每个时间各占一行，不把一天里分散的几次连成「从几点到几点」
      for (const at of segmentTimes(day.segments)) {
        entry(`${task.id}@planned@${at.getTime()}`, at, at, 1, [
          { start: at.toISOString(), step_seconds: 0, count: 1 },
        ]);
      }
    }
  }
  return list;
});

const triggerOf = (entry: Entry): string => {
  const trigger = entry.run?.trigger ?? entry.skip?.trigger;
  if (!trigger) return "schedule";
  if (trigger.kind === "event") return trigger.event ?? "event";
  return trigger.kind;
};

const filtered = computed(() => {
  const tasks = props.filters.tasks ?? [];
  const results = props.filters.results ?? [];
  const triggers = props.filters.triggers ?? [];
  const query = props.search.trim().toLowerCase();
  return entries.value
    .filter((entry) => tasks.length === 0 || tasks.includes(entry.taskId))
    .filter((entry) => results.length === 0 || results.includes(entry.status))
    .filter((entry) => triggers.length === 0 || triggers.includes(triggerOf(entry)))
    .filter((entry) => {
      if (!query) return true;
      const haystack = [
        entry.taskName,
        entry.detail,
        ...Object.values((entry.run ?? entry.skip)?.trigger.variables ?? {}),
      ]
        .join(" ")
        .toLowerCase();
      return haystack.includes(query);
    })
    .toSorted((a, b) => a.at.getTime() - b.at.getTime());
});

function dayKey(date: Date): string {
  return `${date.getFullYear()}-${date.getMonth()}-${date.getDate()}`;
}

function worst(statuses: EntryStatus[]): EntryStatus {
  for (const status of [
    "failed",
    "interrupted",
    "missed",
    "skipped",
    "succeeded_with_skips",
    "cancelled",
    "running",
    "queued",
  ] as const) {
    if (statuses.includes(status)) return status;
  }
  return statuses.every((status) => status === "planned") ? "planned" : "succeeded";
}

/** 一行：单条记录（用记录自己的 key），或者合并的几条。 */
function makeRow(key: string, items: Entry[]): Row {
  const details = new Set(items.map((entry) => entry.detail));
  return {
    key: items.length === 1 ? items[0].key : key,
    first: items[0].at,
    last: items[items.length - 1].until ?? items[items.length - 1].at,
    count: items.reduce((sum, entry) => sum + entry.count, 0),
    taskName: items[0].taskName,
    deleted: items[0].deleted,
    // 结果都一样时（单条、连续合并）就是它；整天合并的取最需要注意的那个
    status: items.every((entry) => entry.status === items[0].status)
      ? items[0].status
      : worst(items.map((entry) => entry.status)),
    // 合并的几条说明都一样时照常显示，比如连续几次被同一个原因拦下
    detail: details.size === 1 ? items[0].detail : "",
    entries: items,
  };
}

const groups = computed<DayGroup[]>(() => {
  const byDay = new Map<string, Entry[]>();
  for (const entry of filtered.value) {
    const key = dayKey(entry.at);
    byDay.set(key, [...(byDay.get(key) ?? []), entry]);
  }
  const today = dayKey(new Date(props.now));
  const todayInRange = props.from.getTime() <= props.now && props.now < props.to.getTime();
  if (todayInRange && !byDay.has(today)) byDay.set(today, []);

  return [...byDay.entries()]
    .map(([key, dayEntries]) => {
      // 同一天同一任务次数太多时，整天合并成一行。已经发生的和计划中的分开合并，
      // 不放进同一行：否则标着“成功”的行展开后里面却有“计划中”
      const rows: Row[] = [];
      const byTask = new Map<string, Entry[]>();
      for (const entry of dayEntries) {
        // 错过的自成一行：它本来就是一段时间合成的一条记录
        if (entry.status === "missed") {
          rows.push(makeRow(entry.key, [entry]));
          continue;
        }
        const group = `${entry.taskId}:${entry.status === "planned" ? "planned" : "past"}`;
        byTask.set(group, [...(byTask.get(group) ?? []), entry]);
      }
      const rest: Entry[] = [];
      for (const [group, taskEntries] of byTask) {
        if (taskEntries.length > MERGE_THRESHOLD) {
          rows.push(makeRow(`${key}:${group}`, taskEntries));
        } else {
          rest.push(...taskEntries);
        }
      }
      // 其余的按时间排好，同一任务、同一结果连续出现的合并
      let streak: Entry[] = [];
      const flush = () => {
        if (streak.length > 0) rows.push(makeRow(`${key}:${streak[0].key}`, streak));
        streak = [];
      };
      for (const entry of rest.toSorted((a, b) => a.at.getTime() - b.at.getTime())) {
        const prev = streak.at(-1);
        if (prev && (prev.taskId !== entry.taskId || prev.status !== entry.status)) flush();
        streak.push(entry);
      }
      flush();
      rows.sort((a, b) => a.first.getTime() - b.first.getTime());
      const date = rows[0]?.first ?? new Date(props.now);
      const nowIndex =
        key === today ? rows.findIndex((row) => row.first.getTime() > props.now) : null;
      return {
        key,
        date,
        rows,
        nowIndex: nowIndex === null ? null : nowIndex < 0 ? rows.length : nowIndex,
        // 错过不算失败（用警告色），只有执行出错的才标
        hasFailure: rows.some((row) => row.status === "failed"),
      };
    })
    .toSorted((a, b) => a.date.getTime() - b.date.getTime());
});

// ---- 展开与折叠 ----
const rangeDays = computed(() =>
  Math.round((props.to.getTime() - props.from.getTime()) / 86_400_000),
);
/** 点过的日期（和默认的展开、收起相反）。默认：区间超过 4 天时只展开今天。 */
const toggledDays = ref(new Set<string>());
const expandedRows = ref(new Set<string>());

// 只在换了日期范围时重置：区间的起止随「现在」一起刷新（每 30 秒、每次推送），
// 按日期比较才不会把展开、收起的状态一直重置掉。默认状态按日期算，不按换区间那一刻
// 已有的数据算（新区间的数据那时还没回来）
watch(
  () => `${dayKey(props.from)}~${dayKey(props.to)}`,
  () => {
    expandedRows.value = new Set();
    toggledDays.value = new Set();
  },
  { immediate: true },
);

function isCollapsed(key: string): boolean {
  const collapsedByDefault = rangeDays.value > 4 && key !== dayKey(new Date(props.now));
  return collapsedByDefault !== toggledDays.value.has(key);
}

function toggleDay(key: string) {
  const next = new Set(toggledDays.value);
  if (next.has(key)) next.delete(key);
  else next.add(key);
  toggledDays.value = next;
}

function toggleRow(key: string) {
  const next = new Set(expandedRows.value);
  if (next.has(key)) next.delete(key);
  else next.add(key);
  expandedRows.value = next;
}

/** 合并行点开列出每一次；单次执行、未执行和计划中的点开详情抽屉。 */
function rowAction(row: Row): "expand" | "open" {
  if (mergedPlanned(row)) return "open";
  return row.entries.length > 1 ? "expand" : "open";
}

/** 合并的计划中：整行当成一条记录，时间合成时间段。不是合并的计划中时为 null。 */
function mergedPlanned(row: Row): PlannedRun | null {
  const first = row.entries[0].planned;
  if (row.entries.length < 2 || !first) return null;
  if (!row.entries.every((entry) => entry.planned)) return null;
  return {
    ...first,
    id: row.key,
    times: toSegments(row.entries.map((entry) => entry.at)),
  };
}

/** 每一条都是执行记录、未执行记录或计划中的其中一种，都能打开详情。 */
function recordOf(entry: Entry): RunRecord | null {
  return entry.run ?? entry.skip ?? entry.planned;
}

function openEntry(entry: Entry) {
  const record = recordOf(entry);
  if (record) emit("open", record);
}

function onRowClick(row: Row) {
  const action = rowAction(row);
  if (action === "expand") toggleRow(row.key);
  else if (action === "open") {
    const merged = mergedPlanned(row);
    if (merged) emit("open", merged);
    else openEntry(row.entries[0]);
  }
}

function entrySelected(entry: Entry): boolean {
  const record = recordOf(entry);
  return !!record && record.id === props.selectedId;
}

function isSelected(row: Row): boolean {
  if (row.entries.length === 1) return entrySelected(row.entries[0]);
  return row.key === props.selectedId && mergedPlanned(row) !== null;
}

// ---- 文本 ----
function dayName(date: Date): string {
  return formatDayName(date, props.now);
}

function dayDate(date: Date): string {
  return formatDayDate(date, props.now);
}

function nowLabel(): string {
  return i18n.t("automation.now_line", { time: clock(new Date(props.now)) });
}

function statusLabel(status: EntryStatus): string {
  return i18n.t(`automation.status_${status}`);
}

/** 未执行记录按原因显示图标和提示，其余按状态。 */
function entryIcon(entry: Entry): Component {
  return entry.skip ? SKIP_REASON_ICONS[entry.skip.reason] : STATUS_ICONS[entry.status];
}

/** 行里都是同一个原因的未执行时，返回这个原因（单条或连续合并）。 */
function rowSkipReason(row: Row) {
  const reason = row.entries[0].skip?.reason;
  return reason && row.entries.every((entry) => entry.skip?.reason === reason) ? reason : null;
}

function rowIcon(row: Row): Component {
  const reason = rowSkipReason(row);
  return reason ? SKIP_REASON_ICONS[reason] : STATUS_ICONS[row.status];
}

function rowTip(row: Row): string {
  const reason = rowSkipReason(row);
  return reason ? i18n.t(`automation.skip_reason_${reason}`) : statusLabel(row.status);
}
</script>

<template>
  <div class="auto-timeline">
    <p v-if="groups.length === 0" class="auto-timeline-empty">
      {{ i18n.t("automation.timeline_empty") }}
    </p>

    <section v-for="group in groups" :key="group.key" class="auto-day">
      <button
        type="button"
        class="auto-day-header"
        :aria-expanded="!isCollapsed(group.key)"
        @click="toggleDay(group.key)"
      >
        <ChevronRight
          :size="14"
          class="auto-day-chevron"
          :class="{ 'is-open': !isCollapsed(group.key) }"
        />
        <span class="auto-day-name">{{ dayName(group.date) }}</span>
        <span class="auto-day-date">{{ dayDate(group.date) }}</span>
        <CircleAlert
          v-if="group.hasFailure"
          :size="14"
          class="auto-day-alert"
          :aria-label="i18n.t('automation.day_has_failure')"
        />
      </button>

      <ol v-if="!isCollapsed(group.key)" class="auto-rows">
        <li v-if="group.rows.length === 0 && group.nowIndex === null" class="auto-timeline-empty">
          {{ i18n.t("automation.day_empty") }}
        </li>
        <template v-for="(row, index) in group.rows" :key="row.key">
          <li v-if="group.nowIndex === index" class="auto-now-line" role="separator">
            <span>{{ nowLabel() }}</span>
          </li>
          <li class="auto-row-item">
            <button
              type="button"
              class="auto-row"
              :class="[`is-${row.status}`, { 'is-selected': isSelected(row) }]"
              :aria-expanded="rowAction(row) === 'expand' ? expandedRows.has(row.key) : undefined"
              @click="onRowClick(row)"
            >
              <span class="auto-row-time">
                {{ clock(row.first)
                }}<template v-if="clock(row.last) !== clock(row.first)">
                  – {{ clock(row.last) }}</template
                >
              </span>
              <cmz-tooltip :content="rowTip(row)">
                <component
                  :is="rowIcon(row)"
                  :size="15"
                  class="auto-row-status"
                  :class="{ 'auto-spin': row.status === 'running' }"
                />
              </cmz-tooltip>
              <span class="auto-row-name">
                {{ row.taskName }}
                <span v-if="row.count > 1" class="auto-row-count">{{
                  i18n.t("automation.row_times", { n: row.count.toLocaleString(i18n.getLocale()) })
                }}</span>
                <span v-if="row.deleted" class="auto-tag">{{
                  i18n.t("automation.task_deleted")
                }}</span>
              </span>
              <span class="auto-row-detail">{{ row.detail }}</span>
              <ChevronRight
                v-if="rowAction(row) === 'expand'"
                :size="14"
                class="auto-row-chevron"
                :class="{ 'is-open': expandedRows.has(row.key) }"
              />
            </button>

            <!-- 合并行展开：列出每一次，点某一次打开详情 -->
            <ol
              v-if="rowAction(row) === 'expand' && expandedRows.has(row.key)"
              class="auto-subrows"
            >
              <li v-for="entry in row.entries" :key="entry.key">
                <button
                  type="button"
                  class="auto-subrow"
                  :class="[`is-${entry.status}`, { 'is-selected': entrySelected(entry) }]"
                  @click="openEntry(entry)"
                >
                  <span class="auto-row-time">{{ clock(entry.at) }}</span>
                  <component :is="entryIcon(entry)" :size="14" class="auto-row-status" />
                  <span class="auto-row-detail">{{ entry.detail }}</span>
                </button>
              </li>
            </ol>
          </li>
        </template>
        <li
          v-if="group.nowIndex !== null && group.nowIndex === group.rows.length"
          class="auto-now-line"
          role="separator"
        >
          <span>{{ nowLabel() }}</span>
        </li>
      </ol>
    </section>
  </div>
</template>
