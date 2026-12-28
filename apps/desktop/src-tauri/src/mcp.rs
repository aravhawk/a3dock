//! MCP server so coding agents on this computer (Claude Code, Codex) can drive A3Dock:
//! streamable HTTP on loopback, one JSON response per request. Local processes are trusted
//! (they run as the user, who controls the connected accounts); Host and Origin checks keep web
//! pages out.

use crate::app::App;
use crate::machine::login::Cancelled;
use crate::machine::signin::Agent;
use anyhow::{anyhow, bail, Context, Result};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::header::{HOST, ORIGIN};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use crate::process::command;
use tokio::sync::OnceCell;

pub const MCP_PORT: u16 = 47730;
const NAME: &str = crate::branding::NAME;
const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];
const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";
/// Longer calls answer early and finish in the background, staying under clients' tool
/// timeouts (Codex: 60 s).
const WAIT: Duration = Duration::from_secs(40);

const INSTRUCTIONS: &str = "Manage remote T3 Code machines. list_machines gives account IDs, current machines, \
capabilities, sleep behavior and cost information. Pass account to address a different connected workspace. \
Use machine name or ID within that account. Check capabilities before requesting sleep or resizing. \
A linked machine is also available to T3 Code as an environment.";

pub fn url() -> String {
    format!("http://127.0.0.1:{MCP_PORT}/mcp")
}

pub async fn serve(app: Arc<App>) -> Result<()> {
    listen(app).await
}

pub async fn serve_fleet(fleet: Arc<crate::fleet::Fleet>) -> Result<()> {
    listen(fleet).await
}

async fn listen<T: Tools>(tools: Arc<T>) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", MCP_PORT))
        .await
        .with_context(|| format!("listening on port {MCP_PORT}"))?;
    axum::serve(listener, router(tools)).await?;
    Ok(())
}

/// What `tools/call` runs; a trait so the protocol is testable without a real app.
trait Tools: Send + Sync + 'static {
    fn call(self: Arc<Self>, call: Call) -> impl Future<Output = Result<String>> + Send;
    fn scoped(self: Arc<Self>, account: Option<String>, call: Call) -> impl Future<Output = Result<String>> + Send {
        async move {
            if account.is_some() {
                bail!("This server manages a single account.");
            }
            self.call(call).await
        }
    }
}

/// `tools/call` params: the tool's name and its arguments.
#[derive(Debug, Deserialize)]
#[serde(tag = "name", content = "arguments", rename_all = "snake_case")]
enum Call {
    ListMachines {},
    CreateMachine {
        name: String,
        size: Option<String>,
        template: Option<bool>,
        #[serde(default)]
        projects: Vec<String>,
    },
    ListProjects {},
    AddProject { machine: String, project: String },
    WakeMachine { machine: String },
    SleepMachine { machine: String },
    ResizeMachine { machine: String, size: String },
    KeepAwake { machine: String, minutes: u32 },
    SignInAgent { machine: String, agent: String },
    SignInGithub { machine: String },
    OpenTerminal { machine: String },
    TurnOnConnect { machine: String },
    MachineDetails { machine: String },
    SetAutoSleep { machine: String, on: bool },
    OpenInT3 { machine: String },
    AddToT3 { machine: String },
    DeleteMachine {
        machine: String,
        #[serde(default)]
        discard: bool,
    },
}

// Keep Axum's 2 MiB ceiling explicit. The limit applies as the body streams in,
// including requests with no Content-Length, before allocating a JSON tree.
const MAX_MESSAGE_BYTES: usize = 2 * 1024 * 1024;

fn router<T: Tools>(tools: Arc<T>) -> Router {
    // Only POST is routed, so GET gets 405.
    Router::new()
        .route("/mcp", post(handle::<T>))
        .layer(DefaultBodyLimit::max(MAX_MESSAGE_BYTES))
        .with_state(tools)
}

