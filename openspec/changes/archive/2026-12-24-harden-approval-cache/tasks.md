# Tasks — harden-approval-cache

- [x] 1. 红测：三组回归测试入库并确认失败（符号链接状态目录 / 符号链接缓存文件 / 超大缓存文件）——首跑 0/3 通过
- [x] 2. 实现：读路径 symlink 逐级判定 + 1 MiB 限长读；persist 前置同判定，越界拒绝（目录不存在放行给 create_dir_all）
- [x] 3. 绿验：`cargo test --locked -p dilu-core --test approval_engine` 26 passed / 0 failed
- [x] 4. 复查：修复 diff 独立审查（无越界残留、无顺手改动，仅 file.rs 两处 clippy 必要修复），`openspec validate harden-approval-cache --strict` 通过
