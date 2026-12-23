use std::collections::HashMap;
use std::error::Error;
use std::path::PathBuf;

use dilu::config::RuntimeConfig;
use dilu::runtime::RuntimeBackend;
use dilu::tui::run_tui;

fn main() {
    if let Err(error) = run() {
        eprintln!("dilu: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    // Linux 沙箱 helper 隐藏模式（ADR-0020）：launcher spawn 自身并传请求于
    // stdin；此分支不进 TUI，装配失败即非零退出（fail closed）。
    // 用 args_os 判断，路径含非 UTF-8 字节也能正确分发。
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == dilu_sandbox::HELPER_ARG)
    {
        dilu_sandbox::helper::run_helper();
    }
    // tool-docs 门禁双命令（ADR-0016 决策 2）：文档漂移即红，不进 TUI。
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("tool-docs") {
        return tool_docs_command(args.get(1).map(String::as_str));
    }
    // 版本查询与自升级（release-selfupdate）：都在 TUI 之外，不碰会话与工作区。
    if args.first().map(String::as_str) == Some("version")
        || args.first().map(String::as_str) == Some("--version")
    {
        println!("dilu {}", dilu::harness_version());
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("update") {
        return update_command();
    }

    let variables: HashMap<String, String> = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    let config = RuntimeConfig::from_env_map(&variables)?;
    let workspace = std::env::current_dir()?;
    let (backend, mcp_warnings) = RuntimeBackend::new_with_mcp(
        &config,
        workspace,
        variables
            .get(dilu::instructions_compat::DILU_COMPAT_CLAUDE_ENV)
            .map(String::as_str),
    )?;
    for warning in &mcp_warnings {
        // MCP 是增强面：连接失败不阻断启动，只提示（mcp-client D6）。
        eprintln!("dilu: warning: {warning}");
    }
    run_tui(backend)?;
    Ok(())
}

/// `dilu update`：GitHub Releases 最新产物校验后原子替换（release-selfupdate）。
fn update_command() -> Result<(), Box<dyn Error>> {
    let current = dilu::selfupdate::current_exe_path()?;
    let runner = dilu::selfupdate::ureq_runner();
    match dilu::selfupdate::run_update(&runner, &current) {
        Ok(version) => {
            println!("updated to {version}");
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

/// `dilu tool-docs generate|check`：门禁双命令。注册表与用户默认工具面同源
/// （build_registry，MCP 关闭态——外部定义非编译期事实，见 proposal Non-goals）。
fn tool_docs_command(action: Option<&str>) -> Result<(), Box<dyn Error>> {
    const DOCS_PATH: &str = "docs/tools.md";
    let workspace = std::env::current_dir()?;
    // 门禁必须看规范默认面：剥离面开关（DILU_CONTEXT_TOOLS / DILU_CODE_MODE /
    // DILU_PROVIDER 等）与凭据，避免开发者本机环境误红/污染入库产物（评审 F2）；
    // provider 缺 key 在 build_registry 内降级跳过（评审 F1，不产出定义）。
    let variables: HashMap<String, String> = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(name, _)| !name.starts_with("DILU_") && !name.ends_with("_API_KEY"))
        .collect();
    let config = RuntimeConfig::from_env_map_opt(&variables, true)?;
    let registry = config.build_registry(&workspace)?;
    let generated = dilu_core::docs_gen::generate_tool_docs(&registry);
    match action {
        Some("generate") => {
            let path = PathBuf::from(DOCS_PATH);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, generated)?;
            println!("tool docs written to {DOCS_PATH}");
            Ok(())
        }
        Some("check") => {
            let on_disk = std::fs::read_to_string(DOCS_PATH).map_err(|_| {
                dilu_core::docs_gen::DocsDrift { tool: None }.to_string()
                    + format!(" (missing {DOCS_PATH}; run `dilu tool-docs generate`)").as_str()
            })?;
            dilu_core::docs_gen::check_tool_docs(&registry, &on_disk)
                .map_err(std::convert::Into::into)
        }
        _ => Err("usage: dilu tool-docs <generate|check>".into()),
    }
}