async fn handle<T: Tools>(State(tools): State<Arc<T>>, headers: HeaderMap, body: Bytes) -> Response {
    if !from_local_process(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(Json(request)) = Json::<Value>::from_bytes(&body) else {
        return Json(reply(Value::Null, Err((-32700, "parse error".into())))).into_response();
    };
    // MCP uses JSON-RPC 2.0 with named parameters and string or integer IDs.
    // Notifications omit the ID. Reject malformed envelopes before running a tool.
    if request["jsonrpc"] != "2.0"
        || request["method"].as_str().is_none_or(str::is_empty)
        || request.get("id").is_some_and(|id| !(id.is_string() || id.is_i64() || id.is_u64()))
        || request.get("params").is_some_and(|params| !params.is_object())
    {
        return Json(reply(Value::Null, Err((-32600, "invalid request".into())))).into_response();
    }
    match dispatch(tools, request).await {
        Some(response) => Json(response).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

/// Keeps web pages out: browsers send `Origin` on every POST (even from a localhost page)
/// and agents' MCP clients never do; a local `Host` also blocks DNS rebinding.
fn from_local_process(headers: &HeaderMap) -> bool {
    !headers.contains_key(ORIGIN)
        && headers.get(HOST).and_then(|h| h.to_str().ok()).is_some_and(|host| {
            url::Url::parse(&format!("http://{host}"))
                .is_ok_and(|u| matches!(u.host_str(), Some("localhost" | "127.0.0.1")))
        })
}

/// The response to a JSON-RPC message; none for notifications.
async fn dispatch<T: Tools>(tools: Arc<T>, request: Value) -> Option<Value> {
    let id = request.get("id")?.clone();
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    let account = params["arguments"].get("account");
    if request["method"] == "tools/call" && account.is_some_and(|v| v.as_str().is_none_or(str::is_empty)) {
        return Some(reply(id, Err((-32602, "Select an account ID from list_machines.".into()))));
    }
    let account = account.and_then(Value::as_str).map(str::to_owned);
    let result = match request["method"].as_str().unwrap_or_default() {
        "initialize" => Ok(initialize(&params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_list() })),
        "tools/call" => match parse_call(params) {
            Ok(call) => Ok(match tools.scoped(account, call).await {
                Ok(text) => content(text, false),
                Err(e) => content(format!("{e:#}"), true),
            }),
            Err(e) => Err((-32602, format!("invalid tool call: {e}"))),
        },
        method => Err((-32601, format!("unknown method {method}"))),
    };
    Some(reply(id, result))
}

fn reply(id: Value, result: Result<Value, (i64, String)>) -> Value {
    match result {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, message)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
    }
}

fn initialize(params: &Value) -> Value {
    let asked = params["protocolVersion"].as_str().unwrap_or_default();
    let version = PROTOCOL_VERSIONS.iter().find(|v| **v == asked).unwrap_or(&DEFAULT_PROTOCOL_VERSION);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": NAME, "version": env!("CARGO_PKG_VERSION") },
        "instructions": INSTRUCTIONS,
    })
}

fn parse_call(mut params: Value) -> serde_json::Result<Call> {
    if let Some(p) = params.as_object_mut() {
        p.entry("arguments").or_insert_with(|| json!({}));
    }
    serde_json::from_value(params)
}

fn content(text: String, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
}

