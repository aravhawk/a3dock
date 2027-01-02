//! Shared HTTP discipline. Credentials are attached to a request, never a client. Redirects
//! are disabled, including on provider-supplied proxy URLs. No response body reaches the UI.
use super::*;
use futures_util::{StreamExt, TryStreamExt, stream};
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use url::Url;

pub struct Api {
    pub client: reqwest::Client,
    pub base: String,
    key: String,
    provider: ProviderId,
}

impl Api {
    pub fn new(provider: ProviderId, base: &str, key: &str) -> Result<Self> {
        ensure!(!key.chars().any(char::is_control), "Check the credential for extra lines.");
        Ok(Self { client: client()?, base: base.trim_end_matches('/').to_owned(), key: key.to_owned(), provider })
    }

    pub fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let req = self.client.request(method, format!("{}{path}", self.base));
        match self.provider {
            ProviderId::E2b => req.header("X-API-Key", &self.key),
            ProviderId::Sprites => req.header("Sprites-Api-Version", "2026-12-01").bearer_auth(&self.key),
            ProviderId::Instabox if self.key.is_empty() => req, // OAuth signs after any rotation.
            _ => req.bearer_auth(&self.key),
        }
    }
    pub fn get(&self, path: &str) -> RequestBuilder {
        self.request(Method::GET, path)
    }
    pub fn post(&self, path: &str) -> RequestBuilder {
        self.request(Method::POST, path)
    }
    pub fn delete(&self, path: &str) -> RequestBuilder {
        self.request(Method::DELETE, path)
    }
    pub fn bearer(&self) -> String {
        format!("Bearer {}", self.key)
    }
}

/// Snapshot creation can be asynchronous even on 201. Poll only reads, never
/// resubmit a save on an ambiguous response.
pub async fn snapshot_ready(mut snapshot: Value, get: impl Fn() -> RequestBuilder, envelope: Option<&str>) -> Result<()> {
    for _ in 0..120 {
        match field(&snapshot, "status")? {
            "ready" => return Ok(()),
            "pending" | "saving" => (),
            _ => bail!("The provider could not save the snapshot. Check storage and the snapshot quota."),
        }
        tokio::time::sleep(Duration::from_millis(if cfg!(test) { 1 } else { 3000 })).await;
        let mut response = json(get()).await?;
        snapshot = match envelope {
            Some(key) => response[key].take(),
            None => response,
        };
    }
    bail!("The snapshot is still being saved. Check its status in the provider dashboard before trying again.")
}

pub fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(45))
        .build()?)
}

pub fn segment(id: &str) -> Result<&str> {
    ensure!(
        !id.is_empty()
            && id.len() <= 256
            && !matches!(id, "." | "..")
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
        "Invalid machine identifier."
    );
    Ok(id)
}

pub fn origin(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).context("Enter a complete HTTPS endpoint.")?;
    ensure!(
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path() == "/",
        "Enter only the HTTPS origin, without credentials, path or query."
    );
    Ok(url)
}

/// Limit where a provider can cause credentials to be sent. Some APIs return a path prefix.
pub fn trusted_url(raw: &str, suffixes: &[&str]) -> Result<String> {
    let url = Url::parse(raw).context("Invalid provider route.")?;
    let host = url.host_str().unwrap_or_default();
    ensure!(
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && suffixes.iter().any(|domain| host == *domain || host.ends_with(&format!(".{domain}"))),
        "Refusing an unexpected provider route."
    );
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

pub async fn send(request: RequestBuilder) -> Result<Response> {
    request
        .send()
        .await
        .map_err(|e| anyhow!(e.without_url()))
        .context("Could not reach the provider. Check the network and endpoint.")
}

#[derive(Debug)]
pub struct Refusal {
    pub status: StatusCode,
    pub trial_limit: bool,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let hint = match self.status.as_u16() {
            401 => "Credential rejected. Reconnect with a current key or sign in again.",
            403 => "Access denied. Check the workspace, project and credential permissions.",
            404 => "Resource not found. Check the project, machine and endpoint.",
            409 => "Another operation may still be in progress. Check the provider and try again.",
            402 | 429 => "Provider limit reached. Check credit, quota and request limits.",
            400 | 422 => "Check the template, size and account settings.",
            500..=599 => "The provider is unavailable. Try again in a moment.",
            _ => "The provider declined the request. Check the account and endpoint.",
        };
        write!(f, "{} (HTTP {})", hint, self.status.as_u16())
    }
}
impl std::error::Error for Refusal {}

