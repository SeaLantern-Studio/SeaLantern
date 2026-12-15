# 插件 v2 设计与安全边界

当前插件实现是 Lua 插件 API v2。插件不是主应用业务层的前置依赖；它通过明确的 manifest、能力声明和宿主 dispatcher 接入。

本文描述 SeaLantern 应用插件。Minecraft 服务端插件由[独立的服务](../../application/src/service/server_plugin.rs)管理。后续工作和验收标准见[插件开发计划（待评审）](../tmp/plugin-plan.md)。

## 代码落位

| 层           | 路径                                                             | 职责                                                                           |
| ------------ | ---------------------------------------------------------------- | ------------------------------------------------------------------------------ |
| 能力契约     | `crates/core/src/app_plugin`                                     | 能力目录、调用请求、scope、trust、风险和策略决策类型；不执行 Lua、不访问持久化 |
| 运行时       | `crates/feature/src/app_plugin`                                  | API v2 manifest 校验、Lua engine、loader、manager、生命周期和插件私有数据边界  |
| 应用层       | `application/src/plugin`                                         | 策略 SQLite、持久/会话授权、审批令牌、审计记录和能力 dispatcher                |
| Desktop 适配 | `src-tauri/src/adapter/tauri/commands/plugin.rs`                 | `plugin_v2_*` Tauri commands                                                   |
| Web 适配     | `server/src/rpc/methods/plugin`、`server/src/rpc/plugin_auth.rs` | `plugin.v2.invoke` RPC 与 Bearer token 认证                                    |

## Manifest

运行时只接受 `apiVersion: 2` 的严格 manifest。顶层至少需要插件身份、版本和入口脚本，能力必须显式声明：

```json
{
  "apiVersion": 2,
  "id": "example.plugin",
  "name": "Example Plugin",
  "version": "1.0.0",
  "main": "main.lua",
  "capabilities": [{ "id": "plugin.log.emit" }]
}
```

manifest 和能力声明拒绝未知字段；未知的能力 ID、旧 API 版本和已删除的 `permissions` 形状都应在脚本执行前失败。插件 bundle 指纹会在加载时与策略状态协调，不能从 HTTP 请求中接受“我声明过这个能力”的信任。

### 服务器绑定

| 模式 | 声明形式                                                    | Lua 获取实例                                      | 面板                                          |
| ---- | ----------------------------------------------------------- | ------------------------------------------------- | --------------------------------------------- |
| 固定 | `"scope": {"kind": "server_instance", "value": "survival"}` | `sl.server.declared_ids()` 列出固定的状态读取声明 | 按下表填写 `serverId`                         |
| 动态 | `"scopeKind": "server_instance"`                            | `sl.server.selected_id()` 在启用期间返回一个 ID   | 所有插槽自动绑定所选实例，禁止填写 `serverId` |

[加载器](../../crates/feature/src/app_plugin/loader.rs)仅允许状态读取和启停订阅使用动态绑定。两项可共同声明，各限一次。同一插件不能混用动态和固定服务器能力，仍可独立声明具体的插件私有存储。类型声明不能与 `scope` 并存，即使值为 `null`。旧版 v2 清单保持原来的固定绑定语义。可用[编辑器 Schema](../../examples/manifest.schema.json)做结构检查。

[桌面管理入口](../../src/components/plugin/ServerBinding.vue)从 `plugin_v2_servers` 读取 ID 和名称。点击授权才调用 `plugin_v2_bind_server`。选服和启用时均核对宿主当前的实例列表。调用者只提交插件 ID 和目标 ID，宿主从加载的清单中提取能力。传入 `server_id: null` 可撤销，原实例无需仍在线或存在。插件自身不能调用管理入口。固定能力 `server.instance.list` 只返回所授权实例的 ID 与名称。

[应用服务](../../application/src/plugin/service/binding.rs)串行处理生命周期和选服操作。换服或撤销前先停用插件，清理订阅和面板会话。[授权库](../../application/src/plugin/policy.rs)在同一事务中撤销旧服务器授权并写入新实例的具体授权。事务失败保留原授权，已停用的插件不会自动重启。只有全部动态能力均已授权且只对应同一个实例时，才能从持久记录恢复选择。没有新增通配授权。插件包指纹变化会使原授权失效。

选服不会清空插件私有存储。插件可以保留以前获得的数据，宿主不会自动把插件的存储按实例切分。示例将计数和暂停标志按实例 ID 保存，避免换服后展示旧服数据。

