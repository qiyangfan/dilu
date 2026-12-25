# 提案：read_file 分页读取——大文件永不因大小直接失败

## Why

`read_file` 当前对超过上限（1 MiB）的文件直接返回错误，模型无法读取大文件的任何部分。
用户要求：理论上允许读取无限大的文件（不要求一次读完，可分批，类似 `tail -n 1000`），
但绝对不允许因为文件大而直接挂掉。当前行为在评测（长上下文基准）与真实使用（大日志、
大数据文件）中都构成硬阻塞。

现状事实（file.rs）：`read_file()` 用 `read_to_string` 一次性读入，无大小分页参数；
`WriteFileTool` 有 `FILE_TOUCH_SNAPSHOT_LIMIT`（快照上限，与读取无关）。读路径没有任何
分页语义。

## What Changes

- `read_file` 新增可选分页参数（行窗口）：`offset`（起始行，1 起，默认 1）与
  `limit`（本次最多返回的行数，默认值封顶单次返回量）。响应携带分页游标：
  `total_lines`、`next_offset`（还有剩余行时给出，读完为 null），模型据此连续翻页。
- 超大文件不再报错：无论文件多大，读任意窗口都成功；行锚点只为本次窗口的行生成
  （编辑锚点语义不变：锚点仍对应文件当前内容的行号与哈希）。
- 无参调用（默认窗口）保持向后兼容：小文件一次读完，行为与现在一致；差异只在
  超过单次窗口上限的文件——从「报错」变为「返回第一窗 + 游标」。
- 非法参数（offset=0、limit=0、负数、非整数）返回 `InvalidInput` 类型错误。

### Non-goals

- 不改 `edit_file` 锚点机制（行号 + SHA-256 语义不变）。
- 不改 `search_files`、memory 工具、回收站、回滚快照的大小口径。
- 不引入按字节偏移读取（byte-offset）或 tail 语义（从尾部读）；分页从文件头开始，
  模型要读尾部就翻到尾窗。
- 不做跨行截断保护之外的内容改写：窗口内内容原样返回。

## Capabilities

### Modified Capabilities

- `tools`: read_file 获得分页读取要求——任意大小文件可分批读完，大文件不再整体失败；
  分页参数非法时返回类型化错误；游标让模型能定位下一窗。

## Impact

- 影响 spec：openspec/specs/tools/spec.md（File tools requirement 追加分页场景）。
- 影响代码：crates/dilu-core/src/tools/file.rs（ReadFileTool 输入 schema、execute、
  read_file 辅助函数）、工具文档（tool-docs 门禁）。
- 兼容性：对外工具输入新增两个可选字段（旧调用不传 = 现行为 + 大文件不再失败）；
  输出新增游标字段（增量，旧消费者按 extra field 处理）。
