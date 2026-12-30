use std::collections::HashMap;
use std::error::Error;
use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;

use dilu::config::RuntimeConfig;
use dilu::runtime::RuntimeBackend;
use dilu::tui::{BackendError, TuiPreferences, run_tui_with_preferences};

/// 环境变量快照（C18 单源）：main/run/tool-docs 三处入口共用同一收集
/// 规则——仅收 UTF-8 可无损转换的键值（OsString 非法字节直接丢弃）。
fn environment_variables() -> HashMap<String, String> {
    std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect()
}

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
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let mut config_path: Option<PathBuf> = None;
    let mut lang_override: Option<String> = None;
    let mut status_override: Option<String> = None;
    let mut index = 0;
    while index < raw_args.len() {
        match raw_args[index].as_str() {
            "--config" => {
                let value = raw_args.get(index + 1).ok_or("--config requires a path")?;
                config_path = Some(PathBuf::from(value));
                index += 2;
            }
            "--lang" => {
                let value = raw_args.get(index + 1).ok_or("--lang requires zh or en")?;
                if value != "zh" && value != "en" {
                    return Err(format!("invalid --lang value: {value} (expected zh or en)").into());
                }
                lang_override = Some(value.clone());
                index += 2;
            }
            "--status" => {
                let value = raw_args.get(index + 1).ok_or("--status requires a mode")?;
                if !matches!(value.as_str(), "full" | "compact" | "minimal") {
                    return Err(format!(
                        "invalid --status value: {value} (expected full, compact, or minimal)"
                    )
                    .into());
                }
                status_override = Some(value.clone());
                index += 2;
            }
            _ => break,
        }
    }
    let args = raw_args[index..].to_vec();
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
    // `dilu run`（headless-runner D0）：显式子命令进入单次运行；无子命令仍进 TUI。
    if args.first().map(String::as_str) == Some("run") {
        return run_command(&args[1..], config_path.as_deref());
    }
    if !args.is_empty() {
        return Err(format!("unknown argument: {}", args[0]).into());
    }

    let config = load_config(config_path.as_deref(), false)?;
    let workspace = std::env::current_dir()?;
    let (backend, mcp_warnings) = RuntimeBackend::new_with_mcp(&config, workspace)?;
    for warning in &mcp_warnings {
        // MCP 是增强面：连接失败不阻断启动，只提示（mcp-client D6）。
        eprintln!("dilu: warning: {warning}");
    }
    let language = lang_override.as_deref().or(config.tui_language());
    let status_mode = status_override.as_deref().or(config.tui_status_mode());
    run_tui_with_preferences(backend, TuiPreferences::from_config(language, status_mode))?;
    Ok(())
}

fn load_config(
    path: Option<&std::path::Path>,
    optional_credentials: bool,
) -> Result<RuntimeConfig, Box<dyn Error>> {
    let environment = environment_variables();
    let config = match path {
        Some(path) => RuntimeConfig::load_from_path(path, &environment, optional_credentials)?,
        None => RuntimeConfig::load_default(&environment, optional_credentials)?,
    };
    Ok(config)
}

/// `dilu run` 的参数（headless-runner 1.3）：标准库手写解析。
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct RunOptions {
    format: RunFormat,
    session_file: Option<PathBuf>,
    prompt: Option<String>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum RunFormat {
    Text,
    Jsonl,
}

#[derive(Debug)]
pub(crate) enum RunOptionsError {
    UnknownOption(String),
    InvalidFormat(String),
    UnexpectedPositional(String),
}

impl std::fmt::Display for RunOptionsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownOption(option) => write!(formatter, "unknown option: {option}"),
            Self::InvalidFormat(value) => {
                write!(
                    formatter,
                    "invalid --format value: {value} (expected text or jsonl)"
                )
            }
            Self::UnexpectedPositional(value) => {
                write!(formatter, "unexpected extra positional argument: {value}")
            }
        }
    }
}

