# 用 Lua 写第一个 SeaLantern 应用插件

在仓库根目录运行下面的命令。首次构建需要 Rust 工具链和 Cargo 依赖，项目自带 Lua 5.4，无需单独安装 Lua 或启动 Minecraft。

```sh
cargo run --locked -p sealantern-application --example plugin_demo
```

[演示程序](../application/examples/plugin_demo.rs)使用真实的插件加载器、Lua 引擎、能力分发器和临时 SQLite 授权库。服务器和市场返回本地样本。退出后删除临时数据，下一次运行从未授权状态开始。已缓存构建依赖时，可以为 Cargo 加上 `--offline`。

## 从四个插件开始

| 示例                                              | 观察内容                                     | 可以动手改的地方                                     |
| ------------------------------------------------- | -------------------------------------------- | ---------------------------------------------------- |
| [hello-world](plugins/hello-world/main.lua)       | 加载、启用、禁用和卸载时分别输出日志         | 改一句问候，重新运行命令即可看到新输出               |
| [server-status](plugins/server-status/main.lua)   | 读取选定服务器的状态，在首页手动刷新         | 在首页增加一个显示运行时长的指标                     |
| [market-search](plugins/market-search/main.lua)   | 从搜索结果读取分页信息，用 `ipairs` 遍历资源 | 在日志里显示每项资源的下载次数 `item.download_count` |
| [server-history](plugins/server-history/main.lua) | 在三个面板中显示事件、暂停记录和切换详情     | 在两台服务器间切换，验证计数和暂停设置各自保留       |

演示程序固定加载这四个目录并检查示例请求。新增目录不会自动运行。修改服务端实例、市场搜索条件或调用次数时，需要同步调整演示程序中的样本和断言。市场示例在真实宿主上会向对应市场发起查询。

## 在桌面端选服

两个服务器示例都可以直接复制到不同机器，无需改写清单或 Lua 文件。

1. 将 [server-status](plugins/server-status) 或 [server-history](plugins/server-history) 整个目录放进 SeaLantern 数据目录的 `plugins/` 下。如 `plugins/server-history/manifest.json` 与 `plugins/server-history/main.lua`。
2. 打开「插件 → 本地插件 · v2」，刷新后核对目录，点击「加载脚本」。这一步会执行入口和 `on_load`，只加载你已检查过的插件。
3. 从下拉框选择服务器，核对名称、ID 和申请的能力，点击「授权所选服务器」。仅更改下拉框不会授权。
4. 状态快照只申请读取状态，可直接启用并在首页点击「刷新状态」。启停记录还要点击「信任本地插件」，分别为 `plugin.storage.read` 和 `plugin.storage.write` 授权，再启用。可在首页查看计数，在控制台切换详情，在插件列表下方暂停记录。
5. 要换服，选择另一个实例，点击「更换授权」后重新启用。更换和撤销都会停用当前插件，原来绑定的面板随刷新消失。撤销服务器授权会保留插件私有存储和独立的读写授权。原服务器被删除后仍可撤销或更换。

相同插件包卸载后再加载会恢复授权，启用仍需手动操作。修改包内文件后重新加载，需要重新授权和设置信任。普通卸载不会删除插件文件和保存的数据。

三个面板的布局在[清单](plugins/server-history/manifest.json)中声明。下面是只保留暂停开关的最小回调示例，使用清单里的 `paused` 和 `set_paused`。这个片段只保留会话内状态，完整示例用私有存储保存设置。

```lua
function on_enable()
    assert(sl.ui.update({ paused = false }))
    assert(sl.ui.on("set_paused", function(value)
        assert(sl.ui.update({ paused = value }))
    end))
end
```

部署前可用上面的离线演示验证 Lua 和面板动作。它从 Rust 读取面板快照并模拟点击，不会打开桌面窗口。Web 模式暂未开放本地插件管理或面板。

## 声明并使用一个动态实例

[状态插件清单](plugins/server-status/manifest.json)中的服务器能力只声明资源类型。

```json
{ "id": "server.status.read", "scopeKind": "server_instance" }
```

```lua
function on_enable()
    local id = assert(sl.server.selected_id())
    local snapshot, err = sl.server.status(id)
    if err then
        sl.log.warn(id .. " " .. (err.reason or err.message))
        return
    end
    sl.log.info(id .. " " .. snapshot.state)
end
```

`sl.server.selected_id()` 在本次启用期间返回宿主选择的实例 ID。启用前和停用后返回 `nil`。动态模式下所有面板自动绑定该实例，清单中省略 `serverId`。两个动态能力 `server.status.read` 和 `server.lifecycle.subscribe` 可以一起申请，共用一个选择。

