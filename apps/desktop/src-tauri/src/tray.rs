//! The tray app: tray icon, the popover window, and the commands the UI calls.
//! Contract with the UI: docs/ui-contract.md.

#[path = "tray_accounts.rs"]
mod accounts;
#[cfg(any(target_os = "macos", test))]
#[path = "tray_click.rs"]
mod tray_click;
use accounts::init;
use crate::cloud::{LaunchOptions, ProviderInfo, ProviderRegistry, Profile};
use crate::fleet::{AccountView, Fleet};
use crate::app::{self, App, Costs, MachineView, Setup};
use crate::baseenv::{BaseEnv, BaseEnvView, StepId, TemplateView};
use crate::keychain::KeyStore;
use crate::machine::provision::{self, SizeInfo};
use crate::machine::Event;
use crate::mcp;
use crate::store::Settings;
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, State, WindowEvent};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tauri_plugin_notification::NotificationExt;

const PANEL: &str = "panel";
const ACCOUNT_EVERY: Duration = Duration::from_secs(300);
/// How often the base env's checklist is read again while the panel is shown.
const BASE_ENV_EVERY: Duration = Duration::from_secs(20);
/// macOS tints the black template icon to its menu bar; other trays show it as is, and their
/// panels are often dark, so they get the app icon.
const TRAY_ICON: &[u8] = if cfg!(target_os = "macos") {
    include_bytes!("../icons/tray@2x.png")
} else {
    include_bytes!("../icons/64x64.png")
};

#[derive(Default)]
struct Ui {
    #[cfg(target_os = "macos")]
    tray_click: Mutex<tray_click::TrayClick>,
    fleet: Arc<Fleet>,
    /// The app's MCP server: stopped with the app when the key is forgotten.
    mcp_server: Mutex<Option<tauri::async_runtime::JoinHandle<()>>>,
    tasks: Mutex<std::collections::HashMap<String, Vec<tauri::async_runtime::JoinHandle<()>>>>,
    setup: Mutex<SetupState>,
    account: Mutex<Option<(String, crate::cloud::Wallet)>>,
    mcp: Mutex<McpStatus>,
    /// No tray to open the panel from, so it is an ordinary window: see `follow_tray_host`.
    windowed: AtomicBool,
    /// One `init` at a time: the startup check and "Check again" must not both build an App.
    init_lock: tokio::sync::Mutex<()>,
    /// Switching the visible account is safe while applying a profile. Replacing a credential is not.
    credential_lock: tokio::sync::Mutex<()>,
    /// The state the panel was last sent.
    sent: Mutex<Option<UiState>>,
}

/// Whether each coding agent CLI has A3Dock's MCP server; `None`: that CLI is not installed.
#[derive(Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct McpStatus {
    claude_code: Option<bool>,
    codex: Option<bool>,
}

async fn mcp_status() -> McpStatus {
    let status = |client| async move {
        if mcp::installed(client).await { Some(mcp::registered(client).await) } else { None }
    };
    let (claude_code, codex) = tokio::join!(status(mcp::Client::ClaudeCode), status(mcp::Client::Codex));
    McpStatus { claude_code, codex }
}

async fn refresh_mcp(handle: &AppHandle) {
    let status = mcp_status().await;
    *handle.state::<Ui>().mcp.lock().unwrap() = status;
    emit_state(handle);
}

#[derive(Clone, Default)]
struct SetupState {
    setup: Setup,
    busy: bool,
}

#[derive(Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct UiState {
    providers: &'static [ProviderInfo],
    active_profile: Option<Profile>,
    connection: Option<String>,
    active_provider: Option<&'static ProviderInfo>,
    accounts: Vec<AccountView>,
    oauth_client_id: Option<&'static str>,
    app_name: &'static str,
    setup: Setup,
    setup_busy: bool,
    account: Option<crate::cloud::Wallet>,
    machines: Vec<MachineView>,
    costs: Costs,
    settings: Settings,
    sizes: Vec<SizeInfo>,
    disk_monthly_per_gb: Option<f64>,
    template: Option<TemplateView>,
    base_env: Option<BaseEnvView>,
    catalog: crate::templates::Catalog,
    template_busy: bool,
    checklist: crate::templates::Checklist,
    mcp: McpStatus,
}

impl Ui {
    fn app(&self) -> Result<Arc<App>, String> {
        self.fleet.app(None).map_err(err)
    }

    fn connected(&self, connection: &str) -> Res<Arc<App>> {
        self.fleet.connected(connection).map_err(err)
    }

    fn base_env(&self, connection: &str) -> Result<BaseEnv, String> {
        self.connected(connection)?.base_env().cloned().ok_or_else(|| "No earlier setup to resume. Open Templates to start a new one.".into())
    }