fn tool_list() -> Value {
    let machine = json!({ "type": "string", "description": "Machine name or id" });
    let sizes = crate::machine::provision::sizes();
    let size = |description: &str| {
        let ids: Vec<&str> = sizes.iter().map(|s| s.id).collect();
        json!({ "type":"string", "enum":ids, "description":format!("{description}. Exact resources and pricing depend on the provider.") })
    };
    let tool = |name: &str, description: &str, mut properties: Value, required: &[&str]| {
        properties["account"] = json!({"type":"string","description":"Provider/account ID from list_machines. Defaults to the selected account."});
        json!({
            "name": name,
            "description": description,
            "inputSchema": { "type": "object", "properties": properties, "required": required },
        })
    };
    json!([
        tool(
            "list_machines",
            "Lists connected accounts, selected provider capabilities and this account's machines. \
             Each machine reports its ID, name, size, power, work, projects, agents, T3 Connect, \
             template, disk and available costs. A sleepWarning means billing may continue. \
             Costs use UTC periods. Check costs.source for billed or estimated values and costs.current \
             for freshness. Null source means no meter. Untracked machines may be in use on other computers. \
             Configure the base environment or provider templates in the desktop app.",
            json!({}),
            &[],
        ),
        tool(
            "create_machine",
            "Creates a billable remote machine with T3 Code or attaches the configured SSH host. When it is ready, \
             T3 Code shows the user a dialog to add it as a backend; tell the user to confirm it there. \
             `projects` (ids from list_projects) are then added to it as add_project does.",
            json!({
                "name": { "type": "string", "description": "Unique machine name" },
                "size": size("Defaults to small"),
                "template": { "type": "boolean", "description": "Use the selected account's default template. Defaults to true when one is selected." },
                "projects": { "type": "array", "items": { "type": "string" }, "description": "Project ids from list_projects" },
            }),
            &["name"],
        ),
        tool(
            "list_projects",
            "The user's T3 Code projects on this computer that can be added to a machine (those with a \
             git remote): id, title, path and repoKey. A machine already has the ones whose repoKey \
             list_machines shows under its projects.",
            json!({}),
            &[],
        ),
        tool(
            "add_project",
            "Adds one of the user's T3 Code projects to a machine as T3 Code's own \"Add to another \
             machine\" does: clones it from its git remote there, registers it as a T3 project and \
             copies its env files. Returns once cloned. A clone GitHub refuses needs GitHub signed in on \
             that machine with an account that has access (sign_in_github).",
            json!({
                "machine": machine,
                "project": { "type": "string", "description": "Project id, title or path from list_projects" },
            }),
            &["machine", "project"],
        ),
        tool(
            "wake_machine",
            "Wakes a sleeping machine and waits until it is up. Machines also wake on their own when \
             used from T3 Code, so this is only needed to prepare one ahead of time.",
            json!({ "machine": machine }),
            &["machine"],
        ),
        tool(
            "sleep_machine",
            "Puts a machine to sleep now instead of after 3 idle minutes. Refused while an agent works on it.",
            json!({ "machine": machine }),
            &["machine"],
        ),
        tool(
            "keep_awake",
            "Keeps a machine up even when nobody uses it (e.g. a dev server or long job the agent \
             watches) for `minutes`, waking it if asleep; it ends by itself. minutes 0 ends it now. \
             To keep it up until stopped, use set_auto_sleep with on false. The user pays per minute awake.",
            json!({
                "machine": machine,
                "minutes": { "type": "integer", "minimum": 0, "maximum": 1440, "description": "0 turns it off" },
            }),
            &["machine", "minutes"],
        ),
        tool(
            "resize_machine",
            "Changes a machine's size. An idle or asleep machine is resized now (woken if asleep; the VM reboots, \
             so T3 there is unavailable for about 10 seconds); a working one (agent or build), or one where an agent \
             waits on the user, is resized once it next goes idle.",
            json!({ "machine": machine, "size": size("New size") }),
            &["machine", "size"],
        ),
        tool(
            "sign_in_agent",
            "Signs a coding agent in on a machine with the vendor's own login. Opens the sign-in page in \
             the user's browser on this computer; the user must click Authorize there, so tell them to. \
             The credential is created on the machine; this computer's logins are not touched.",
            json!({
                "machine": machine,
                "agent": {
                    "type": "string",
                    "enum": ["claudeAgent", "codex"],
                    "description": "The agent's instanceId, as list_machines' agents give it",
                },
            }),
            &["machine", "agent"],
        ),
        tool(
            "sign_in_github",
            "Signs GitHub in on a machine with `gh auth login`, so clones and pushes there use the user's GitHub \
             account. Opens GitHub's device page in the user's browser on this computer and shows the code to \
             type in the menu bar panel (list_machines' login.code has it too); the user must enter it and approve, so tell them to.",
            json!({ "machine": machine }),
            &["machine"],
        ),
        tool(
            "open_terminal",
            "Opens an SSH or private browser terminal for the user on this computer.",
            json!({ "machine": machine }),
            &["machine"],
        ),
        tool(
            "turn_on_connect",
            "Turns on T3 Connect on a machine, so the user's other devices (the T3 Code phone app, a \
             browser) reach it with their T3 account. Opens T3's sign-in page in the user's browser on \
             this computer; the user must approve it there, so tell them to. Restarts T3 on the \
             machine, so it refuses while an agent works there or waits on the user. A sleeping machine still wakes only \
             through the desktop app on this computer or for its own scheduled work.",
            json!({ "machine": machine }),
            &["machine"],
        ),
        tool(
            "machine_details",
            "One machine's cost today and this month, time awake today and creation time. Never wakes it.",
            json!({ "machine": machine }),
            &["machine"],
        ),
        tool(
            "set_auto_sleep",
            "Enables the account's configured idle timer or keeps the machine awake. Disabling the timer \
             wakes a sleeping machine and can incur charges. Requires autoSleep.",
            json!({ "machine": machine, "on": { "type": "boolean" } }),
            &["machine", "on"],
        ),
        tool(
            "open_in_t3",
            "Shows the machine to the user in the T3 Code desktop app, on its most recent thread. If T3 \
             Code doesn't have the machine yet, shows its dialog to add it instead.",
            json!({ "machine": machine }),
            &["machine"],
        ),
        tool(
            "add_to_t3",
            "Shows T3 Code's dialog to add this machine again (e.g. after the user removed it there); \
             the user confirms in T3 Code.",
            json!({ "machine": machine }),
            &["machine"],
        ),
        tool(
            "delete_machine",
            "Permanently deletes a cloud machine, including unpushed work. For Custom SSH this only detaches \
             the server and hosting charges continue. Ask the user first. Refuses during work unless discard is true.",
            json!({ "machine": machine, "discard": { "type": "boolean", "description": "Delete even while work runs" } }),
            &["machine"],
        ),
    ])
}

