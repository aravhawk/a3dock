//! Keep user-facing errors free of URLs, transport internals and unrelated provider names.
use crate::agent37::Agent37Error;

pub fn plain(e: &anyhow::Error) -> String {
    format_error(e, network_plain)
}

pub(crate) fn format_error(e: &anyhow::Error, network: fn(&reqwest::Error) -> &'static str) -> String {
    let mut parts = Vec::new();
    for cause in e.chain() {
        if let Some(r) = cause.downcast_ref::<Agent37Error>() {
            parts.push(r.plain());
            break;
        }
        if let Some(r) = cause.downcast_ref::<reqwest::Error>() {
            parts.push(network(r).to_owned());
            break;
        }
        parts.push(cause.to_string());
    }
    parts.join(": ")
}

fn network_plain(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "The request timed out. Check your internet connection and try again."
    } else {
        "The service is unreachable. Check your internet connection."
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn transport_failure_keeps_the_action_without_naming_another_provider_or_the_url() {
        let error = reqwest::Client::new().get("not-a-url").build().unwrap_err();
        let error = anyhow::Error::new(error).context("Refreshing the Boat account");
        assert_eq!(
            super::plain(&error),
            "Refreshing the Boat account: The service is unreachable. Check your internet connection."
        );
    }
}