    fn state(&self) -> UiState {
        let setup = self.setup.lock().unwrap().clone();
        let active_profile = self.fleet.active();
        let app = active_profile.as_ref().and_then(|p| self.fleet.app(Some(&p.id())).ok());
        let (base_env, template) = app.as_ref().and_then(|a| a.base_env()).map(|env| env.view()).unwrap_or_default();
        UiState {
            active_provider: app.as_ref().map(|app| app.provider().info()),
            providers: ProviderRegistry::all(),
            active_profile,
            connection: app.as_ref().map(|app| app.connection.clone()),
            accounts: self.fleet.accounts(),
            app_name: crate::branding::NAME,
            oauth_client_id: option_env!("INSTABOX_OAUTH_CLIENT_ID"),
            setup: setup.setup,
            setup_busy: setup.busy,
            account: app.as_ref().and_then(|a| {
                self.account.lock().unwrap().as_ref().filter(|(id, _)| *id == a.connection).map(|(_, w)| w.clone())
            }),
            machines: app.as_ref().map(|a| a.views()).unwrap_or_default(),
            costs: app.as_ref().map(|a| a.costs()).unwrap_or_default(),
            settings: Settings {
                start_at_login: self.fleet.start_at_login(),
                ..app.as_ref().map(|a| a.settings()).unwrap_or_default()
            },
            sizes: provision::sizes_for(app.as_ref().map(|a| a.provider())),
            disk_monthly_per_gb: app.as_ref().and_then(|a| a.provider().monthly_per_gb()),
            template,
            base_env,
            catalog: app.as_ref().map(|a| a.templates.view()).unwrap_or_default(),
            checklist: app.as_ref().map(|a| a.templates.checklist()).unwrap_or_default(),
            template_busy: app.as_ref().is_some_and(|a| a.templates.busy()),
            mcp: self.mcp.lock().unwrap().clone(),
        }
    }
}

/// Sends the panel the state if it changed. A hidden panel gets it as it opens.
fn emit_state(handle: &AppHandle) {
    let shown = handle.get_webview_window(PANEL).is_some_and(|p| p.is_visible().unwrap_or(false));
    send_state(handle, shown);
}

fn send_state(handle: &AppHandle, to_panel: bool) {
    let ui = handle.state::<Ui>();
    let state = {
        // Built under the lock: a concurrent call can't send an older state last.
        let mut sent = ui.sent.lock().unwrap();
        let state = ui.state();
        if to_panel && sent.as_ref() != Some(&state) {
            let _ = handle.emit("state", &state);
            *sent = Some(state.clone());
        }
        state
    };
    update_tray(handle, &state);
}

fn update_tray(handle: &AppHandle, state: &UiState) {
    let Some(tray) = handle.tray_by_id("main") else { return };
    let awake: usize = state.accounts.iter().map(|a| a.awake).sum();
    let warnings: usize = state.accounts.iter().map(|a| a.warnings).sum();
    let name = crate::branding::NAME;
    let tip = if warnings > 0 {
        format!("{name} · {warnings} billing warnings")
    } else if awake > 0 {
        format!("{name} · {awake} awake")
    } else {
        format!("{name} · no machines awake")
    };
    let _ = tray.set_tooltip(Some(tip));
}

fn refresh_templates(handle: &AppHandle, app: &Arc<App>) {
    if !app.shared.key_vouched() || app.provider().agent37().is_none() {
        return;
    }
    let handle = handle.clone();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let Some(client) = app.provider().agent37() else { return };
        match app.templates.reconcile_agent37(client).await {
            Ok(true) => emit_state(&handle),
            Ok(false) => {}
            Err(e) => tracing::warn!("checking Agent37 templates: {e:#}"),
        }
    });
}