impl Call {
    /// The answer when the call outlasts `WAIT`.
    fn pending(&self) -> String {
        match self {
            Self::CreateMachine { name, .. } => format!(
                "Creating {name}, about half a minute. list_machines shows its progress. When it is ready, \
                 T3 Code asks the user to add it as a backend."
            ),
            Self::SignInGithub { machine } => format!(
                "GitHub's sign-in for {machine} is open in the browser; the user must enter the code {NAME} shows and \
                 approve. list_machines shows github: true once done."
            ),
            Self::SignInAgent { machine, agent } => format!(
                "The {agent} sign-in for {machine} is open in the browser; the user must click Authorize. \
                 list_machines shows {agent} signed in under agents once done."
            ),
            Self::AddProject { machine, project } => format!(
                "Still cloning {project} onto {machine}; list_machines shows its progress under the machine's projects."
            ),
            Self::TurnOnConnect { machine } => format!(
                "T3's sign-in page for {machine} is open in the browser; the user must approve it. \
                 list_machines shows connect: true once other devices can reach it."
            ),
            _ => "Still running in the background; list_machines shows the machine's state.".into(),
        }
    }
}

impl Tools for crate::fleet::Fleet {
    async fn call(self: Arc<Self>, call: Call) -> Result<String> {
        self.scoped(None, call).await
    }

    async fn scoped(self: Arc<Self>, account: Option<String>, call: Call) -> Result<String> {
        let app = self.app(account.as_deref())?;
        // The user may switch accounts while the tool is running.
        let selected = app.profile.id();
        let listing = matches!(call, Call::ListMachines {});
        let result = app.call(call).await?;
        if !listing {
            return Ok(result);
        }
        let mut response: Value = serde_json::from_str(&result)?;
        response["accounts"] = json!(
            self.accounts()
                .iter()
                .map(|a| json!({
                    "id":a.profile.id(),"provider":a.profile.provider,"machines":a.machines,"awake":a.awake,
                    "billingWarnings":a.warnings,"ready":a.ready,
                }))
                .collect::<Vec<_>>()
        );
        response["account"] = json!(selected);
        Ok(response.to_string())
    }
}

impl Tools for App {
    async fn call(self: Arc<Self>, call: Call) -> Result<String> {
        let pending = call.pending();
        let (tx, rx) = tokio::sync::oneshot::channel();
        // Detached, so a client that gives up does not cancel the work halfway.
        tokio::spawn(async move {
            // A sign-in the user cancelled needs no telling.
            if let Err(Err(e)) = tx.send(run(&self, call).await)
                && !e.is::<Cancelled>()
            {
                tracing::warn!("tool call the client stopped waiting for: {e:#}");
                self.shared.notify(NAME, crate::cloud::plain(&e));
            }
        });
        match tokio::time::timeout(WAIT, rx).await {
            Ok(result) => result?,
            Err(_) => Ok(pending),
        }
    }
}

