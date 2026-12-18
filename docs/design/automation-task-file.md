# 自动任务文件格式

自动任务的定义存成 YAML 文件，可以在软件里编辑，也可以在软件外手写。本文记录这个格式的规则和为什么这样定，最后给出一套插件扩展语法的建议。

源码锚点：

- 格式的读写：[`task_file.rs`](../../crates/feature/src/server/automation/task_file.rs)
- 文件的存放、扫描、保存和删除：[`task_store.rs`](../../crates/feature/src/server/automation/task_store.rs)
- 内容检查和取值范围：[`validate.rs`](../../crates/feature/src/server/automation/validate.rs)
- 定时表达式：[`schedule.rs`](../../crates/feature/src/server/automation/schedule.rs)
- 条件和 `{= }` 表达式：[`condition_text.rs`](../../crates/feature/src/server/automation/condition_text.rs)、[`expr.rs`](../../crates/feature/src/server/automation/expr.rs)
- 读文件、坏文件处理和同步：[`application/src/service/automation/sync.rs`](../../application/src/service/automation/sync.rs)

格式的测试在 `task_file.rs` 和 `task_store.rs` 的 `tests` 模块里，包括每种步骤的往返、省略默认值、手写文件、报错位置、插件名字和锚点。

## 文件在哪

每台服务器（实例目录）各有一份：

```text
<实例目录>/.sealantern/automation/
  settings.yaml      跨任务的设置
  tasks/
    每日备份.yaml     一个文件一个任务
    欢迎玩家.yaml
  removing/          软件删除任务时暂放文件用，不是任务
```

- 只把 `tasks/` 下直接放着、扩展名是 `.yaml` 的文件当任务读。`.yml`、子文件夹和别的文件都不读。
- 任务靠文件里的 `id` 区分，文件名不重要。软件新建任务时按任务名起文件名：去掉不能用的字符，重名时加 `-2`。在软件里改名时，文件跟着改名。手写的文件叫什么都行。
- 执行记录、未执行记录和计数不在这里，在实例数据库里，按任务 `id` 关联。
- 只有实例目录存在时，才会建 `.sealantern/automation/tasks`。

## 读和写

**读：**

- 调度器每轮之间隔 1 秒。每 2 轮比较一次 `tasks/` 和 `settings.yaml` 的指纹（文件名、大小、修改时间），变了才读内容；每 30 轮完整重读一次所有受信任的服务器，这一轮不再单独比较指纹。间隔按轮数算，一轮里的处理耗时会让实际间隔略长。打开任务列表或任务时也会先读一遍。
- 文件内容的 SHA-256 前 12 字节就是这份内容的版本号（`revision`）。

**写：**

- 一律原子写入：先写临时文件，再改名覆盖。
- 编辑页保存时会带上打开时读到的版本号。文件在这之后被软件外面改过，就拒绝保存（`FileChanged`），不覆盖。
- 删除也一样，只删确认删除时的那个版本：先把文件改名挪进 `removing/`，核对版本，对上才删，对不上就放回原处，放回时不覆盖。软件在这期间退出，下次读之前会放回去；放不回去的列成文件问题。

**坏文件：**

- 读不出来或检查不通过的文件就是坏文件。坏文件不运行：正在执行的那次照常跑完，排队的移出。
- 软件永远不改、不删、不覆盖坏文件。坏文件在任务列表里显示成一张卡片，写明文件名和原因，能定位时再写位置：读文件时发现的问题写第几行第几列；内容检查发现的问题属于某一步时，写第几行、第几步；`id` 写法、`created` 格式、文件太大、`id` 重复、执行规则超出范围这类问题没有位置。在软件外改好后，下一次读到就自动恢复，不用重启。
- 两个文件写了同一个 `id`，两个都当坏文件，都不运行。不按文件名或修改时间猜哪个是对的。
- 软件里目前没有 YAML 文本编辑，坏文件只能在软件外改。

**编码和大小：**

- 读时接受带 BOM 的 UTF-8 和 Windows 换行（`\r\n`）。
- 软件写出的文件不带 BOM，用 `\n` 换行。
- 单个文件超过 1 MiB 算坏文件（`file_too_large`）。软件保存时如果写出来会超过 1 MiB，就拒绝保存（`TaskTooLarge`），原文件不动。

