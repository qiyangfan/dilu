# Tasks

## 1. 共享契约

- [x] 1.1 在 `dilu-core` 定义文本消息、工具定义、模型请求、工具调用结果、用量和显式未知的注册信息；先测试未知元数据和工具参数保真，再实现并用 `cargo test -p dilu-core` 验证。
- [x] 1.2 定义提供方 trait 与明确的错误类别；先写 HTTP 状态错误类别及安全错误文本测试，再实现并用 `cargo test -p dilu-core` 验证。

## 2. HTTP 传输和凭据保护

- [x] 2.1 添加锁定版本的 JSON/HTTP 依赖及 `dilu-providers` crate；用 `cargo check --locked` 验证依赖解析和 crate 编译。
- [x] 2.2 先写本地模拟 HTTP 服务测试，覆盖超时、HTTP 错误、无效 JSON、关闭跳转、错误文本不含密钥及 16 MiB 响应上限，再实现传输层并用 `cargo test -p dilu-providers --locked` 验证。

## 3. Anthropic Messages

- [x] 3.1 先写 Anthropic 请求和响应固定样例测试，覆盖文本、工具调用、用量及 API 错误，再实现适配器并用 `cargo test -p dilu-providers --locked` 验证。

## 4. OpenAI Chat 与本地端点

- [x] 4.1 先写 Chat Completions 固定样例测试，覆盖文本、工具调用和用量，再实现适配器并用 `cargo test -p dilu-providers --locked` 验证。
- [x] 4.2 先写自定义基础地址、可选凭据、端点不可达、不信任的远端地址拒绝和不自动转发测试，再实现仅允许 loopback 的本地 OpenAI 兼容配置并用 `cargo test -p dilu-providers --locked` 验证。

## 5. OpenAI Responses

- [x] 5.1 先写 Responses 固定样例测试，覆盖文本、函数调用、用量和错误，再实现独立适配器并用 `cargo test -p dilu-providers --locked` 验证。

## 6. Gemini

- [x] 6.1 先写 Gemini 固定样例测试，覆盖文本、函数调用、用量、密钥只走请求头和工具调用 ID 不重复，再实现适配器并用 `cargo test -p dilu-providers --locked` 验证。

## 6A. DeepSeek（用户在执行期提供 DEEPSEEK_API_KEY 后新增）

- [x] 6A.1 先写 DeepSeek 固定样例测试，覆盖文本、工具调用、用量、`reasoning_content` 可缺省、缓存拆分用量兑底和密钥只在请求头，再实现适配器并用 `cargo test -p dilu-providers --locked` 验证（新增 4 项测试全绿；红：`E0432 no DeepSeekProvider` + `E0599 no ProviderId::DeepSeek`）。
- [x] 6A.2 应用配置接入 `DILU_PROVIDER=deepseek`（默认模型 `deepseek-chat`，凭据变量 `DEEPSEEK_API_KEY`），注册表测试扩展到 `provider.deepseek`；`cargo test -p dilu --locked` 26 项全绿。
- [x] 6A.3 真实端点冒烟 `live_deepseek_smoke`（`--ignored` 门控）通过：HTTP 200，文本与用量正常。

## 7. 注册信息与集成

- [x] 7.1 先写能力、上下文窗口和价格缺省为未知的测试，以及不支持能力在发请求前被拒绝的测试，再实现 `ModelRegistry` 并用 `cargo test -p dilu-core --locked`、`cargo clippy -p dilu-core --all-targets --locked -- -D warnings` 验证。
- [x] 7.2 运行 `cargo test --workspace --locked`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo fmt --all -- --check` 和 `cargo deny check`；修复并验证全部协议适配器和模拟端点集成。
- [x] 7.3 独立复核 HTTP 传输和协议适配器；修复发现的问题，再运行受影响测试、clippy 和 fmt。
- [x] 7.4 在独立复核完成且 `make check` 全绿后归档 change 并同步规格、回写 ROADMAP。

## 验收记录

- 当前全工作区结果：`cargo test --workspace --locked` 通过 72 项、2 项真实端点测试跳过；clippy、fmt、cargo deny 均通过。`cargo deny` 仅有重复依赖与未使用许可证条目警告。
- Gemini 真实 Google Search 请求返回 HTTP 429 配额不足；本 change 的本地模拟测试通过，真实搜索验收仍列在 `core-tools` 5.3。

## Workflow follow-up

- `openspec validate provider-protocols --strict` 已通过。完成 7.3 后再跑 `make check`；只有全绿才可执行 7.4 归档与 ROADMAP 回写。