## 实验性 Lua SDK

从[可运行的示例插件](../../examples/README.md)开始。引擎注入 `sl.plugin` 元数据和 `sl.log` 日志方法。[SDK](../../crates/feature/src/app_plugin/engine/sdk.rs) 的状态读取和市场搜索与底层 `sl.capabilities.invoke` 共用同一分发路径。SDK 将宿主业务错误转换为 Lua 返回值，底层入口保留抛错语义。修改 Lua 元数据或声明列表副本不会改变宿主保存的身份与清单。

### 服务器事件

[服务器进程服务](../../application/src/service/server.rs)在进程注册完成时发布 `server.started`，在移除已注册进程时发布 `server.stopped`。这两个信号描述进程管理状态。意外退出需要现有状态检查等流程观察到后才会通知，当前没有独立的崩溃事件。载荷只有 `name` 和 `server_id`。

[应用装配](../../application/src/services.rs)在初始化插件服务时接入容量为 128 的广播。每个启用周期有独立游标，[事件任务](../../crates/feature/src/app_plugin/engine/worker.rs)顺序执行同一插件的回调，不持有全局管理器锁。积压时跳过最旧的事件并记录数量。禁用或卸载会取消接收任务，等待已执行的回调结束并清理订阅。未注入事件源时订阅返回 `unavailable`。

订阅和交付均检查 `server.lifecycle.subscribe` 的实例绑定与当前持久授权。拒绝时不交付，已开始执行的回调不会被强行中断。同一插件对同一实例及事件只保留最后注册的处理函数。没有事件重放或可靠送达保证。

### 私有存储

[SQLite 存储处理器](../../application/src/plugin/storage.rs)使用插件策略库的第 3 版迁移。读写分别声明 `plugin.storage.read`、`plugin.storage.write`，两者均为 M1，需要显式信任和持久授权，免除逐会话确认。`plugin_data` 的绑定必须等于调用插件 ID。Lua SDK 由宿主填写该绑定，实际 SQL 查询按执行主体隔离。插件包指纹变化会撤销信任和授权，已存数据保留在原插件 ID 下。

键长为 1 至 256 个 UTF-8 字节，禁止控制字符和纯空白键。单值 JSON 不超过 256 KiB，每个插件最多 1024 条，键及 JSON 总量不超过 1 MiB。写入在同一事务中检查配额并更新记录。数据按普通 JSON 保存，不提供密钥保管功能。

### 声明式面板

[面板结构](../../crates/feature/src/app_plugin/ui.rs)内联在清单的可选 `ui` 数组中。每个插件最多声明 8 个面板，每个面板有 1 至 16 个平铺组件。标题和标签最多 80 个字符。每个面板的 `id` 在插件内唯一。`id`、`bind` 和 `action` 使用最长 64 字节的 ASCII 字母、数字、下划线及连字符，禁止前导连字符和保留键。加载器在执行脚本前拒绝未知属性和冲突的绑定类型。

| 插槽        | 桌面位置           | 固定模式下的资源绑定 |
| ----------- | ------------------ | -------------------- |
| `dashboard` | 首页服务器列表上方 | 可选 `serverId`      |
| `settings`  | 本地插件列表下方   | 可选 `serverId`      |
| `server`    | 对应实例的控制台   | 必填 `serverId`      |

[渲染器](../../src/components/plugin/PluginComponentRenderer.vue)只支持 `text`、`metric`、`button` 和 `toggle`。插件没有 HTML、样式或宿主 DOM 入口。按钮与开关只调用本插件已注册的动作，不能触发宿主授权。所有能力调用仍经过原有 Dispatcher。

- 在 `on_enable` 中用 `sl.ui.update(fields)` 初始化状态。文本和指标接收有限数值或最多 1024 字节的 UTF-8 字符串，开关接收布尔值。更新按插件合并，未声明字段或类型错误会拒绝整批更新。每个面板的快照只包含它绑定的字段。
- 用 `sl.ui.on(action, callback)` 注册或替换处理函数。按钮传入 `nil`，开关传入目标布尔值。回调与其他 Lua 回调串行执行，使用独立的指令预算。插件通过 `update` 返回新状态。禁用时清空状态和处理函数，重新启用后生成新的会话标识。
- 带 `serverId` 的面板需要清单声明对应实例的 `server.status.read` 或 `server.lifecycle.subscribe`。[应用服务](../../application/src/plugin/service.rs)在读取快照和处理动作时核对该资源的持久授权与当前启用状态。运行时还核对会话、面板、动作和值类型。使用固定绑定的插件应为展示服务器数据的所有面板标明实例，宿主无法追踪 Lua 变量的数据来源。
- 桌面端按页面轮询快照，有面板时约 1.5 秒一次，空列表时约 5 秒一次。操作后主动刷新。面板消失可能有刷新延迟，旧快照本身不授予执行权限。