async fn run(app: &Arc<App>, call: Call) -> Result<String> {
    Ok(match call {
        Call::ListMachines {} => {
            let (base_env, template) = app.base_env().map(|e| e.view()).unwrap_or_default();
            json!({ "provider": app.provider().info(), "catalog":app.templates.view(), "machines": app.views(), "costs": app.costs(), "untracked": app.untracked(), "template": template, "baseEnv": base_env })
                .to_string()
        }
        Call::CreateMachine { name, size, template, projects } => {
            let template = template.unwrap_or(app.has_template());
            let m = app.create_machine(&name, size.as_deref().unwrap_or("small"), template, projects).await?;
            format!(
                "Created {} ({}). T3 Code now asks the user to add it as a backend; tell them to confirm.",
                m.record().name,
                m.id()
            )
        }
        Call::ListProjects {} => serde_json::to_string(&app.local_projects().await?)?,
        Call::AddProject { machine, project } => {
            let m = app.machine(&machine)?;
            let p = app.add_project(&m, &project).await?;
            format!("{} is on {} now, in T3 Code.", p.title, m.record().name)
        }
        Call::WakeMachine { machine } => {
            let m = app.machine(&machine)?;
            m.ensure_awake("an agent's wake_machine").await?;
            format!("{} is awake.", m.record().name)
        }
        Call::SleepMachine { machine } => {
            let m = app.machine(&machine)?;
            m.sleep_now().await?;
            format!("{} is going to sleep.", m.record().name)
        }
        Call::KeepAwake { machine, minutes } => {
            let m = app.machine(&machine)?;
            let name = m.record().name;
            m.keep_awake(Some(minutes)).await?;
            match minutes {
                0 => format!("{name} sleeps as usual again."),
                n => format!("{name} stays awake for {n} minutes."),
            }
        }
        Call::ResizeMachine { machine, size } => {
            let m = app.machine(&machine)?;
            m.resize(&size).await?;
            format!("{} is set to {size}; it is resized now if it was idle (T3 there restarts), else once it next goes idle.", m.record().name)
        }
        Call::SignInAgent { machine, agent } => {
            let Some(agent) = Agent::from_instance(&agent) else {
                bail!("agent must be claudeAgent or codex");
            };
            let m = app.machine(&machine)?;
            m.sign_in(agent).await?;
            format!("{} is signed in on {}.", agent.name(), m.record().name)
        }
        Call::SignInGithub { machine } => {
            let m = app.machine(&machine)?;
            m.sign_in_github().await?;
            format!("GitHub is signed in on {}.", m.record().name)
        }
        Call::OpenTerminal { machine } => {
            app.open_terminal(&machine).await?;
            format!("Opened a terminal on {machine}.")
        }
        Call::TurnOnConnect { machine } => {
            let m = app.machine(&machine)?;
            m.turn_on_connect().await?;
            format!("T3 Connect is on for {}: the user's other devices reach it with their T3 account.", m.record().name)
        }
        Call::MachineDetails { machine } => serde_json::to_string(&app.details(&machine)?)?,
        Call::SetAutoSleep { machine, on } => {
            let m = app.machine(&machine)?;
            m.keep_awake(if on { Some(0) } else { None }).await?;
            match on {
                true => format!("{} uses the {}-minute idle timer again.", m.record().name, app.settings().idle_minutes),
                false => format!("{} stays up until auto sleep is turned back on.", m.record().name),
            }
        }
        Call::OpenInT3 { machine } => {
            let m = app.machine(&machine)?;
            app.open_in_t3(&m, m.latest_thread().await.as_deref())?;
            format!("Showed {} in T3 Code.", m.record().name)
        }
        Call::AddToT3 { machine } => {
            let m = app.machine(&machine)?;
            app.pair(&m)?;
            format!("T3 Code now asks the user to add {}; tell them to confirm.", m.record().name)
        }
        Call::DeleteMachine { machine, discard } => {
            let m = app.machine(&machine)?;
            let record = m.record();
            app.delete_machine(&m, discard).await?;
            let name = record.name;
            let outcome = if app.provider().detach_only(&record.id) {
                format!("Detached {name}. The host is still running and may incur charges.")
            } else {
                format!("Removed {name}. The app will verify deletion with the provider.")
            };
            if record.client_tokens.is_empty() {
                outcome
            } else {
                format!("{outcome} Remove its entry in T3 Code under Settings → Environments.")
            }
        }
    })
}

