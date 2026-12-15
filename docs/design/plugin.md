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

## 实验性 Lua SDK

从[可运行的示例插件](../../examples/README.md)开始。引擎注入 `sl.plugin` 元数据和 `sl.log` 日志方法。[SDK](../../crates/feature/src/app_plugin/engine/sdk.rs) 的状态读取和市场搜索与底层 `sl.capabilities.invoke` 共用同一分发路径。SDK 将宿主业务错误转换为 Lua 返回值，底层入口保留抛错语义。修改 Lua 元数据或声明列表副本不会改变宿主保存的身份与清单。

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

通过宿主入口调用时，应用服务根据已加载插件的清单重新计算 `declared`。Lua 的 `sl.capabilities.invoke` 由引擎注入插件身份并匹配清单。两条路径都要求能力 ID 和具体的 scope 绑定与声明匹配，信任来源由策略存储读取。

[策略求值器](../../crates/core/src/app_plugin/policy.rs)拒绝未启用的能力和 H1、H2 请求。L2 及以上还要求满足来源信任条件。授权有效期和运行时确认分别判定。单次审批令牌绑定会话、插件、能力和 scope，当前未绑定请求参数。[策略存储](../../application/src/plugin/policy.rs)记录策略判定，`allow` 只表示通过判定，后续令牌校验和宿主操作仍可能失败。

## 宿主差异

- Desktop 将生命周期、策略管理和能力调用暴露为 `plugin_v2_*` Tauri commands。
- Web 只通过 `POST /api/rpc/plugin/v2/invoke` 暴露当前插件能力调用。认证 token 来自 `SEALANTERN_PLUGIN_RPC_TOKEN`，少于 32 字节时不接受请求。请求必须使用 `Authorization: Bearer <token>`，认证失败返回 `401`。
- 两个宿主都进入同一个 `CorePluginService` 和 dispatcher；宿主不应复制一套授权逻辑。
- 插件不获得完整的 Tauri/Axum Context。Dispatcher 通过 `PluginReadHost` 等端口访问宿主。该端口也包含服务器启停和控制台命令，调用方应按具体能力判断权限。

## 当前可用范围

- [Lua 引擎](../../crates/feature/src/app_plugin/engine/mod.rs)使用 Lua 5.4，提供加载、启用、禁用和卸载回调。每个 Lua 实例限制为 8 MiB，入口脚本和每次生命周期回调分别设置 100 万条指令预算。宿主调用的耗时不由 Lua 指令计数衡量。
- [能力目录](../../crates/core/src/app_plugin/catalog.rs)定义权限策略。实际支持还取决于 [Dispatcher](../../application/src/plugin/dispatcher.rs) 和宿主实现。例如服务器状态读取已接通，指标读取和配置补丁仍返回 `Unavailable`。引擎的直接私有存储仅供测试，生产路径尚未接通存储处理器。
- [前端 RPC 映射](../../src/api/rpc.ts)已有 v2 命令名，[插件管理 API](../../src/api/plugin.ts)仍调用 `list_plugins`、`enable_plugin` 等旧命令。Web 的能力调用入口不提供生命周期管理。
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
