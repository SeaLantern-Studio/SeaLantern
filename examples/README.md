# 用 Lua 写第一个 SeaLantern 应用插件

在仓库根目录运行下面的命令。首次构建需要 Rust 工具链和 Cargo 依赖，项目自带 Lua 5.4，无需单独安装 Lua 或启动 Minecraft。

```sh
cargo run --locked -p sealantern-application --example plugin_demo
```

[演示程序](../application/examples/plugin_demo.rs)使用真实的插件加载器、Lua 引擎、能力分发器和临时 SQLite 授权库。服务器和市场返回本地样本。退出后删除临时数据，下一次运行从未授权状态开始。已缓存构建依赖时，可以为 Cargo 加上 `--offline`。

## 从四个插件开始

| 示例                                              | 观察内容                                         | 可以动手改的地方                                                                                 |
| ------------------------------------------------- | ------------------------------------------------ | ------------------------------------------------------------------------------------------------ |
| [hello-world](plugins/hello-world/main.lua)       | 加载、启用、禁用和卸载时分别输出日志             | 改一句问候，重新运行命令即可看到新输出                                                           |
| [server-status](plugins/server-status/main.lua)   | 同一个插件先被拒绝，授权后读到一次服务器状态快照 | 查看[清单](plugins/server-status/manifest.json)里的实例绑定，成功读取后再输出进程号 `status.pid` |
| [market-search](plugins/market-search/main.lua)   | 从搜索结果读取分页信息，用 `ipairs` 遍历资源     | 在日志里显示每项资源的下载次数 `item.download_count`                                             |
| [server-history](plugins/server-history/main.lua) | 订阅启停事件，卸载并重新加载后恢复计数           | 在记录中加入事件携带的 `server_id`，重新加载时输出它                                             |

演示程序固定加载这四个目录并检查示例请求。新增目录不会自动运行。修改服务端实例、市场搜索条件或调用次数时，需要同步调整演示程序中的样本和断言。市场示例在真实宿主上会向对应市场发起查询。

## 读懂一次调用

```lua
function on_enable()
    for _, id in ipairs(sl.server.declared_ids()) do
        local snapshot, err = sl.server.status(id)
        if err then
            sl.log.warn(id .. " " .. (err.reason or err.message))
        else
            sl.log.info(id .. " " .. snapshot.state)
        end
    end
end
```

宿主在执行入口脚本前注入 `sl`。读取状态和搜索市场放在 `on_enable` 里，脚本顶层和 `on_load` 执行时插件尚未启用。两个请求都会同步等待宿主返回。不要在回调中循环轮询。

`sl.server.declared_ids()` 只列出该插件清单为 `server.status.read` 声明的实例。用户仍需逐个授权。第一次运行时会看到以下两条日志，中间由演示程序授权并重新启用插件。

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

[server-history 的清单](plugins/server-history/manifest.json)分别申请指定服务器的事件权限、插件自己的读权限和写权限。演示程序在临时策略库中为此示例设置本地信任并授予这三项权限。它依次发送启动和停止事件，卸载并重载插件，再发送一次启动事件。日志应显示恢复了两次状态变化，随后计数变成 3。

以下片段演示只保存最后一次启动的实例。完整示例还会读取历史数据并处理写入失败。

```lua
function on_enable()
    local ok, err = sl.events.on("server.started", "survival", function(event)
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
- 同一插件对同一实例和事件再次调用 `on` 会替换回调。`sl.events.off("server.started", "survival")` 取消这项订阅。禁用时清空订阅，重新启用时在 `on_enable` 中重新注册。
- `sl.storage.get(key)` 在键不存在时返回 `nil, nil`。用第二个返回值区分读取失败和缺失，布尔值 `false` 也能存储。`set` 支持 UTF-8 字符串、有限数值、布尔值、字符串键对象和从 1 开始的连续数组。空表按对象写入。删除用 `remove(key)`，列出排序后的键用 `keys()`。
- 读写仅限本插件，数据随宿主策略库保存。普通卸载不会清除已保存的键。请勿用它存放密钥。每个插件最多 1024 个键，单键最多 256 字节，单值最多 256 KiB，键与 JSON 值合计最多 1 MiB。

## 编辑和验证

用 LuaLS 打开插件目录时，将 [types](types) 的绝对路径加入 `Lua.workspace.library`，将 `Lua.runtime.version` 设为 `Lua 5.4`。[类型声明](types/sealantern.lua)仅供编辑器补全，无需在入口脚本加载。每个插件目录只需自己的 `manifest.json` 和 `main.lua`。

```sh
cargo test --locked -p sealantern-feature --lib app_plugin::engine::sdk
cargo test --locked -p sealantern-application --lib plugin
cargo test --locked -p sealantern-application --example plugin_demo
```

这批接口处于实验阶段，沿用 [API v2 清单及安全边界](../docs/design/plugin.md)。桌面插件页和后续扩展的进度见[开发计划](../docs/tmp/plugin-plan.md)。
