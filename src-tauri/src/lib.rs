//! The desktop shell: exposes the engine to the window and starts the MCP server.

mod app_tools;
#[cfg(target_os = "macos")]
mod awake;
#[cfg(target_os = "macos")]
mod capture;
mod chat;
#[cfg(target_os = "macos")]
mod file_provider;
mod finder;
mod preview;

// App Nap, the WebKit window capture and the Finder locations are macOS's, and the objc2 crates
// they use build only for Apple targets. Elsewhere these stand in, so the shell still builds and
// its tests and lints run on Linux.
#[cfg(not(target_os = "macos"))]
mod awake {
    /// No App Nap to hold off outside macOS.
    pub fn keep_awake_while_open() {}
}

#[cfg(not(target_os = "macos"))]
mod capture {
    pub fn capture_window(_app: &tauri::AppHandle) -> anyhow::Result<Vec<u8>> {
        anyhow::bail!("Capturing the app window works only on macOS.")
    }
}

#[cfg(not(target_os = "macos"))]
mod file_provider {
    /// Finder locations exist only on macOS, so Finder is never offered.
    pub fn available() -> bool {
        false
    }

    pub fn run(_command: &str, _request: &serde_json::Value) -> anyhow::Result<serde_json::Value> {
        anyhow::bail!("Finder locations work only on macOS.")
    }
}

use captainsalvage::engine::{Engine, AUTHOR_USER};
use captainsalvage::mcp::{self, McpInfo};
use captainsalvage::media::{MediaInfo, MediaServer};
use captainsalvage::session::{Layer, Lens, Scope, MAX_READ_BYTES};
use chat::ChatState;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use tauri::ipc::Response;
use tauri::{Emitter, Manager, State};

/// Longest stream the window may load to preview a file.
const MAX_PREVIEW_BYTES: u64 = 256 * 1024 * 1024;
const LAST_DEVICE_FILE: &str = "last-device";
const THEME_FILE: &str = "theme";
const MODE_FILE: &str = "mode";
/// Simple shows what recovering files needs; Investigate adds the map, bytes and raw tools.
const MODE_SIMPLE: &str = "simple";
const MODE_INVESTIGATE: &str = "investigate";
const THEME_SYSTEM: &str = "system";
const UI_SETTINGS_FILE: &str = "ui-settings.json";
const LANGUAGE_FILE: &str = "language";
/// The window's languages. An unset or unknown choice follows macOS, decided by the window.
const LANGUAGES: [&str; 4] = ["en", "fr", "de", "es"];

/// Longest piece of a file the window reads at once as text.
const MAX_TEXT_READ_BYTES: u64 = 1024 * 1024;

pub(crate) struct AppState {
    pub(crate) engine: Arc<Engine>,
    thumbs: preview::ThumbQueue,
    pub(crate) media: Option<Arc<MediaServer>>,
    mcp: Option<McpInfo>,
    mcp_error: Option<String>,
}

fn config_dir() -> Option<PathBuf> {
    captainsalvage::workspace::app_support().ok()
}

fn text_error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(text_error)?
        .map_err(|error| format!("{error:#}"))
}

