<script setup lang="ts">
/**
 * 工具栏上的资源占用：平时只显示这台服务器自己的占用，点开看它在整台电脑里占多少。
 * 整台电脑的占用超过告警线时标红，告警线在面板里拖动。
 */
import { computed, onDeactivated, ref, type Component } from "vue";
import { Cpu, HardDrive, MemoryStick } from "lucide-vue-next";
import SLPopover from "@components/common/SLPopover.vue";
import SLTooltip from "@components/common/SLTooltip.vue";
import type { MachineUsage, ServerResourceUsage } from "@api/system";
import { formatBytes } from "@utils/serverUtils";
import { i18n } from "@language";

type ResourceKey = "cpu" | "memory" | "disk";

const props = defineProps<{
  /** 这台服务器最近一次的占用，还没取到时为空。 */
  usage: ServerResourceUsage | null;
  /** 整台电脑的占用。 */
  machine: MachineUsage | null;
  running: boolean;
  /** 服务器的内存上限（字节）。 */
  memoryLimit: number;
  /** 告警线，整台电脑占用的百分比。 */
  alerts: Record<ResourceKey, number>;
}>();

const emit = defineEmits<{
  (e: "alert", key: ResourceKey, value: number): void;
}>();

const open = ref(false);
onDeactivated(() => (open.value = false));

const ratio = (part: number, total: number) =>
  total > 0 ? Math.min(100, Math.max(0, (part / total) * 100)) : 0;
const percent = (value: number, digits = 0) => `${value.toFixed(digits)}%`;

/** 整台电脑各项占用的百分比。磁盘看服务器所在的那一块。 */
const load = computed<Record<ResourceKey, number>>(() => {
  const { machine, usage } = props;
  return {
    cpu: machine?.cpu.usage ?? 0,
    memory: machine ? ratio(machine.memory.used, machine.memory.total) : 0,
    disk: usage ? ratio(usage.disk.total - usage.disk.available, usage.disk.total) : 0,
  };
});

const exceeded = (key: ResourceKey) => load.value[key] > props.alerts[key];

/** 工具栏上的三项。没有 percent 的不画进度条。 */
const summary = computed(() => {
  const live = props.running ? props.usage : null;
  const cpu = live?.cpu.usage;
  const memory = live ? ratio(live.memory.used, props.memoryLimit) : undefined;
  const items: {
    key: ResourceKey;
    icon: Component;
    label: string;
    percent?: number;
    text: string;
  }[] = [
    {
      key: "cpu",
      icon: Cpu,
      label: i18n.t("home.cpu"),
      percent: cpu ?? 0,
      // 核心多的电脑上常常不到 1%，取整会一直显示 0%
      text: cpu === undefined ? "--" : percent(cpu, cpu < 10 ? 1 : 0),
    },
    {
      key: "memory",
      icon: MemoryStick,
      label: i18n.t("home.memory"),
      percent: memory ?? 0,
      text: memory === undefined ? "--" : percent(memory),
    },
    {
      key: "disk",
      icon: HardDrive,
      label: i18n.t("home.disk"),
      text: props.usage ? formatBytes(props.usage.disk.used) : "--",
    },
  ];
  // 数字是服务器自己的，标红看的是整台电脑，所以悬停时说明原因
  return items.map((item) => ({
    ...item,
    alert: exceeded(item.key)
      ? i18n.t("console.resource_alert_exceeded", {
          used: percent(load.value[item.key]),
          line: percent(props.alerts[item.key]),
        })
      : "",
  }));
});

/**
 * 把总量分成本服务器、系统其他、空闲三份，占比为 0 的不要。
 * 系统对进程和整机的统计口径略有不同，差值可能为负。
 */
function split(
  server: number,
  used: number,
  total: number,
  describe: (value: number, share: string) => string,
) {
  const other = Math.max(0, used - server);
  const free = Math.max(0, total - server - other);
  return [
    { kind: "server", label: "console.resource_server", value: server },
    { kind: "other", label: "console.resource_other", value: other },
    { kind: "free", label: "console.resource_free", value: free },
  ]
    .filter(({ value }) => value > 0)
    .map(({ kind, label, value }) => {
      const share = ratio(value, total);
      return {
        kind,
        percent: share,
        text: `${i18n.t(label)} ${describe(value, share < 0.1 ? "<0.1%" : percent(share, 1))}`,
      };
    });
}

const sizeAndShare = (size: number, share: string) => `${formatBytes(size)} · ${share}`;

