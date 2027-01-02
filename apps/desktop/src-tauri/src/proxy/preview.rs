//! A short-lived, loopback-only origin for a user-selected dev server or terminal.
//! The browser exchanges a one-time link for a local HttpOnly cookie. Neither that
//! cookie nor any provider authorization is forwarded to the application in the VM.
use super::{auth::random_token, media};
use crate::{
    app,
    cloud::{Edge, Provider},
    machine::{MachineRuntime, Power, Shared},
};
use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    body::Body,
    extract::{
        Request, State,
        ws::{WebSocket, WebSocketUpgrade, rejection::WebSocketUpgradeRejection},
    },
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const TERMINAL: u16 = 3778;
const START_TERMINAL: &str = include_str!("../machine/terminal.sh");
const IDLE: Duration = Duration::from_secs(15 * 60);

pub fn dev_port(port: u16) -> bool {
    port >= 1024 && !matches!(port, 3773..=3779 | 22022 | 49983)
}

fn ports(table: &str) -> Vec<u16> {
    let mut ports: Vec<_> =
        table.lines().filter_map(|s| u16::from_str_radix(s.trim(), 16).ok()).filter(|port| dev_port(*port)).collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

impl MachineRuntime {
    /// On demand only. Listing ports should never wake a stopped machine.
    pub async fn listening_ports(&self) -> Result<Vec<u16>> {
        ensure!(self.power() == Power::Running && !self.is_quiet(), "Wake the machine to look for dev servers.");
        let output = self
            .provider()
            .exec_ok(
                &self.id(),
                r#"awk '$4 == "0A" {split($2, address, ":"); print address[2]}' /proc/net/tcp /proc/net/tcp6"#,
            )
            .await?;
        Ok(ports(&output))
    }

    pub async fn open_preview(self: &Arc<Self>, port: u16) -> Result<()> {
        ensure!(self.listening_ports().await?.contains(&port), "This port is no longer listening. Refresh the list.");
        self.user_action();
        let id = self.id();
        self.provider().prepare(&id).await?;
        let edge = self.provider().gateway(&id, port, &self.record().watchdog_secret)?;
        serve(edge, Some(self.clone()), std::future::pending()).await
    }

    pub async fn open_console(self: &Arc<Self>, request: &TerminalRequest) -> Result<()> {
        request.validate()?;
        self.ensure_awake("opening a terminal").await?;
        self.user_action();
        let edge = terminal(self.provider(), &self.id(), &self.record().watchdog_secret, request).await?;
        serve(edge, Some(self.clone()), std::future::pending()).await
    }
}

/// Terminal arguments are guest input, never host shell fragments. No Debug,
/// serialization to a profile, or inclusion of user commands in failure logs.
#[derive(Default, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum TerminalRequest {
    #[default]
    Shell,
    Attach { session: String },
    Command { command: String },
    Logs { service: String },
    Diagnostics,
}

impl TerminalRequest {
    fn validate(&self) -> Result<()> {
        match self {
            Self::Attach { session } => ensure!(
                (1..=48).contains(&session.len())
                    && session.starts_with(|c: char| c.is_ascii_alphanumeric())
                    && session.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
                "Enter a short session name using letters, numbers, dashes or underscores."
            ),
            Self::Command { command } => ensure!(
                !command.trim().is_empty() && command.len() <= 4096 && !command.contains('\0'),
                "Enter a command of up to 4096 bytes."
            ),
            Self::Logs { service } => ensure!(
                matches!(service.as_str(), "t3" | "watchdog" | "gateway" | "boot"), "Unknown log."
            ),
            _ => {}
        }
        Ok(())
    }

    fn args(&self) -> Result<String> {
        self.validate()?;
        Ok(match self {
            Self::Shell => "shell".into(),
            Self::Attach { session } => format!("attach {session}"),
            Self::Command { command } => format!("command {}", crate::cloud::shell_quote(command)),
            Self::Logs { service } => format!("logs {service}"),
            Self::Diagnostics => "diagnostics".into(),
        })
    }
}

pub async fn terminal(cloud: &Provider, id: &str, secret: &str, request: &TerminalRequest) -> Result<Edge> {
    let args = request.args()?;
    let session = crate::app::random_tag();
    cloud.prepare(id).await?;
    let script = format!("bash -c {} -- {session} {args}", crate::cloud::shell_quote(START_TERMINAL));
    let result = cloud.exec(id, &script).await?;
    ensure!(result.success(), "Could not start the private terminal. Check the guest tools and connection.");
    cloud.gateway(id, TERMINAL, secret)?.header("x-a3dock-terminal", &session)
}

struct Preview {
    edge: Edge,
    host: String,
    link: Mutex<Option<String>>,
    cookie: String,
    prefix: String,
    http: reqwest::Client,
    last_used: Mutex<Instant>,
    machine: Option<Arc<MachineRuntime>>,
    closed: watch::Receiver<()>,
}

