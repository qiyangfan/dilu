# Tasks

## 1. 红测试（先红后绿，宪法 Article 9）

- [x] 1.1 超限文件返回首窗 + 游标而非报错（造 >默认窗口行数的文件，断言 `next_offset` 非空、无错误）
- [x] 1.2 顺序翻页覆盖全文件（follow next_offset 拼接结果与原文行序一致、无重无漏）
- [x] 1.3 尾窗（offset=total-9 断言恰好最后 10 行）
- [x] 1.4 offset 越界自愈（空 content + 真实 total_lines + null）
- [x] 1.5 非法参数拒绝（offset/limit 为 0、负数、浮点、字符串 → InvalidInput）
- [x] 1.6 超长单行截断不失败（锚点为 null + 截断标记）
- [x] 1.7 分页不绕过守护（凭据路径 / .dilu 路径带窗口参数仍拒）
- [x] 1.8 锚点对齐全文件行号（读后窗编辑窗内行成功、篡改哈希报 StaleAnchor）

## 2. 实现（dilu-core）

- [x] 2.1 `read_file` 改逐行流式扫描：窗口截取 + total_lines 计数，内存 O(窗口)
- [x] 2.2 ReadFileTool：input schema 加 `offset`/`limit` 可选字段；参数校验（fail closed）
- [x] 2.3 响应加 `total_lines`/`next_offset` 游标；超长行截断 + null 锚点
- [x] 2.4 tool-docs 同步（`make check` 的 tool-docs 门禁防漂移）

## 3. 验证与收口

- [x] 3.1 dilu-core 测试全过 + clippy `-D warnings` 干净
- [x] 3.2 `make check` 全绿（含 spec-check 严格校验本 change）
- [x] 3.3 归档 change、主 spec 同步、ROADMAP 勾稽（如有对应条目）