const sections = computed(() => {
  const { machine, usage } = props;
  if (!machine || !usage) return [];
  const { cpu, memory, disk } = usage;
  const total = (size: number) => i18n.t("console.resource_total", { size: formatBytes(size) });
  const diskUsed = disk.total - disk.available;
  return [
    {
      key: "cpu" as const,
      icon: Cpu,
      label: i18n.t("home.cpu"),
      note: `${cpu.count} ${i18n.t("home.core")}`,
      used: percent(machine.cpu.usage, 1),
      parts: split(cpu.usage, machine.cpu.usage, 100, (_, share) => share),
    },
    {
      key: "memory" as const,
      icon: MemoryStick,
      label: i18n.t("home.memory"),
      note: total(machine.memory.total),
      used: formatBytes(machine.memory.used),
      parts: split(memory.used, machine.memory.used, machine.memory.total, sizeAndShare),
      limit: ratio(props.memoryLimit, machine.memory.total),
    },
    {
      key: "disk" as const,
      icon: HardDrive,
      label: i18n.t("home.disk"),
      note: total(disk.total),
      used: formatBytes(diskUsed),
      parts: split(disk.used, diskUsed, disk.total, sizeAndShare),
    },
  ];
});

const dragging = ref<ResourceKey | null>(null);

function setAlert(key: ResourceKey, value: number) {
  const next = Math.min(100, Math.max(1, Math.round(value)));
  if (next !== props.alerts[key]) emit("alert", key, next);
}

function startDrag(key: ResourceKey, event: PointerEvent) {
  if (event.button !== 0) return;
  (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
  dragging.value = key;
}

function drag(key: ResourceKey, event: PointerEvent) {
  const track = (event.currentTarget as HTMLElement).parentElement?.getBoundingClientRect();
  if (dragging.value !== key || !track) return;
  setAlert(key, ((event.clientX - track.left) / track.width) * 100);
}
</script>

<template>
  <SLPopover v-model:open="open" align="end">
    <template #trigger="{ toggle }">
      <button type="button" class="console-resources" :aria-expanded="open" @click="toggle">
        <SLTooltip
          v-for="item in summary"
          :key="item.key"
          class="console-resources-item"
          :class="{ 'is-alert': item.alert }"
          :content="item.alert"
          :aria-label="`${item.label} ${item.text}`"
        >
          <component :is="item.icon" :size="16" />
          <span v-if="item.percent !== undefined" class="console-resources-bar">
            <span :style="{ width: `${item.percent}%` }"></span>
          </span>
          <span
            class="console-resources-value"
            :class="{ 'is-percent': item.percent !== undefined }"
          >
            {{ item.text }}
          </span>
        </SLTooltip>
      </button>
    </template>

    <div class="console-resources-panel">
      <strong class="console-resources-title">{{ i18n.t("console.resource_title") }}</strong>
      <section v-for="section in sections" :key="section.key">
        <div class="console-resources-head">
          <component :is="section.icon" :size="16" />
          <strong>{{ section.label }}</strong>
          <span>{{ section.note }}</span>
          <strong class="console-resources-used" :class="{ 'is-alert': exceeded(section.key) }">
            {{ section.used }}
          </strong>
        </div>
        <div class="console-resources-track">
          <div class="console-resources-segments">
            <SLTooltip
              v-for="part in section.parts"
              :key="part.kind"
              class="console-resources-segment"
              :content="part.text"
              placement="bottom"
              :style="{ flexGrow: part.percent }"
            >
              <span role="img" :aria-label="part.text" :class="`is-${part.kind}`"></span>
            </SLTooltip>
          </div>
          <i v-if="section.limit" :style="{ left: `${section.limit}%` }"></i>
          <span
            class="console-resources-alert"
            :class="{ 'is-dragging': dragging === section.key }"
            :style="{ left: `${alerts[section.key]}%` }"
            role="slider"
            tabindex="0"
            :aria-label="`${section.label} ${i18n.t('console.resource_alert_line')}`"
            aria-valuemin="1"
            aria-valuemax="100"
            :aria-valuenow="alerts[section.key]"
            @pointerdown="startDrag(section.key, $event)"
            @pointermove="drag(section.key, $event)"
            @pointerup="dragging = null"
            @pointercancel="dragging = null"
            @keydown.left.prevent="setAlert(section.key, alerts[section.key] - 1)"
            @keydown.right.prevent="setAlert(section.key, alerts[section.key] + 1)"
          >
            <!-- 往回挪同样的比例，拖到两头时也不会伸出面板 -->
            <span :style="{ transform: `translateX(-${alerts[section.key]}%)` }">
              {{ i18n.t("console.resource_alert_line") }} {{ alerts[section.key] }}%
            </span>
          </span>
        </div>
        <div v-if="section.limit" class="console-resources-row">
          <span class="console-resources-limit"></span>
          <span>{{ i18n.t("console.resource_memory_limit") }}</span>
          <span class="console-resources-amount">{{ formatBytes(memoryLimit) }}</span>
        </div>
      </section>
    </div>
  </SLPopover>
</template>
