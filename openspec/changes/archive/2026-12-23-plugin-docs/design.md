# plugin-docs 设计

## D1 生成来源：运行时注册表，非编译期收集

生成器签名：`pub fn generate_tool_docs(registry: &PluginRegistry) -> String`（dilu-core
`docs_gen.rs`）。数据源是 `registry.tool_definitions()`（运行时 `ToolDefinition`：
name/description/input_schema），与模型看到的工具面完全同源——「真启动每个插件」
在 native 插件架构下即「构建生产注册表并注册全部内置插件」，无独立进程
（插件是进程内 trait 对象，见 ADR-0016 决策 1；dsh 的「真启动插件」针对外部插件进程，
此处同语义落在「真注册」）。

被否决备选：编译期 proc-macro 收集 description 常量——绕过注册表，与模型实际
看到的定义仍可能漂移（注册处可改写）；且 require 宏面扩大。

## D2 输出格式与确定性

Markdown，单文件三节：头注（生成器声明 + 勿手改 + 生成命令）、工具数统计、
每个工具一节 `### <name>` + 描述原文 + fenced json 的 input_schema。
排序：按工具名字典序（BTreeMap 已然），注册顺序无关。换行统一 `\n`，
末尾单换行——保证逐字节可比。

## D3 check 的比对单位

`check` = 内存重新生成 vs 磁盘逐字节比对（不 parse markdown——任何字节差即漂移，
最严口径且实现最短）。报错定位到首个差异工具：找到磁盘/内存两版第一个
`### ` 行级差异，报工具名；找不到节边界就报文件级差异。退出码 1，stderr 英文
（CLI 用户可见文本英文，仓库铁律 9）。

## D4 注册表构建的复用

`dilu` 侧已有 `RuntimeConfig::build_registry()`（含全部内置工具、MCP 关闭态）。
check/generate 都用它——门禁看到的面 = 用户默认拿到的面。MCP 动态工具不入库
（外部定义非编译期事实，proposal Non-goals）。

## D5 门禁接入点

`make check` 在 doclink 之前加 `cargo run --quiet -- tool-docs check`
（工作区已编译，cargo run 增量零成本）。GATES.md 台账已有该条目（「漂移注入须
红一次」），负向验收由 dilu-core 单元测试承载（篡改 tmp 目录文件 → check 红 →
复原 → 绿），不依赖改仓库真实文件。