async fn refresh_account(handle: &AppHandle, app: &Arc<App>) {
    refresh_templates(handle, app);
    let ui = handle.state::<Ui>();
    match app.provider().wallet().await {
        Ok(wallet) if ui.app().is_ok_and(|current| Arc::ptr_eq(&current, app)) => {
            *ui.account.lock().unwrap() = wallet.map(|w| (app.connection.clone(), w));
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("reading the provider balance: {e:#}"),
    }
}

async fn events(handle: AppHandle, app: Arc<App>, mut rx: tokio::sync::mpsc::UnboundedReceiver<Event>) {
    while let Some(ev) = rx.recv().await {
        match ev {
            Event::Persist => app.save(),
            Event::Changed => emit_state(&handle),
            Event::Notify { title, body } => notify(&handle, &title, &body),
        }
    }
}

/// The wallet changes slowly; refreshed on a timer, while this app runs on its key.
async fn background(handle: AppHandle, app: Arc<App>) {
    loop {
        tokio::time::sleep(ACCOUNT_EVERY).await;
        app.templates.pause_if_idle(&app).await;
        if handle.state::<Ui>().app().is_ok_and(|current| Arc::ptr_eq(&current, &app)) {
            refresh_account(&handle, &app).await;
            emit_state(&handle);
        }
    }
}

/// Reads the base env's checklist again every 20 s while the panel is shown: a sign-in made in
/// its terminal shows up. Ends with the app (`stop`).
async fn refresh_base_env(handle: AppHandle, env: BaseEnv) {
    let mut tick = tokio::time::interval(BASE_ENV_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let shown = handle.get_webview_window(PANEL).is_some_and(|p| p.is_visible().unwrap_or(false));
        if shown && let Err(e) = env.refresh().await {
            tracing::debug!("checking the base env: {e:#}");
        }
    }
}

fn notify(handle: &AppHandle, title: &str, body: &str) {
    let _ = handle.notification().builder().title(title).body(body).show();
}

fn apply_autostart(handle: &AppHandle, on: bool) -> Result<(), tauri_plugin_autostart::Error> {
    let autolaunch = handle.autolaunch();
    if on { autolaunch.enable() } else { autolaunch.disable() }
}

/// The clicked tray icon: its rect, and the cursor that says which screen it is on (each screen
/// has its own menu bar).
struct Anchor {
    icon: tauri::Rect,
    cursor: PhysicalPosition<f64>,
}

fn click_panel(handle: &AppHandle, button: MouseButtonState, anchor: Anchor) {
    let Some(panel) = handle.get_webview_window(PANEL) else { return };
    #[cfg(target_os = "macos")]
    let close = {
        let visible = panel.is_visible().unwrap_or(false);
        let ui = handle.state::<Ui>();
        let mut click = ui.tray_click.lock().unwrap();
        if button == MouseButtonState::Down {
            click.press(visible, std::time::Instant::now());
            return;
        }
        click.release(visible)
    };
    #[cfg(not(target_os = "macos"))]
    let close = {
        if button != MouseButtonState::Up {
            return;
        }
        panel.is_visible().unwrap_or(false)
    };
    if close {
        let _ = panel.hide();
    } else {
        open_panel(handle, Some(anchor));
    }
}

fn windowed(handle: &AppHandle) -> bool {
    handle.state::<Ui>().windowed.load(Ordering::Relaxed)
}

/// Shows the panel: under the tray icon, or as it was left when it is a window.
fn open_panel(handle: &AppHandle, anchor: Option<Anchor>) {
    let Some(panel) = handle.get_webview_window(PANEL) else { return };
    if !windowed(handle) {
        place_under_tray(handle, &panel, anchor);
    }
    show_focused(&panel);
    send_state(handle, true);
    if let Ok(app) = handle.state::<Ui>().app() {
        app.want_fresh_costs();
        refresh_templates(handle, &app);
    }
    let handle = handle.clone();
    tauri::async_runtime::spawn(async move { refresh_mcp(&handle).await });
}

fn place_under_tray(handle: &AppHandle, panel: &tauri::WebviewWindow, anchor: Option<Anchor>) {
    let anchor = anchor.or_else(|| {
        let cursor = handle.cursor_position().ok()?;
        // Linux trays don't say where their icon is; there the panel opens from the tray
        // menu, so the cursor that just picked "Open A3Dock" stands in for the icon.
        let icon = handle.tray_by_id("main")?.rect().ok().flatten().unwrap_or(tauri::Rect {
            position: cursor.into(),
            size: tauri::PhysicalSize::new(0, 0).into(),
        });
        Some(Anchor { icon, cursor })
    });
    if let Some(at) = anchor.and_then(|a| panel_position(handle, panel, &a)) {
        let _ = panel.set_position(at);
    }
}

/// Follows whether a tray can show A3Dock's icon. Linux desktops may have none (GNOME without
/// the AppIndicator extension): there the panel becomes an ordinary window, shown at once and
/// reopened by launching A3Dock again. Trays find icons through the StatusNotifierWatcher on
/// the session bus, so its owner coming and going switches modes, also when the tray starts
/// after A3Dock at login.
#[cfg(target_os = "linux")]
fn follow_tray_host(handle: &AppHandle) {
    use gtk::gio;
    let (appeared, vanished) = (handle.clone(), handle.clone());
    gio::bus_watch_name(
        gio::BusType::Session,
        "org.kde.StatusNotifierWatcher",
        gio::BusNameWatcherFlags::NONE,
        move |_, _, _| set_windowed(&appeared, false),
        move |_, _| set_windowed(&vanished, true),
    );
}

#[cfg(target_os = "linux")]
fn set_windowed(handle: &AppHandle, windowed: bool) {
    if handle.state::<Ui>().windowed.swap(windowed, Ordering::Relaxed) == windowed {
        return;
    }
    let Some(panel) = handle.get_webview_window(PANEL) else { return };
    let _ = panel.set_decorations(windowed);
    let _ = panel.set_skip_taskbar(!windowed);
    let _ = panel.set_always_on_top(!windowed);
    if windowed {
        // GTK centers it as it maps; the window is not mapped yet, so its size reads zero here.
        if let Ok(window) = panel.gtk_window() {
            gtk::prelude::GtkWindowExt::set_position(&window, gtk::WindowPosition::Center);
        }
        open_panel(handle, None);
    } else {
        let _ = panel.hide();
    }
}

/// Shows the panel with focus, so clicking elsewhere hides it.
fn show_focused(panel: &tauri::WebviewWindow) {
    let _ = panel.show();
    #[cfg(target_os = "linux")]
    {
        // `set_focus` is dropped while the queued show is pending, so GTK presents it here.
        let panel = panel.clone();
        let _ = panel.clone().run_on_main_thread(move || {
            if let Ok(window) = panel.gtk_window() {
                present(&window);
            }
        });
    }
    #[cfg(not(target_os = "linux"))]
    let _ = panel.set_focus();
}

/// Shows and focuses a window as of now. The click reached us through the tray host, so GTK has
/// no event time of ours: stamped "current time", window managers take it for focus stealing
/// and refuse. On X11 the server's clock gives a real time; Wayland has no such check here.
#[cfg(target_os = "linux")]
fn present(window: &gtk::ApplicationWindow) {
    use gtk::prelude::*;
    window.realize();
    match window.window().and_then(|w| w.downcast::<gdkx11::X11Window>().ok()) {
        Some(w) => window.present_with_time(gdkx11::x11_get_server_time(&w)),
        None => window.present(),
    }
}

/// A dropdown card under the tray icon (above it for a bottom taskbar), kept on its screen.
///
/// macOS reports the icon in points times its own screen's scale and each monitor in points
/// times its scale, so with mixed scales those "physical" ranges overlap: there everything is
/// worked out in points. Elsewhere physical coordinates are one consistent space.
fn panel_position(handle: &AppHandle, panel: &tauri::WebviewWindow, a: &Anchor) -> Option<tauri::Position> {
    const GAP: f64 = 6.0;
    let monitors = handle.available_monitors().ok()?;
    let unit = |m: &tauri::Monitor| if cfg!(target_os = "macos") { m.scale_factor() } else { 1.0 };
    let icon_in = |m: &tauri::Monitor| {
        let (at, size) = (a.icon.position.to_physical::<f64>(m.scale_factor()), a.icon.size.to_physical::<f64>(m.scale_factor()));
        let u = unit(m);
        (at.x / u, at.y / u, size.width / u, size.height / u)
    };
    let bounds = |m: &tauri::Monitor| {
        let u = unit(m);
        let (p, s) = (m.position(), m.size());
        (f64::from(p.x) / u, f64::from(p.y) / u, f64::from(s.width) / u, f64::from(s.height) / u)
    };
    let contains = |m: &tauri::Monitor| {
        let (x, y, ..) = icon_in(m);
        let (mx, my, mw, mh) = bounds(m);
        x >= mx && x < mx + mw && y >= my && y < my + mh
    };
    let monitor = if cfg!(target_os = "macos") {
        // Of the screens that could hold it, the one where the icon is menu-bar tall.
        const MENU_BAR_PT: f64 = 24.0;
        monitors.iter().filter(|m| contains(m)).min_by(|x, y| {
            let off = |m: &tauri::Monitor| (icon_in(m).3 / MENU_BAR_PT).ln().abs();
            off(x).total_cmp(&off(y))
        })
    } else {
        monitors.iter().find(|m| {
            let (mx, my, mw, mh) = bounds(m);
            a.cursor.x >= mx && a.cursor.x < mx + mw && a.cursor.y >= my && a.cursor.y < my + mh
        })
    }?;
    let (ix, iy, iw, ih) = icon_in(monitor);
    let (mx, my, mw, mh) = bounds(monitor);
    let logical = panel.outer_size().ok()?.to_logical::<f64>(panel.scale_factor().ok()?);
    let (w, h) = if cfg!(target_os = "macos") {
        (logical.width, logical.height)
    } else {
        (logical.width * monitor.scale_factor(), logical.height * monitor.scale_factor())
    };
    let gap = GAP * if cfg!(target_os = "macos") { 1.0 } else { monitor.scale_factor() };
    let x = (ix + iw / 2.0 - w / 2.0).clamp(mx + gap, (mx + mw - w - gap).max(mx + gap));
    let y = if iy < my + mh / 2.0 { iy + ih + gap } else { iy - h - gap };
    Some(if cfg!(target_os = "macos") {
        tauri::Position::Logical(tauri::LogicalPosition::new(x, y))
    } else {
        tauri::Position::Physical(tauri::PhysicalPosition::new(x.round() as i32, y.round() as i32))
    })
}

type Res<T = ()> = Result<T, String>;

fn err(e: anyhow::Error) -> String {
    tracing::info!("command failed: {e:#}");
    crate::cloud::plain(&e)
}

#[tauri::command]
fn get_state(ui: State<'_, Ui>) -> UiState {
    ui.state()
}

/// `template`: from the user's template; by default when there is one.
#[tauri::command]
async fn create_machine(
    ui: State<'_, Ui>,
    connection: String,
    name: String,
    size: String,
    template: Option<bool>,
    projects: Option<Vec<String>>,
    options: Option<LaunchOptions>,
) -> Res {
    let app = ui.connected(&connection)?;
    let template = template.unwrap_or(app.has_template());
    let projects = projects.unwrap_or_default();
    match options {
        Some(options) => app.launch(&name, &size, template, projects, options).await,
        None => app.create_machine(&name, &size, template, projects).await,
    }.map(drop).map_err(err)
}

/// This computer's T3 projects that can go to a machine.
#[tauri::command]
async fn local_projects(ui: State<'_, Ui>, connection: String) -> Res<Vec<crate::projects::Project>> {
    ui.connected(&connection)?.local_projects().await.map_err(err)
}

#[tauri::command]
async fn add_project(ui: State<'_, Ui>, connection: String, id: String, project_id: String) -> Res {
    let app = ui.connected(&connection)?;
    let machine = app.machine(&id).map_err(err)?;
    app.add_project(&machine, &project_id).await.map(drop).map_err(err)
}

#[tauri::command]
async fn wake_machine(ui: State<'_, Ui>, connection: String, id: String) -> Res {
    ui.connected(&connection)?.machine(&id).map_err(err)?.ensure_awake("the Wake now button").await.map_err(err)
}

#[tauri::command]
async fn sleep_machine(ui: State<'_, Ui>, connection: String, id: String) -> Res {
    ui.connected(&connection)?.machine(&id).map_err(err)?.sleep_now().await.map_err(err)
}

#[tauri::command]
async fn open_machine(ui: State<'_, Ui>, connection: String, id: String, thread: Option<String>) -> Res {
    let app = ui.connected(&connection)?;
    let machine = app.machine(&id).map_err(err)?;
    app.open_in_t3(&machine, thread.as_deref()).map_err(err)
}

#[tauri::command]
async fn pair_machine(ui: State<'_, Ui>, connection: String, id: String) -> Res {
    let app = ui.connected(&connection)?;
    let machine = app.machine(&id).map_err(err)?;
    app.pair(&machine).map_err(err)
}

/// The id of the thread "Open" goes to; never wakes the machine.
#[tauri::command]
async fn latest_thread(ui: State<'_, Ui>, connection: String, id: String) -> Res<Option<String>> {
    Ok(ui.connected(&connection)?.machine(&id).map_err(err)?.latest_thread().await)
}

/// For the details view; never wakes the machine.
#[tauri::command]
fn get_machine_details(ui: State<'_, Ui>, connection: String, id: String) -> Res<app::MachineDetails> {
    ui.connected(&connection)?.details(&id).map_err(err)
}

/// Signs an agent in on the machine through the vendor's own login in the browser. False when
/// the user cancelled it.
#[tauri::command]
async fn sign_in_agent(ui: State<'_, Ui>, connection: String, id: String, instance_id: String) -> Res<bool> {
    let agent = crate::machine::signin::Agent::from_instance(&instance_id)
        .ok_or("this agent has to be signed in from T3 Code's settings")?;
    finished(ui.connected(&connection)?.machine(&id).map_err(err)?.sign_in(agent).await)
}

/// `gh auth login` on the machine, with a device code in the browser. False when cancelled.
#[tauri::command]
async fn sign_in_github(ui: State<'_, Ui>, connection: String, id: String) -> Res<bool> {
    finished(ui.connected(&connection)?.machine(&id).map_err(err)?.sign_in_github().await)
}

/// Opens a private, short-lived terminal on the requested account.
#[tauri::command]
async fn open_terminal(ui: State<'_, Ui>, connection: String, id: String, request: Option<crate::proxy::preview::TerminalRequest>) -> Res {
    ui.connected(&connection)?.open_console(&id, &request.unwrap_or_default()).await.map_err(err)
}

#[tauri::command]
async fn listening_ports(ui: State<'_, Ui>, connection: String, id: String) -> Res<Vec<u16>> {
    ui.connected(&connection)?.machine(&id).map_err(err)?.listening_ports().await.map_err(err)
}

#[tauri::command]
async fn open_preview(ui: State<'_, Ui>, connection: String, id: String, port: u16) -> Res {
    ui.connected(&connection)?.machine(&id).map_err(err)?.open_preview(port).await.map_err(err)
}

/// The webview follows no links: the UI opens https pages with this.
#[tauri::command]
fn open_url(url: String) -> Res {
    app::open_web_page(&url).map_err(err)
}

/// Enumerate destination references and enrollment status without returning any secrets.
#[tauri::command]
fn developer_targets(ui: State<'_, Ui>, include_machines: Option<bool>) -> Vec<crate::developer::Choice> {
    ui.fleet.developer_targets(include_machines.unwrap_or(false))
}

#[tauri::command]
async fn sync_developer(
    ui: State<'_, Ui>,
    targets: Vec<crate::developer::Target>,
    settings: Option<crate::developer::Settings>,
    source: Option<crate::developer::Target>,
) -> Res<usize> {
    let _guard = ui.credential_lock.lock().await;
    ui.fleet.sync_developer(targets, settings, source).await.map_err(err)
}

#[tauri::command]
async fn sync_template(
    ui: State<'_, Ui>,
    source: crate::developer::Target,
    targets: Vec<crate::developer::Target>,
    credentials: bool,
) -> Res<usize> {
    let _guard = ui.credential_lock.lock().await;
    ui.fleet.sync_template(source, targets, credentials).map_err(err)
}

#[tauri::command]
async fn git_identity() -> [String; 2] {
    crate::developer::git_identity().await
}

#[tauri::command]
async fn template_action(ui: State<'_, Ui>, connection: String, request: crate::templates::Action) -> Res {
    let _guard = if matches!(request, crate::templates::Action::Forget { .. }) {
        Some(ui.credential_lock.lock().await)
    } else {
        None
    };
    let app = ui.connected(&connection)?;
    app.templates.run(&app, request).await.map_err(err)
}

#[tauri::command]
async fn start_base_env(ui: State<'_, Ui>, connection: String, edit: bool) -> Res {
    ui.base_env(&connection)?.start(edit).await.map_err(err)
}

/// A checklist step on the base env: true when done, false when cancelled.
#[tauri::command]
async fn base_env_step(ui: State<'_, Ui>, connection: String, step: StepId) -> Res<bool> {
    ui.base_env(&connection)?.step(step).await.map_err(err)
}

#[tauri::command]
fn cancel_base_env_login(ui: State<'_, Ui>, connection: String) -> Res {
    ui.base_env(&connection)?.cancel_login();
    Ok(())
}

/// Saves the base env as the template, then deletes the old template and the VM.
#[tauri::command]
async fn save_base_env(ui: State<'_, Ui>, connection: String) -> Res {
    ui.base_env(&connection)?.save().await.map_err(err)
}

#[tauri::command]
async fn discard_base_env(ui: State<'_, Ui>, connection: String) -> Res {
    ui.base_env(&connection)?.discard().await.map_err(err)
}

/// Machines made from it keep running.
#[tauri::command]
async fn delete_template(ui: State<'_, Ui>, connection: String) -> Res {
    ui.base_env(&connection)?.delete_template().await.map_err(err)
}

/// Turns on T3 Connect there; resolves once other devices can reach it, after the user signed in
/// to their T3 account in the browser. False when the user cancelled it.
#[tauri::command]
async fn turn_on_connect(ui: State<'_, Ui>, connection: String, id: String) -> Res<bool> {
    finished(ui.connected(&connection)?.machine(&id).map_err(err)?.turn_on_connect().await)
}

/// Restarts T3 there to bring T3 Connect's tunnel back; resolves once other devices reach it.
#[tauri::command]
async fn repair_connect(ui: State<'_, Ui>, connection: String, id: String) -> Res {
    ui.connected(&connection)?.machine(&id).map_err(err)?.repair_connect().await.map_err(err)
}

/// Turns T3 Connect off there, keeping its sign-in.
#[tauri::command]
async fn turn_off_connect(ui: State<'_, Ui>, connection: String, id: String) -> Res {
    ui.connected(&connection)?.machine(&id).map_err(err)?.turn_off_connect().await.map_err(err)
}

/// T3 Connect there, checked now, with the devices waiting for approval. Never wakes it.
#[tauri::command]
async fn connect_status(
    ui: State<'_, Ui>,
    connection: String,
    id: String,
) -> Res<crate::machine::connect::ConnectStatus> {
    ui.connected(&connection)?.machine(&id).map_err(err)?.connect_status().await.map_err(err)
}

#[tauri::command]
async fn approve_connect_device(ui: State<'_, Ui>, connection: String, id: String, code: String) -> Res {
    ui.connected(&connection)?.machine(&id).map_err(err)?.approve_connect_device(&code).await.map_err(err)
}

/// Opens the machine's direct link if needed and makes a one-time pairing code for another
/// device. Wakes the machine.
#[tauri::command]
async fn pair_device(ui: State<'_, Ui>, connection: String, id: String) -> Res<crate::machine::direct::DevicePairing> {
    ui.connected(&connection)?.machine(&id).map_err(err)?.pair_device().await.map_err(err)
}

/// Takes the machine's public address down.
#[tauri::command]
async fn close_direct_link(ui: State<'_, Ui>, connection: String, id: String) -> Res {
    ui.connected(&connection)?.machine(&id).map_err(err)?.close_direct_link().await.map_err(err)
}

/// Gives the machine's MCP server a public address for outside clients. Wakes the machine.
#[tauri::command]
async fn enable_mcp(ui: State<'_, Ui>, connection: String, id: String) -> Res<String> {
    ui.connected(&connection)?.machine(&id).map_err(err)?.enable_mcp().await.map_err(err)
}

#[tauri::command]
async fn disable_mcp(ui: State<'_, Ui>, connection: String, id: String) -> Res {
    ui.connected(&connection)?.machine(&id).map_err(err)?.disable_mcp().await.map_err(err)
}

/// A one-time code for the sign-in page an outside MCP client opens. Wakes the machine.
#[tauri::command]
async fn mcp_sign_in(ui: State<'_, Ui>, connection: String, id: String) -> Res<crate::machine::McpSignIn> {
    ui.connected(&connection)?.machine(&id).map_err(err)?.mcp_sign_in().await.map_err(err)
}

/// Ends the sign-in running there: its command resolves false.
#[tauri::command]
fn cancel_login(ui: State<'_, Ui>, connection: String, id: String) -> Res {
    ui.connected(&connection)?.machine(&id).map_err(err)?.cancel_login();
    Ok(())
}

/// A sign-in's outcome: done, or cancelled by the user.
fn finished(result: anyhow::Result<()>) -> Res<bool> {
    match result {
        Ok(()) => Ok(true),
        Err(e) if e.is::<crate::machine::login::Cancelled>() => Ok(false),
        Err(e) => Err(err(e)),
    }
}

/// "Keep awake" for `minutes`; null: until stopped; 0 ends it.
#[tauri::command]
async fn keep_awake(ui: State<'_, Ui>, connection: String, id: String, minutes: Option<u32>) -> Res {
    ui.connected(&connection)?.machine(&id).map_err(err)?.keep_awake(minutes).await.map_err(err)
}

#[tauri::command]
async fn grow_disk(ui: State<'_, Ui>, connection: String, id: String, gib: u32) -> Res {
    ui.connected(&connection)?.machine(&id).map_err(err)?.grow_disk(gib).await.map_err(err)
}

/// More disk for a machine whose disk A3Dock sizes, `gb` in all. It reboots once idle.
#[tauri::command]
async fn resize_disk(ui: State<'_, Ui>, connection: String, id: String, gb: u32) -> Res {
    ui.connected(&connection)?.machine(&id).map_err(err)?.resize_disk(gb).await.map_err(err)
}

#[tauri::command]
async fn resize_machine(ui: State<'_, Ui>, connection: String, id: String, size: String) -> Res {
    ui.connected(&connection)?.machine(&id).map_err(err)?.resize(&size).await.map_err(err)
}

#[tauri::command]
async fn delete_machine(ui: State<'_, Ui>, connection: String, id: String, discard: Option<bool>) -> Res {
    let app = ui.connected(&connection)?;
    let machine = app.machine(&id).map_err(err)?;
    app.delete_machine(&machine, discard.unwrap_or(false)).await.map_err(err)
}

#[tauri::command]
async fn update_settings(handle: AppHandle, ui: State<'_, Ui>, connection: String, settings: Settings) -> Res {
    let _guard = ui.init_lock.lock().await;
    let app = ui.connected(&connection)?;
    settings.validate(app.provider().capabilities()).map_err(err)?;
    let previous = ui.fleet.start_at_login();
    if previous != settings.start_at_login {
        let root = handle.path().app_data_dir().map_err(|e| e.to_string())?;
        let mut profiles = ui.fleet.profiles();
        profiles.start_at_login = Some(settings.start_at_login);
        apply_autostart(&handle, settings.start_at_login).map_err(|e| format!("Couldn't change start at login: {e}"))?;
        if let Err(e) = ui.fleet.commit(&root, profiles) {
            let _ = apply_autostart(&handle, previous);
            return Err(err(e));
        }
    }
    app.update_settings(settings).await.map_err(err)?;
    emit_state(&handle);
    Ok(())
}

#[tauri::command]
async fn setup_action(handle: AppHandle, ui: State<'_, Ui>, action: String) -> Res {
    match action.as_str() {
        "installT3" => app::open_url("https://t3.codes").map_err(err)?,
        "recheck" => {}
        other => return Err(format!("unknown setup action {other}")),
    }
    let app = ui.app().ok();
    match app {
        None => init(handle.clone()).await,
        Some(app) => {
            refresh_account(&handle, &app).await;
            emit_state(&handle);
        }
    }
    Ok(())
}

/// Lets a coding agent CLI control A3Dock (registers the MCP server in its user config).
#[tauri::command]
async fn add_mcp(handle: AppHandle, client: mcp::Client) -> Res {
    let result = mcp::register(client).await.map_err(err);
    refresh_mcp(&handle).await;
    result
}

#[tauri::command]
fn quit_app(handle: AppHandle) {
    handle.exit(0);
}

pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "info".into()))
        .init();
    tauri::Builder::default()
        // Launching A3Dock again, from an app launcher say, shows it.
        .plugin(tauri_plugin_single_instance::init(|handle, _, _| open_panel(handle, None)))
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, None))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .manage(Ui::default())
        .invoke_handler(tauri::generate_handler![
            get_state,
            accounts::set_api_key,
            accounts::select_account,
            accounts::clear_api_key,
            create_machine,
            local_projects,
            add_project,
            wake_machine,
            sleep_machine,
            open_machine,
            pair_machine,
            delete_machine,
            resize_machine,
            grow_disk,
            resize_disk,
            keep_awake,
            sign_in_agent,
            sign_in_github,
            open_terminal,
            listening_ports,
            open_preview,
            open_url,
            template_action,
            developer_targets,
            sync_developer,
            sync_template,
            git_identity,
            start_base_env,
            base_env_step,
            cancel_base_env_login,
            save_base_env,
            discard_base_env,
            delete_template,
            turn_on_connect,
            repair_connect,
            turn_off_connect,
            connect_status,
            approve_connect_device,
            pair_device,
            close_direct_link,
            enable_mcp,
            disable_mcp,
            mcp_sign_in,
            cancel_login,
            get_machine_details,
            latest_thread,
            update_settings,
            setup_action,
            add_mcp,
            quit_app
        ])
        .setup(|app| {
            crate::cloud::resource_dir(app.path().resource_dir()?);
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let open = MenuItem::with_id(app, "open", format!("Open {}", crate::branding::NAME), true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", format!("Quit {}", crate::branding::NAME), true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &quit])?;
            TrayIconBuilder::with_id("main")
                .icon_templated(tauri::image::Image::from_bytes(TRAY_ICON)?)
                .tooltip(crate::branding::NAME)
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => open_panel(app, None),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state,
                        rect,
                        position,
                        ..
                    } = event
                    {
                        click_panel(tray.app_handle(), button_state, Anchor { icon: rect, cursor: position });
                    }
                })
                .build(app)?;

            if let Some(panel) = app.get_webview_window(PANEL) {
                panel.set_title(crate::branding::NAME)?;
                let hide = panel.clone();
                let handle = app.handle().clone();
                // For screen recordings: keep the card up while clicking around other apps.
                let keep_open = std::env::var_os("A3DOCK_KEEP_PANEL_OPEN").is_some();
                panel.on_window_event(move |e| match e {
                    WindowEvent::Focused(false) if !keep_open && !windowed(&handle) => {
                        #[cfg(target_os = "macos")]
                        if hide.is_visible().unwrap_or(false) {
                            handle.state::<Ui>().tray_click.lock().unwrap().dismissed(std::time::Instant::now());
                        }
                        let _ = hide.hide();
                    }
                    // The panel lives as long as the app: a close (Alt+F4, Cmd+W) only hides it.
                    WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        let _ = hide.hide();
                    }
                    _ => {}
                });
            }
            #[cfg(target_os = "linux")]
            follow_tray_host(app.handle());
            tauri::async_runtime::spawn(init(app.handle().clone()));
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building the desktop app")
        .run(|_, event| {
            // A tray app keeps running with its window closed.
            if let tauri::RunEvent::ExitRequested { api, code: None, .. } = event {
                api.prevent_exit();
            }
        });
}
