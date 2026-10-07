// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Native streamable-HTTP transport for the MCP server.
//!
//! The rmcp streamable-http service is a plain `tower::Service`: the
//! listener, the bind address, and the security posture are ours. Three
//! rules this module exists to hold:
//!
//! 1. **One shared server instance.** The 2026-07-28 stateless path calls
//!    the service factory per request. A factory that constructs a fresh
//!    `NaskServer` per call gives every request its own locks and caches —
//!    cross-request mutation serialization collapses and every request
//!    re-pays startup. The factory clones ONE instance built at startup;
//!    the private `shared_factory` is its single construction site.
//! 2. **Origin/CSRF allowlist.** rmcp validates the `Origin` header only
//!    when the allowlist is non-empty; binding a non-loopback address
//!    without an explicit host/origin allowlist is refused before the
//!    socket opens ([`validate_bind_policy`]).
//! 3. **Loopback by default.** The default bind is `127.0.0.1`; LAN and
//!    public exposure are reverse-proxy and tunnel stories, documented in
//!    the README.
//!
//! The default stdio transport is untouched — this module is compiled
//! only with the `http` cargo feature.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use anyhow::Context as _;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use tokio::net::TcpListener;

use crate::{HTTP_DEFAULT_BIND, HTTP_DEFAULT_PORT, NaskServer};

/// Options for the native HTTP transport.
#[derive(Debug, Clone)]
pub struct HttpOptions {
    /// Address to bind.
    pub bind: IpAddr,
    /// Port to bind.
    pub port: u16,
    /// Additional allowed `Host` values; the loopback defaults stay
    /// allowed. Entries follow the explicit-port or `:*` semantics.
    pub allowed_hosts: Vec<String>,
    /// Allowed browser `Origin` values; a non-empty list enables Origin
    /// validation (requests without an `Origin` header still pass).
    pub allowed_origins: Vec<String>,
}

impl Default for HttpOptions {
    fn default() -> Self {
        Self {
            bind: HTTP_DEFAULT_BIND,
            port: HTTP_DEFAULT_PORT,
            allowed_hosts: Vec::new(),
            allowed_origins: Vec::new(),
        }
    }
}

/// The refusal for an unsafe bind/allowlist combination.
#[derive(Debug, thiserror::Error)]
pub enum HttpConfigError {
    /// A non-loopback bind without an explicit host/origin allowlist.
    #[error(
        "refusing to bind {bind}: a non-loopback address needs an explicit allowlist — \
         pass --allowed-hosts <host[:port],...> and --allowed-origins <scheme://host[:port],...> \
         (for example --allowed-hosts myhost:8300 --allowed-origins http://myhost:8300), \
         or keep the loopback default and put a reverse proxy in front"
    )]
    NonLoopbackWithoutAllowlist {
        /// The refused bind address.
        bind: IpAddr,
    },
}

/// Validate the bind/allowlist policy: a non-loopback bind requires an
/// explicit `Host` AND `Origin` allowlist, refused before the socket
/// opens. Loopback binds need neither (the loopback defaults apply).
///
/// # Errors
///
/// [`HttpConfigError::NonLoopbackWithoutAllowlist`] when `bind` is not a
/// loopback address and either allowlist is empty.
pub const fn validate_bind_policy(
    bind: IpAddr,
    allowed_hosts: &[String],
    allowed_origins: &[String],
) -> Result<(), HttpConfigError> {
    if bind.is_loopback() {
        return Ok(());
    }
    // The Host allowlist is the DNS-rebinding guard and the Origin
    // allowlist is the CSRF guard: a non-loopback bind needs both, because
    // the Host check alone does not close cross-origin requests.
    if allowed_hosts.is_empty() || allowed_origins.is_empty() {
        return Err(HttpConfigError::NonLoopbackWithoutAllowlist { bind });
    }
    Ok(())
}

/// The one shared server instance, cloned per request.
///
/// The factory runs per request on the stateless path; the clone shares
/// every lock and cache through the `NaskServer`'s `Arc`s, so mutations
/// stay serialized across requests and sessions. Constructing a fresh
/// server per call would silently break that.
fn shared_factory(
    server: NaskServer,
) -> impl Fn() -> Result<NaskServer, std::io::Error> + Send + Sync + 'static {
    move || Ok(server.clone())
}