/// A coding agent CLI that can use this server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Client {
    ClaudeCode,
    Codex,
}

impl Client {
    fn cli(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude",
            Self::Codex => "codex",
        }
    }

    fn add_args(self) -> Vec<String> {
        let args: &[&str] = match self {
            Self::ClaudeCode => &["mcp", "add", "--transport", "http", "--scope", "user", NAME],
            Self::Codex => &["mcp", "add", NAME, "--url"],
        };
        args.iter().map(|a| a.to_string()).chain([url()]).collect()
    }
}

/// Whether the client's CLI is on this computer at all.
pub async fn installed(client: Client) -> bool {
    locate(client.cli()).await.is_some()
}

pub async fn registered(client: Client) -> bool {
    run_cli(client, &["mcp".into(), "get".into(), NAME.into()]).await.is_ok()
}

/// Adds this server to the client's user config; nothing to do when it is there already.
pub async fn register(client: Client) -> Result<()> {
    if registered(client).await {
        return Ok(());
    }
    run_cli(client, &client.add_args()).await
}

async fn run_cli(client: Client, args: &[String]) -> Result<()> {
    let cli = client.cli();
    let bin = locate(cli).await.ok_or_else(|| anyhow!("the {cli} CLI is not installed"))?;
    // Its directory first, so a Node CLI finds the `node` installed next to it.
    let dirs = bin.parent().map(PathBuf::from).into_iter();
    let search = login_path().await.cloned().or_else(|| std::env::var_os("PATH")).unwrap_or_default();
    let path = std::env::join_paths(dirs.chain(std::env::split_paths(&search)))?;
    let out = command(&bin).args(args).env("PATH", path).stdin(Stdio::null()).output().await?;
    if !out.status.success() {
        bail!("{cli} {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// On PATH, else on the login shell's PATH.
async fn locate(cli: &str) -> Option<PathBuf> {
    if let Ok(bin) = which::which(cli) {
        return Some(bin);
    }
    which::which_in(cli, login_path().await, std::env::current_dir().ok()?).ok()
}

/// The login shell's PATH, read once: apps started from the Finder do not inherit it.
async fn login_path() -> Option<&'static OsString> {
    static PATH: OnceCell<Option<OsString>> = OnceCell::const_new();
    PATH.get_or_init(|| async {
        let shell = std::env::var("SHELL").ok()?;
        let out = command(shell)
            .args(["-lic", "echo \"$PATH\""])
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output();
        let out = tokio::time::timeout(Duration::from_secs(5), out).await.ok()?.ok()?;
        // Last line: an interactive shell may print its own output first.
        let path = String::from_utf8_lossy(&out.stdout).lines().last()?.trim().to_owned();
        (!path.is_empty()).then(|| path.into())
    })
    .await
    .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_fleet_tool_routes_to_its_account_and_rejects_a_disconnected_target() {
        use crate::{
            agent37::fake::FakeAgent37,
            app::Workspace,
            cloud::{Profile, ProviderId, ProviderRegistry},
            fleet::Fleet,
            keychain::KeyStore,
            machine::tests::{desktop, temp_dir},
        };
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = Cleanup(temp_dir("mcp-accounts"));
        let fleet = Arc::new(Fleet::default());
        fleet.load(&dir.0).unwrap();
        let legacy = Profile::legacy();
        let host = Profile {
            provider: ProviderId::Ssh,
            account: "work".into(),
            workspace: "test-host".into(),
            endpoint: String::new(),
        };
        let mut profiles = fleet.profiles();
        profiles.select(host.clone()).unwrap();
        fleet.commit(&dir.0, profiles).unwrap();
        let fake = FakeAgent37::start().await;
        // No SSH command is possible during inventory of an unattached host.
        let ssh = ProviderRegistry::connect(&host, "", &KeyStore::new(&dir.0)).unwrap();
        for (profile, provider) in [(&legacy, fake.client().into()), (&host, ssh)] {
            let data = profile.dir(&dir.0).unwrap();
            std::fs::create_dir_all(&data).unwrap();
            let workspace = Workspace { profile: profile.clone(), credential_id: "fixture".into(), ports: fleet.ports() };
            let app = App::with_provider(
                provider,
                workspace,
                desktop(&data, "1.0"),
                data,
                tokio::sync::mpsc::unbounded_channel().0,
                "a3dock-test",
                None,
            )
            .unwrap();
            fleet.insert(profile, app);
        }
        let list = |account| fleet.clone().scoped(account, Call::ListMachines {});
        let selected: Value = serde_json::from_str(&list(None).await.unwrap()).unwrap();
        assert_eq!(selected["account"], "ssh/work");
        for capability in ["autoSleep", "resize", "templateBuilder", "previews"] {
            assert_eq!(selected["provider"]["capabilities"][capability], true);
        }
        assert_eq!(selected["provider"]["sizing"], "container");
        assert_eq!(selected["accounts"].as_array().unwrap().len(), 2);
        let other: Value = serde_json::from_str(&list(Some(legacy.id())).await.unwrap()).unwrap();
        assert_eq!(other["account"], "agent37/default");
        assert_eq!(other["provider"]["capabilities"]["wallet"], true);
        assert_eq!(fleet.active(), Some(host.clone()));
        fleet.stop(&legacy.id());
        assert!(list(Some(legacy.id())).await.is_err());
        assert!(list(None).await.is_ok());
        fleet.stop(&host.id());
    }

    /// Echoes the parsed call; fails `sleep_machine`, and checks sizes as the app does.
    struct Echo;

    impl Tools for Echo {
        async fn call(self: Arc<Self>, call: Call) -> Result<String> {
            match call {
                Call::SleepMachine { .. } => bail!("an agent is working"),
                Call::ResizeMachine { size, .. } => Ok(crate::machine::provision::size(&size)?.id.into()),
                call => Ok(format!("{call:?}")),
            }
        }
    }

    async fn rpc(method: &str, params: Value) -> Value {
        let request = json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params });
        dispatch(Arc::new(Echo), request).await.unwrap()
    }

    #[tokio::test]
    async fn initialize_negotiates_the_version() {
        let r = rpc("initialize", json!({ "protocolVersion": "2025-03-26" })).await;
        assert_eq!(r["id"], 7);
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(r["result"]["serverInfo"]["name"], "A3Dock");
        assert_eq!(r["result"]["capabilities"], json!({ "tools": {} }));
        let r = rpc("initialize", json!({ "protocolVersion": "1999-01-01" })).await;
        assert_eq!(r["result"]["protocolVersion"], DEFAULT_PROTOCOL_VERSION);
    }

    #[tokio::test]
    async fn lists_tools_and_rejects_unknown_methods() {
        let tools = rpc("tools/list", json!({})).await["result"]["tools"].clone();
        let names: Vec<&str> = tools.as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names.len(), 17);
        assert!(names.contains(&"sign_in_github") && names.contains(&"open_terminal"));
        assert!(names.contains(&"sign_in_agent") && names.contains(&"delete_machine"));
        assert_eq!(rpc("ping", json!({})).await["result"], json!({}));
        assert_eq!(rpc("resources/list", json!({})).await["error"]["code"], -32601);
    }

    #[tokio::test]
    async fn calls_tools() {
        let r = rpc("tools/call", json!({ "name": "list_machines" })).await;
        assert_eq!(r["result"], content("ListMachines".into(), false));
        let r = rpc("tools/call", json!({ "name": "create_machine", "arguments": { "name": "dev" } })).await;
        assert_eq!(r["result"]["content"][0]["text"], r#"CreateMachine { name: "dev", size: None, template: None, projects: [] }"#);
        let r = rpc("tools/call", json!({ "name": "create_machine", "arguments": { "name": "dev", "size": "large", "template": false } })).await;
        assert_eq!(r["result"]["content"][0]["text"], r#"CreateMachine { name: "dev", size: Some("large"), template: Some(false), projects: [] }"#);
        let r = rpc("tools/call", json!({ "name": "sleep_machine", "arguments": { "machine": "dev" } })).await;
        assert_eq!(r["result"], content("an agent is working".into(), true));
        let r = rpc("tools/call", json!({ "name": "resize_machine", "arguments": { "machine": "dev", "size": "huge" } })).await;
        assert_eq!(r["result"], content("unknown size huge; A3Dock offers small and large".into(), true));
        let r = rpc("tools/call", json!({ "name": "resize_machine", "arguments": { "machine": "dev", "size": "large" } })).await;
        assert_eq!(r["result"], content("large".into(), false));
        for bad in [
            json!({ "name": "format_disk", "arguments": { "machine": "dev" } }),
            json!({ "name": "wake_machine", "arguments": {} }),
        ] {
            assert_eq!(rpc("tools/call", bad).await["error"]["code"], -32602);
        }
    }

    #[tokio::test]
    async fn every_tool_accepts_a_scope_and_invalid_accounts_never_fall_back_to_the_active_one() {
        for t in tool_list().as_array().unwrap() {
            assert_eq!(t["inputSchema"]["properties"]["account"]["type"], "string");
        }
        for account in [json!(123), json!(""), Value::Null] {
            let r =
                rpc("tools/call", json!({"name":"delete_machine", "arguments":{"machine":"dev", "account":account}})).await;
            assert_eq!(r["error"]["code"], -32602);
        }
        let r = rpc("tools/call", json!({"name":"list_machines", "arguments":{"account":"boat/default"}})).await;
        assert_eq!(r["result"], content("This server manages a single account.".into(), true));
    }

    async fn serve_echo() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router(Arc::new(Echo))).await });
        format!("http://{addr}/mcp")
    }

    async fn post(headers: &[(&str, &str)], body: Value) -> (StatusCode, String) {
        let mut req = reqwest::Client::new().post(serve_echo().await).json(&body);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let res = req.send().await.unwrap();
        (res.status(), res.text().await.unwrap())
    }

    #[tokio::test]
    async fn http_answers_requests_and_notifications() {
        let (status, body) = post(&[], json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" })).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["result"], json!({}));
        let (status, body) = post(&[], json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await;
        assert_eq!((status, body.as_str()), (StatusCode::ACCEPTED, ""));
        let ok = &[("host", "localhost:47730")];
        assert_eq!(post(ok, json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" })).await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn http_rejects_malformed_and_oversized_mcp_messages_before_dispatch() {
        let url = serve_echo().await;
        let client = reqwest::Client::new();
        let error = |code, message: &str| reply(Value::Null, Err((code, message.into())));
        let bad = client.post(&url).body("{").send().await.unwrap();
        assert_eq!(bad.json::<Value>().await.unwrap(), error(-32700, "parse error"));
        for message in [
            json!({"jsonrpc":"1.0", "id":1, "method":"ping"}),
            json!({"jsonrpc":"2.0", "id":null, "method":"ping"}),
            json!({"jsonrpc":"2.0", "id":{}, "method":"ping"}),
            json!({"jsonrpc":"2.0", "id":1, "method":42}),
            json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":[]}),
        ] {
            let response = client.post(&url).json(&message).send().await.unwrap();
            assert_eq!(response.json::<Value>().await.unwrap(), error(-32600, "invalid request"), "{message}");
        }
        // A valid ping with whitespace padding, streamed without a Content-Length.
        let ping = br#"{"jsonrpc":"2.0","id":"request","method":"ping"}"#;
        let chunks = futures_util::stream::iter([
            Ok::<_, std::io::Error>(vec![b' '; MAX_MESSAGE_BYTES - ping.len() + 1]),
            Ok(ping.to_vec()),
        ]);
        let response = client.post(url).body(reqwest::Body::wrap_stream(chunks)).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn http_rejects_web_pages_and_get() {
        let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
        for headers in [
            &[("host", "evil.example:47730")][..],
            &[("host", "localhost.evil.example")],
            &[("origin", "https://evil.example")],
            &[("origin", "http://localhost:3000"), ("host", "localhost:47730")],
            &[("origin", "null")],
        ] {
            assert_eq!(post(headers, ping.clone()).await.0, StatusCode::FORBIDDEN, "{headers:?}");
        }
        let res = reqwest::get(serve_echo().await).await.unwrap();
        assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED);
    }
}