pub async fn checked(response: Response) -> Result<Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = response.json::<Value>().await.unwrap_or_default();
    let trial_limit = ["/code", "/error/code", "/error"]
        .into_iter()
        .any(|k| body.pointer(k).and_then(Value::as_str) == Some("trial_auto_stop_required"));
    Err(Refusal { status, trial_limit }.into())
}

/// A delete, whatever it answers. One already gone is no error.
pub async fn removed(req: RequestBuilder) -> Result<()> {
    let response = send(req).await?;
    if response.status() != StatusCode::NOT_FOUND {
        checked(response).await?;
    }
    Ok(())
}

pub async fn response(req: RequestBuilder) -> Result<Response> {
    checked(send(req).await?).await
}

pub async fn bytes(req: RequestBuilder) -> Result<bytes::Bytes> {
    Ok(response(req).await?.bytes().await.map_err(reqwest::Error::without_url)?)
}

pub async fn json(req: RequestBuilder) -> Result<Value> {
    let bytes = bytes(req).await?;
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&bytes).context("The provider returned invalid JSON.")
}

pub async fn optional(req: RequestBuilder) -> Result<Option<Value>> {
    let response = send(req).await?;
    if response.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let bytes = checked(response).await?.bytes().await.map_err(reqwest::Error::without_url)?;
    Ok(Some(serde_json::from_slice(&bytes)?))
}

pub fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key].as_str().filter(|s| !s.is_empty()).with_context(|| format!("Provider response is missing {key}."))
}

pub fn list<'a>(v: &'a Value, key: &str) -> Result<&'a Vec<Value>> {
    v[key].as_array().with_context(|| format!("Provider response is missing {key}."))
}

pub fn result(v: &Value) -> Result<ExecResult> {
    ensure!(v["timedOut"] != true, "Remote command timed out.");
    let code =
        v["exitCode"].as_i64().and_then(|n| i32::try_from(n).ok()).context("Remote command returned no exit status.")?;
    Ok(ExecResult {
        exit_code: Some(code),
        stdout: v["stdout"].as_str().unwrap_or_default().to_owned(),
        stderr: v["stderr"].as_str().unwrap_or_default().to_owned(),
        truncated: v["truncated"] == true || v["stdoutTruncated"] == true || v["stderrTruncated"] == true,
    })
}

pub fn as_root(command: &str) -> String {
    let script = format!("export HOME=/root; cd /root || exit 1; {command}");
    format!(
        "if [ \"$(id -u)\" != 0 ]; then set -- sudo -nH; else set --; fi; exec \"$@\" bash -c {s}",
        s = shell_quote(&script)
    )
}

pub fn window(from: NaiveDate, to: NaiveDate) -> Result<(String, String)> {
    let end = to.succ_opt().context("Invalid usage date.")?.and_hms_opt(0, 0, 0).unwrap().and_utc().min(chrono::Utc::now());
    Ok((format!("{from}T00:00:00Z"), end.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)))
}

pub fn usage_row(id: &str, dollars: f64, seconds: i64) -> UsageRow {
    UsageRow {
        id: id.to_owned(),
        total_micros: (dollars * 1_000_000.0).round() as i64,
        awake_minutes: seconds.max(0) / 60,
        ..Default::default()
    }
}

/// A deleted machine's missing meter must not prevent an account's other
/// machines from being billed. All errors except a definitive 404 propagate.
pub async fn per_machine_usage(
    ids: &[String],
    request: impl Fn(&str) -> Result<RequestBuilder>,
    parse: impl Fn(&str, &Value) -> Result<UsageRow>,
) -> Result<Usage> {
    let parse = &parse;
    let rows = stream::iter(ids.to_vec())
        .map(|id| {
            let req = request(&id);
            async move {
                let row = optional(req?).await?.map(|v| parse(&id, &v)).transpose()?;
                Ok::<_, anyhow::Error>((id, row))
            }
        })
        .buffer_unordered(4)
        .try_collect()
        .await?;
    Ok(Usage { rows })
}