/// Build the rmcp HTTP service over one shared server instance.
fn build_service(
    server: NaskServer,
    options: &HttpOptions,
) -> StreamableHttpService<NaskServer, LocalSessionManager> {
    let mut config = StreamableHttpServerConfig::default();
    config
        .allowed_hosts
        .extend(options.allowed_hosts.iter().cloned());
    if !options.allowed_origins.is_empty() {
        config.allowed_origins.clone_from(&options.allowed_origins);
    }
    StreamableHttpService::new(
        shared_factory(server),
        Arc::new(LocalSessionManager::default()),
        config,
    )
}

/// Serve the MCP server over streamable HTTP until the process ends.
///
/// The bind policy is validated BEFORE the socket opens: a non-loopback
/// bind without an explicit allowlist is refused (fail-fast).
///
/// # Errors
///
/// [`HttpConfigError`] for a refused bind/allowlist combination; bind and
/// serve I/O errors otherwise.
pub async fn serve_http(server: NaskServer, options: &HttpOptions) -> anyhow::Result<()> {
    validate_bind_policy(
        options.bind,
        &options.allowed_hosts,
        &options.allowed_origins,
    )?;
    let listener = TcpListener::bind(SocketAddr::new(options.bind, options.port))
        .await
        .with_context(|| format!("bind {}:{}", options.bind, options.port))?;
    serve_on(listener, server, options).await
}

/// Blocking entrypoint for the `nask mcp --http` subcommand.
///
/// Builds a multi-threaded tokio runtime around [`serve_http`] — the
/// same construction the stdio blocking entrypoint uses
/// ([`crate::run_stdio`]) — and serves until the process ends.
///
/// # Errors
///
/// [`anyhow::Error`] when the tokio runtime cannot be built, the server
/// cannot be constructed, or [`serve_http`] fails — including a refused
/// bind/allowlist combination.
pub fn serve_http_blocking(options: &HttpOptions) -> anyhow::Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async {
        let server = NaskServer::new()?;
        serve_http(server, options).await
    })
}

/// Serve on an already-bound listener — the integration harness binds an
/// ephemeral loopback port and reads the assigned address.
///
/// The bind policy is validated against the listener's actual address.
///
/// # Errors
///
/// [`HttpConfigError`] for a refused bind/allowlist combination; serve
/// I/O errors otherwise.
pub async fn serve_http_on(
    listener: TcpListener,
    server: NaskServer,
    options: &HttpOptions,
) -> anyhow::Result<()> {
    validate_bind_policy(
        listener.local_addr()?.ip(),
        &options.allowed_hosts,
        &options.allowed_origins,
    )?;
    serve_on(listener, server, options).await
}

