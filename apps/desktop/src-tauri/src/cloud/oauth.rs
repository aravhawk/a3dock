//! InstaBox native-app OAuth. A public client needs a registered client ID, never a client
//! secret. Only the system browser and this loopback listener see the authorization code.
use super::http;
use crate::{keychain::KeyStore, proxy::auth::random_token};
use anyhow::{Context, Result, bail, ensure};
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    sync::Mutex,
    time::timeout,
};
use url::Url;

const ISSUER: &str = "https://api.instabox.sh";
const SCOPES: &str = "machines:read machines:write machines:delete images:read images:write";

#[derive(Serialize, Deserialize)]
struct Grant {
    client_id: String,
    access_token: String,
    refresh_token: String,
    expires: i64,
    identity: String,
}

#[derive(Deserialize)]
struct Exchange {
    access_token: String,
    refresh_token: String,
    expires_in: i64,
    scope: Option<String>,
}

pub struct Session {
    keys: KeyStore,
    // Serializes refreshes. After an ambiguous exchange never replay the single-use token.
    grant: Mutex<Option<Grant>>,
}

impl Session {
    pub fn load(raw: &str, keys: &KeyStore) -> Result<Self> {
        let grant = serde_json::from_str(raw).context("Sign in to InstaBox again.")?;
        Ok(Self { keys: keys.clone(), grant: Mutex::new(Some(grant)) })
    }

    pub async fn token(&self, client: &reqwest::Client) -> Result<String> {
        let mut guard = self.grant.lock().await;
        let old = guard.as_ref().context("Sign in to InstaBox again to refresh access.")?;
        if old.expires > chrono::Utc::now().timestamp() + 90 {
            return Ok(old.access_token.clone());
        }
        let old = guard.take().unwrap();
        let new = exchange(
            client,
            &old.client_id,
            &old.identity,
            &[("grant_type", "refresh_token"), ("refresh_token", &old.refresh_token), ("client_id", &old.client_id)],
        )
        .await
        .context("InstaBox access expired. Sign in again.")?;
        self.keys.save(&serde_json::to_string(&new)?)?;
        let access = new.access_token.clone();
        *guard = Some(new);
        Ok(access)
    }
}

pub fn identity(credential: &str) -> String {
    serde_json::from_str::<Grant>(credential).map(|g| g.identity).unwrap_or_else(|_| credential.to_owned())
}

async fn exchange(client: &reqwest::Client, client_id: &str, identity: &str, fields: &[(&str, &str)]) -> Result<Grant> {
    let reply: Exchange =
        serde_json::from_slice(&http::bytes(client.post(format!("{ISSUER}/oauth/token")).form(fields)).await?)?;
    if let Some(scope) = &reply.scope {
        ensure!(
            SCOPES.split_whitespace().all(|s| scope.split_whitespace().any(|item| item == s)),
            "Approve machine access and image read and write permissions for InstaBox templates."
        );
    }
    ensure!(
        !reply.access_token.is_empty() && !reply.refresh_token.is_empty() && reply.expires_in > 0,
        "Invalid OAuth grant."
    );
    Ok(Grant {
        client_id: client_id.to_owned(),
        identity: identity.to_owned(),
        access_token: reply.access_token,
        refresh_token: reply.refresh_token,
        expires: chrono::Utc::now().timestamp().saturating_add(reply.expires_in),
    })
}

fn authorize_url(client: &str, redirect: &str, state: &str, verifier: &str) -> Result<Url> {
    ensure!(
        client.starts_with("ibapp_") && client.len() > 6 && client.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "Enter the public InstaBox app ID beginning with ibapp_."
    );
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let mut url = Url::parse(&format!("{ISSUER}/oauth/authorize"))?;
    url.query_pairs_mut().extend_pairs([
        ("response_type", "code"),
        ("client_id", client),
        ("redirect_uri", redirect),
        ("scope", SCOPES),
        ("state", state),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
    ]);
    Ok(url)
}

fn callback(target: &str, expected: &str) -> Result<Option<String>> {
    let Some(query) = target.strip_prefix("/callback?") else {
        return Ok(None);
    };
    let params = url::form_urlencoded::parse(query.as_bytes()).into_owned().collect::<HashMap<_, _>>();
    if params.get("state").map(String::as_str) != Some(expected) || params.get("iss").map(String::as_str) != Some(ISSUER) {
        return Ok(None);
    }
    if params.contains_key("error") {
        bail!("InstaBox sign-in was cancelled.");
    }
    Ok(params.get("code").filter(|s| !s.is_empty()).cloned())
}

async fn receive(listener: TcpListener, state: &str) -> Result<String> {
    loop {
        let (mut stream, _) = listener.accept().await?;
        let mut line = String::new();
        let mut read = BufReader::new((&mut stream).take(8192));
        if !matches!(timeout(Duration::from_secs(3), read.read_line(&mut line)).await, Ok(Ok(_))) {
            continue;
        }
        let Some(target) = line.strip_prefix("GET ").and_then(|s| s.split_once(' ')).map(|(s, _)| s) else { continue };
        let result = callback(target, state);
        let reply = if matches!(result, Ok(Some(_))) {
            "200 OK\r\nCache-Control: no-store\r\nContent-Type: text/plain\r\n\r\nReturn to the app to finish connecting."
        } else {
            "400 Bad Request\r\nCache-Control: no-store\r\n\r\nSign-in was not completed."
        };
        let _ = stream.write_all(format!("HTTP/1.1 {reply}").as_bytes()).await;
        if let Some(code) = result? {
            return Ok(code);
        }
    }
}

pub async fn sign_in(client_id: &str) -> Result<String> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let redirect = format!("http://{}/callback", listener.local_addr()?);
    let (state, verifier) = (random_token(), random_token());
    let url = authorize_url(client_id, &redirect, &state, &verifier)?;
    crate::app::open_web_page(url.as_str())?;
    let code = timeout(Duration::from_secs(180), receive(listener, &state))
        .await
        .context("Sign-in timed out. Please try again.")??;
    let grant = exchange(
        &http::client()?,
        client_id,
        &random_token(),
        &[
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("code", &code),
            ("redirect_uri", &redirect),
            ("code_verifier", &verifier),
        ],
    )
    .await?;
    Ok(serde_json::to_string(&grant)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pkce_and_redirect_use_one_loopback_state_and_exact_issuer() {
        let url = authorize_url(
            "ibapp_desktop",
            "http://127.0.0.1:54321/callback",
            "expected",
            "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk",
        )
        .unwrap();
        assert!(url.as_str().contains("code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"));
        assert!(url.as_str().contains("code_challenge_method=S256"));
        let target = "/callback?code=ok&state=expected&iss=https%3A%2F%2Fapi.instabox.sh";
        assert_eq!(callback(target, "expected").unwrap().as_deref(), Some("ok"));
        assert!(callback(target, "wrong").unwrap().is_none());
        assert!(callback(&target.replace("instabox", "other"), "expected").unwrap().is_none());
        assert!(callback(&target.replace("code=ok", "error=access_denied"), "expected").is_err());
    }
}