## 一次能力调用

```text
宿主入口
  -> 解析插件身份与请求
  -> 检查插件已加载/已启用
  -> 按 manifest 确认 capability + scope 已声明
  -> 应用层重新计算策略
       capability / scope / trust / session / approval token
  -> dispatcher 执行有界操作
  -> 返回调用结果
```

通过宿主入口调用时，应用服务根据已加载插件的清单重新计算 `declared`。Lua 的 `sl.capabilities.invoke` 由引擎注入插件身份并匹配清单。两条路径都通过 `PluginManifest::declares_for` 检查能力 ID、具体资源和本次启用的实例选择，信任来源由策略存储读取。

[策略求值器](../../crates/core/src/app_plugin/policy.rs)拒绝未启用的能力和 H1、H2 请求。L2 及以上还要求满足来源信任条件。授权有效期和运行时确认分别判定。单次审批令牌绑定会话、插件、能力和 scope，当前未绑定请求参数。[策略存储](../../application/src/plugin/policy.rs)记录策略判定，`allow` 只表示通过判定，后续令牌校验和宿主操作仍可能失败。

## 宿主差异

- Desktop 将生命周期、策略管理和能力调用暴露为 `plugin_v2_*` Tauri commands。
- Web 只通过 `POST /api/rpc/plugin/v2/invoke` 暴露当前插件能力调用。认证 token 来自 `SEALANTERN_PLUGIN_RPC_TOKEN`，少于 32 字节时不接受请求。请求必须使用 `Authorization: Bearer <token>`，认证失败返回 `401`。
- 两个宿主都进入同一个 `CorePluginService` 和 dispatcher；宿主不应复制一套授权逻辑。
- 插件不获得完整的 Tauri/Axum Context。Dispatcher 通过 `PluginReadHost` 等端口访问宿主。该端口也包含服务器启停和控制台命令，调用方应按具体能力判断权限。

## 当前可用范围

- [Lua 引擎](../../crates/feature/src/app_plugin/engine/mod.rs)使用 Lua 5.4，提供加载、启用、禁用和卸载回调。每个 Lua 实例限制为 8 MiB，入口脚本、每次生命周期、服务器事件和面板动作回调分别设置 100 万条指令预算。宿主调用的耗时不由 Lua 指令计数衡量。
- [能力目录](../../crates/core/src/app_plugin/catalog.rs)定义权限策略。实际支持还取决于 [Dispatcher](../../application/src/plugin/dispatcher.rs) 和宿主实现。例如服务器状态读取已接通，指标读取和配置补丁仍返回 `Unavailable`。
- 桌面端的[本地插件页](../../src/components/plugin/LocalPluginList.vue)用 [v2 适配器](../../src/api/pluginV2.ts)发现目录、加载脚本、管理信任和授权、启停及卸载。首次加载需要手动操作。旧插件页和市场仍保留原有入口。Web 仅提供能力调用，不提供本地管理和面板。
- [执行主体类型](../../crates/core/src/app_plugin/types.rs)包含 Agent 会话和内置宿主。当前[应用服务](../../application/src/plugin/service.rs)和 Dispatcher 只接受插件主体。

## 变更规则

1. 新能力先在 `crates/core/src/app_plugin/catalog.rs` 定义描述、风险、scope 和限制，再实现 dispatcher。
2. manifest、策略判断、dispatcher 和至少一个宿主入口必须同时更新并测试。
3. 不恢复旧的 Lua API 或隐式权限字段；兼容需求必须先形成独立设计。
4. 不在插件文档中维护一份脱离源码的完整函数清单；能力目录和 manifest 类型是唯一事实来源。

## 源码锚点

- [能力契约](../../crates/core/src/app_plugin)
- [manifest 与 loader](../../crates/feature/src/app_plugin)
- [插件应用服务](../../application/src/plugin)
- [Desktop plugin commands](../../src-tauri/src/adapter/tauri/commands/plugin.rs)
- [Web plugin RPC](../../server/src/rpc/methods/plugin/invoke.rs)
