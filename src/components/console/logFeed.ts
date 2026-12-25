import type { ConsoleLogFilter } from "@api/server";
import { matchesQuery } from "./logFilter.ts";
import { parseLogLine, type ConsoleLine, type LineInfo } from "./logLine.ts";

/** 后端记录的一行日志。编号在一台服务器里唯一，从 1 开始连续递增。 */
export interface LogEntry extends LineInfo {
  sequence: number;
  /** Unix 秒。 */
  timestamp: number;
  line: string;
}

export interface LogFeedOptions {
  /** 取编号大于 since、符合 query 的日志，最多取最近 limit 行，按编号升序。 */
  fetch: (
    serverId: string,
    since: number,
    limit: number,
    query: ConsoleLogFilter | undefined,
  ) => Promise<LogEntry[]>;
  /** 当前的筛选条件，load 时读取一次；改了条件要重新 load。 */
  query?: () => ConsoleLogFilter | undefined;
  /** 最多保留多少行。 */
  limit: () => number;
  onChange: (lines: ConsoleLine[]) => void;
  /** 加载后一行日志都没有时显示的说明，空字符串表示不加。 */
  emptyNote: () => string;
  failedNote: () => string;
}

/** 日志刷得快时攒这么久再更新一次界面。 */
const BATCH_MS = 50;

/**
 * 控制台一台服务器的日志：先读历史，再接实时推送。
 *
 * 按后端的编号去重和补漏：重复的丢掉，发现跳号就向后端补取中间的行。
 * 有筛选条件时只留下符合的行，不符合的也照样记下编号，免得当成跳号。
 * 界面自己加的只有“没有日志”“加载失败”这类状态说明，没有编号，重新加载时不保留。
 */
export class LogFeed {
  private readonly options: LogFeedOptions;
  private lines: ConsoleLine[] = [];
  private nextId = 0;
  private serverId = "";
  private query: ConsoleLogFilter | undefined;
  /** 已经收下的最后一个编号和时间。 */
  private last = 0;
  private lastTimestamp = 0;
  private loaded = false;
  /** 正在进行的整体加载，页面几处同时要求加载时共用一次。 */
  private loading: Promise<void> | null = null;
  /** 正在向后端取日志，这期间来的实时日志先放进 waiting。 */
  private fetching = false;
  private request = 0;
  private waiting: LogEntry[] = [];
  /** 已经收下、还没更新到界面的行。 */
  private batch: ConsoleLine[] = [];
  private batchTimer: ReturnType<typeof setTimeout> | null = null;
  private lastFlush = -Infinity;

  constructor(options: LogFeedOptions) {
    this.options = options;
  }

  /** 显示这台服务器的日志；已经加载过就只补上缺的。 */
  async sync(serverId: string): Promise<void> {
    if (serverId !== this.serverId) await this.load(serverId);
    else if (this.loading) await this.loading;
    else if (this.loaded) await this.catchUp();
    else await this.load(serverId);
  }

  /** 从后端重新读一遍。 */
  async load(serverId: string): Promise<void> {
    const loading = this.fetchAll(serverId);
    this.loading = loading;
    await loading;
    if (this.loading === loading) this.loading = null;
  }

  private async fetchAll(serverId: string): Promise<void> {
    if (serverId !== this.serverId) {
      this.serverId = serverId;
      this.waiting = [];
      this.last = 0;
      this.lastTimestamp = 0;
      this.show([]);
    }
    const request = ++this.request;
    this.query = this.options.query?.();
    this.loaded = false;
    this.fetching = true;
    try {
      const entries = await this.options.fetch(serverId, 0, this.options.limit(), this.query);
      if (request !== this.request) return;
      this.replaceWith(entries);
      this.loaded = true;
      if (this.lines.length === 0) this.addStatus(this.options.emptyNote());
    } catch (error) {
      if (request !== this.request) return;
      console.warn("加载服务器日志失败:", error);
      this.addStatus(this.options.failedNote());
    }
    this.fetching = false;
    this.acceptWaiting();
  }

  /** 收到一行实时日志。 */
  receive(serverId: string, entry: LogEntry): void {
    if (serverId !== this.serverId) return;
    if (this.fetching) {
      this.waiting.push(entry);
    } else if (entry.sequence === this.last + 1) {
      this.accept(entry);
    } else if (entry.sequence > this.last) {
      this.waiting.push(entry);
      void this.catchUp();
    } else if (entry.timestamp > this.lastTimestamp) {
      // 编号变小了、时间却更新：日志库被换过（比如恢复了备份），编号重新开始
      this.waiting = [entry];
      this.show([]);
      void this.load(serverId);
    }
  }

