<script setup lang="ts">
/**
 * 分段进度条：像 IDM 一样按文件位置画出每条连接已下载的部分，
 * 各段从自己的起点往后长，接上后看起来连成一片。只用于下载中、大小已知的任务。
 *
 * 每段以起点为标识单独渲染，接上后也不合并成一个元素，
 * 这样不会出现合并时某一段宽度突变、重新播放伸长动画的情况。
 * 还没有分段信息时按总进度画一段。
 */
import { computed } from "vue";
import type { DownloadSegment } from "@api/downloader";

const props = defineProps<{
  /** 每一段已下载的部分，按起点排序。 */
  segments: DownloadSegment[];
  /** 文件总大小（字节）。 */
  total: number;
  /** 进度百分比 0-100，没有分段信息时使用。 */
  progress: number;
}>();

interface Block {
  key: number;
  left: number;
  width: number;
  active: boolean;
}

const blocks = computed<Block[]>(() => {
  if (props.total > 0 && props.segments.length > 0) {
    return props.segments.map((seg) => ({
      key: seg.start,
      left: (seg.start / props.total) * 100,
      width: ((seg.end - seg.start) / props.total) * 100,
      active: seg.active,
    }));
  }
  const width = Math.min(100, Math.max(0, props.progress));
  return width > 0 ? [{ key: 0, left: 0, width, active: false }] : [];
});
</script>

<template>
  <div
    class="segmented-progress"
    role="progressbar"
    aria-valuemin="0"
    aria-valuemax="100"
    :aria-valuenow="Math.round(progress)"
  >
    <div
      v-for="block in blocks"
      :key="block.key"
      class="segment"
      :class="{ active: block.active }"
      :style="{ left: `${block.left}%`, width: `calc(${block.width}% + 1px)` }"
    ></div>
  </div>
</template>

<style scoped>
.segmented-progress {
  position: relative;
  width: 100%;
  height: 6px;
  border-radius: 3px;
  overflow: hidden;
  background: var(--sl-border-light);
}

.segment {
  --segment-color: var(--sl-primary);
  position: absolute;
  top: 0;
  bottom: 0;
  /* 刚开始的连接也能看到一道细线；宽度多 1px 盖住相邻两段之间的亚像素缝隙 */
  min-width: 2px;
  background-color: var(--segment-color);
  /* 宽度与 800ms 的轮询间隔对齐，平滑地往后长 */
  transition: width 0.8s linear;
}

/* 正在写入的末端：一道更亮的细线，表示这里有连接在下载 */
.segment.active::after {
  content: "";
  position: absolute;
  top: 0;
  right: 0;
  bottom: 0;
  width: 3px;
  background: color-mix(in srgb, var(--segment-color) 40%, white);
  animation: segment-head 1.2s ease-in-out infinite;
}

@keyframes segment-head {
  0%,
  100% {
    opacity: 1;
  }
  50% {
    opacity: 0.4;
  }
}

@media (prefers-reduced-motion: reduce) {
  .segment {
    transition: none;
  }

  .segment.active::after {
    animation: none;
  }
}
</style>
