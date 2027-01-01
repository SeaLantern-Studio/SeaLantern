# 贡献与验证

本页面向仓库外贡献者，所有要求都应能从公开仓库验证。涉及架构、宿主边界或插件安全模型的修改，先阅读 [当前架构](../design/architecture.md) 和[插件设计](../design/plugin.md)。

## 开发环境

以仓库当前配置为准：

| 工具    | 要求                                                   |
| ------- | ------------------------------------------------------ |
| Node.js | 24 LTS；CI 使用 LTS 通道                               |
| pnpm    | 9.15.9，版本由 `package.json` 的 `packageManager` 固定 |
| Rust    | stable，见 `rust-toolchain.toml`                       |
| Only    | 0.4.0+，可选；仅用于调用 `Onlyfile` 任务               |

安装依赖：

```bash
pnpm install
```

## 开发与检查命令

前端页面预览和 Desktop 开发：

```bash
pnpm dev
pnpm tauri dev
```

Web/Axum 宿主开发、构建和打包：

```bash
pnpm axctl dev
pnpm axctl build
pnpm axctl package
```

如果安装了 Only，可从根目录运行：

```bash
only                 # 查看任务
only check           # 前后端检查
only test            # 前后端测试
only ci              # 完整本地 CI
only front ci        # 只检查前端
only back ci         # 只检查后端
```

不使用 Only 时，提交前至少运行与改动相关的检查：

```bash
pnpm fmt:check
pnpm lint
pnpm build:check
pnpm test

cargo fmt --all -- --check
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo test --all-targets --workspace
```

CI 按改动范围选择前端、后端和文档检查。后端改动会运行完整的后端测试，覆盖跨 crate 的影响。
在仓库根目录运行 `bash scripts/ci/check.sh frontend` 或 `bash scripts/ci/check.sh backend` 可复现对应检查。

## 发版

![CI 与发布流程图](../design/ci.svg)

流程图涵盖日常检查、版本发布和 Nightly 构建。

1. 在 Actions 的「发版」选择 `main` 并填写新版本号，如 `1.4.0` 或 `1.4.0-rc.1`。工作流更新版本和 NOTICE，通过全量检查后用 `RELEASE_TOKEN` 一起推送提交和标签。
2. 标签触发同一工作流的「构建草稿」。也可直接推送指向 `main` 历史提交的 `v*` 或 `sea-lantern-v*` 标签。项目版本必须与标签一致，且该提交的 main CI 必须通过。
3. 在 Releases 核对安装包、编辑说明并公开草稿。仅稳定版会从 Linux x64 的 deb 生成 Arch 直装包，并在公开后分发到 AUR 和 CNB。

构建失败可重跑对应标签的任务，无需重新升版。分发失败可在「分发稳定版」选择标签和渠道重试。
Nightly 每天北京时间零点调度，若上次已发布相同提交则跳过。手动运行可强制重建。

## 代码落位

- 新的共享业务用例进入 `application/src/service`，能力端口进入 `application/src/port`，公共 DTO 和错误进入 `crates/contract`，领域逻辑进入 `crates/core`，功能实现进入 `crates/feature`，通用技术能力进入 `crates/infra`。
- Tauri command/event 只做 Desktop 传输和宿主上下文适配；Axum handler 只做 HTTP 传输和宿主上下文适配。
- 页面通过 `src/api` 调用业务。不要在页面中复制 Rust 业务规则或手写一套只在某个宿主有效的共享逻辑。
- 新增错误优先使用现有的领域错误或具名错误类型，在宿主边界转换为适合 Tauri/HTTP 的响应；不存在统一的 `Result<String>` 规则。
- Rust 使用 `snake_case` 文件和函数名、`PascalCase` 类型名；公共 API 和非显然逻辑补充简短文档注释。
- Vue 组件使用 `<script setup>` 和 TypeScript，复用项目现有 UI 与图标依赖，不复制已经过期的组件清单。

## Pull Request

1. 一个 PR 保持一个清晰主题；架构或安全边界变化应同时更新对应 `docs/design` 文档。
2. PR 描述写明问题、处理方式、影响范围和已执行的验证。
3. 外部作者提交的 PR 需要关联当前仓库的 Issue；`issue-check.yml` 对项目成员、所有者和带 `internal` 标签的 PR 有明确豁免。
4. 只修改文档时也要检查内部链接、源码路径和命令是否仍然存在。
5. 不提交构建产物、运行时日志或根目录 `tmp/` 内容；临时文档按[文档维护规则](./documentation.md)处理。
6. 在 Review 或 PR 过程中发现 `docs/tmp` 中的文档已经过期，可以直接删除该文档；即使它与当前 PR 的主题无关，也不需要为了保留它而修改或关联当前 PR 内容。

## 不确定时

如果实现和文档不一致，先以源码、配置和 CI 的可复现行为为准，再在同一变更中修文档。不要依赖未公开的团队文档作为 PR 通过条件。
