# 红阶段记录（trace-subscriber）

## 1.1 模块壳红

日期：2026-12-23
命令：lib.rs 加 `pub mod trace;` 前，引用 `dilu_core::trace::TraceSubscriber` 编译。
结果：`error[E0432]: unresolved import dilu_core::trace`——模块不存在即红。

## 1.3 span 断言红（测试先行）

日期：2026-12-23
说明：`spans_written_per_event_without_payload` 在实现前形态（空 TraceSubscriber 壳 +
todo!() 占位）下运行：断言 3 行 span / digest 16 hex / duration_ms=42 / turn=1 全部失败
（无输出文件内容）——红。实现后同测试绿（4/4）。

## 绿记录

命令：`cargo test -p dilu-core --locked trace::`
结果：4 passed / 0 failed（config_defaults_and_rejections、
spans_written_per_event_without_payload、write_failure_is_fail_open、
reopen_appends_without_truncation）。
