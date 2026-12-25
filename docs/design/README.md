# Design

这里维护当前实现应遵守的架构和设计契约。设计文档不替代源码 API 文档，也不把未批准的方案写成当前事实。

## 文档

- [当前架构与代码组织](./architecture.md)
- [RESTful RPC 设计](./RESTful-RPC-Design.md)
- [插件 v2 设计与安全边界](./plugin.md)
- [前端设计契约](./frontend.md)
- [自动任务文件格式](./automation-task-file.md)
- [控制台日志](./console-log.md)

## 维护要求

- 调整 crate、宿主、传输或插件边界时，同步更新对应设计文档。
- 只描述能够在当前源码中定位的行为；未来方案放到 `docs/tmp/`，确认后再转入这里。
- 目录职责、依赖方向和安全边界优先于具体文件列表；文件移动时只更新必要的源码锚点。