#[tauri::command]
async fn engine_call(
    state: State<'_, AppState>,
    tool: String,
    args: Value,
) -> Result<Value, String> {
    let engine = state.engine.clone();
    blocking(move || {
        let result = engine.call(&tool, &args, AUTHOR_USER)?;
        if tool == "open_volume" {
            if let (Some(dir), Some(path)) =
                (config_dir(), args.get("path").and_then(Value::as_str))
            {
                let _ = std::fs::write(dir.join(LAST_DEVICE_FILE), path);
            }
        }
        Ok(result)
    })
    .await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn map_layer(
    state: State<'_, AppState>,
    layer: Layer,
    start: u32,
    end: u32,
    buckets: usize,
    rows: usize,
    floor: f64,
    lens: Option<Lens>,
) -> Result<Response, String> {
    let engine = state.engine.clone();
    let bytes = blocking(move || {
        let session = engine.session()?;
        Ok(session.map_raster(layer, start, end, buckets, rows, floor, lens.as_ref()))
    })
    .await?;
    Ok(Response::new(bytes))
}

#[tauri::command]
async fn read_raw(
    state: State<'_, AppState>,
    offset: u64,
    length: u64,
) -> Result<Response, String> {
    if length > MAX_READ_BYTES {
        return Err(format!("read of {length} bytes is over the limit"));
    }
    let engine = state.engine.clone();
    let bytes = blocking(move || {
        let session = engine.session()?;
        session.note_viewing();
        session.read(Scope::Partition, offset, length)
    })
    .await?;
    Ok(Response::new(bytes))
}

#[tauri::command]
async fn read_entry_bytes(state: State<'_, AppState>, id: i64) -> Result<Response, String> {
    let engine = state.engine.clone();
    let bytes =
        blocking(move || Ok(engine.session()?.read_entry(id, MAX_PREVIEW_BYTES)?.1)).await?;
    Ok(Response::new(bytes))
}

#[tauri::command]
async fn read_entry_range(
    state: State<'_, AppState>,
    id: i64,
    start: u64,
    length: u64,
) -> Result<Response, String> {
    let engine = state.engine.clone();
    let part = blocking(move || {
        Ok(engine
            .session()?
            .read_entry_range(id, start, length.min(MAX_TEXT_READ_BYTES))?
            .data)
    })
    .await?;
    Ok(Response::new(part))
}

/// The stretches of a file, within a range, whose clusters could not be read, as bytes from the
/// start of the file. The preview shows them as missing, not as the zeros that stand in for them.
#[tauri::command]
async fn entry_unreadable(
    state: State<'_, AppState>,
    id: i64,
    start: u64,
    length: u64,
) -> Result<Vec<captainsalvage::browse::ByteRange>, String> {
    let engine = state.engine.clone();
    blocking(move || {
        Ok(engine
            .session()?
            .read_entry_range(id, start, length.min(MAX_TEXT_READ_BYTES))?
            .unreadable)
    })
    .await
}

/// Whether ffmpeg is installed, and where the window's player can reach converted files.
#[tauri::command]
fn media_info(state: State<'_, AppState>) -> Option<MediaInfo> {
    state.media.as_ref().map(|media| media.info())
}

/// Connection details the window shows so other MCP clients can connect.
#[tauri::command]
fn mcp_info(state: State<'_, AppState>) -> Value {
    json!({"info": state.mcp, "error": state.mcp_error})
}

/// Shows the system's file chooser. Cancelling it gives nothing.
#[tauri::command(async)]
fn choose_disk_image() -> Option<String> {
    // macOS draws this dialog, so its prompt is chosen here, in the window's language.
    let prompt = match get_language().as_deref() {
        Some("fr") => "Choisissez une image brute d'un disque ou d'une partition",
        Some("de") => "Wählen Sie ein Rohabbild eines Datenträgers oder einer Partition",
        Some("es") => "Elija una imagen sin procesar de un disco o una partición",
        _ => "Choose a raw disk or partition image",
    };
    let script = format!("POSIX path of (choose file with prompt \"{prompt}\")");
    let output = std::process::Command::new("/usr/bin/osascript")
        .args(["-e", &script])
        .output()
        .ok()?;
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !path.is_empty()).then_some(path)
}

#[tauri::command]
fn last_device() -> Option<String> {
    let text = std::fs::read_to_string(config_dir()?.join(LAST_DEVICE_FILE)).ok()?;
    Some(text.trim().to_string()).filter(|path| !path.is_empty())
}

/// `None` follows macOS. The window's appearance drives the sidebar's translucency, the
/// page's colours and native controls together, so they can never disagree.
fn window_theme(name: &str) -> Option<tauri::Theme> {
    match name {
        "light" => Some(tauri::Theme::Light),
        "dark" => Some(tauri::Theme::Dark),
        _ => None,
    }
}

#[tauri::command]
fn get_theme() -> String {
    config_dir()
        .and_then(|dir| std::fs::read_to_string(dir.join(THEME_FILE)).ok())
        .map(|text| text.trim().to_string())
        .filter(|name| window_theme(name).is_some())
        .unwrap_or_else(|| THEME_SYSTEM.to_string())
}

