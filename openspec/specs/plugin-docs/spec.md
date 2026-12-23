# plugin-docs Specification

## Purpose

工具文档自动生成强校验门禁：`dilu tool-docs generate/check` 双命令。生成器真启动每个
内置插件、从生产注册表的运行时 `ToolDefinition` 取值产出 `docs/tools.md`；check 逐字节
比对磁盘文档，任何漂移即非零退出（ADR-0016；GATES #9）。

## Requirements

### Requirement: 生成器真启动插件

The tool documentation generator SHALL produce `docs/tools.md` content exclusively from runtime `ToolDefinition` values obtained by actually registering every built-in plugin into the production registry. Hand-written text SHALL NOT be a source.

#### Scenario: 文档来自运行时定义

- **WHEN** 生成器对生产注册表执行
- **THEN** 输出含全部已注册工具的名称、一句话描述与 input_schema，且与运行时定义逐字段一致

#### Scenario: 修改描述后文档随之变化

- **WHEN** 修改某工具 description 后重跑生成器
- **THEN** 文档相应行变化（真启动语义）

### Requirement: 漂移即红

The `tool-docs check` command SHALL regenerate documentation in memory from the production registry and compare it byte-for-byte against `docs/tools.md` on disk; any difference SHALL cause a non-zero exit with the first drifted tool named.

#### Scenario: 篡改描述被门禁拦下

- **WHEN** docs/tools.md 中某工具描述与运行时定义不一致
- **THEN** check 以非零码退出，stderr 含该工具名与「漂移」语义的英文报错

#### Scenario: 缺失条目被门禁拦下

- **WHEN** 磁盘文档缺一个已注册工具的条目
- **THEN** check 以非零码退出
- **THEN** 负向验收（红一次）：漂移注入用例先红后绿——复原磁盘后 check 通过

### Requirement: 确定性输出

Generation SHALL be deterministic: for the same registry content, two consecutive generations SHALL be byte-identical regardless of plugin registration order.

#### Scenario: 注册顺序不影响输出

- **WHEN** 以不同顺序注册同一组插件并分别生成
- **THEN** 两份输出逐字节一致
