//! Agent37's refusals: one error type for both envelopes, what is worth retrying, and plain words
//! for the UI.

use serde_json::Value;

/// Agent37 answered a call with an error status. Carries no key and no request body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agent37Error {
    /// The call, as `POST /v1/instances/{id}/sleep` with the id filled in.
    pub op: String,
    pub status: u16,
    /// Agent37's stable code (`try_again`, `insufficient_balance`, ...). None when the body was
    /// not Agent37's JSON, as with a Cloudflare page.
    pub code: Option<String>,
    /// Agent37's own words, safe to log; or what the page said.
    pub message: String,
}

impl Agent37Error {
    /// Reads either envelope: the control plane's `{"error":{"code","message"}}`, the edge's and
    /// exec's `{"error":"code","message"}`, or a body that isn't JSON at all.
    pub fn from_body(op: impl Into<String>, status: u16, body: &[u8]) -> Self {
        let (code, message) = match serde_json::from_slice::<Value>(body) {
            Ok(v) => match &v["error"] {
                Value::Object(e) => (
                    e.get("code").and_then(Value::as_str).map(str::to_owned),
                    e.get("message").and_then(Value::as_str).unwrap_or_default().to_owned(),
                ),
                Value::String(code) => (Some(code.clone()), v["message"].as_str().unwrap_or_default().to_owned()),
                _ => (None, v["message"].as_str().unwrap_or_default().to_owned()),
            },
            Err(_) => (None, page_text(body)),
        };
        Self { op: op.into(), status, code, message }
    }

    /// The platform refused before acting, and says a retry may well work.
    pub fn transient(&self) -> bool {
        matches!(
            self.code.as_deref(),
            Some(
                "try_again"
                    | "wake_failed"
                    | "wake_timeout"
                    | "upstream_unreachable"
                    | "host_mesh_not_ready"
                    | "instance_saturated"
            )
        )
    }

    /// Cloudflare or the platform failed with no code of Agent37's: worth a retry only for a call
    /// that may run twice.
    pub fn gateway_failure(&self) -> bool {
        self.code.is_none() && matches!(self.status, 502..=504)
    }

    fn plain(&self) -> String {
        let thing = || {
            if self.op.contains("/templates") {
                "base environment"
            } else if self.op.contains("/ssh-keys") {
                "SSH key"
            } else if self.op.contains("/public-ports") {
                "public address"
            } else if self.op.contains("/crons") {
                "schedule"
            } else {
                "machine"
            }
        };
        let said = match self.code.as_deref() {
            Some("invalid_api_key") => "Agent37 didn't accept your API key. Check it, or make a new one in the Agent37 dashboard.",
            Some("ip_not_allowed") => "Your Agent37 API key doesn't allow this computer's network address.",
            Some("insufficient_balance") => "Your Agent37 wallet is too low for this. Top up your Agent37 wallet, then try again.",
            Some("instance_suspended") => "Agent37 suspended this machine because the wallet ran out. Top up your Agent37 wallet to use it again.",
            Some("instance_limit_reached") => {
                "Your Agent37 workspace already has as much memory running as it allows. Put another machine to sleep first."
            }
            Some("capacity_unavailable" | "no_capacity") => "Agent37 has no room for this machine right now. Try again in a few minutes.",
            Some("try_again" | "wake_failed" | "wake_timeout") => {
                "The machine is busy waking or going to sleep on Agent37. Try again in a moment."
            }
            Some("upstream_unreachable" | "host_mesh_not_ready" | "instance_saturated") => {
                "Agent37 couldn't reach the machine just now. Try again in a moment."
            }
            Some("auto_wake_disabled") => "The machine is asleep and set not to wake on its own. Wake it first.",
            Some("container_unreachable") => "The machine is up, but nothing answered there yet. Try again in a moment.",
            Some("container_unavailable") => "The machine is stopped on Agent37. Start it first.",
            Some("memory_not_saved") => "Agent37 couldn't keep the machine's memory: it starts fresh next time, with its files.",
            Some("upstream_timeout") => "The machine took too long to answer.",
            Some("rate_limited") => "Agent37 is limiting these requests for now. Try again shortly.",
            Some("ssh_key_exists") => "That SSH key is already registered with Agent37.",
            Some("not_found") => return format!("Agent37 no longer has this {}.", thing()),
            // Agent37's message for a bad request is written to be shown.
            Some("invalid_request" | "forbidden" | "template_conflict") if !self.message.is_empty() => {
                return format!("Agent37 refused: {}", self.message);
            }
            None if self.status == 404 => return format!("Agent37 no longer has this {}.", thing()),
            None if self.status == 413 => "That was too large for Agent37 to take in one request.",
            _ if self.status >= 500 => "Agent37 is having trouble right now. Try again in a moment.",
            _ => "Agent37 couldn't do that just now. Try again in a moment.",
        };
        said.to_owned()
    }
}

impl std::fmt::Display for Agent37Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} failed ({}", self.op, self.status)?;
        if let Some(code) = &self.code {
            write!(f, " {code}")?;
        }
        write!(f, ")")?;
        if !self.message.is_empty() {
            write!(f, ": {}", self.message)?;
        }
        Ok(())
    }
}