/// The serving body shared by both entry points: log the bound address,
/// wire the service into the router, and run the listener.
async fn serve_on(
    listener: TcpListener,
    server: NaskServer,
    options: &HttpOptions,
) -> anyhow::Result<()> {
    let addr = listener.local_addr()?;
    eprintln!("nask mcp: serving MCP over HTTP on http://{addr}/mcp");
    let service = build_service(server, options);
    let router = axum::Router::new().nest_service("/mcp", service);
    axum::serve(listener, router)
        .await
        .context("serve MCP over HTTP")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths; module-level exemption per rust-guidelines §Lints"
    )]

    use super::*;
    use nask_core::vault::Vault;

    fn temp_server(name: &str) -> NaskServer {
        let root = nask_core::test_support::scratch_path(format!(
            "nask-mcp-http-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let vault = Vault::init(&root, "TEST").expect("vault init");
        NaskServer::with_vault(vault).expect("server with vault")
    }

    #[test]
    fn non_loopback_bind_requires_both_allowlists() {
        let bind: IpAddr = "0.0.0.0".parse().expect("ip");
        let hosts = vec!["myhost:8300".to_string()];
        let origins = vec!["http://myhost:8300".to_string()];
        assert!(
            validate_bind_policy(bind, &[], &[]).is_err(),
            "both lists empty must be refused"
        );
        assert!(
            validate_bind_policy(bind, &hosts, &[]).is_err(),
            "a Host allowlist alone must be refused"
        );
        assert!(
            validate_bind_policy(bind, &[], &origins).is_err(),
            "an Origin allowlist alone must be refused"
        );
        assert!(
            validate_bind_policy(bind, &hosts, &origins).is_ok(),
            "both lists present must pass"
        );
    }

    #[test]
    fn loopback_bind_needs_no_allowlist() {
        for bind in ["127.0.0.1", "::1"] {
            assert!(
                validate_bind_policy(bind.parse().expect("ip"), &[], &[]).is_ok(),
                "loopback bind {bind} must pass without allowlists"
            );
        }
    }

    #[tokio::test]
    async fn factory_clones_share_the_server_state() {
        let server = temp_server("factory");
        let factory = shared_factory(server);
        let first = factory().expect("first request server");
        let second = factory().expect("second request server");
        assert!(
            Arc::ptr_eq(&first.mutation_lock, &second.mutation_lock),
            "factory clones must share the mutation lock (cross-request serialization)"
        );
        assert!(
            Arc::ptr_eq(&first.index_lock, &second.index_lock),
            "factory clones must share the index lock"
        );
        assert!(
            Arc::ptr_eq(&first.target_locks, &second.target_locks),
            "factory clones must share the per-target locks"
        );
        assert!(
            Arc::ptr_eq(&first.linked_cache, &second.linked_cache),
            "factory clones must share the linked-commits cache"
        );
        assert!(
            Arc::ptr_eq(&first.tool_filter, &second.tool_filter),
            "factory clones must share the tool filter"
        );
    }

    /// Hard requirement 1 at the wire: a request served over HTTP waits on
    /// the shared mutation lock while another holder of the SAME instance
    /// keeps it — the cross-request serialization a per-request factory
    /// would silently drop. The lock is held by the test through the
    /// instance the service factory clones from, so the parking is
    /// deterministic: the request cannot complete until the guard drops.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn http_requests_wait_on_the_shared_mutation_lock() {
        use rmcp::{
            ClientHandler, ServiceExt, model::CallToolRequestParams,
            transport::StreamableHttpClientTransport,
        };

        #[derive(Debug, Default, Clone)]
        struct ProbeClient;

        impl ClientHandler for ProbeClient {}

        let root = nask_core::test_support::scratch_path(format!(
            "nask-mcp-http-lock-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        Vault::init(&root, "TEST").expect("vault init");
        let server = NaskServer::with_vault(Vault::discover(&root).expect("discover vault"))
            .expect("server with vault");

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("bound address");
        let serve = tokio::spawn({
            let server = server.clone();
            let options = HttpOptions::default();
            async move { serve_http_on(listener, server, &options).await }
        });

        let transport = StreamableHttpClientTransport::from_uri(format!("http://{addr}/mcp"));
        let client = ProbeClient
            .serve(transport)
            .await
            .expect("client connects over HTTP");

        // Hold the shared lock; the edit request must park on it. The
        // target is deliberately invalid — the parking happens before any
        // target read, so the assertion needs no fixture.
        let guard = server.mutation_lock.lock().await;
        let call = tokio::spawn(async move {
            let arguments = serde_json::json!({
                "target": "some-target",
                "operations": [],
                "dry_run": true,
            })
            .as_object()
            .expect("arguments object")
            .clone();
            client
                .call_tool(CallToolRequestParams::new("edit").with_arguments(arguments))
                .await
        });

        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(
            !call.is_finished(),
            "the request must wait on the shared mutation lock (a per-request \
             factory would let it complete)"
        );
        drop(guard);

        let outcome = tokio::time::timeout(std::time::Duration::from_secs(10), call)
            .await
            .expect("the parked request completes once the lock is released")
            .expect("call task joins");
        assert!(
            outcome.is_ok(),
            "the request must reach the handler once the lock is free: {outcome:?}"
        );

        serve.abort();
        let _ = std::fs::remove_dir_all(&root);
    }
}
