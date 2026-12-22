use std::collections::HashMap;
use std::error::Error;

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
    let variables: HashMap<String, String> = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    let config = RuntimeConfig::from_env_map(&variables)?;
    let workspace = std::env::current_dir()?;
    let backend = RuntimeBackend::new(&config, workspace)?;
    run_tui(backend)?;
    Ok(())
}