/// The language chosen in the window, or nothing when it should follow macOS.
#[tauri::command]
fn get_language() -> Option<String> {
    config_dir()
        .and_then(|dir| std::fs::read_to_string(dir.join(LANGUAGE_FILE)).ok())
        .map(|text| text.trim().to_string())
        .filter(|name| LANGUAGES.contains(&name.as_str()))
}

#[tauri::command]
fn set_language(language: String) -> Result<(), String> {
    if !LANGUAGES.contains(&language.as_str()) {
        return Err(format!("unknown language {language}"));
    }
    if let Some(dir) = config_dir() {
        std::fs::write(dir.join(LANGUAGE_FILE), &language).map_err(text_error)?;
    }
    Ok(())
}

#[tauri::command]
fn set_theme(app: tauri::AppHandle, theme: String) -> Result<(), String> {
    if let Some(window) = app.get_webview_window("main") {
        window.set_theme(window_theme(&theme)).map_err(text_error)?;
    }
    if let Some(dir) = config_dir() {
        std::fs::write(dir.join(THEME_FILE), &theme).map_err(text_error)?;
    }
    Ok(())
}

/// Simple until the person chooses otherwise, so a first look never needs a cluster number.
#[tauri::command]
fn get_mode() -> String {
    config_dir()
        .and_then(|dir| std::fs::read_to_string(dir.join(MODE_FILE)).ok())
        .map(|text| text.trim().to_string())
        .filter(|name| name == MODE_SIMPLE || name == MODE_INVESTIGATE)
        .unwrap_or_else(|| MODE_SIMPLE.to_string())
}

#[tauri::command]
fn set_mode(mode: String) -> Result<(), String> {
    if mode != MODE_SIMPLE && mode != MODE_INVESTIGATE {
        return Err(format!("mode must be {MODE_SIMPLE} or {MODE_INVESTIGATE}"));
    }
    if let Some(dir) = config_dir() {
        std::fs::write(dir.join(MODE_FILE), &mode).map_err(text_error)?;
    }
    Ok(())
}

#[tauri::command(async)]
fn chat_models(agent: String) -> Result<Vec<captainsalvage::agent::Model>, String> {
    ChatState::models(&agent).map_err(|error| format!("{error:#}"))
}

/// The window's remembered choices, such as which agent to ask, kept in the app's folder so
/// they last across restarts.
#[tauri::command]
fn ui_settings() -> Value {
    config_dir()
        .and_then(|dir| std::fs::read_to_string(dir.join(UI_SETTINGS_FILE)).ok())
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| json!({}))
}

#[tauri::command]
fn set_ui_setting(key: String, value: Value) -> Result<(), String> {
    let mut settings = ui_settings();
    settings[key.as_str()] = value;
    if let Some(dir) = config_dir() {
        std::fs::write(dir.join(UI_SETTINGS_FILE), settings.to_string()).map_err(text_error)?;
    }
    Ok(())
}

#[tauri::command]
fn chat_agents() -> Vec<captainsalvage::agent::AgentInfo> {
    ChatState::agents()
}

#[tauri::command]
fn chat_send(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    chat: State<'_, ChatState>,
    agent: String,
    model: Option<String>,
    message: String,
    selection: Value,
) -> Result<(), String> {
    let info = state
        .mcp
        .clone()
        .ok_or("the MCP server is not running, so the agent has no tools")?;
    chat.send(app, &info, &agent, model.as_deref(), &message, &selection)
        .map_err(|error| format!("{error:#}"))
}

#[tauri::command]
fn chat_cancel(chat: State<'_, ChatState>) {
    chat.cancel();
}

#[tauri::command]
fn chat_reset(chat: State<'_, ChatState>) {
    chat.reset();
}

