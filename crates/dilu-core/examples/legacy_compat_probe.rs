//! M1 退出判据「老项目文件零改动可用」的真机探针（只读，不落仓库产物）。
//! 用法：cargo run -p dilu-core --example legacy_compat_probe -- /path/to/legacy-project
//! 校验：AGENTS.md 注入 + .agents/skills 索引；发现模块本身只读，本探针不写任何文件。

use std::path::Path;

fn main() {
    let Some(workspace_arg) = std::env::args().nth(1) else {
        eprintln!("usage: legacy_compat_probe <workspace>");
        std::process::exit(2);
    };
    let workspace = Path::new(&workspace_arg);
    let compat = (std::env::args().nth(2).as_deref() == Some("--compat-claude")).then_some("1");
    let instructions =
        match dilu_core::instructions::collect_project_instructions(workspace, compat) {
            Ok(text) => text,
            Err(error) => {
                eprintln!("instructions discovery failed: {error}");
                std::process::exit(1);
            }
        };
    println!("=== instructions ===\n{instructions}");
    let skills = match dilu_core::skills::collect_skill_index(workspace) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("skill index discovery failed: {error}");
            std::process::exit(1);
        }
    };
    println!("=== skills ===\n{skills}");
}
