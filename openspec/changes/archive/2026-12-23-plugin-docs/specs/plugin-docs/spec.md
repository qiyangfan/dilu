# plugin-docs Delta Spec

## ADDED Requirements

### Requirement: 生成器真启动插件

The tool documentation generator SHALL produce `docs/tools.md` content exclusively from runtime `ToolDefinition` values obtained by actually registering every built-in plugin into the production registry. Hand-written text SHALL NOT be a source.

- 场景：生成器产出包含注册表内全部工具的名称与描述，与 `registry.tool_definitions()` 一致。
- 场景：修改某工具 description 后重跑生成器，文档相应行变化（真启动语义）。

#### Scenario: 文档来自运行时定义

- **WHEN** 生成器对生产注册表执行
- **THEN** 输出含全部已注册工具的名称、一句话描述与 input_schema，且与运行时定义逐字段一致

### Requirement: 漂移即红

The `tool-docs check` command SHALL regenerate documentation in memory from the production registry and compare it byte-for-byte against `docs/tools.md` on disk; any difference SHALL cause a non-zero exit with the first drifted tool named.

- 场景：篡改磁盘文档某工具描述一行 → check 非零退出，报错含该工具名；
- 场景：磁盘文档缺一个新注册工具的条目 → check 非零退出；
- 负向验收（红一次）：漂移注入用例先红后绿——复原磁盘后 check 通过。

#### Scenario: 篡改描述被门禁拦下

- **WHEN** docs/tools.md 中某工具描述与运行时定义不一致
- **THEN** check 以非零码退出， stderr 含该工具名与「漂移」语义的英文报错

### Requirement: 确定性输出

Generation SHALL be deterministic: for the same registry content, two consecutive generations SHALL be byte-identical regardless of plugin registration order.

- 场景：乱序注册同一组插件两次生成，输出逐字节一致（按工具名排序）。

#### Scenario: 注册顺序不影响输出

- **WHEN** 以不同顺序注册同一组插件并分别生成
- **THEN** 两份输出逐字节一致
