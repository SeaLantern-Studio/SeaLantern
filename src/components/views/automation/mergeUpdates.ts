/**
 * 拿到最新的一份列表后按差异更新：内容没变的条目沿用原来的对象，界面上对应的卡片、
 * 行就完全不动；变了的换成新的，新出现的加上，没了的去掉，顺序按新的。
 * 列表页的任务、执行记录抽屉里的记录都用它（推送、定时刷新时都是「更新」，不是整个重来）。
 */
export function mergeUpdates<T>(
  current: readonly T[],
  next: readonly T[],
  key: (item: T) => string,
): T[] {
  const old = new Map(current.map((item) => [key(item), item]));
  return next.map((item) => {
    const previous = old.get(key(item));
    return previous !== undefined && sameContent(previous, item) ? previous : item;
  });
}

/** 两份后端数据内容一样（都是普通的 JSON 数据，按字段逐个比）。 */
function sameContent(a: unknown, b: unknown): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}
