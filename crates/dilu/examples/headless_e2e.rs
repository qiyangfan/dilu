//! 无头端到端冒烟：真实仓库任务（修复 calc.py），走 RuntimeBackend 完整链路。
use dilu::config::RuntimeConfig;
use dilu::runtime::RuntimeBackend;
use dilu::tui::ConversationBackend;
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
    match backend
        .respond("Fix the bug in calc.py: add() must return the sum of a and b. Read the file first, then edit it.".to_owned())
    {
        Ok(reply) => println!("REPLY: {reply}"),
        Err(error) => {
            eprintln!("respond failed: {error:?}");
            std::process::exit(1);
        }
    }
}