  /** 清空显示。后端的日志不受影响，下次 sync 会重新读出来。 */
  clear(): void {
    this.show([]);
    this.loaded = false;
  }

  /** 去掉这一刻（Unix 秒）之前的行，用于“最近一小时”这种会往后移的时间段。 */
  dropBefore(timestamp: number): void {
    this.flush();
    const kept = this.lines.filter((line) => (line.timestamp ?? timestamp) >= timestamp);
    if (kept.length < this.lines.length) this.show(kept);
  }

  /** 正在显示的全部原文；除了“没有日志”这类说明以外什么都没有时是空字符串。 */
  text(): string {
    this.flush();
    const lines = this.lines.filter((line) => line.sequence !== undefined);
    return lines.map((line) => line.raw).join("\n");
  }

  flush(): void {
    if (this.batchTimer !== null) clearTimeout(this.batchTimer);
    this.batchTimer = null;
    if (this.batch.length === 0) return;
    this.lastFlush = performance.now();
    const next = [...this.lines, ...this.batch];
    this.batch = [];
    this.lines = next.slice(-this.options.limit());
    this.options.onChange(this.lines);
  }

  /** 补上最后一个编号之后的日志。 */
  private async catchUp(): Promise<void> {
    if (this.fetching) return;
    const request = ++this.request;
    this.fetching = true;
    let progressed = true;
    // 取的时候日志还在来，后面可能又跳号，取到没有进展为止
    while (progressed) {
      const before = this.last;
      const limit = this.options.limit();
      let entries: LogEntry[] = [];
      try {
        // eslint-disable-next-line no-await-in-loop
        entries = await this.options.fetch(this.serverId, before, limit, this.query);
      } catch (error) {
        console.warn("补取服务器日志失败:", error);
      }
      if (request !== this.request) return;
      if (entries.length >= limit && entries[0].sequence > before + 1) {
        // 缺的比能显示的还多，前面的旧日志接不上了，整个换掉
        this.replaceWith(entries);
      } else {
        entries.forEach((entry) => this.accept(entry));
      }
      this.acceptWaiting(true);
      progressed = this.waiting.length > 0 && this.last > before;
    }
    this.fetching = false;
    this.acceptWaiting();
  }

  /** 收下等着的实时日志。contiguousOnly 时遇到跳号就停，留给下一次补取。 */
  private acceptWaiting(contiguousOnly = false): void {
    const waiting = this.waiting.toSorted((a, b) => a.sequence - b.sequence);
    let index = 0;
    for (; index < waiting.length; index += 1) {
      if (contiguousOnly && waiting[index].sequence > this.last + 1) break;
      this.accept(waiting[index]);
    }
    this.waiting = waiting.slice(index);
  }

  private accept(entry: LogEntry): void {
    if (entry.sequence <= this.last) return;
    this.markSeen(entry);
    if (this.query && !matchesQuery(entry, this.query)) return;
    this.batch.push(this.toLine(entry));
    // 零星的日志马上显示，刷得快时攒一批
    if (performance.now() - this.lastFlush >= BATCH_MS && !this.fetching) this.flush();
    else this.batchTimer ??= setTimeout(() => this.flush(), BATCH_MS);
  }

  private toLine(entry: LogEntry): ConsoleLine {
    return {
      ...parseLogLine(this.nextId++, entry.line, entry),
      sequence: entry.sequence,
      timestamp: entry.timestamp,
    };
  }

  private markSeen(entry: LogEntry): void {
    this.last = entry.sequence;
    this.lastTimestamp = Math.max(this.lastTimestamp, entry.timestamp);
  }

  /** 换成刚从后端读到的日志。 */
  private replaceWith(entries: LogEntry[]): void {
    this.show(entries.map((entry) => this.toLine(entry)));
    entries.forEach((entry) => this.markSeen(entry));
  }

  /** 加一行加载状态的说明，重新加载时不保留。 */
  private addStatus(text: string): void {
    if (!text) return;
    this.batch.push(parseLogLine(this.nextId++, text));
    this.flush();
  }

  private show(lines: ConsoleLine[]): void {
    if (this.batchTimer !== null) clearTimeout(this.batchTimer);
    this.batchTimer = null;
    this.batch = [];
    this.lines = lines.slice(-this.options.limit());
    this.options.onChange(this.lines);
  }
}