impl Preview {
    fn touch(&self) {
        *self.last_used.lock().unwrap() = Instant::now();
        if let Some(m) = &self.machine {
            m.tunnel_input();
        }
    }

    fn same_origin(&self, headers: &HeaderMap) -> bool {
        headers.get(header::HOST).is_some_and(|v| v.as_bytes() == self.host.as_bytes())
            && headers.get(header::ORIGIN).is_none_or(|v| v.as_bytes() == format!("http://{}", self.host).as_bytes())
            && headers.get("sec-fetch-site").is_none_or(|v| v == "none" || v == "same-origin")
    }

    fn authorize(&self, req: &Request) -> Option<Response> {
        if !self.same_origin(req.headers()) {
            return Some(StatusCode::FORBIDDEN.into_response());
        }
        if req.method() == Method::GET
            && req.uri().query().is_none()
            && self.link.lock().unwrap().take_if(|link| link == req.uri().path()).is_some()
        {
            let cookie = format!("{}; Path=/; SameSite=Strict; HttpOnly; Max-Age=43200", self.cookie);
            return Some(
                (
                    StatusCode::SEE_OTHER,
                    [
                        (header::SET_COOKIE, cookie.as_str()),
                        (header::LOCATION, "/"),
                        (header::CACHE_CONTROL, "no-store"),
                        (header::REFERRER_POLICY, "no-referrer"),
                    ],
                )
                    .into_response(),
            );
        }
        if !cookies(req.headers()).any(|c| c == self.cookie) {
            return Some(StatusCode::FORBIDDEN.into_response());
        }
        None
    }

    fn headers(&self, incoming: &HeaderMap) -> HeaderMap {
        let mut out = self.edge.headers.clone();
        for name in [
            header::ACCEPT,
            header::ACCEPT_LANGUAGE,
            header::CONTENT_TYPE,
            header::RANGE,
            header::IF_NONE_MATCH,
            header::IF_MODIFIED_SINCE,
            header::USER_AGENT,
            header::CACHE_CONTROL,
        ] {
            if let Some(v) = incoming.get(&name) {
                out.insert(name, v.clone());
            }
        }
        if let Some(auth) = incoming.get(header::AUTHORIZATION) {
            out.insert(self.edge.auth_header(), auth.clone());
        }
        let app_cookies = cookies(incoming).filter_map(|c| c.strip_prefix(&self.prefix)).collect::<Vec<_>>().join("; ");
        if !app_cookies.is_empty()
            && let Ok(value) = HeaderValue::from_str(&app_cookies)
        {
            out.insert(if self.edge.portable { "x-a3dock-cookie" } else { "cookie" }, value);
        }
        out
    }
}

fn cookies(headers: &HeaderMap) -> impl Iterator<Item = &str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .map(str::trim)
}

/// The owner can end a template terminal by completing 'until'. A runtime preview
/// ends on sleep or deletion as well as inactivity, including upgraded sockets.
pub async fn serve(
    edge: Edge,
    machine: Option<Arc<MachineRuntime>>,
    until: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let host = listener.local_addr()?.to_string();
    let link = format!("/{}", random_token());
    let url = format!("http://{host}{link}");
    let (close, closed) = watch::channel(());
    let preview = Arc::new(Preview {
        edge,
        host,
        link: Mutex::new(Some(link)),
        cookie: format!("a3dock_{}={}", random_token(), random_token()),
        prefix: format!("dev_{}_", random_token()),
        http: Shared::edge_http()?,
        last_used: Mutex::new(Instant::now()),
        machine,
        closed,
    });
    let router = Router::new().fallback(handle).with_state(preview.clone());
    app::open_url(&url)?;
    tokio::spawn(async move {
        let stop = async {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                if preview.machine.as_ref().is_some_and(|m| m.power() != Power::Running || m.is_quiet())
                    || preview.last_used.lock().unwrap().elapsed() >= IDLE
                {
                    return;
                }
            }
        };
        tokio::select! {
            _ = stop => (),
            _ = until => (),
            _ = axum::serve(listener,router).into_future() => (),
        }
        drop(close);
    });
    Ok(())
}

