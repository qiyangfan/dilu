# 任务：回收站删除（recycle-bin-delete）

## 1. 工具与守卫（dilu-core）

- [x] 1.1 `ToolAction` 增加 `DeleteFile { path }` / `RestoreFile { entry }`；
      access_class 归 Execute（permissions.rs）。
- [x] 1.2 `DeleteFileTool`：守卫链（reserved → credential-like → `.dilu/` 自身 →
      普通文件）→ rename 进 `.dilu/trash/<id>/payload/<原相对路径>` + manifest.json
      （version/original_path/deleted_at/size）→ 审计 allowed。
- [x] 1.3 `RestoreFileTool`：manifest 校验（version=1、原路径不出 workspace）→
      目标已存在拒绝 → rename 回原位 → 清 entry → 审计 allowed。

## 2. 测试（先红后绿，红记录进 red-record.md）

- [x] 2.1 删除→原路径消失、回收站 payload+manifest 正确、审计 allowed。
- [x] 2.2 拒绝矩阵：MEMORY.md、凭据类路径、`.dilu/` 内、目录、符号链接——
      全部拒绝且工作区与回收站不变；凭据类发 credential denial。
- [x] 2.3 恢复→内容与原路径一致、entry 清除、审计 allowed。
- [x] 2.4 恢复目标已存在→拒绝，两侧不变。
- [x] 2.5 权限面：只读档调用删除/恢复被档位拒绝（Execute 才放行）。

## 3. 接线与收尾

- [x] 3.1 config.rs 注册两工具；tool-docs 门禁过。
- [x] 3.2 `openspec validate --strict recycle-bin-delete` 过；独立评审通过后归档 +
      ROADMAP 回写（含回收站删除勾稽）。
