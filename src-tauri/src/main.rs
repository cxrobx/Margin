// Prevents an extra console window on Windows in release.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

/// Margin 0.1.x ran its MCP server and Alfred capture as Electron-as-Node:
/// `Margin Notes <app>/server/index.mjs [--http PORT]` or `.../scripts/capture.mjs`
/// with ELECTRON_RUN_AS_NODE=1. Assistant registrations, LaunchAgents and old
/// Alfred workflows still call it that way after an update, so hand those to
/// the bundled margin-mcp instead of opening the panel.
fn legacy_node_call() -> Option<Vec<String>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let script = args.first()?;
    let electron = std::env::var_os("ELECTRON_RUN_AS_NODE").is_some();
    if script.ends_with("server/index.mjs") && electron {
        return Some(args[1..].to_vec());
    }
    if script.ends_with("scripts/capture.mjs") && electron {
        return Some(vec!["capture".into()]);
    }
    None
}

fn main() {
    if let Some(args) = legacy_node_call() {
        use std::os::unix::process::CommandExt;
        let mcp = std::env::current_exe().expect("own path").with_file_name("margin-mcp");
        let error = std::process::Command::new(mcp).args(args).env_remove("ELECTRON_RUN_AS_NODE").exec();
        eprintln!("margin: could not start margin-mcp: {error}");
        std::process::exit(1);
    }
    margin_lib::run()
}