async fn handle(
    State(state): State<Arc<Preview>>,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
    req: Request,
) -> Response {
    if let Some(reply) = state.authorize(&req) {
        return reply;
    }
    if state.closed.has_changed().is_err() {
        return StatusCode::GONE.into_response();
    }
    let target = req.uri().path_and_query().map_or("/", |pq| pq.as_str());
    if !target.starts_with('/') || target.starts_with("//") {
        return StatusCode::BAD_REQUEST.into_response();
    }
    state.touch();
    let url = format!("{}{target}", state.edge.url);
    let headers = state.headers(req.headers());
    if let Ok(ws) = ws {
        return websocket(state, ws, url, headers, req.headers())
            .await
            .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response());
    }
    let Ok(response) = state
        .http
        .request(req.method().clone(), url)
        .headers(headers)
        .body(reqwest::Body::wrap_stream(req.into_body().into_data_stream()))
        .send()
        .await
    else {
        return (StatusCode::BAD_GATEWAY, "The dev server did not answer. Check that it is still running.").into_response();
    };
    let mut output = Response::builder().status(response.status());
    for (name, value) in response.headers() {
        match name.as_str() {
            "set-cookie" => {
                if let Ok(cookie) = value.to_str() {
                    output = output.header(name, format!("{}{cookie}", state.prefix));
                }
            }
            "connection"
            | "transfer-encoding"
            | "keep-alive"
            | "proxy-authenticate"
            | "upgrade"
            | "clear-site-data"
            | "alt-svc"
            | "access-control-allow-origin"
            | "access-control-allow-credentials" => (),
            key if crate::cloud::forward_header(key) => output = output.header(name, value),
            _ => (),
        }
    }
    output.body(Body::from_stream(response.bytes_stream())).unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}

async fn websocket(
    state: Arc<Preview>,
    mut ws: WebSocketUpgrade,
    url: String,
    headers: HeaderMap,
    incoming: &HeaderMap,
) -> Result<Response> {
    let mut req = url.replacen("https://", "wss://", 1).replacen("http://", "ws://", 1).into_client_request()?;
    req.headers_mut().extend(headers);
    if let Some(protocols) = incoming.get(header::SEC_WEBSOCKET_PROTOCOL) {
        req.headers_mut().insert(header::SEC_WEBSOCKET_PROTOCOL, protocols.clone());
    }
    let (up, response) = tokio::time::timeout(Duration::from_secs(15), tokio_tungstenite::connect_async(req))
        .await
        .context("The preview timed out.")??;
    if let Some(protocol) = response.headers().get(header::SEC_WEBSOCKET_PROTOCOL) {
        ws = ws.protocols([protocol.to_str()?.to_owned()]);
    }
    Ok(ws.on_upgrade(move |down| bridge(state, down, up)))
}

async fn bridge(state: Arc<Preview>, mut down: WebSocket, mut up: super::upstream::Upstream) {
    let mut closed = state.closed.clone();
    loop {
        tokio::select! {
            _ = closed.changed() => break,
            frame = down.next() => {
                let Some(Ok(frame)) = frame else { break };
                if let Some(msg) = media::machine_message(frame) {
                    state.touch();
                    if up.send(msg).await.is_err() { break; }
                }
            }
            frame = up.next() => {
                let Some(Ok(frame)) = frame else { break };
                if let Some(msg) = media::client_message(frame)
                    && down.send(msg).await.is_err() { break; }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excludes_internal_and_duplicate_listeners() {
        assert_eq!(ports("0016\n0EBF\n0EC0\n0EC2\n0EBE\n0BB8\n0BB8\n5606\nC33F\n1F90\n"), [3000, 8080]);
    }

    #[tokio::test]
    async fn one_use_link_same_origin_and_scoped_cookies() {
        let (_close, closed) = watch::channel(());
        let preview = Preview {
            edge: Edge::new("https://example.com").header("authorization", "Bearer ingress").unwrap(),
            host: "127.0.0.1:5000".into(),
            link: Mutex::new(Some("/start".into())),
            cookie: "cookie=secret".into(),
            prefix: "dev_123_".into(),
            http: Shared::edge_http().unwrap(),
            last_used: Mutex::new(Instant::now()),
            machine: None,
            closed,
        };
        let local = || Request::builder().uri("/start").header("host", "127.0.0.1:5000").body(Body::empty()).unwrap();
        assert_eq!(preview.authorize(&local()).unwrap().status(), StatusCode::SEE_OTHER);
        assert_eq!(preview.authorize(&local()).unwrap().status(), StatusCode::FORBIDDEN);
        let mut req = local();
        let headers = req.headers_mut();
        headers.insert("cookie", "cookie=secret; unrelated=private; dev_123_test=value".parse().unwrap());
        headers.insert("authorization", "Bearer browser".parse().unwrap());
        headers.insert("x-a3dock-port", "3774".parse().unwrap());
        let out = preview.headers(headers);
        assert_eq!(out["authorization"], "Bearer ingress");
        assert_eq!(out["x-a3dock-authorization"], "Bearer browser");
        assert_eq!(out["x-a3dock-cookie"], "test=value");
        assert!(!out.contains_key("x-a3dock-port"));
        assert!(preview.authorize(&req).is_none());
        req.headers_mut().insert("origin", "https://other.example".parse().unwrap());
        assert_eq!(preview.authorize(&req).unwrap().status(), StatusCode::FORBIDDEN);
    }
}
