//! A browser sign-in's localhost callback, relayed to the machine. The vendor's page sends the
//! browser to `http://localhost:<port>/...` on this computer once the user approves; the CLI
//! waiting for that runs on the machine, where `tools.sh` makes its server reachable from
//! the authenticated callback route for as long as the sign-in runs. So the credential is made
//! on the machine and stays there, and no SSH key needs to reach the VM first.

use anyhow::{Context, Result};
use axum::body::Body;
use axum::extract::Request;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use tokio::task::JoinHandle;

/// A callback is a redirect with a code in its query; a form post at most.
const MAX_BODY: usize = 1024 * 1024;

/// Serves the callback port here while it lives; dropping it closes the port.
pub(crate) struct CallbackRelay {
    task: JoinHandle<()>,
}

impl Drop for CallbackRelay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl CallbackRelay {
    #[cfg(test)]
    pub(super) async fn start(m: &super::MachineRuntime, port: u16, remote_port: u16) -> Result<Self> {
        Self::open(m.shared.http.clone(), m.route(remote_port)?, port).await
    }

    /// Binds the callback only for this sign-in's lifetime.
    pub(crate) async fn open(http: reqwest::Client, edge: crate::cloud::Edge, port: u16) -> Result<Self> {
        anyhow::ensure!(port >= 1024, "The callback must use an unprivileged port.");
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .with_context(|| format!("port {port} on this computer is taken; quit what uses it and sign in again"))?;
        let app = axum::Router::new()
            .fallback(move |req: Request| {
                let (http, edge) = (http.clone(), edge.clone());
                async move {
                    forward(&http, &edge, req)
                        .await
                        .unwrap_or_else(|e| (StatusCode::BAD_GATEWAY, format!("{e:#}")).into_response())
                }
            })
            // As the proxy: a web page reaching 127.0.0.1 through DNS rebinding names its own
            // host, and must not plant a sign-in's callback (an attacker's code).
            .layer(axum::middleware::from_fn(crate::proxy::local_host_only));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self { task })
    }
}

async fn forward(http: &reqwest::Client, edge: &crate::cloud::Edge, req: Request) -> Result<Response> {
    let (parts, body) = req.into_parts();
    let target = parts.uri.path_and_query().map_or("/", |p| p.as_str());
    let body = axum::body::to_bytes(body, MAX_BODY).await?;
    let mut rb = http.request(parts.method, format!("{}{target}", edge.url)).body(body);
    for (k, v) in &parts.headers {
        // The edge sets its own Host; the length is what is sent here.
        if k != header::HOST
            && k != header::CONTENT_LENGTH
            && k != header::CONNECTION
            && crate::cloud::forward_header(k.as_str())
        {
            rb = rb.header(k, v);
        }
    }
    let res = rb.headers(edge.headers.clone()).send().await?;
    let mut out = Response::builder().status(res.status());
    for (k, v) in res.headers() {
        if k != header::TRANSFER_ENCODING && k != header::CONNECTION {
            out = out.header(k, v);
        }
    }
    Ok(out.body(Body::from(res.bytes().await?))?)
}
