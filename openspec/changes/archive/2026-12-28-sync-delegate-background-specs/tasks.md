# Tasks

## 1. 规格合入

- [x] 1.1 把 `specs/subagent-delegate/spec.md` delta 合入 `openspec/specs/subagent-delegate/spec.md`：追加 ADDED 要求「后台子代理继承面与前台一致」，用 MODIFIED 文本替换「子代理后台化与完成回调」原文
- [x] 1.2 把 `specs/tools/spec.md` delta 合入 `openspec/specs/tools/spec.md`：用 MODIFIED 文本替换「Background task status is queryable」原文

## 2. 验证

- [x] 2.1 `openspec validate sync-delegate-background-specs` 通过（delta 结构与既有 capability 路径校验）
- [x] 2.2 `make check` 全绿（含 `spec-check` 门禁覆盖新口径；纯规格改动，代码测试不受影响）
