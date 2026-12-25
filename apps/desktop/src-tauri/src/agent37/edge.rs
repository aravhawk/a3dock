//! Instance URLs on Agent37's edge: every port of an instance answers at
//! `https://{id}-{port}.agent37.app` to requests carrying the key in `X-Agent37-Key`. The edge
//! strips that header before the instance, passes `Authorization`, `Cookie` and `Origin`, and
//! rewrites `Host`. A service must listen on 0.0.0.0: one on loopback answers
//! `502 container_unreachable`. A request to a sleeping instance wakes it (about 1 s) unless its
//! `auto_wake` is off.

use super::Client;
use anyhow::{Context, Result};
use std::time::Duration;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::client::Request;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};

/// The header that carries the workspace key on the edge and the exec plane.
pub const KEY_HEADER: &str = "X-Agent37-Key";

/// The SSH host name of an instance, as `ssh` and the tunnel take it.
pub fn instance_host(id: &str) -> String {
    format!("{id}.agent37.app")
}

/// The instance id in a host name: its first DNS label (`abc.agent37.app`, or `abc` alone).
pub fn instance_id_from_host(host: &str) -> Option<&str> {
    let id = host.split('.').next()?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())).then_some(id)
}

impl Client {
    /// `https://{id}-{port}.agent37.app`, with no trailing slash.
    pub fn edge_url(&self, id: &str, port: u16) -> String {
        self.endpoints.edge.replace("{id}", id).replace("{port}", &port.to_string())
    }

    /// `edge_url` for WebSockets: `wss://...`.
    pub fn edge_ws_url(&self, id: &str, port: u16) -> String {
        let url = self.edge_url(id, port);
        match url.split_once("://") {
            Some(("https", rest)) => format!("wss://{rest}"),
            Some(("http", rest)) => format!("ws://{rest}"),
            _ => url,
        }
    }

    /// A request to `path` (with its query) on an instance port, carrying the key. Its timeout
    /// waits out a wake; set a shorter one for a probe.
    pub fn edge_request(&self, method: reqwest::Method, id: &str, port: u16, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.edge_url(id, port)))
            .header(KEY_HEADER, &*self.key)
            .timeout(Duration::from_secs(240))
    }

    /// A WebSocket upgrade request to `path` (with its query) on an instance port, for
    /// `tokio_tungstenite::connect_async`: the key plus `headers` (as T3's own `Authorization`).
    pub fn edge_ws_request(&self, id: &str, port: u16, path: &str, headers: &[(&str, &str)]) -> Result<Request> {
        let mut req = format!("{}{path}", self.edge_ws_url(id, port)).into_client_request()?;
        let h = req.headers_mut();
        h.insert(KEY_HEADER, HeaderValue::from_str(&self.key).context("the Agent37 key is not a valid header value")?);
        for (name, value) in headers {
            h.insert(HeaderName::from_bytes(name.as_bytes())?, HeaderValue::from_str(value)?);
        }
        Ok(req)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_edge_urls_and_requests() {
        let c = Client::new("sk_live_test").unwrap();
        assert_eq!(c.edge_url("ab12cd34ef", 3773), "https://ab12cd34ef-3773.agent37.app");
        assert_eq!(c.edge_ws_url("ab12cd34ef", 3773), "wss://ab12cd34ef-3773.agent37.app");
        let req = c.edge_ws_request("ab12cd34ef", 3773, "/ws?orchestrationProtocol=2", &[("authorization", "Bearer t3")]).unwrap();
        assert_eq!(req.uri().to_string(), "wss://ab12cd34ef-3773.agent37.app/ws?orchestrationProtocol=2");
        assert_eq!(req.headers()["x-agent37-key"], "sk_live_test");
        assert_eq!(req.headers()["authorization"], "Bearer t3");
        let req = c.edge_request(reqwest::Method::GET, "ab12cd34ef", 3774, "/health").build().unwrap();
        assert_eq!(req.url().as_str(), "https://ab12cd34ef-3774.agent37.app/health");
        assert_eq!(req.headers()["x-agent37-key"], "sk_live_test");
        assert!(!format!("{c:?}").contains("sk_live"), "Debug never shows the key");
    }

    #[test]
    fn reads_instance_ids_from_hosts() {
        assert_eq!(instance_host("ab12cd34ef"), "ab12cd34ef.agent37.app");
        assert_eq!(instance_id_from_host("ab12cd34ef.agent37.app"), Some("ab12cd34ef"));
        assert_eq!(instance_id_from_host("ab12cd34ef"), Some("ab12cd34ef"));
        assert_eq!(instance_id_from_host("Evil;rm.agent37.app"), None);
        assert_eq!(instance_id_from_host(""), None);
    }
}