固定绑定仍可用。例如 `{"id":"server.status.read","scope":{"kind":"server_instance","value":"survival"}}`。此时 `sl.server.declared_ids()` 列出清单静态声明的状态读取目标，读取仍需逐个授权。一个插件只能使用一种服务器绑定方式。状态查询和市场搜索同步等待宿主返回，避免在回调中循环轮询。

桌面端会阻止尚未选服的动态插件启用。离线演示为测试底层权限检查，先单独向运行时传入实例 ID，故意不写入授权，随后授予读取权限并重新启用。可看到以下日志。

```text
[WARN] 无权读取 survival 的状态（persistent_grant_required）
[INFO] survival 当前状态为 running，已运行 300 秒
```

`sl.server.status` 和 `sl.market.search` 成功时返回 `result, nil`，业务失败时返回 `nil, err`。用 `err.code` 判断类别，`err.message` 用于展示。仅 `denied` 提供策略原因 `err.reason`。脚本本身和 Lua 虚拟机的异常仍会抛出。

| `err.code`        | 建议处理                                   |
| ----------------- | ------------------------------------------ |
| `denied`          | 检查清单声明和对应资源的授权，跳过本次操作 |
| `invalid_request` | 检查参数类型、市场名称或分页范围           |
| `unavailable`     | 宿主暂不提供这项能力，停用依赖它的功能     |
| `failed`          | 记录错误，保留其他可用功能                 |

## 订阅进程变化并保存记录

[server-history 的清单](plugins/server-history/manifest.json)申请启停订阅和插件自己的读写权限。离线演示通过应用服务选择 `survival`，模拟两次启停，暂停记录并卸载重载。换到 `creative` 后从零计数。切回 `survival` 时仍有两条记录且处于暂停状态。恢复记录并再次启动后计数变成 3。最后撤权，检查面板消失且无法重新启用。

示例用 `history_by_server` 保存以实例 ID 为键的对象。旧版 `history` 未记录所属实例，因此保留原键，不自动导入。私有存储按插件隔离，同一插件的不同服务器共用配额。

以下片段演示只保存最后一次启动的实例。完整示例还会读取历史数据并处理写入失败。

```lua
function on_enable()
    local id = assert(sl.server.selected_id())
    local ok, err = sl.events.on("server.started", id, function(event)
        local saved, failure = sl.storage.set("last_server", event.server_id)
        if not saved then
            sl.log.warn(failure.message)
        end
    end)
    if not ok then
        sl.log.warn(err.message)
    end
end
```

- `server.started` 表示进程已注册，游戏服务可能仍在初始化。`server.stopped` 表示宿主已观察到进程退出。插件只接收启用期间的新事件。队列积压时旧事件可能丢失，因此示例统计的是收到的事件数。
- 同一插件对同一实例和事件再次调用 `on` 会替换回调。`sl.events.off("server.started", id)` 取消这项订阅。禁用时清空订阅，重新启用时在 `on_enable` 中重新注册。
- `sl.storage.get(key)` 在键不存在时返回 `nil, nil`。用第二个返回值区分读取失败和缺失，布尔值 `false` 也能存储。`set` 支持 UTF-8 字符串、有限数值、布尔值、字符串键对象和从 1 开始的连续数组。空表按对象写入。删除用 `remove(key)`，列出排序后的键用 `keys()`。
- 读写仅限本插件，数据随宿主策略库保存。普通卸载不会清除已保存的键。请勿用它存放密钥。每个插件最多 1024 个键，单键最多 256 字节，单值最多 256 KiB，键与 JSON 值合计最多 1 MiB。

## 编辑和验证

可在编辑器中将 `manifest.json` 关联到 [JSON Schema](manifest.schema.json)。严格清单不接受额外的 `$schema` 属性，请通过编辑器配置关联。能力目录、资源匹配、字节限制和绑定冲突以宿主校验为准。

用 LuaLS 打开插件目录时，将 [types](types) 的绝对路径加入 `Lua.workspace.library`，将 `Lua.runtime.version` 设为 `Lua 5.4`。[类型声明](types/sealantern.lua)仅供编辑器补全，无需在入口脚本加载。每个插件目录只需自己的 `manifest.json` 和 `main.lua`。

```sh
cargo test --locked -p sealantern-feature --lib app_plugin::engine::sdk
cargo test --locked -p sealantern-application --lib plugin
cargo test --locked -p sealantern-application --example plugin_demo
```

这批接口处于实验阶段，沿用 [API v2 清单及安全边界](../docs/design/plugin.md)。桌面插件页和后续扩展的进度见[开发计划](../docs/tmp/plugin-plan.md)。