/// 解析 `dilu run` 参数：`--format text|jsonl`、`--session-file PATH` 与可选
/// 位置提示词（headless-runner 1.3；D0 不引入 CLI 依赖）。
pub(crate) fn parse_run_options(args: &[String]) -> Result<RunOptions, RunOptionsError> {
    let mut options = RunOptions {
        format: RunFormat::Text,
        session_file: None,
        prompt: None,
    };
    let mut positionals = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let argument = args[index].as_str();
        match argument {
            "--format" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| RunOptionsError::UnknownOption(argument.to_owned()))?;
                options.format = match value.as_str() {
                    "text" => RunFormat::Text,
                    "jsonl" => RunFormat::Jsonl,
                    other => return Err(RunOptionsError::InvalidFormat(other.to_owned())),
                };
                index += 2;
            }
            "--session-file" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| RunOptionsError::UnknownOption(argument.to_owned()))?;
                options.session_file = Some(PathBuf::from(value));
                index += 2;
            }
            _ if argument.starts_with("--") => {
                return Err(RunOptionsError::UnknownOption(argument.to_owned()));
            }
            _ => {
                positionals.push(argument.to_owned());
                index += 1;
            }
        }
    }
    let mut positionals = positionals.into_iter();
    options.prompt = positionals.next();
    if let Some(extra) = positionals.next() {
        return Err(RunOptionsError::UnexpectedPositional(extra));
    }
    Ok(options)
}

/// 读取运行提示词（headless-runner D2）：位置参数优先；否则非终端 stdin 读到
/// EOF；终端 stdin 缺提示词与空提示词都报用法错误。
pub(crate) fn read_prompt(options: &RunOptions) -> Result<String, String> {
    if let Some(prompt) = options.prompt.as_ref() {
        let prompt = prompt.clone();
        return if prompt.trim().is_empty() {
            Err("empty prompt".to_owned())
        } else {
            Ok(prompt)
        };
    }
    if std::io::stdin().is_terminal() {
        return Err("no prompt given; pass PROMPT or pipe text via stdin".to_owned());
    }
    let mut prompt = String::new();
    std::io::stdin()
        .read_to_string(&mut prompt)
        .map_err(|error| format!("failed to read stdin: {error}"))?;
    if prompt.trim().is_empty() {
        return Err("empty prompt".to_owned());
    }
    Ok(prompt)
}

