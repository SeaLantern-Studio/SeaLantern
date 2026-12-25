# 控制台日志

每台服务器的控制台日志存在实例目录的 `sea_lantern_logs.sqlite` 里，表是 `log_lines`。服务器输出、用户在控制台输入的命令、软件的提示和自动任务的说明都写进这张表，前端只负责显示，不自己往日志里加内容。

| 列          | 含义                                         |
| ----------- | -------------------------------------------- |
| `id`        | 行号，从 1 递增，前端用它去重、排序和补漏    |
| `timestamp` | 写入时间，Unix 秒                            |
| `source`    | 来源：这一行是谁写的                         |
| `line`      | 一行文字，服务器输出保留原文（包括颜色代码） |

## 来源

| `source`                 | 内容                                       | `line` 的格式                                                                                                  |
| ------------------------ | ------------------------------------------ | -------------------------------------------------------------------------------------------------------------- |
| `server`                 | 服务器进程的输出                           | 原文                                                                                                           |
| `sealantern`             | 软件自己的提示，如操作失败的原因           | `[时:分:秒] [Sea Lantern] 内容`；出错时是 `[时:分:秒] [Sea Lantern] [ERROR] 内容`                              |
| `sealantern::user`       | 用户在软件的控制台里输入的命令             | 只存命令本身，提示符 `>>>` 由前端显示时加                                                                      |
| `sealantern::automation` | 自动任务每一步的说明，包括它发送了什么命令 | `[时:分:秒] [Sea Lantern] [自动任务·任务名] 内容`；检测日志格式时是 `[时:分:秒] [Sea Lantern] [自动任务] 内容` |

软件提示和自动任务说明开头的时间、`[Sea Lantern]` 由 `log_recorder.rs` 的 `app_line_text` 统一加，写日志的地方只给后面的内容。时间用服务器所在电脑的时区，和服务器打印的一致；按时间筛选用的是 `timestamp`，不看文字里的时间。

旧日志没有改动：软件提示没有时间，“服务器启动中...”也没有 `[Sea Lantern]`。增加后两种来源之前写入的自动任务说明也在 `sealantern` 下，按来源筛选旧日志时要考虑到。

## 新增来源

- 用 `::` 分级，从大到小：软件写的都以 `sealantern` 开头，再写是哪一部分，例如 `sealantern::automation`。需要区分具体对象时再加一级，例如插件建议用 `sealantern::plugin::<插件 ID>`。
- 各级用小写英文；插件 ID 这类标识照原样写。
- `server` 只用于服务器进程的真实输出。自动任务的触发条件、日志格式检测和停止命令的识别都只看 `server` 的行，其他内容写成 `server` 会误触发。
- 来源说明是谁写的，级别（如 `[ERROR]`）和文字内容放在 `line` 里。要按来源判断的地方不要去认 `line` 的开头，它会跟着软件语言变。
- 数据库不限制来源的取值，新增来源不需要迁移。读取方遇到不认识的来源按普通日志显示。

## 级别

级别不存进数据库，由后端读取或推送时从 `line` 识别，随日志行一起给前端（`level` 和标出级别的方括号 `level_tag`），前端不自己识别。

- 只看行首连续的 `[...]`，正文里出现的 `ERROR` 等字样不算。
- 行首没有方括号的行（如 Java 打印的 `WARNING: ...`）看全文，只认报错和警告。
- 用户输入的命令，以及没有标级别的行（如报错后面的堆栈），级别是 `none`。

## 筛选

可以按级别、来源、时间筛选：同一类满足一个即可，不同类要同时满足，不填表示不限。后端在全部保存的日志里从新往旧找，凑够要求的行数就停，所以能找到早就不在控制台里的日志。实时推送来的行由前端按同样的条件决定要不要显示。

## 源码锚点

- 来源定义：`crates/feature/src/server/log/mod.rs` 的 `LogSource`
- 表结构：`crates/feature/src/server/log/store.rs`
- 级别识别：`crates/feature/src/server/log/line.rs` 的 `detect_level`
- 筛选查询：`crates/feature/src/server/log/store.rs` 的 `read_filtered_logs`
- 写入：`application/src/service/log_recorder.rs`、`application/src/service/server.rs`
- 前端筛选：`src/components/console/logFilter.ts`、`src/components/console/ConsoleLogFilter.vue`
- 前端显示：`src/components/console/logLine.ts`、`src/components/console/logFeed.ts`
