# btw-side-channel 红记录

日期：2026-12-23。测试先行域：非宪法强制域（会话存储已先行过），本轮仍按测试先行执行。

## 红阶段命令与输出

1. `cargo test -p dilu --locked btw`：

```
error[E0599]: no method named `ask_btw` found for mutable reference `&mut RuntimeBackend`
error[E0599]: no method named `bring_back_btw` found for mutable reference `&mut RuntimeBackend`
error[E0425]: cannot find function `drain_backend_results_test_hook` in module `super`
```

（测试已可编译到「方法缺失」点：夹具与断言全部就位，ask_btw / bring_back_btw /
append_btw_exchange / BtwQuestion 角色 / Ctrl+B / Ctrl+G / worker 分支均未实现。
另修一处既有测试结构问题：ScriptProvider 从注入测试函数内提升为测试模块级，
供 btw 夹具复用——行为零变化，注入测试仍过。）

实现后按同命令转绿，绿记录见 tasks.md 1.1 勾稽。
