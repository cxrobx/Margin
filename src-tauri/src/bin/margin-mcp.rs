//! Margin's MCP server and command-line helpers, bundled as
//! `Contents/MacOS/margin-mcp`. Reads and writes the same notebook as the app
//! (`MARGIN_DATA_DIR` applies here too), and runs while the app is closed.
//!
//! - `margin-mcp` serves MCP over stdio:
//!   `claude mcp add --scope user margin -- "/Applications/Margin Notes.app/Contents/MacOS/margin-mcp"`
//! - `margin-mcp --http PORT` (or `MARGIN_MCP_HTTP_PORT`) serves streamable HTTP
//!   at `http://127.0.0.1:PORT/mcp`, so one long-lived process serves every
//!   session. Loopback only; rmcp refuses a non-loopback `Host`, so a web page
//!   can't reach it by DNS rebinding.
//! - `margin-mcp capture` saves stdin to the Inbox and prints
//!   `{"title","url","demoMode"}`: the Alfred workflow's back end.

use margin_lib::mcp::{http_port, MarginMcp};
use margin_lib::store::{default_data_dir, Store};
use rmcp::transport::streamable_http_server::{session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{transport::stdio, ServiceExt};
use std::io::Read;
use std::sync::Arc;

async fn serve_http(port: u16, server: MarginMcp) -> Result<(), Box<dyn std::error::Error>> {
    // A browser page may only reach this server from the server's own origin,
    // as with the Node server; rebinding a foreign name fails the Host check.
    let config = StreamableHttpServerConfig::default()
        .with_allowed_hosts([format!("127.0.0.1:{port}"), format!("localhost:{port}"), "127.0.0.1".into(), "localhost".into()])
        .with_allowed_origins([format!("http://127.0.0.1:{port}"), format!("http://localhost:{port}")]);
    let stop = config.cancellation_token.clone();
    let service = StreamableHttpService::new(move || Ok(server.session()), Arc::new(LocalSessionManager::default()), config);
    let app = axum::Router::new().nest_service("/mcp", service);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    eprintln!("margin-mcp: listening on http://127.0.0.1:{port}/mcp");
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            stop.cancel();
        })
        .await?;
    Ok(())
}

fn capture(store: &Store) -> Result<String, String> {
    let mut body = String::new();
    std::io::stdin().take(1_000_001).read_to_string(&mut body).map_err(|e| e.to_string())?;
    if body.len() > 1_000_000 {
        return Err("Capture up to 1 MB of text.".into());
    }
    if body.trim().is_empty() {
        return Err("The clipboard is empty. Type n followed by your note, or copy some text first.".into());
    }
    let heading = regex::Regex::new(r"^#{1,6}\s+").unwrap();
    let title = body.lines().find(|l| !l.trim().is_empty()).map(|l| margin_lib::model::slice16(&heading.replace(l.trim(), ""), 200)).filter(|t| !t.is_empty()).unwrap_or_else(|| "Quick capture".into());
    let note = store.create(&serde_json::json!({ "title": title, "body": body, "folderId": "inbox", "source": "Alfred" })).map_err(|e| e.message)?;
    let demo = store.read().map_err(|e| e.message)?.demo.is_some();
    Ok(serde_json::json!({ "title": note.title, "url": margin_lib::links::note_link(&note.id)?, "demoMode": demo }).to_string())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let store = match Store::open(default_data_dir()) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    if args.first().map(String::as_str) == Some("capture") {
        match capture(&store) {
            Ok(out) => print!("{out}"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return Ok(());
    }
    let server = MarginMcp::new(store);
    match http_port(&args, std::env::var("MARGIN_MCP_HTTP_PORT").ok()) {
        Ok(Some(port)) => return serve_http(port, server).await,
        Ok(None) => {}
        Err(e) => {
            eprintln!("margin-mcp: {e}");
            std::process::exit(2);
        }
    }
    // stdout is the protocol; anything for a person goes to stderr.
    let service = server.serve(stdio()).await.inspect_err(|e| eprintln!("margin-mcp: {e:?}"))?;
    service.waiting().await?;
    Ok(())
}