pub fn run() {
    // From here until the app quits, macOS cannot mount the volumes the person blocked. This
    // comes before the window, because a disk attached at login is mounted within seconds, and
    // on a busy Mac the window can take longer than that to appear.
    if let Ok(folder) = captainsalvage::workspace::app_support() {
        if let Err(error) = captainsalvage::mountblock::start(&folder) {
            eprintln!("mount blocking did not start: {error:#}");
        }
    }
    tauri::Builder::default()
        .manage(ChatState::default())
        .register_asynchronous_uri_scheme_protocol(
            "captainsalvage",
            |context, request, responder| {
                let app = context.app_handle();
                match app.try_state::<AppState>() {
                    Some(state) => preview::handle(
                        state.engine.clone(),
                        state.thumbs.clone(),
                        request,
                        responder,
                    ),
                    None => responder.respond(
                        tauri::http::Response::builder()
                            .status(tauri::http::StatusCode::SERVICE_UNAVAILABLE)
                            .body(Vec::new())
                            .unwrap_or_default(),
                    ),
                }
            },
        )
        .setup(|app| {
            captainsalvage::mount::keep_disks_awake();
            let engine = Engine::new();
            let handle = app.handle().clone();
            #[cfg(feature = "test-hooks")]
            let allow_test_scripts = std::env::var_os("SALVAGE_TEST_UI").is_some();
            engine.set_ui_sink(Arc::new(move |event, payload| {
                // Script for the window, sent by a test. This exists only in a test-hooks build,
                // and even there it is inert unless this launch explicitly enabled it.
                #[cfg(feature = "test-hooks")]
                if event == "test-eval" {
                    if let (true, Some(window), Some(code)) = (
                        allow_test_scripts,
                        handle.get_webview_window("main"),
                        payload.get("code").and_then(Value::as_str),
                    ) {
                        let _ = window.eval(code);
                    }
                    return;
                }
                let _ = handle.emit(&format!("salvage-{event}"), payload);
            }));
            let (info, error) = match mcp::start(engine.clone()) {
                Ok(info) => (Some(info), None),
                Err(error) => (None, Some(format!("{error:#}"))),
            };
            // Lets a test instance run beside a window the user is working in. Only a test-hooks
            // build reads these variables.
            #[cfg(feature = "test-hooks")]
            if std::env::var_os("SALVAGE_TEST_HIDDEN").is_some() {
                // Off screen, not hidden: a hidden web view cannot take its own picture.
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.set_position(tauri::LogicalPosition::new(-6000.0, 40.0));
                    if std::env::var_os("SALVAGE_TEST_DARK").is_some() {
                        let _ = window.set_theme(Some(tauri::Theme::Dark));
                    }
                }
            }
            if let Some(window) = app.get_webview_window("main") {
                let saved = window_theme(&get_theme());
                #[cfg(feature = "test-hooks")]
                let saved = saved.filter(|_| std::env::var_os("SALVAGE_TEST_DARK").is_none());
                if saved.is_some() {
                    let _ = window.set_theme(saved);
                }
            }
            let hook_handle = app.handle().clone();
            engine.set_app_hook(Arc::new(move |tool, args| {
                app_tools::app_tool(&hook_handle, tool, args)
            }));
            awake::keep_awake_while_open();
            let capture_handle = app.handle().clone();
            engine.set_screenshot_hook(Arc::new(move || capture::capture_window(&capture_handle)));

            // MCP clients must not depend on the window having loaded.
            let opener = engine.clone();
            std::thread::spawn(move || {
                if let Some(path) = last_device() {
                    let _ = opener.open(&path);
                }
            });
            let media = MediaServer::start(engine.clone()).ok();
            if let Some(media) = &media {
                engine.set_media(media.clone());
            }
            app.manage(AppState {
                thumbs: preview::ThumbQueue::start(engine.clone(), media.clone()),
                media,
                engine,
                mcp: info,
                mcp_error: error,
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            choose_disk_image,
            engine_call,
            map_layer,
            read_raw,
            read_entry_bytes,
            read_entry_range,
            entry_unreadable,
            media_info,
            mcp_info,
            last_device,
            get_theme,
            set_theme,
            get_mode,
            set_mode,
            get_language,
            set_language,
            chat_agents,
            chat_models,
            ui_settings,
            set_ui_setting,
            chat_send,
            chat_cancel,
            chat_reset,
            finder::finder_status,
            finder::finder_show,
            finder::finder_hide,
            finder::finder_sync,
        ])
        .build(tauri::generate_context!())
        .expect("the app failed to start")
        .run(|_, event| {
            if let tauri::RunEvent::Exit = event {
                finder::go_offline();
            }
        });
}