/// JSONL 事件输出缝（headless-runner D3/3.3）：把 lifecycle 摘要包装成
/// `{"schema_version":1,"type":"lifecycle","event":...}` 写 stdout。
struct JsonlEventForwarder {
    output_failed: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

fn jsonl_event_line(event: &dilu_core::events::LifecycleEvent) -> serde_json::Value {
    serde_json::json!({
        "schema_version": 1,
        "type": "lifecycle",
        "event": event.to_json(),
    })
}

impl dilu_core::events::EventSubscriber for JsonlEventForwarder {
    fn on_event(&self, event: &dilu_core::events::LifecycleEvent) {
        let result = write_jsonl_line(&jsonl_event_line(event));
        if result.is_err() {
            self.output_failed
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

fn write_jsonl_line(value: &serde_json::Value) -> std::io::Result<()> {
    let stdout = std::io::stdout();
    write_jsonl_line_to(&mut stdout.lock(), value)
}

fn write_jsonl_line_to(writer: &mut impl Write, value: &serde_json::Value) -> std::io::Result<()> {
    writeln!(writer, "{value}")?;
    writer.flush()
}

/// `dilu run`：单次运行入口（headless-runner 2.1–3.3）。与 TUI 完全同一装配
/// （RuntimeConfig / RuntimeBackend::new_with_mcp）；无审批消费者时 Ask 类动作
/// 由 AgentLoop fail closed 立即拒绝并记审计。
fn run_command(
    args: &[String],
    config_path: Option<&std::path::Path>,
) -> Result<(), Box<dyn Error>> {
    let options = match parse_run_options(args) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("dilu run: {error}");
            eprintln!("usage: dilu run [--format text|jsonl] [--session-file PATH] [PROMPT]");
            std::process::exit(2);
        }
    };
    let prompt = match read_prompt(&options) {
        Ok(prompt) => prompt,
        Err(message) => {
            eprintln!("dilu run: {message}");
            std::process::exit(2);
        }
    };

    let config = load_config(config_path, false)?;
    let config = match options.session_file.as_ref() {
        Some(path) => config.with_session_file(Some(path.clone())),
        None => config,
    };
    let workspace = std::env::current_dir()?;
    // 装配失败发生在事件流开始前（D3）：错误走 stderr、非零退出。
    let (mut backend, mcp_warnings) = match RuntimeBackend::new_with_mcp(&config, workspace) {
        Ok(pair) => pair,
        Err(error) => {
            eprintln!("dilu run: {error}");
            std::process::exit(1);
        }
    };
    for warning in &mcp_warnings {
        eprintln!("dilu: warning: {warning}");
    }

    match options.format {
        RunFormat::Text => match backend.respond_headless(prompt) {
            Ok(answer) => {
                println!("{answer}");
                Ok(())
            }
            Err(BackendError::ContextOverflow(text)) => {
                eprintln!("dilu run: {text}");
                std::process::exit(1);
            }
            Err(_) => {
                eprintln!("dilu run: agent run failed");
                std::process::exit(1);
            }
        },
        RunFormat::Jsonl => {
            write_jsonl_line(&serde_json::json!({
                "schema_version": 1,
                "type": "run.started",
            }))?;
            let output_failed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            backend = backend.with_headless_event_sink(std::sync::Arc::new(JsonlEventForwarder {
                output_failed: std::sync::Arc::clone(&output_failed),
            }));
            let result = backend.respond_headless(prompt);
            if output_failed.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(std::io::Error::other("failed to write JSONL event stream").into());
            }
            match result {
                Ok(answer) => {
                    write_jsonl_line(&serde_json::json!({
                        "schema_version": 1,
                        "type": "run.completed",
                        "response": answer,
                    }))?;
                    Ok(())
                }
                Err(BackendError::ContextOverflow(text)) => {
                    // run.failed 不复制 provider/工具错误原文（D3）；守护超限是
                    // 用户输入自身问题，文本照 design D4 展示；诊断走 stderr。
                    write_jsonl_line(&serde_json::json!({
                        "schema_version": 1,
                        "type": "run.failed",
                    }))?;
                    eprintln!("dilu run: {text}");
                    std::process::exit(1);
                }
                Err(_) => {
                    // run.failed 不复制 provider/工具错误原文（D3）；诊断走 stderr。
                    write_jsonl_line(&serde_json::json!({
                        "schema_version": 1,
                        "type": "run.failed",
                    }))?;
                    eprintln!("dilu run: agent run failed");
                    std::process::exit(1);
                }
            }
        }
    }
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
/// 门禁剥离开发者的 `DILU_*` 设置与凭据，再显式选择内部 provider；不发起模型请求。
fn tool_docs_command(action: Option<&str>) -> Result<(), Box<dyn Error>> {
    const DOCS_PATH: &str = "docs/tools.md";
    let workspace = std::env::current_dir()?;
    // 门禁只看规范默认面，不读取用户配置文件或凭据环境变量。
    let config = RuntimeConfig::tool_docs()?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "closed output",
            ))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "closed output",
            ))
        }
    }

    #[test]
    fn jsonl_lifecycle_line_keeps_schema_and_carries_optional_usage_summary_only()
    -> Result<(), Box<dyn std::error::Error>> {
        let summary = dilu_core::usage::UsageSummary::from_token_usage(
            &dilu_core::TokenUsage {
                input_tokens: 200,
                output_tokens: 50,
                cache_read_tokens: Some(80),
                cache_creation_tokens: None,
                cache_write_1h_tokens: None,
                reasoning_tokens: Some(10),
                reported_cost_microusd: None,
            },
            &dilu_core::ModelMetadata::default(),
            1000,
        )
        .ok_or("summary")?;
        let event = dilu_core::events::LifecycleEvent::provider_completed(
            "provider.openai",
            "gpt-5",
            1000,
            Some(summary),
        );
        let line = jsonl_event_line(&event);
        assert_eq!(line["schema_version"], 1);
        assert_eq!(line["type"], "lifecycle");
        assert_eq!(line["event"]["event"], "provider_completed");
        assert_eq!(line["event"]["provider_id"], "provider.openai");
        assert_eq!(line["event"]["usage_summary"]["total_tokens"], 250);
        assert_eq!(line["event"]["usage_summary"]["cache_read_tokens"], 80);
        assert_eq!(line["event"]["usage_summary"]["reasoning_tokens"], 10);
        assert!(
            line["event"]["usage_summary"]
                .get("cache_write_tokens")
                .is_none()
        );
        assert!(line["event"].get("prompt").is_none());
        assert!(line["event"].get("response").is_none());
        assert!(line["event"].get("tool_calls").is_none());

        let unknown = jsonl_event_line(&dilu_core::events::LifecycleEvent::provider_completed(
            "provider.openai",
            "gpt-5",
            10,
            None,
        ));
        assert!(unknown["event"].get("usage_summary").is_none());
        Ok(())
    }

    #[test]
    fn jsonl_optional_cost_summary_keeps_schema_and_never_adds_payloads()
    -> Result<(), Box<dyn std::error::Error>> {
        let summary = dilu_core::usage::UsageSummary::from_token_usage(
            &dilu_core::TokenUsage {
                input_tokens: 1_000_000,
                output_tokens: 0,
                ..dilu_core::TokenUsage::default()
            },
            &dilu_core::ModelMetadata::default(),
            1000,
        )
        .ok_or("summary")?
        .with_cost(Some(dilu_core::usage::CostSummary {
            amount_microusd: 3_000_000,
            currency: "USD".to_owned(),
            kind: dilu_core::usage::CostKind::LocalEstimate,
            source: "https://platform.claude.com/docs/en/about-claude/pricing".to_owned(),
            verified_at: Some("2026-12-29".to_owned()),
            conditions: vec![
                "service_tier:standard".to_owned(),
                "input_tier:standard".to_owned(),
            ],
        }));
        let event = dilu_core::events::LifecycleEvent::provider_completed(
            "provider.anthropic",
            "claude-sonnet-4-5-20250929",
            1000,
            Some(summary),
        );
        let line = jsonl_event_line(&event);
        assert_eq!(line["schema_version"], 1);
        assert_eq!(line["type"], "lifecycle");
        assert_eq!(line["event"]["event"], "provider_completed");
        assert_eq!(line["event"]["provider_id"], "provider.anthropic");
        assert_eq!(line["event"]["model"], "claude-sonnet-4-5-20250929");
        assert_eq!(line["event"]["duration_ms"], 1000);
        let cost = &line["event"]["usage_summary"]["cost_summary"];
        assert_eq!(cost["amount_microusd"], 3_000_000);
        assert_eq!(cost["currency"], "USD");
        assert_eq!(cost["kind"], "local_estimate");
        assert_eq!(cost["verified_at"], "2026-12-29");
        assert_eq!(
            cost["source"],
            "https://platform.claude.com/docs/en/about-claude/pricing"
        );
        let serialized = line.to_string();
        for forbidden in ["prompt", "response", "api_key", "sk-", "authorization"] {
            assert!(!serialized.contains(forbidden));
        }

        let unknown = jsonl_event_line(&dilu_core::events::LifecycleEvent::provider_completed(
            "provider.anthropic",
            "claude-sonnet-4-5-20250929",
            1000,
            dilu_core::usage::UsageSummary::from_token_usage(
                &dilu_core::TokenUsage {
                    input_tokens: 10,
                    output_tokens: 1,
                    ..dilu_core::TokenUsage::default()
                },
                &dilu_core::ModelMetadata::default(),
                1000,
            ),
        ));
        assert!(
            unknown["event"]["usage_summary"]
                .get("cost_summary")
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn text_run_format_is_the_default_and_jsonl_only_changes_format() {
        let defaults = match parse_run_options(&args(&["answer me"])) {
            Ok(options) => options,
            Err(error) => panic!("unexpected parse error: {error}"),
        };
        assert_eq!(defaults.format, RunFormat::Text);
        let jsonl = match parse_run_options(&args(&["--format", "jsonl", "answer me"])) {
            Ok(options) => options,
            Err(error) => panic!("unexpected parse error: {error}"),
        };
        assert_eq!(jsonl.format, RunFormat::Jsonl);
        assert_eq!(jsonl.prompt.as_deref(), Some("answer me"));
    }

    #[test]
    fn jsonl_writer_propagates_closed_output() {
        let result = write_jsonl_line_to(&mut FailingWriter, &serde_json::json!({"type": "test"}));
        assert!(matches!(
            result,
            Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe
        ));
    }

    /// 位置参数与开关混排、格式解析（headless-runner 1.1）。
    #[test]
    fn parses_positional_format_and_session_file() {
        let options = match parse_run_options(&args(&[
            "--session-file",
            "sessions/x.jsonl",
            "do the task",
            "--format",
            "jsonl",
        ])) {
            Ok(options) => options,
            Err(error) => panic!("parse failed: {error}"),
        };
        assert_eq!(options.format, RunFormat::Jsonl);
        assert_eq!(
            options.session_file,
            Some(PathBuf::from("sessions/x.jsonl"))
        );
        assert_eq!(options.prompt.as_deref(), Some("do the task"));
    }

    /// 缺省格式是 text，无提示词也是合法参数组合（stdin 路径）。
    #[test]
    fn defaults_to_text_and_allows_missing_prompt() {
        let options = match parse_run_options(&args(&[])) {
            Ok(options) => options,
            Err(error) => panic!("parse failed: {error}"),
        };
        assert_eq!(options.format, RunFormat::Text);
        assert_eq!(options.session_file, None);
        assert_eq!(options.prompt, None);
    }

    /// 未知选项与非法格式值拒绝（headless-runner 1.1 格式错误）。
    #[test]
    fn rejects_unknown_option_and_bad_format() {
        let error = match parse_run_options(&args(&["--yolo"])) {
            Ok(options) => panic!("unexpected ok: {options:?}"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("--yolo"), "got: {error}");
        let error = match parse_run_options(&args(&["--format", "xml"])) {
            Ok(options) => panic!("unexpected ok: {options:?}"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("xml"), "got: {error}");
    }

    /// 多个位置参数拒绝（headless-runner 1.1）。
    #[test]
    fn rejects_extra_positionals() {
        let error = match parse_run_options(&args(&["one", "two"])) {
            Ok(options) => panic!("unexpected ok: {options:?}"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("two"), "got: {error}");
    }

    /// 空提示词（纯空白）拒绝（headless-runner 1.1 空提示词）。
    #[test]
    fn rejects_empty_positional_prompt() {
        let options = match parse_run_options(&args(&["   "])) {
            Ok(options) => options,
            Err(error) => panic!("parse failed: {error}"),
        };
        let error = match read_prompt(&options) {
            Ok(prompt) => panic!("unexpected prompt: {prompt}"),
            Err(message) => message,
        };
        assert_eq!(error, "empty prompt");
    }

    /// --session-file 覆盖配置文件里的 session_file（headless-runner 4.2 优先级）。
    #[test]
    fn with_session_file_overrides_env_value() -> Result<(), Box<dyn std::error::Error>> {
        let variables = HashMap::from([
            ("protocol".to_owned(), "gemini".to_owned()),
            ("GEMINI_API_KEY".to_owned(), "test-key".to_owned()),
            ("session_file".to_owned(), "env/default.jsonl".to_owned()),
        ]);
        let config = RuntimeConfig::from_config_values(&variables, false)?;
        assert_eq!(
            config.session_file(),
            Some(std::path::Path::new("env/default.jsonl"))
        );
        let overridden = config.with_session_file(Some(PathBuf::from("cli/explicit.jsonl")));
        assert_eq!(
            overridden.session_file(),
            Some(std::path::Path::new("cli/explicit.jsonl"))
        );
        Ok(())
    }

    /// 未提供 --session-file 时保持 env 值（headless-runner 4.2 缺省路径）。
    #[test]
    fn without_session_file_keeps_env_value() -> Result<(), Box<dyn std::error::Error>> {
        let variables = HashMap::from([
            ("protocol".to_owned(), "gemini".to_owned()),
            ("GEMINI_API_KEY".to_owned(), "test-key".to_owned()),
            ("session_file".to_owned(), "env/default.jsonl".to_owned()),
        ]);
        let config = RuntimeConfig::from_config_values(&variables, false)?;
        assert_eq!(
            config.session_file(),
            Some(std::path::Path::new("env/default.jsonl"))
        );
        Ok(())
    }
}
