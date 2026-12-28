//! 无头端到端冒烟：真实仓库任务（修复 calc.py），走 RuntimeBackend 完整链路。
use dilu::config::RuntimeConfig;
use dilu::runtime::RuntimeBackend;
use std::collections::HashMap;

fn main() {
    let mut variables = HashMap::new();
    for (key, value) in std::env::vars() {
        variables.insert(key, value);
    }
    let config = match RuntimeConfig::from_env_map(&variables) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("config error: {error}");
            std::process::exit(1);
        }
    };
    let workspace = std::path::PathBuf::from("/tmp/dilu-smoke-repo");
    let mut backend = match RuntimeBackend::new(&config, workspace) {
        Ok(backend) => backend,
        Err(error) => {
            eprintln!("backend init failed: {error:?}");
            std::process::exit(1);
        }
    };
    println!("provider={:?}", config.provider_id());
    // 无头专用入口（headless-runner）：执行类动作 fail-closed 立即拒绝，
    // 不经交互审批网关（ad15d62 收敛遗留回补：旧例走 respond 交互路径）。
    match backend
        .respond_headless("Fix the bug in calc.py: add() must return the sum of a and b. Read the file first, then edit it.".to_owned())
    {
        Ok(reply) => println!("REPLY: {reply}"),
        Err(error) => {
            eprintln!("respond failed: {error:?}");
            std::process::exit(1);
        }
    }
}
