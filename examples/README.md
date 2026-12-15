# 用 Lua 写第一个 SeaLantern 应用插件

在仓库根目录运行下面的命令。首次构建需要 Rust 工具链和 Cargo 依赖，项目自带 Lua 5.4，无需单独安装 Lua 或启动 Minecraft。

```sh
cargo run --locked -p sealantern-application --example plugin_demo
```

[演示程序](../application/examples/plugin_demo.rs)使用真实的插件加载器、Lua 引擎、能力分发器和临时 SQLite 授权库。服务器和市场返回本地样本。退出后删除临时数据，下一次运行从未授权状态开始。已缓存构建依赖时，可以为 Cargo 加上 `--offline`。

## 从三个插件开始

| 示例                                            | 观察内容                                         | 可以动手改的地方                                                                                 |
| ----------------------------------------------- | ------------------------------------------------ | ------------------------------------------------------------------------------------------------ |
| [hello-world](plugins/hello-world/main.lua)     | 加载、启用、禁用和卸载时分别输出日志             | 改一句问候，重新运行命令即可看到新输出                                                           |
| [server-status](plugins/server-status/main.lua) | 同一个插件先被拒绝，授权后读到一次服务器状态快照 | 查看[清单](plugins/server-status/manifest.json)里的实例绑定，成功读取后再输出进程号 `status.pid` |
| [market-search](plugins/market-search/main.lua) | 从搜索结果读取分页信息，用 `ipairs` 遍历资源     | 在日志里显示每项资源的下载次数 `item.download_count`                                             |

演示程序固定加载这三个目录并检查示例请求。新增目录不会自动运行。修改服务端实例、市场搜索条件或调用次数时，需要同步调整演示程序中的样本和断言。市场示例在真实宿主上会向对应市场发起查询。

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

## 编辑和验证

用 LuaLS 打开插件目录时，将 [types](types) 的绝对路径加入 `Lua.workspace.library`，将 `Lua.runtime.version` 设为 `Lua 5.4`。[类型声明](types/sealantern.lua)仅供编辑器补全，无需在入口脚本加载。每个插件目录只需自己的 `manifest.json` 和 `main.lua`。

```sh
cargo test --locked -p sealantern-feature --lib app_plugin::engine::sdk
cargo test --locked -p sealantern-application --example plugin_demo
```

这批接口处于实验阶段，沿用 [API v2 清单及安全边界](../docs/design/plugin.md)。示例只演示启用时的单次请求。桌面插件页、事件订阅和持久化存储的进度见[开发计划](../docs/tmp/plugin-plan.md)。
