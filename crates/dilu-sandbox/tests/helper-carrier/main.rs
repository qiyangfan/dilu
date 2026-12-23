//! helper 端到端载体（仅测试编译）：单测壳（libtest）不认 `HELPER_ARG`，
//! `LinuxLauncher` 在测试里无法用 `current_exe` 自分发。本二进制提供与
//! `crates/dilu/src/main.rs` 相同的隐藏模式分发，供端到端用例经
//! `DILU_SANDBOX_HELPER_EXE` 注入。
fn main() {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == dilu_sandbox::HELPER_ARG)
    {
        dilu_sandbox::helper::run_helper();
    }
    // cargo test 会把本载体当 harness=false 的测试目标空跑一次（无参数）：
    // 直接成功退出，避免被计为失败；带未知参数才报错。
    if std::env::args_os().nth(1).is_none() {
        return;
    }
    eprintln!("this binary only serves --dilu-sandbox-helper");
    std::process::exit(2);
}
