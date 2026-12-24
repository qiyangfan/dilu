# 设计：回收站删除（recycle-bin-delete）

## D1 删除 = 移动，不是复制后删

`cap-std` 的 `Dir::rename` 在同一文件系统内是原子移动。回收站固定放
`<workspace>/.dilu/trash/`，与被删文件同卷，rename 一步到位、无半态。
被否决备选：复制到回收站再删原文件——崩溃窗口内两边都不完整，还要处理复制失败后
「删还是不删」的两难。

## D2 回收站布局与清单

```
.dilu/trash/<entry-id>/payload/<原相对路径>
.dilu/trash/<entry-id>/manifest.json
```

- `entry-id`：时间戳 + 计数器（`trash-<epoch_secs>-<seq>`），同秒多次删除不冲突。
- `manifest.json`：`{"version":1,"original_path":"...","deleted_at":<epoch_secs>,"size":<bytes>}`。
- payload 目录保留原相对路径结构，恢复时按 manifest 回原位。
- `.dilu/` 已是保留目录（trust/approvals/audit/hooks 同住），回收站搭既有边界：
  workspace 围栏内、不进会话树、随 workspace 走。

## D3 审批与守卫（安全面 fail closed）

- 两个动作都归 `AccessClass::Execute`（permissions.rs access_class）：删除改变用户资产，
  与命令执行同级；恢复是「从回收站取出文件放回工作区」，等价一次写 + 能力面操作，同级。
- 删除前守卫链（顺序，与实现一致：凭据先拒并发 credential denial 审计，
  故守卫链以凭据判定打头）：`input_path`（workspace 围栏）→
  `is_credential_like_path` 拒绝（凭据文件不进回收站也不留副本——
  回收站等于复制一份，凭据拒读语义必须一致，发 credential denial 审计）→
  `reject_reserved_memory_path`（MEMORY.md 系列不删）→
  拒绝删 `.dilu/` 自身（含回收站自己、trust.json、approvals.json——
  删安全锚是自拆围栏）→ 目标必须是普通文件（拒绝目录/符号链接，与 atomic_write 同口径）。
- 恢复守卫：entry 存在、manifest 合法（version=1）、原路径不越出 workspace、
  目标已存在即拒绝（不覆盖，防恢复踩掉用户手改的新版本）。

## D4 恢复语义

- 恢复 = `Dir::rename` 从 payload 回原位 + 删除 entry 目录（先移 payload，成功后
  清 manifest 与空目录；清理失败只留垃圾不影响正确性）。
- 恢复后审计一条 allowed（source=file_recycle_bin）；删除同理。
- 跨设备/目标被占等 rename 失败：原样报 Io 错，两处状态不变（rename 原子性保证）。
- 已知窄窗口（备案，不阻塞）：① 恢复覆盖检查是 check-then-rename，窗口内并行进程
  在原路径放入文件会被 POSIX rename 静默覆盖；单代理场景基本无窗，项目已假定
  单写者。② 条目 id = 秒级时间戳 + 进程内计数器，「同秒多次删除不冲突」只在单
  进程内成立；跨进程同秒同工作区会撞 id 且 create 截断写覆盖前者 manifest。
  升级条件：引入并行后台写工作区或跨进程协同场景时，改用 uuid 或 O_EXCL 重试。

## D5 与后续成对回滚的关系

ADR-0017 第三批文件成对回滚会复用本 change 的回收站基建（回滚被覆盖/被删的文件先
进同一回收站）。本 change 只提供「删进回收站 + 按 id 恢复」两个原语，不预建
快照锚点/回溯编排（不为假想需求预建抽象，翻转条件：成对回滚 change 落地时若
需要批量恢复接口，再扩展）。

## D6 翻转条件

- 若目录递归删除有真实诉求（重构任务批量删文件），扩 payload 树 + 目录守卫，另立
  change 评估；本版明确不支持。
- 若回收站容量成为问题（大文件），加 TTL/配额治理 change；删除动作语义不变。
