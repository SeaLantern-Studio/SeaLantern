/**
 * 让时钟图标（assets/icons/clock.svg）静止时指向当前时间。
 *
 * 图标是内联的静态 SVG，指针角度通过根元素上的 CSS 变量
 * `--sl-clock-hour` / `--sl-clock-minute` 传入，这里每到整分钟更新一次。
 */

let timer: number | undefined;
let users = 0;

function update(now: Date) {
  const minutes = now.getMinutes();
  const hours = (now.getHours() % 12) + minutes / 60;
  const root = document.documentElement.style;
  root.setProperty("--sl-clock-minute", `${minutes * 6}deg`);
  root.setProperty("--sl-clock-hour", `${hours * 30}deg`);
}

function tick() {
  const now = new Date();
  update(now);
  // 对齐到下一个整分钟，休眠唤醒后也会在下一次触发时校正
  const delay = 60_000 - (now.getSeconds() * 1000 + now.getMilliseconds());
  timer = window.setTimeout(tick, delay);
}

/** 开始更新时钟图标的指针，返回停止函数（多处调用时按引用计数共享一个定时器）。 */
export function startClockIconTime(): () => void {
  if (users++ === 0) tick();
  let stopped = false;
  return () => {
    if (stopped) return;
    stopped = true;
    if (--users === 0) {
      window.clearTimeout(timer);
      timer = undefined;
    }
  };
}
