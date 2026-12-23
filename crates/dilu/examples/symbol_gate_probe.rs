//! ADR-0014 M1 退出判据真机探针：样例仓库 find_definition 命中 +
//! 杀掉 LSP 进程后 definition 仍可用（降级路径）。
//! 用法：cargo run -p dilu --example symbol_gate_probe -- <workspace> <相对文件> <符号>
//! 可选：DILU_LSP_SERVER=<命令行> 开启 LSP；配合 `kill` 触发降级。

use dilu::config::RuntimeConfig;
use dilu::runtime::RuntimeBackend;
use dilu::tui::ConversationBackend;
use std::collections::HashMap;
use std::path::PathBuf;

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(workspace) = args.next() else {
        eprintln!("usage: symbol_gate_probe <workspace> <rel-file> <symbol>");
        std::process::exit(2);
    };
    let Some(rel_file) = args.next() else {
        eprintln!("usage: symbol_gate_probe <workspace> <rel-file> <symbol>");
        std::process::exit(2);
    };
    let Some(symbol) = args.next() else {
        eprintln!("usage: symbol_gate_probe <workspace> <rel-file> <symbol>");
        std::process::exit(2);
    };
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
    let mut backend = match RuntimeBackend::new(&config, PathBuf::from(&workspace)) {
        Ok(backend) => backend,
        Err(error) => {
            eprintln!("backend init failed: {error:?}");
            std::process::exit(1);
        }
    };
    let prompt = format!(
        "Use the find_definition tool to locate the definition of `{symbol}` in {rel_file}. \
         Reply with the file, line and kind only."
    );
    match backend.respond(prompt) {
        Ok(reply) => println!("REPLY: {reply}"),
        Err(error) => {
            eprintln!("respond failed: {error:?}");
            std::process::exit(1);
        }
    }
}