## 最小可用的文件

```yaml
version: 1
id: daily-restart
name: 每日重启
trigger:
  schedule: "0 4 * * *"
steps:
  - restart
```

必须有的键只有 `version`、`id`、`name`、`trigger`、`steps`，而且至少要有一个步骤。写 `steps: []` 能读出来，但过不了内容检查（`actions_required`），任务不运行。

## 完整示例

下面这一个任务用到了所有顶层键、每种步骤和它的全部选项、事件块的各种筛选项、条件和 `{= }` 表达式、各种时长写法，以及全部执行规则。它能被软件读入并通过内容检查。一个任务只能有一种触发方式，所以事件触发的写法放在注释里，事件块的写法另见例子里的 `listen`。插件的写法见[插件扩展语法建议](#插件扩展语法建议)。

```yaml
# 完整示例：用到了所有顶层键、所有步骤类型和选项、所有执行规则。
version: 1
id: weekend-event # ASCII 字母、数字、- 和 _
name: 周末活动
created: 2026-12-16T18:30:00+08:00 # RFC 3339；可省
icon: archive # 可省
color: blue # 可省
enabled: false # 默认 true，停用时才写
trigger:
  # 定时：5 段 cron，每周六 20:00。也可以写 6 段（带秒）、7 段（带年份，单次任务）或 '@every 30m'。
  # 事件触发写法和下面的 listen 一样，比如：
  #   event: player_chat
  #   players: [Steve, Alex]
  #   keyword: 签到
  schedule: "0 20 * * 6"
steps:
  # 发送命令：多行文字每行发一条；{名字} 是变量，{= } 里是计算
  - command: |-
      say 周末活动 5 分钟后开始
      say 倒计时 {= 5 * 60} 秒
    when_unmet: skip
  - wait: 4m30s # 时长必须带单位，可以组合
  # 没有主参数、也没有选项的步骤只写类型名
  - record_start
  # 没有主参数但有选项：类型名后面写冒号，选项并列写在下面
  - stop:
    force_after: never # 不强制结束；默认 2m
    when_unmet: fail
  - backup: [world, config, plugins, core, logs] # 只写 - backup 等于 [world, config, plugins]
    when_running: stop_and_resume
  - start:
    wait_ready: false
    timeout: 10m
    when_unmet: fail
  - notify: 活动开始
    message: 服务器已经开好
  # 监听：只写事件名的短写法
  - listen: player_join
    timeout: 2m
    then:
      - command: "say 欢迎 {player}"
    on_timeout:
      - command: say 还没人进来
  # 监听：带筛选项时写成事件块，比 timeout、then 多缩进一层
  - listen:
      event: player_chat
      players: [Steve, Alex]
      keyword: 签到
    timeout: 1h30m
    then:
      - set: count
        to: "0"
      # 循环：次数可以是表达式；as 是轮次变量；until 是退出条件，check 决定每轮前还是每轮后判断
      - loop: "{= 2 * 3}"
        as: round
        until: "{count} >= 3"
        check: after
        do:
          - if: "({round} > 4 && {count} == 0) || {player} == Alex"
            then:
              - break
            else:
              - set: count
                to: "{= floor(({count} + 1) * 1.5) % 10}"
          - if: "{player} != Steve"
            then:
              - continue
          - wait: 10s
        else: # 跑满仍没满足退出条件时执行
          - end: failure
  # 监听自定义规则：两个正则，前缀和正文
  - listen:
      event: custom
      prefix_pattern: '^\[\d{2}:\d{2}:\d{2} INFO\]: '
      body_pattern: 'Done \(.*\)!'
    then:
      - record_stop
  - restart:
    wait_ready: false
    timeout: 3m
  - end: success
settings: # 只写和默认不同的
  when_running: queue
  queue_limit: 10
  rate_limit_per_minute: 30
  skip_notice: system
  failure_notice: system
  catch_up: true
  catch_up_limit: 3
  max_depth: 4
  listen_max: 2h
  keep_runs: 100
  max_runs: 1000
```

## 顶层的键

| 键         | 必填 | 说明                                                                                                                                                                                                        |
| ---------- | ---- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `version`  | 是   | 格式版本，整数，现在是 `1`（见[版本和兼容](#版本和兼容)）。                                                                                                                                                 |
| `id`       | 是   | ASCII 字母、数字、`-`、`_`，最长 64 个字符，同一台服务器里不能重复。软件新建时用 UUID；手写时可以起好记的名字，如 `daily-backup`。改了 `id`，以前的执行记录就对不上这个任务，会显示成已删除任务的记录。     |
| `name`     | 是   | 任务名，最长 100 个字符。                                                                                                                                                                                   |
| `created`  | 否   | 创建时间，RFC 3339 格式。任务列表里排不出先后的任务按它排。没写时用文件系统的创建时间（读不到就用修改时间），在软件里保存时补上。不用文件系统的时间，是因为原子保存、复制、恢复备份、git 拉取都会把它变掉。 |
| `icon`     | 否   | 图标名。                                                                                                                                                                                                    |
| `color`    | 否   | 图标颜色。                                                                                                                                                                                                  |
| `enabled`  | 否   | 默认 `true`。软件只在停用时写 `enabled: false`。                                                                                                                                                            |
| `trigger`  | 是   | 触发方式，见下一节。                                                                                                                                                                                        |
| `steps`    | 是   | 步骤列表。                                                                                                                                                                                                  |
| `settings` | 否   | 执行规则。和默认值一样的不写，全是默认时整段不写。                                                                                                                                                          |

除此之外的键都算坏文件（`file_unknown_key`），每一层都是这样。

## 值的写法

- **文字**：可以加引号，也可以不加。数字和 `true`/`false` 写在需要文字的地方，也当文字收下（`loop: 3`）。软件写出时，单行文字一律加单引号；含控制字符的用双引号转义；多行的用块文字（`|`、`|-`）。
- **时长**：必须带单位，`30s`、`5m`、`2h`，可以组合成 `1h30m`。单位要从大到小写，每种最多一次。不带单位的数字算错（`file_duration_unit`），这样不会分不清是秒还是分。软件写出时用 `1m30s` 这样的组合。
- **名字**：事件、选项值都用小写加下划线的名字（`player_join`、`stop_and_resume`），和软件内部的名字一致。
- **条件**：写成一行表达式，就是条件弹窗「表达式」模式的写法：
  - 比较：`==`、`!=`、`>`、`<`、`>=`、`<=`；
  - 组合：`&&`、`||`，可以用括号；
  - 例子：`'{online} > 5 && {player} == Steve'`。
- **模板**：命令、通知这类文字里，`{名字}` 换成变量值，`{= 表达式}` 换成算出来的结果。表达式支持加减乘除、取余、括号和 `floor()`、`round()`、`ceil()`。

## 触发方式

`trigger` 里 `schedule` 和 `event` 二选一。

**定时**：`schedule: '<表达式>'`，按软件所在机器的时区计算。接受这几种写法：

- 5 段 cron：会在最前面补上秒位 `0`；
- 6 段 cron：带秒位；
- 7 段 cron：带年份。日期和时间都是具体数字、星期写 `*` 或 `?` 的，算单次任务；
- `@every Nm`：每天从 0:00 起每 N 分钟一次，N 不超过 1440。

数字星期按常见 crontab 的写法：0 和 7 是周日，1 是周一。底层用的 cron 库沿用 Quartz 写法（1 是周日），软件读进来时先换算。另外，日和星期都写了限定时，和 crontab 一样，满足其中一个就执行。

**事件**：一个事件块，由 `event` 和这个事件能用的筛选项组成：

```yaml
version: 1
id: sign-in
name: 签到
trigger:
  event: player_chat
  keyword: 签到
  players: [Steve, Alex]
steps:
  - command: "say {player} 签到成功"
```

| 事件名                                                                             | 能用的筛选项                                 |
| ---------------------------------------------------------------------------------- | -------------------------------------------- |
| `player_join`、`player_leave`、`player_login`、`player_advancement`                | `players`                                    |
| `player_chat`                                                                      | `players`、`keyword`                         |
| `server_ready`、`server_lag`、`server_started`、`server_stopped`、`server_crashed` | 无                                           |
| `custom`                                                                           | `prefix_pattern`、`body_pattern`（两个正则） |

写了这个事件用不上的筛选项算坏文件（`file_option_not_for_event`）。有这条规则，是因为编辑页换了事件后，界面上已经隐藏的旧筛选项还留在数据里；软件保存前会先把这些清掉。

触发方式和「监听」步骤用的是同一种事件块，见下文 `listen`。

## 步骤

### 写法规则

1. 每个步骤是列表里的一项：
   - 没有参数时，只写类型名：`- start`、`- break`；
   - 否则写成一张表，表里恰好有一个键是步骤类型。
2. **类型键的值是主参数**：`- wait: 5s`、`- command: 'say hi'`、`- if: '{n} > 1'`。没有主参数的类型，键后面不写东西：`- stop:`。
3. **其他选项和类型键并列**，缩进和类型键对齐：

   ```yaml
   - stop:
     force_after: 30s
   ```

   分支（`then`、`else`、`do`、`on_timeout`）也是选项，值是步骤列表，里面用同一套写法，可以继续嵌套。

4. **步骤类型名和选项名属于同一套名字，永远不会重名**。所以一张表里出现了哪个类型名，那个键就是步骤类型，和键的先后无关。
5. **每个选项的值类型是固定的**：`timeout` 在哪种步骤里都是时长，`then` 在哪种步骤里都是步骤列表。所以读到一个键就能按它的类型解析，报错能指到准确的行列。之后再检查这个选项能不能用在这种步骤上（`file_option_not_for_step`）。
6. 步骤 `id` 不写进文件。读入时按位置生成，比如 `3`、`3.then.1`，同一份文件每次读出来都一样。执行记录存的是每一步的快照，不依赖步骤 `id`。

### 各种步骤

「默认」一列的值，是编辑页「添加步骤」时的初始值。和默认一样的不用写。

| 步骤                                           | 主参数（类型键的值）                                                           | 选项和默认值                                                                                                                                                  |
| ---------------------------------------------- | ------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `command` 发送命令                             | 命令文字，必填；多行时每行发一条                                               | `when_unmet: fail`                                                                                                                                            |
| `wait` 等待                                    | 时长，必填                                                                     | 无                                                                                                                                                            |
| `start` 启动                                   | 无                                                                             | `wait_ready: true`、`timeout: 5m`、`when_unmet: skip`                                                                                                         |
| `stop` 停止                                    | 无                                                                             | `force_after: 2m`（写 `never` 表示不强制结束）、`when_unmet: skip`                                                                                            |
| `restart` 重启                                 | 无                                                                             | `wait_ready: true`、`timeout: 5m`                                                                                                                             |
| `backup` 备份                                  | 备份内容列表，可省，默认 `[world, config, plugins]`；可选值还有 `core`、`logs` | `when_running: skip`（还可以是 `fail`、`stop_and_resume`）                                                                                                    |
| `notify` 桌面通知                              | 标题，必填                                                                     | `message`，默认空                                                                                                                                             |
| `listen` 监听                                  | 事件名，或一个事件块，必填                                                     | `timeout: 30s`；`then`（匹配到）、`on_timeout`（超时）                                                                                                        |
| `record_start` / `record_stop` 开始 / 结束记录 | 无                                                                             | 无                                                                                                                                                            |
| `end` 结束任务                                 | `success` 或 `failure`，必填                                                   | 无                                                                                                                                                            |
| `if` 判断                                      | 条件，必填                                                                     | `then`、`else`                                                                                                                                                |
| `loop` 循环                                    | 次数，必填，可以是表达式                                                       | `as: i`（循环变量）、`until`（退出条件，默认不设）、`check: before`（`before` 或 `after`，只能和 `until` 一起写）、`do`、`else`（跑满仍未满足退出条件时执行） |
| `set` 设置变量                                 | 变量名，必填                                                                   | `to`，必填                                                                                                                                                    |
| `break` / `continue` 跳出循环 / 下一轮         | 无                                                                             | 无                                                                                                                                                            |

`when_unmet` 只有 `fail`（这一步失败）和 `skip`（跳过）两个值。

### 紧凑写法和完整写法

同一个意思可以写短，也可以写全。下面两段读出来完全一样：

```yaml
- start
- listen: player_join
  then:
    - command: "say hi {player}"
- backup
```

```yaml
- start:
  wait_ready: true
  timeout: 5m
  when_unmet: skip
- listen:
    event: player_join
  timeout: 30s
  then:
    - command: "say hi {player}"
      when_unmet: fail
- backup: [world, config, plugins]
  when_running: skip
```

- **没有主参数的步骤**：没有选项时只写名字，有选项时写成 `- 类型:`，选项并列写在下面。
- **监听的事件**：不带筛选项时，直接写事件名；带筛选项时写成事件块，比 `timeout`、`then` 多缩进一层：

  ```yaml
  - listen:
      event: player_chat
      keyword: 签到
    timeout: 1m
    then:
      - command: "say 签到成功"
    on_timeout:
      - command: "say 没人签到"
  ```

- **软件写出时**总用最短的写法：省掉和默认值一样的选项，备份内容是默认的三项时只写 `- backup`。

### 参数和作用域

- **选项的作用范围**：每种步骤只认上表里列出的选项，每种事件只认它的筛选项。写在别处的同名键都算坏文件，不会被悄悄忽略。
- **变量**：执行时变量一层一层叠起来，读的时候从最内层往外找：
  - 事件变量在最外层，比如 `{player}`；
  - 监听匹配到的内容、循环的轮次变量（`as`）、分支里新建的变量，各占一层，离开那个分支或循环就没了；
  - `set` 设置的变量外层已经有时，改外层那个的值；外层没有时，在当前这一层新建。
- **变量名**只能用字母、数字和下划线，不能以数字开头。所以 `{a/b}` 不是变量，在命令里原样保留成文字。
- **嵌套层数**受 `settings.max_depth` 限制，默认 3。

一个带循环和判断的例子：

```yaml
- set: count
  to: "0"
- loop: 10
  as: round
  until: "{count} >= 3"
  check: after
  do:
    - if: "{round} > 5"
      then:
        - break
    - set: count
      to: "{= {count} + 1}"
  else:
    - end: failure
```

## 执行规则（`settings`）

| 键                      | 默认   | 范围或取值                       |
| ----------------------- | ------ | -------------------------------- |
| `when_running`          | `skip` | `skip`（跳过）或 `queue`（排队） |
| `queue_limit`           | 5      | 1–100                            |
| `rate_limit_per_minute` | 10     | 1–600                            |
| `skip_notice`           | `page` | `page` 或 `system`               |
| `failure_notice`        | `page` | `off`、`page` 或 `system`        |
| `catch_up`              | false  |                                  |
| `catch_up_limit`        | 1      | 1–50                             |
| `max_depth`             | 3      | 1–10                             |
| `listen_max`            | `1h`   | 时长，1 秒到 24 小时             |
| `keep_runs`             | 不限   | 1–100000                         |
| `max_runs`              | 不限   | 1–100000；单次任务固定为 1       |

范围检查在 `validate.rs`，编辑页和读文件用的是同一份。

## `settings.yaml`

```yaml
version: 1
log_prefix: '^\[\d{2}:\d{2}:\d{2} \w+\]: '
```

- `log_prefix`：手动设的日志前缀正则，不写就自动识别。
- 软件还会写一个 `detected_format` 段（`family`、`file`、`size`、`modified`），用来缓存识别出的日志格式和识别依据，不需要手写。
- 没有这个文件时，全用默认值。

## 读入的过程

一份任务文件按下面的顺序检查，遇到第一个问题就停下。整份文件有任何问题就整份不用，不会只执行对的那部分。

1. 去掉 BOM。
2. 找 YAML 锚点（`&名字`、`*名字`）和合并键（`<<`），有就报 `file_anchor`。
3. 按普通 YAML 解析：
   - 语法错报 `file_syntax`，同一层有重复的键、一个文件里写了多个文档（`---`）也在这一步报；
   - 根不是键值表报 `file_not_mapping`。
4. 检查 `version`（见[版本和兼容](#版本和兼容)）。
5. 按格式逐个读键：
   - 不认识的键、步骤类型、值都在这一步报，带行和列；
   - 带 `/` 的名字也在这一步报，见下文。
6. 检查 `id` 的写法和 `created` 的时间格式，给步骤编 `id`。
7. 内容检查（`validate.rs` 的 `check_draft`），规则和编辑页保存时完全一样：取值范围、表达式写法、正则、嵌套层数、`break` 是否在循环里等。
   - 这一步只能报出是第几步，所以会再用能记位置的解析器扫一遍原文，找出这一步在第几行。
   - 有两条在这里不算文件有误：「单次任务的时间已过」（任务只是不会再执行），以及「写出来会超过 1 MiB」（原文没超过就照常用）。

带 `/` 的名字留给插件（见[插件扩展语法建议](#插件扩展语法建议)）。步骤类型、事件名，以及步骤和事件块里带 `/` 的键，报 `file_plugin_required` 并带上插件 ID；以 `/` 开头、没有插件 ID 的报 `file_plugin_shorthand`。顶层和 `settings` 里带 `/` 的键按不认识的键报，顶层的 `aliases` 也一样；条件和 `{= }` 里的 `插件ID/函数(...)` 按表达式写法错误报。模板里的 `{a/b}` 不是变量，原样当文字。

第 1～6 步和文件本身的问题（读不了、太大、`id` 重复）报 `file_*` 代码，界面文字在 `src/language/*.json` 的 `automation.file_problem_*` 键里。第 7 步报的是编辑页保存时同一套代码（如 `actions_required`、`expression`），界面文字也和编辑页共用 `automation.error_*`。

## 往返：软件保存时会变成什么样

- `parse(write(任务))` 得到原来的任务；`write` 写出的文本再读、再写，结果一字不差。测试 `every_step_round_trips` 覆盖了每种步骤和非默认选项。
- 软件保存时会重写整个文件。以下内容不会保留：
  - 注释；
  - 键的顺序；
  - 引号风格；
  - 和默认值一样的选项；
  - 手写时省略的 `created`，保存时会补上。
- 步骤 `id` 保存时不写，读入时重新按位置生成，所以手写增删步骤不会让 `id` 对不上。

## 版本和兼容

- `version` 必须是整数：
  - 等于 1 才读；
  - 比 1 大，报 `file_too_new`，提示更新软件；
  - 其他值，包括写成文字的 `"1"`，报 `file_bad_version`。
- **默认值是格式的一部分**。省略的选项按默认值理解，所以改默认值等于改已有文件的含义。
- **什么时候升版本**：
  - 不用升：只加新东西，比如新步骤、新事件、新选项，前提是新选项的默认值等于原来的行为；
  - 要升：改名、改含义、改默认值。
- **旧版软件读到新内容**：读到不认识的步骤或键，按坏文件处理。任务不运行，文件不改，所以新版写的内容不会被旧版弄丢。
- **不支持的写法**，都算坏文件：YAML 锚点和合并键；一个文件写多个文档。
- `.yml` 文件不会被扫描，不算任务，也不算坏文件。

## 插件扩展语法建议

v1 已给带斜杠的名字留出空间：不带 `/` 的名字都属于软件，带 `插件ID/` 的属于那个插件。下面用一套可选写法说明可以怎样扩展，具体语法由插件开发者按需调整。

### 插件步骤

```yaml
- example.plugin/teleport: spawn
  /players: [Steve, Alex]
  example.plugin/delay: 5s
```

插件步骤的类型写成 `插件ID/动作`，主参数写在类型键上，和自带步骤一样。插件自己的参数和类型键并列，可以写完整名字（`example.plugin/delay`），也可以简写成 `/参数`（`/players`），两种意思一样。插件 ID 本身带点，和软件的名字分得开。

同一个插件的动作名和参数名不重名，读文件时就能按插件的声明认出哪个键是类型，和键的先后无关，这和自带步骤的规则一样。

### 给别的步骤加选项

```yaml
- command: "say hi"
  example.audit/log: true
```

插件可以给任何步骤加选项，包括软件自带的和别的插件的，写完整名字。

### `/x` 指谁

建议 `/x` 只在插件步骤上用，指这个步骤所属的插件；在自带步骤或别的插件的步骤上，一律写完整名字，下文的默认别名也不改变这一点。这样看一个步骤就知道每个键归谁，不用回到文件头找别名；步骤复制到别的文件里，含义也不变。软件写出时，插件步骤自己的参数写 `/x`，别的插件加的选项写完整名字。

### 分支和条件

```yaml
- example.plugin/random: 0.3
  /when: "{online} > 5"
  /then:
    - command: "say 中奖了"
  /else:
    - command: "say 下次再来"
```

插件参数也可以是步骤列表或条件，并且可以继续嵌套。插件声明每个参数的类型（步骤列表、条件、数字、可带变量的文字等），软件按类型用同一套步骤写法和表达式解析器去读。分支里的步骤由软件执行，插件只决定走哪个分支，所以编号、执行记录、跳出循环、变量作用域、嵌套层数和次数保护都照常。

### 事件和变量

```yaml
trigger:
  event: example.plugin/boss_killed
  example.plugin/min_hp: 1000
steps:
  - example.eco/pay: "{player}"
    /amount: 100
    /as: balance
  - command: "say {player} 击败了 {boss}，余额 {balance}"
```

- 插件事件写成 `event: 插件ID/事件`，筛选项放在同一个事件块里，触发方式和「监听」通用。
- 插件事件带的变量和自带事件一样，不加插件 ID（`{boss}`），只在这次触发或监听里有。
- 插件步骤产出的值放进 `/as` 起名的变量；没写 `/as` 时用插件建议的默认名。作用范围和 `set` 新建的变量一样，在分支、循环里产出的，离开就没了。

### 表达式里的函数

```yaml
- if: 'example.text/contains({message}, "签到")'
  then:
    - command: "say {= example.math/max({a}, {b})}"
```

插件只给表达式加函数，函数名带插件 ID，不加运算符或整套写法。函数只算值、不做事。随时可读的全局值（如 TPS）也用函数提供，比如 `example.server/tps() < 15`，不做成 `{插件ID/变量}` 这种模板变量，所以命令里 `{a/b}` 的含义不变。

### 别名

手写时可以在文件顶层加 `aliases`，让名字变短。只用一个插件时写一行：

```yaml
aliases: example.math # 表达式里的 /max(...) 指 example.math/max(...)
```

用到多个插件时写成表：

```yaml
aliases:
  /: example.math # 同上
  tx: example.text # tx/contains(...) = example.text/contains(...)
  boss: example.plugin/boss_killed # 单项别名：event: boss
```

- 单项别名和软件的步骤类型、选项、内置函数同名时报错，包括软件以后新加的名字。
- 软件生成的文件不加别名；文件里原本有别名的，保存时保留，并照着别名缩短名字。
- `aliases` 是新加的顶层键，属于「只加新东西」，不用升版本。

### 插件写法的完整示例

下面这个任务把上面的写法放在一起：别名、插件事件和它的筛选项、插件步骤的主参数和参数（简写和完整名字）、给别的步骤加选项、产出变量、带条件和分支的插件步骤、表达式里的插件函数、监听插件事件。

```yaml
version: 1
id: boss-reward
name: 击败首领发奖励
aliases: # 只用一个插件时也可以只写一行：aliases: example.math
  /: example.math # 不在插件步骤键上的 /x 指它，比如表达式里的 /max(...)
  tx: example.text # tx/contains(...) = example.text/contains(...)
  boss: example.plugin/boss_killed # 单项别名
trigger:
  event: boss # 用单项别名，等于 event: example.plugin/boss_killed
  example.plugin/min_hp: 1000 # 插件事件的筛选项，和 event 写在同一个事件块里
steps:
  # 插件步骤：类型写成 插件ID/动作，主参数写在类型键上
  - example.eco/pay: "{player}" # {player}、{boss}、{damage} 是插件事件带的变量，不加插件 ID
    /amount: "{= /max({damage} * 2, 100)}" # 键上的 /amount 指 example.eco；值里的 /max 走默认别名，指 example.math
    /as: balance # 产出的值放进 {balance}
    example.audit/log: true # 别的插件加的选项：写完整名字
  # 自己的参数也可以写完整名字，和 /top 一样；没写 /as 时，产出的值用插件建议的默认名，比如 {rank}
  - example.plugin/rank: "{player}"
    example.plugin/top: 10
  # 插件步骤带条件和分支，分支里用同一套写法，可以继续嵌套
  - example.plugin/random: 0.3
    /when: "example.server/tps() >= 15" # 随时可读的全局值用函数取
    /then:
      - command: "say {player} 击败了 {boss}，余额 {balance}"
      - example.eco/pay: "{player}"
        /amount: 500
    /else:
      - if: 'tx/contains({player}, "VIP")' # 插件别名
        then:
          - command: "say VIP {player} 获得安慰奖"
  # 自带步骤上加插件的选项：写完整名字，不写 /x
  - command: "say {player} 是第 {rank} 名"
    example.audit/log: true
  # 监听插件事件：事件块里带插件的筛选项，监听自己的选项和自带的一样
  - listen:
      event: example.plugin/boss_spawned
      example.plugin/world: nether
    timeout: 10m
    then:
      - command: "say 新的首领 {boss} 出现在下界"
```

插件怎么声明这些名字和参数类型、软件怎么调用插件、编辑页怎么显示插件步骤，留给插件接口一起设计。

## 为什么这样定

**专门设计格式，不照搬软件内部的 JSON 结构。** 内部结构带着 `kind`、步骤 `id`、空的筛选项和条件树，是给程序用的。读写时在两种结构之间转换，软件内部的结构不用改。

**步骤类型当键名，主参数写在键上。** 绝大多数手写的是软件自带的步骤，`- wait: 5s` 这种写法最短，也最直观。曾考虑过所有步骤统一写成「类型键下面一张参数表」：它的规则只有一条，但每个带选项或分支的步骤都要多缩进一层。而且 YAML 的一个键不能同时有文字值和子表，`- if: '条件'` 的条件就得挪进表里，多出一个 `when` 之类的键。所以没有采用。

**分支和条件跟在 `if` 后面、和 `if` 对齐。** 这和写代码时 `if 条件:`、`else:` 同列，分支里的内容缩进一层，是同一种直觉。

**监听的筛选项放进事件块，不和 `timeout`、`then` 并列。** 事件的筛选项会随事件增加，插件事件还会带自己的筛选项。和监听自己的选项放在同一层，迟早会重名。

**插件的名字建议带插件 ID，并列写。** 比较过的其他方案：

- 插件参数单独放进一张子表（如 `with:`）：自带步骤和插件步骤就成了两种写法。
- 插件参数直接并列、不带前缀：就得维护一份「通用选项保留名单」。名单总会有遗漏，漏了只能升版本；`timeout`、`when` 这些常用名插件也都不能用。
- 只用 `/参数` 做前缀：可以避开撞名，但插件就没法给别人的步骤加选项，插件没装时也说不准缺的是哪个插件。

带插件 ID 以后，所有名字都有归属：不带前缀的属于软件，带 `插件ID/` 的属于那个插件，`/x` 只是简写。

**表达式建议只开放函数。** 函数调用的形式固定是「名字(参数)」，加多少个函数，解析器都能看懂整个表达式。保存时的检查、条件弹窗「可视化 ↔ 表达式」的转换都照样能用。运算符和自定义语法会在插件之间撞名，插件没装时连表达式的边界都分不清。

**别名撞名建议报错。** 别名只会出现在手写的文件里，写错了就该报出来，不让别名默默盖过软件的名字。

**不支持 YAML 锚点。**

- 一个文件只写一个任务，很少用得上锚点；
- 锚点和 `aliases` 名字相近，容易混淆；
- 软件保存时会把锚点展开，手写的锚点会丢；
- 恶意构造的锚点能让解析时间和内存成倍膨胀，不支持就从根上避开了。

**时长必须带单位。** 不带单位的数字分不清是秒还是分。

**`id` 允许手写好记的名字，读时不自动补写。** 软件不主动改用户的文件。手写时编不出 UUID，所以只要求同一台服务器里不重复。

**不认识的键按错误处理，不默默忽略。** 不认识的键多半是拼错了，忽略它会让任务悄悄按默认值运行。按错误处理还有一个好处：旧版软件不会覆盖新版写的文件。