impl std::error::Error for Agent37Error {}

/// A short summary of a non-JSON body: an HTML page's title, else its first words.
fn page_text(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let lower = text.to_ascii_lowercase();
    if let (Some(start), Some(end)) = (lower.find("<title>"), lower.find("</title>"))
        && start + 7 <= end
    {
        return text[start + 7..end].trim().to_owned();
    }
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    flat.chars().take(200).collect()
}

/// The Agent37 refusal in `e`'s chain, if any.
pub fn refusal(e: &anyhow::Error) -> Option<&Agent37Error> {
    e.chain().find_map(|c| c.downcast_ref::<Agent37Error>())
}

/// Agent37 refused with this code.
pub fn is_code(e: &anyhow::Error, code: &str) -> bool {
    refusal(e).is_some_and(|r| r.code.as_deref() == Some(code))
}

/// Agent37 has no such instance, template or key (404).
pub fn is_not_found(e: &anyhow::Error) -> bool {
    refusal(e).is_some_and(|r| r.status == 404)
}

/// The HTTP status Agent37 refused with.
pub fn status(e: &anyhow::Error) -> Option<u16> {
    refusal(e).map(|r| r.status)
}

/// The request never got an answer: no connection, or it timed out.
pub fn is_network(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.downcast_ref::<reqwest::Error>().is_some())
}

/// An error as the user reads it: the context around it as is, then Agent37's refusal or the
/// network failure in plain words, without the transport's own layers.
pub fn plain(e: &anyhow::Error) -> String {
    let mut parts = Vec::new();
    for cause in e.chain() {
        if let Some(r) = cause.downcast_ref::<Agent37Error>() {
            parts.push(r.plain());
            break;
        }
        if let Some(r) = cause.downcast_ref::<reqwest::Error>() {
            parts.push(network_plain(r).to_owned());
            break;
        }
        parts.push(cause.to_string());
    }
    parts.join(": ")
}

fn network_plain(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "Agent37 took too long to answer. Check your internet connection and try again."
    } else {
        "Can't reach Agent37. Check your internet connection."
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(status: u16, body: &str) -> anyhow::Error {
        Agent37Error::from_body("POST /v1/instances", status, body.as_bytes()).into()
    }

    #[test]
    fn reads_both_envelopes_and_pages() {
        let nested = Agent37Error::from_body(
            "op",
            402,
            br#"{"error":{"code":"insufficient_balance","message":"Not enough balance"}}"#,
        );
        assert_eq!(nested.code.as_deref(), Some("insufficient_balance"));
        assert_eq!(nested.message, "Not enough balance");
        let flat = Agent37Error::from_body("op", 401, br#"{"error":"invalid_api_key","message":"Use X-Agent37-Key"}"#);
        assert_eq!(flat.code.as_deref(), Some("invalid_api_key"));
        assert_eq!(flat.message, "Use X-Agent37-Key");
        let page = Agent37Error::from_body(
            "op",
            413,
            b"<html><head><title>413 Payload Too Large</title></head><body>cloudflare</body></html>",
        );
        assert_eq!((page.code, page.message.as_str()), (None, "413 Payload Too Large"));
        let bare = Agent37Error::from_body("op", 502, br#"{"error": "container_unreachable"}"#);
        assert_eq!(bare.code.as_deref(), Some("container_unreachable"));
    }

    #[test]
    fn says_what_to_do_in_plain_words() {
        let e = err(402, r#"{"error":{"code":"insufficient_balance","message":"needs $0.16"}}"#);
        assert_eq!(plain(&e), "Your Agent37 wallet is too low for this. Top up your Agent37 wallet, then try again.");
        assert!(format!("{e:#}").contains("needs $0.16"), "Agent37's own words stay in the logs");
        let e = err(400, r#"{"error":{"code":"invalid_request","message":"Disk cannot shrink."}}"#).context("resizing");
        assert_eq!(plain(&e), "resizing: Agent37 refused: Disk cannot shrink.");
        let e = err(409, r#"{"error":{"code":"instance_limit_reached","message":"32 GB"}}"#);
        assert!(plain(&e).contains("Put another machine to sleep"));
        assert_eq!(plain(&err(503, "<html>bad gateway</html>")), "Agent37 is having trouble right now. Try again in a moment.");
        assert_eq!(plain(&anyhow::anyhow!("T3 did not answer")), "T3 did not answer");
        let gone = Agent37Error::from_body("GET /v1/templates/x", 404, br#"{"error":{"code":"not_found","message":"Template not found."}}"#);
        assert_eq!(plain(&gone.into()), "Agent37 no longer has this base environment.");
    }

    #[test]
    fn finds_codes_through_context() {
        let e = err(409, r#"{"error":{"code":"try_again","message":"checkpoint"}}"#).context("waking");
        assert!(is_code(&e, "try_again"));
        assert!(!is_code(&e, "wake_failed"));
        assert!(refusal(&e).unwrap().transient());
        assert!(is_not_found(&err(404, r#"{"error":{"code":"not_found","message":"x"}}"#)));
        assert_eq!(status(&e), Some(409));
        assert!(!is_network(&e));
    }
}
