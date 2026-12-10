/**
 * 读一台服务器最近的输出，给规则测试和日志前缀测试用。
 */
import { serverApi } from "@api/server";

// eslint-disable-next-line no-control-regex
const ANSI = /\x1b\[[0-9;?]*[ -/]*[@-~]/g;

/**
 * 这台服务器最近 `count` 行输出：只要服务器自己的输出（不要软件写的说明行），
 * 去掉颜色码和空行。多读几倍再筛，筛完才够数。
 */
export async function recentServerLines(serverId: string, count: number): Promise<string[]> {
  const lines = await serverApi.getLogs(serverId, 0, count * 4);
  return lines
    .filter((line) => line.source === "server")
    .map((line) => line.line.replace(ANSI, "").trimEnd())
    .filter((line) => line.trim())
    .slice(-count);
}
