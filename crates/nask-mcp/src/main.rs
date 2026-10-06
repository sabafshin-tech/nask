// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! nask-mcp binary — run the MCP server over stdio (default) or
//! streamable HTTP (`--http`).
//!
//! Layering: this binary IS the MCP server; `nask mcp` execs it
//! in place so clients keep one command while the CLI stays free of the
//! rmcp/tokio server stack. Stdio contract: newline-delimited JSON-RPC
//! frames on stdout exclusively — all logs go to stderr.

use std::net::IpAddr;
use std::process::ExitCode;

use clap::Parser;
use tracing_subscriber::EnvFilter;

/// Nask MCP server — serves a nask vault over stdio (default) or
/// streamable HTTP.
///
/// HTTP mode binds loopback by default; binding any other address
/// requires explicit host and origin allowlists. Run one server per
/// vault; stop it with Ctrl-C.
#[derive(Parser)]
#[command(name = "nask-mcp", version)]
struct Args {
    /// Serve over streamable HTTP instead of stdio.
    #[arg(long)]
    http: bool,
    /// Address to bind in HTTP mode.
    #[arg(
        long,
        value_name = "ADDR",
        default_value_t = nask_mcp::HTTP_DEFAULT_BIND,
        requires = "http"
    )]
    bind: IpAddr,
    /// Port to bind in HTTP mode.
    #[arg(
        long,
        value_name = "N",
        default_value_t = nask_mcp::HTTP_DEFAULT_PORT,
        requires = "http"
    )]
    port: u16,
    /// Additional allowed Host values for HTTP mode, comma-separated
    /// (for example `myhost:8300`); the loopback defaults stay allowed.
    #[arg(long, value_name = "LIST", value_delimiter = ',', requires = "http")]
    allowed_hosts: Vec<String>,
    /// Allowed browser Origin values for HTTP mode, comma-separated
    /// (for example `http://myhost:8300`); setting any enables Origin
    /// validation for requests that carry one.
    #[arg(long, value_name = "LIST", value_delimiter = ',', requires = "http")]
    allowed_origins: Vec<String>,
}

#[tokio::main]
async fn main() -> ExitCode {
    // Mirror the CLI's subscriber setup: stderr writer, NO_COLOR honored,
    // RUST_LOG with a `warn` default filter.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(std::env::var_os("NO_COLOR").is_none())
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()))
        .init();

    match run(Args::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // The nask exit-code map: every error class exits 2.
            eprintln!("Error: {error:?}");
            ExitCode::from(2)
        }
    }
}

/// Run the selected transport.
async fn run(args: Args) -> anyhow::Result<()> {
    if !args.http {
        return nask_mcp::run_stdio_async().await;
    }
    #[cfg(feature = "http")]
    {
        run_http(args).await
    }
    #[cfg(not(feature = "http"))]
    {
        anyhow::bail!(
            "this build has no HTTP transport — rebuild nask-mcp with `--features http` \
             to serve MCP over streamable HTTP"
        )
    }
}

/// Serve the vault over streamable HTTP.
#[cfg(feature = "http")]
async fn run_http(args: Args) -> anyhow::Result<()> {
    let server = nask_mcp::NaskServer::new()?;
    let options = nask_mcp::http::HttpOptions {
        bind: args.bind,
        port: args.port,
        allowed_hosts: args.allowed_hosts,
        allowed_origins: args.allowed_origins,
    };
    nask_mcp::http::serve_http(server, &options).await
}
