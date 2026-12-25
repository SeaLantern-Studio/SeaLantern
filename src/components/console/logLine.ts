import type { ConsoleLogLevel } from "@api/server";

export type TagKind = Exclude<ConsoleLogLevel, "none"> | "time" | "source";

/** 后端给出的这一行的来源和级别。 */
export interface LineInfo {
  source?: string;
  level?: ConsoleLogLevel;
  /** 行首标出级别的那个方括号。 */
  level_tag?: string;
}

export interface LogTag {
  /** 带方括号的原文。 */
  text: string;
  kind: TagKind;
}

export interface LogSegment {
  text: string;
  kind?: TagKind;
}

export interface ConsoleLine {
  /** 界面上的行号，按显示顺序递增，只用来区分和分块。 */
  id: number;
  /** 后端的日志编号；“没有日志”这类状态说明没有。 */
  sequence?: number;
  /** 写入时间，Unix 秒。 */
  timestamp?: number;
  /** 原文，导出和分享用；用户命令带上 USER_PREFIX。 */
  raw: string;
  /** 去掉颜色码的原文。 */
  text: string;
  /** 行首的时间、级别、来源。 */
  tags: LogTag[];
  /** 标签后面的正文，不含分隔用的冒号。 */
  body: string;
  /** 按标签切开的原文，拼起来就是 text。 */
  segments: LogSegment[];
  type: "input" | "error" | "warning" | "output";
}

/** 用户在控制台输入的命令，日志里只存命令本身。 */
const USER_SOURCE = "sealantern::user";
const USER_PREFIX = ">>> ";

// eslint-disable-next-line no-control-regex
const ANSI = /\x1b\[[0-9;]*m/g;

/** 标签是行首连续的 [..]，到第一个不是方括号的字符（通常是冒号）为止，后面的方括号算正文。 */
export function parseLogLine(id: number, raw: string, info: LineInfo = {}): ConsoleLine {
  const { source, level = "none", level_tag: levelTag } = info;
  if (source === USER_SOURCE) {
    const text = USER_PREFIX + raw;
    return { id, raw: text, text, tags: [], body: text, segments: [{ text }], type: "input" };
  }
  const text = raw.replace(ANSI, "");

  const tags: LogTag[] = [];
  const segments: LogSegment[] = [];
  let end = 0;
  const bracket = /(\s*)(\[[^\]]*\])/y;
  for (let match = bracket.exec(text); match; match = bracket.exec(text)) {
    const [, space, tag] = match;
    let kind: TagKind = /\d{2}:\d{2}:\d{2}/.test(tag) ? "time" : "source";
    if (tag === levelTag && level !== "none") kind = level;
    if (space) segments.push({ text: space });
    segments.push({ text: tag, kind });
    tags.push({ text: tag, kind });
    end = bracket.lastIndex;
  }

  const rest = text.slice(end);
  if (rest) segments.push({ text: rest });
  return {
    id,
    raw,
    text,
    tags,
    body: tags.length > 0 ? rest.replace(/^\s*:?\s*/, "") : rest.trimStart(),
    segments,
    // 有标签的行靠标签的颜色区分级别，没有的整行上色
    type: tags.length === 0 && (level === "error" || level === "warning") ? level : "output",
  };
}

export interface LogChunk {
  key: number;
  lines: ConsoleLine[];
}

export const CHUNK_SIZE = 100;

/**
 * 按行号分块。内容没变的块沿用上一次的对象，对应的组件就不用重新渲染：
 * 日志几千行时，来一行新日志只更新最后一块。
 */
export function chunkLines(lines: ConsoleLine[], previous: LogChunk[]): LogChunk[] {
  const known = new Map(previous.map((chunk) => [chunk.key, chunk]));
  const chunks: LogChunk[] = [];
  let start = 0;
  while (start < lines.length) {
    const key = Math.floor(lines[start].id / CHUNK_SIZE);
    let end = start + 1;
    while (end < lines.length && Math.floor(lines[end].id / CHUNK_SIZE) === key) end += 1;
    const old = known.get(key);
    const unchanged =
      old?.lines.length === end - start &&
      old.lines.every((line, index) => line === lines[start + index]);
    chunks.push(unchanged ? old : { key, lines: lines.slice(start, end) });
    start = end;
  }
  return chunks;
}
