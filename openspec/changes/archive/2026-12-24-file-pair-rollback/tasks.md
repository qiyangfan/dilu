# Tasks: file-pair-rollback

## 1. 触达收集（dilu-core）

- [x] 1.1 `FileTouch` 类型与 `with_file_touches` 缝；WriteFile/EditFile 成功前
      抓原字节（>1 MiB 置 oversize），DeleteFile 记 entry_id，RestoreFile 记路径；
      失败/被拒不记。
- [x] 1.2 测试：写/改/删/恢复四动作触达断言（红→绿）。

## 2. 锚点落盘（dilu 运行时）

- [x] 2.1 回合结束触达非空 → 快照写 `.dilu/rollback/<id>/` + 追加
      `agent.file_anchor` 记录（user ID、git sha 或 null、触达清单）。
- [x] 2.2 测试：回合写文件后锚点记录与快照文件存在；无触达回合无锚点（红→绿）。

## 3. 回溯成对回滚（dilu 运行时）

- [x] 3.1 回溯/撤回/编辑后收集被回退回合锚点；确认问答（批准 → 回滚：
      新建进回收站、改动写回快照、删除从回收站恢复；覆写但快照缺 = 跳过
      上报；git sha 仅记录不参与恢复——评审翻转：提交树恢复会冲掉触达路径外
      未提交改动，spec Req3 由「git 优先」改为「仅快照/回收站」，原案移入
      design D6 翻转条件）；结局追加
      `agent.file_rollback`；拒绝/无通道 = 文件不动并如实上屏。
- [x] 3.2 测试：批准回滚后文件内容还原、新建文件进回收站、被删文件恢复；
      拒绝后文件不动；无通道时不动文件（红→绿）。

## 4. 收尾

- [x] 4.1 全量测试 + clippy + fmt；openspec validate --strict。
- [x] 4.2 独立评审 → 归档 + ROADMAP 勾稽回写（评审 BLOCK：P1-1 规格矛盾改口径
      + ADR-0022、P1-2 覆写无快照误判修复、P2-1 回滚接审计，复验全绿后归档）。
