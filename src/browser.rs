//! Browser Source: a web page drawn as a layer with its background clear, for alerts and widgets
//! (Saweria, Sociabuzz, StreamElements, Streamlabs, TikFinity) or a local HTML file.
//!
//! No browser is bundled. Each layer runs the Microsoft Edge already on Windows (Chrome if Edge is
//! missing) headless, with a profile of its own (`%APPDATA%\rustkam\browser-overlays\<id>`),
//! driven over the DevTools protocol (`tungstenite`): the page's background is made transparent,
//! custom CSS added, and its pictures come as PNG screencast frames, decoded into `Bitmap`s that
//! the compositor draws like an image layer. A page that does not change sends no frame, so a
//! widget waiting for an alert costs next to nothing.
//!
//! The browser is started inside a Windows Job Object that kills it when its last handle closes:
//! when the layer goes, and when RustKam exits or crashes, no `msedge.exe` is left behind.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::i18n::tr;
use crate::overlay::Bitmap;
use crate::scene::BrowserItem;

pub const MIN_WIDTH: u32 = 64;
pub const MAX_WIDTH: u32 = 3840;
pub const MIN_HEIGHT: u32 = 64;
pub const MAX_HEIGHT: u32 = 2160;
pub const MAX_FPS: u32 = 30;

/// A page's size and rate within what the source takes.
pub fn clamp_dimensions(width: u32, height: u32, fps: u32) -> (u32, u32, u32) {
    (width.clamp(MIN_WIDTH, MAX_WIDTH), height.clamp(MIN_HEIGHT, MAX_HEIGHT), fps.clamp(1, MAX_FPS))
}

/// The address to open, if it is one a browser source may open: a web page (`https://`,
/// `http://`) or a local file (`file://`). Anything else (`javascript:`, `edge://`, `chrome://`,
/// `data:`…) is refused.
pub fn validate_url(url: &str) -> Result<String, String> {
    let url = url.trim();
    if url.is_empty() {
        return Err(tr!("Escribe la dirección de la página (https://…).", "Enter the page address (https://…).").to_owned());
    }
    let lower = url.to_ascii_lowercase();
    let rest = ["https://", "http://", "file://"].iter().find_map(|scheme| lower.strip_prefix(scheme));
    match rest {
        Some(rest) if !rest.trim_matches('/').is_empty() && !url.chars().any(char::is_control) => Ok(url.to_owned()),
        _ => Err(tr!(
            "Dirección no admitida: solo https://, http:// o file://",
            "Unsupported address: only https://, http:// or file:// pages"
        )
        .to_owned()),
    }
}

/// Standard base64 (padding optional), as DevTools sends pictures: a table lookup per character,
/// fast enough for a few megabytes a second.
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    const INVALID: u8 = 0xFF;
    static TABLE: std::sync::LazyLock<[u8; 256]> = std::sync::LazyLock::new(|| {
        let mut table = [INVALID; 256];
        for (i, &c) in b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/".iter().enumerate() {
            table[c as usize] = i as u8;
        }
        table
    });
    let bytes = text.trim_end().trim_end_matches('=').as_bytes();
    if bytes.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3 + 3);
    for chunk in bytes.chunks(4) {
        let mut n = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            let v = TABLE[c as usize];
            if v == INVALID {
                return None;
            }
            n |= u32::from(v) << (18 - 6 * i);
        }
        out.extend_from_slice(&n.to_be_bytes()[1..chunk.len()]);
    }
    Some(out)
}

/// A screencast frame (base64 PNG) as a picture, its transparency kept.
pub fn decode_frame(data: &str) -> Result<Bitmap, String> {
    let png = base64_decode(data).ok_or_else(|| tr!("imagen del navegador dañada", "damaged picture from the browser").to_owned())?;
    crate::overlay::decode_png(std::io::Cursor::new(png))
}

/// What every page gets, as in OBS: a clear background, no margin, no scroll bars.
const BASE_CSS: &str = "body { background-color: rgba(0, 0, 0, 0); margin: 0px auto; overflow: hidden; }";

/// JavaScript adding the base style and `css` to the page (once, when its document is ready).
pub fn css_script(css: &str) -> String {
    let style = serde_json::Value::String(format!("{BASE_CSS}\n{css}")).to_string();
    format!(
        "(function(){{var css={style};function add(){{if(document.getElementById('rustkam-css'))return;var s=document.createElement('style');s.id='rustkam-css';s.textContent=css;(document.head||document.documentElement).appendChild(s);}}if(document.readyState==='loading'){{document.addEventListener('DOMContentLoaded',add);}}else{{add();}}}})();"
    )
}

/// How a browser layer is doing, for its properties and the Sources dock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Loading,
    Active,
    Error(String),
}

/// What a layer's worker shares with the window.
struct Shared {
    stop: AtomicBool,
    frame: Mutex<Option<Arc<Bitmap>>>,
    status: Mutex<Status>,
}

impl Shared {
    fn set_status(&self, status: Status) {
        *self.status.lock().unwrap() = status;
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
}

/// One layer's browser. Dropping it closes the browser (its thread ends within a moment, and
/// with it the job that holds the browser's processes).
struct Worker {
    item: BrowserItem,
    shared: Arc<Shared>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
    }
}

/// The browsers of the browser layers that should run, by layer id.
#[derive(Default)]
pub struct BrowserSources {
    workers: HashMap<u64, Worker>,
}

impl BrowserSources {
    /// Runs a browser for each of `wanted` (layer id, settings), started again when its settings
    /// change or Refresh is pressed; the others are closed.
    pub fn sync(&mut self, wanted: &[(u64, BrowserItem)], ctx: &eframe::egui::Context) {
        self.workers.retain(|id, worker| wanted.iter().any(|(w, item)| w == id && *item == worker.item));
        for (id, item) in wanted {
            if self.workers.contains_key(id) {
                continue;
            }
            let shared = Arc::new(Shared { stop: AtomicBool::new(false), frame: Mutex::new(None), status: Mutex::new(Status::Loading) });
            start(*id, item.clone(), shared.clone(), ctx.clone());
            self.workers.insert(*id, Worker { item: item.clone(), shared });
        }
    }

    /// The layer's last picture.
    pub fn bitmap(&self, id: u64) -> Option<Arc<Bitmap>> {
        self.workers.get(&id).and_then(|w| w.shared.frame.lock().unwrap().clone())
    }

    /// How the layer's browser is doing; `None` while none runs (hidden, say).
    pub fn status(&self, id: u64) -> Option<Status> {
        self.workers.get(&id).map(|w| w.shared.status.lock().unwrap().clone())
    }

    /// The layers whose browser runs.
    #[cfg(test)]
    pub fn running(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self.workers.keys().copied().collect();
        ids.sort_unstable();
        ids
    }
}

/// Only Windows has the browser source for now.
#[cfg(not(windows))]
fn start(_id: u64, _item: BrowserItem, shared: Arc<Shared>, _ctx: eframe::egui::Context) {
    shared.set_status(Status::Error(unavailable().to_owned()));
}

/// Why there is no browser source here.
#[cfg_attr(windows, allow(dead_code))]
pub fn unavailable() -> &'static str {
    tr!("La fuente de navegador por ahora solo está disponible en Windows.", "Browser Source is currently only available on Windows.")
}

#[cfg(windows)]
fn start(id: u64, item: BrowserItem, shared: Arc<Shared>, ctx: eframe::egui::Context) {
    // In tests no browser is started: they look at which layers would run one.
    if cfg!(test) {
        return;
    }
    let _ = std::thread::Builder::new().name(format!("browser-{id}")).spawn(move || win::run(id, &item, &shared, &ctx));
}

#[cfg(windows)]
mod win {
    use std::net::TcpStream;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};
    use tungstenite::Message;
    use tungstenite::stream::MaybeTlsStream;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_TIMEOUT};
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
    };
    use windows::Win32::System::Threading::{
        CREATE_NO_WINDOW, CREATE_SUSPENDED, CreateProcessW, PROCESS_INFORMATION, ResumeThread, STARTUPINFOW, TerminateProcess,
        WaitForSingleObject,
    };
    use windows::core::{PCWSTR, PWSTR};

    use super::{BrowserItem, Shared, Status, css_script, decode_frame, validate_url};
    use crate::i18n::tr;

    /// Why a browser session ended: worth starting it again, or not (no browser installed).
    enum End {
        Retry(String),
        Fatal(String),
    }

    /// Runs the layer's browser until the layer no longer wants it, starting it again if it
    /// crashes or the page's connection drops.
    pub(super) fn run(id: u64, item: &BrowserItem, shared: &Arc<Shared>, ctx: &eframe::egui::Context) {
        let url = match validate_url(&item.url) {
            Ok(url) => url,
            Err(e) => return shared.set_status(Status::Error(e)),
        };
        // Settings typed into Properties change at every key: a browser starts only once they
        // have stayed the same for a moment (a newer worker replaces this one before that).
        let settled = Instant::now() + Duration::from_millis(700);
        while Instant::now() < settled {
            if shared.stopped() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        while !shared.stopped() {
            shared.set_status(Status::Loading);
            match session(id, item, &url, shared, ctx) {
                Ok(()) => return,
                Err(End::Fatal(e)) => {
                    shared.set_status(Status::Error(e));
                    ctx.request_repaint();
                    return;
                }
                Err(End::Retry(e)) => {
                    shared.set_status(Status::Error(e));
                    ctx.request_repaint();
                }
            }
            let until = Instant::now() + Duration::from_secs(5);
            while Instant::now() < until && !shared.stopped() {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    /// Microsoft Edge, as the TikTok login finds it, or Chrome when Edge is missing.
    fn browser_path() -> Option<PathBuf> {
        crate::tiktok::edge_path().or_else(|| {
            ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
                .iter()
                .filter_map(std::env::var_os)
                .map(|base| PathBuf::from(base).join("Google").join("Chrome").join("Application").join("chrome.exe"))
                .find(|p| p.is_file())
        })
    }

    fn profile_dir(id: u64) -> Result<PathBuf, String> {
        let dir = dirs::config_dir().ok_or_else(|| "no application data folder".to_owned())?.join("rustkam").join("browser-overlays").join(id.to_string());
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Ok(dir)
    }

    /// The command line: a headless browser with a profile of its own, its DevTools port picked by
    /// the system, opening a blank page the page asked for is then loaded into.
    fn command_line(exe: &Path, profile: &Path, item: &BrowserItem) -> String {
        let quote = |s: &str| format!("\"{}\"", s.replace('"', ""));
        let mut args = vec![
            quote(&exe.display().to_string()),
            "--headless=new".to_owned(),
            "--remote-debugging-port=0".to_owned(),
            format!("--user-data-dir={}", quote(&profile.display().to_string())),
            "--disable-extensions".to_owned(),
            "--no-first-run".to_owned(),
            "--no-default-browser-check".to_owned(),
            "--disable-sync".to_owned(),
            "--disable-background-networking".to_owned(),
            "--disable-background-timer-throttling".to_owned(),
            "--disable-renderer-backgrounding".to_owned(),
            "--disable-backgrounding-occluded-windows".to_owned(),
            "--hide-scrollbars".to_owned(),
            "--autoplay-policy=no-user-gesture-required".to_owned(),
            format!("--window-size={},{}", item.width, item.height),
        ];
        if item.mute_audio {
            args.push("--mute-audio".to_owned());
        }
        args.push("about:blank".to_owned());
        args.join(" ")
    }

    /// A process started inside a job that kills it, and everything it starts, when the job's
    /// last handle closes: dropped, or RustKam gone (even killed), the browser goes.
    struct Job {
        job: HANDLE,
        process: HANDLE,
    }

    // The handles are only used from the thread that owns the job, or closed by it.
    unsafe impl Send for Job {}

    impl Job {
        fn spawn(command_line: &str) -> Result<Self, String> {
            unsafe {
                let job = CreateJobObjectW(None, PCWSTR::null()).map_err(|e| e.to_string())?;
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let set = SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const core::ffi::c_void,
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if let Err(e) = set {
                    let _ = CloseHandle(job);
                    return Err(e.to_string());
                }
                let startup = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, ..Default::default() };
                let mut process = PROCESS_INFORMATION::default();
                let mut line: Vec<u16> = command_line.encode_utf16().chain([0]).collect();
                // Suspended until it is in the job, so nothing it starts escapes it.
                let created = CreateProcessW(
                    PCWSTR::null(),
                    Some(PWSTR(line.as_mut_ptr())),
                    None,
                    None,
                    false,
                    CREATE_SUSPENDED | CREATE_NO_WINDOW,
                    None,
                    PCWSTR::null(),
                    &startup,
                    &mut process,
                );
                if let Err(e) = created {
                    let _ = CloseHandle(job);
                    return Err(e.to_string());
                }
                if let Err(e) = AssignProcessToJobObject(job, process.hProcess) {
                    let _ = TerminateProcess(process.hProcess, 1);
                    let _ = CloseHandle(process.hThread);
                    let _ = CloseHandle(process.hProcess);
                    let _ = CloseHandle(job);
                    return Err(e.to_string());
                }
                ResumeThread(process.hThread);
                let _ = CloseHandle(process.hThread);
                Ok(Self { job, process: process.hProcess })
            }
        }

        fn alive(&self) -> bool {
            unsafe { WaitForSingleObject(self.process, 0) == WAIT_TIMEOUT }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            unsafe {
                let _ = TerminateJobObject(self.job, 0);
                let _ = CloseHandle(self.process);
                let _ = CloseHandle(self.job);
            }
        }
    }

    /// One run of the browser, until the layer no longer wants it (`Ok`) or it fails.
    fn session(id: u64, item: &BrowserItem, url: &str, shared: &Shared, ctx: &eframe::egui::Context) -> Result<(), End> {
        let exe = browser_path().ok_or_else(|| {
            End::Fatal(tr!("No se encontró Microsoft Edge (ni Chrome). Instálalo para usar la fuente de navegador.", "Microsoft Edge (or Chrome) was not found. Install it to use the Browser Source.").to_owned())
        })?;
        let profile = profile_dir(id).map_err(End::Fatal)?;
        let port_file = profile.join("DevToolsActivePort");
        let _ = std::fs::remove_file(&port_file);
        let job = Job::spawn(&command_line(&exe, &profile, item)).map_err(|e| End::Fatal(tr!("No se pudo abrir el navegador: {}", "Could not open the browser: {}", e)))?;

        let deadline = Instant::now() + Duration::from_secs(20);
        let port = loop {
            if shared.stopped() {
                return Ok(());
            }
            if let Some(port) = std::fs::read_to_string(&port_file).ok().and_then(|t| t.lines().next()?.trim().parse::<u16>().ok()) {
                break port;
            }
            if !job.alive() || Instant::now() > deadline {
                return Err(End::Retry(tr!("El navegador no respondió.", "The browser did not respond.").to_owned()));
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let socket = page_socket(port, shared)?;
        let Some(socket) = socket else { return Ok(()) };
        let mut cdp = Cdp::connect(&socket).map_err(End::Retry)?;
        let result = drive(&mut cdp, item, url, shared, ctx, &job);
        // Asked to close; the job ends whatever is left of it when dropped.
        let _ = cdp.send("Browser.close", json!({}));
        drop(job);
        result
    }

    /// The DevTools connection of the browser's page (`None` if stopped meanwhile).
    fn page_socket(port: u16, shared: &Shared) -> Result<Option<String>, End> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if shared.stopped() {
                return Ok(None);
            }
            let list = crate::platform::sys::http_get(&format!("http://127.0.0.1:{port}/json/list"));
            let found = list.ok().and_then(|text| serde_json::from_str::<Vec<Value>>(&text).ok()).and_then(|targets| {
                targets
                    .iter()
                    .filter(|t| t.get("type").and_then(Value::as_str) == Some("page"))
                    .find_map(|t| t.get("webSocketDebuggerUrl").and_then(Value::as_str).filter(|u| u.starts_with("ws://")).map(str::to_owned))
            });
            if let Some(url) = found {
                return Ok(Some(url));
            }
            if Instant::now() > deadline {
                return Err(End::Retry(tr!("El navegador no respondió.", "The browser did not respond.").to_owned()));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Sets the page up (its size, a clear background, the style) and loads it, then turns its
    /// screencast frames into pictures, at most `fps` a second (a frame is acknowledged, and the
    /// next one sent, no sooner).
    fn drive(cdp: &mut Cdp, item: &BrowserItem, url: &str, shared: &Shared, ctx: &eframe::egui::Context, job: &Job) -> Result<(), End> {
        let retry = End::Retry;
        let script = css_script(&item.css);
        cdp.call("Page.enable", json!({})).map_err(retry)?;
        cdp.call("Emulation.setDeviceMetricsOverride", json!({ "width": item.width, "height": item.height, "deviceScaleFactor": 1, "mobile": false })).map_err(retry)?;
        cdp.call("Emulation.setDefaultBackgroundColorOverride", json!({ "color": { "r": 0, "g": 0, "b": 0, "a": 0 } })).map_err(retry)?;
        cdp.call("Page.addScriptToEvaluateOnNewDocument", json!({ "source": script })).map_err(retry)?;
        let navigated = cdp.call("Page.navigate", json!({ "url": url })).map_err(retry)?;
        if let Some(error) = navigated.get("errorText").and_then(Value::as_str).filter(|e| !e.is_empty()) {
            return Err(End::Retry(tr!("No se pudo cargar la página: {}", "Could not load the page: {}", error)));
        }
        cdp.call("Page.startScreencast", json!({ "format": "png", "maxWidth": item.width, "maxHeight": item.height, "everyNthFrame": 1 })).map_err(retry)?;
        let interval = Duration::from_secs_f64(1.0 / f64::from(item.fps.max(1)));
        let mut last_ack = Instant::now() - interval;
        let mut pending_ack: Option<i64> = None;
        loop {
            if shared.stopped() {
                return Ok(());
            }
            if !job.alive() {
                return Err(End::Retry(tr!("El navegador se cerró.", "The browser closed.").to_owned()));
            }
            if let Some(session) = pending_ack
                && last_ack.elapsed() >= interval
            {
                cdp.send("Page.screencastFrameAck", json!({ "sessionId": session })).map_err(retry)?;
                (pending_ack, last_ack) = (None, Instant::now());
            }
            let Some(event) = cdp.next_event().map_err(retry)? else { continue };
            match event.get("method").and_then(Value::as_str) {
                Some("Page.screencastFrame") => {
                    let params = event.get("params").cloned().unwrap_or(Value::Null);
                    pending_ack = params.get("sessionId").and_then(Value::as_i64);
                    if let Some(data) = params.get("data").and_then(Value::as_str) {
                        match decode_frame(data) {
                            Ok(bitmap) => {
                                *shared.frame.lock().unwrap() = Some(Arc::new(bitmap));
                                shared.set_status(Status::Active);
                                ctx.request_repaint();
                            }
                            Err(e) => shared.set_status(Status::Error(e)),
                        }
                    }
                }
                // Into the page now too, for one whose document was made before the script was set.
                Some("Page.loadEventFired") => {
                    cdp.send("Runtime.evaluate", json!({ "expression": script })).map_err(retry)?;
                }
                Some("Inspector.detached" | "Inspector.targetCrashed") => {
                    return Err(End::Retry(tr!("El navegador se cerró.", "The browser closed.").to_owned()));
                }
                _ => {}
            }
        }
    }

    /// A DevTools protocol connection.
    struct Cdp {
        socket: tungstenite::WebSocket<MaybeTlsStream<TcpStream>>,
        next_id: i64,
    }

    impl Cdp {
        fn connect(url: &str) -> Result<Self, String> {
            let (socket, _) = tungstenite::connect(url).map_err(|e| tr!("No se pudo conectar con el navegador: {}", "Could not connect to the browser: {}", e))?;
            if let MaybeTlsStream::Plain(stream) = socket.get_ref() {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            }
            Ok(Self { socket, next_id: 1 })
        }

        /// Sends a command without waiting for its answer; returns its id.
        fn send(&mut self, method: &str, params: Value) -> Result<i64, String> {
            let id = self.next_id;
            self.next_id += 1;
            let message = json!({ "id": id, "method": method, "params": params });
            self.socket.send(Message::text(message.to_string())).map_err(|e| e.to_string())?;
            Ok(id)
        }

        /// Sends a command and waits for its answer (events meanwhile are skipped: none matters
        /// before the screencast starts).
        fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
            let id = self.send(method, params)?;
            let deadline = Instant::now() + Duration::from_secs(15);
            while Instant::now() < deadline {
                if let Some(message) = self.next_event()?
                    && message.get("id").and_then(Value::as_i64) == Some(id)
                {
                    if let Some(error) = message.get("error") {
                        return Err(format!("{method}: {error}"));
                    }
                    return Ok(message.get("result").cloned().unwrap_or(Value::Null));
                }
            }
            Err(format!("{method}: no answer"))
        }

        /// The next message, or `None` if none came within the read timeout.
        fn next_event(&mut self) -> Result<Option<Value>, String> {
            match self.socket.read() {
                Ok(Message::Text(text)) => Ok(serde_json::from_str(text.as_str()).ok()),
                Ok(Message::Ping(data)) => {
                    let _ = self.socket.send(Message::Pong(data));
                    Ok(None)
                }
                Ok(Message::Close(_)) => Err(tr!("El navegador se cerró.", "The browser closed.").to_owned()),
                Ok(_) => Ok(None),
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => Ok(None),
                Err(e) => Err(e.to_string()),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_browser_starts_headless_with_its_own_profile_and_muted_when_asked() {
            let item = BrowserItem { width: 640, height: 360, mute_audio: true, ..BrowserItem::default() };
            let line = command_line(Path::new(r"C:\Edge\msedge.exe"), Path::new(r"C:\Users\u\AppData\Roaming\rustkam\browser-overlays\7"), &item);
            for arg in ["--headless=new", "--remote-debugging-port=0", "--disable-extensions", "--no-first-run", "--autoplay-policy=no-user-gesture-required", "--mute-audio", "--window-size=640,360"] {
                assert!(line.contains(arg), "{arg} missing from {line}");
            }
            assert!(line.starts_with("\"C:\\Edge\\msedge.exe\""), "{line}");
            assert!(line.contains(r#"--user-data-dir="C:\Users\u\AppData\Roaming\rustkam\browser-overlays\7""#), "{line}");
            let loud = command_line(Path::new("msedge.exe"), Path::new("p"), &BrowserItem::default());
            assert!(!loud.contains("--mute-audio"), "alerts are heard by default");
        }

        #[test]
        fn a_process_in_the_job_ends_when_the_job_is_dropped() {
            // A process that would otherwise wait for a minute.
            let job = Job::spawn("cmd.exe /c ping -n 60 127.0.0.1 > nul").expect("cmd starts");
            assert!(job.alive());
            let process = job.process;
            // Kept open past the job, to see how it ended.
            let mut copy = HANDLE::default();
            unsafe {
                use windows::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle};
                use windows::Win32::System::Threading::GetCurrentProcess;
                DuplicateHandle(GetCurrentProcess(), process, GetCurrentProcess(), &mut copy, 0, false, DUPLICATE_SAME_ACCESS).unwrap();
            }
            drop(job);
            let ended = unsafe { WaitForSingleObject(copy, 5000) } != WAIT_TIMEOUT;
            unsafe {
                let _ = CloseHandle(copy);
            }
            assert!(ended, "the job left its process running");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_pages_and_local_files_are_opened() {
        for ok in ["https://saweria.co/widgets/alert?streamKey=abc", "http://localhost:8080/overlay", "file:///C:/overlays/alert.html", "  HTTPS://Sociabuzz.com/x  "] {
            assert_eq!(validate_url(ok).as_deref(), Ok(ok.trim()), "{ok}");
        }
        for bad in ["", "   ", "javascript:alert(1)", "edge://settings", "chrome://flags", "data:text/html,hi", "about:blank", "https://", "ftp://x/y", "saweria.co/widget", "https://a\nb"] {
            assert!(validate_url(bad).is_err(), "{bad:?} was accepted");
        }
    }

    #[test]
    fn sizes_and_rates_are_kept_within_range() {
        assert_eq!(clamp_dimensions(800, 600, 20), (800, 600, 20));
        assert_eq!(clamp_dimensions(0, 0, 0), (MIN_WIDTH, MIN_HEIGHT, 1));
        assert_eq!(clamp_dimensions(10_000, 9_000, 240), (MAX_WIDTH, MAX_HEIGHT, MAX_FPS));
        let item = BrowserItem { width: 1, height: 99_999, fps: 99, ..BrowserItem::default() }.clamped();
        assert_eq!((item.width, item.height, item.fps), (64, 2160, 30));
        let d = BrowserItem::default();
        assert_eq!((d.width, d.height, d.fps, d.mute_audio, d.shutdown_when_hidden), (800, 600, 20, false, true));
    }

    #[test]
    fn base64_is_decoded_with_or_without_padding() {
        assert_eq!(base64_decode("aGVsbG8=").as_deref(), Some(&b"hello"[..]));
        assert_eq!(base64_decode("aGVsbG8").as_deref(), Some(&b"hello"[..]));
        assert_eq!(base64_decode("").as_deref(), Some(&b""[..]));
        assert_eq!(base64_decode("AAEC/w==").as_deref(), Some(&[0u8, 1, 2, 255][..]));
        assert_eq!(base64_decode("a$bc"), None);
        assert_eq!(base64_decode("abcde"), None);
    }

    fn base64_encode(data: &[u8]) -> String {
        const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in data.chunks(3) {
            let n = chunk.iter().enumerate().fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
            for i in 0..=chunk.len() {
                out.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
            }
            out.push_str(&"=".repeat(3 - chunk.len()));
        }
        out
    }

    #[test]
    fn a_transparent_frame_keeps_its_alpha() {
        // 2×1: a half-transparent red pixel and a fully clear one, as a page with a clear background.
        let data = [255, 0, 0, 128, 0, 0, 0, 0];
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, 2, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header().unwrap().write_image_data(&data).unwrap();
        let first = decode_frame(&base64_encode(&png)).unwrap();
        assert_eq!((first.width, first.height), (2, 1));
        assert_eq!(first.pixel(0, 0), [255, 0, 0, 128]);
        assert_eq!(first.pixel(1, 0), [0, 0, 0, 0]);
        let second = decode_frame(&base64_encode(&png)).unwrap();
        assert!(second.id > first.id, "each frame a new picture for the compositor");
        assert!(decode_frame("not base64!").is_err());
        assert!(decode_frame(&base64_encode(b"not a png")).is_err());
    }

    #[test]
    fn the_style_script_carries_the_custom_css_safely() {
        let script = css_script("body { color: red; } /* \"quoted\" </script> */");
        assert!(script.contains("rgba(0, 0, 0, 0)"), "a clear background always");
        assert!(script.contains(r#"color: red; } /* \"quoted\" </script> */"#), "{script}");
        assert!(script.contains("rustkam-css"));
    }

    #[test]
    fn a_browser_runs_for_each_layer_wanted_and_starts_again_on_refresh() {
        let ctx = eframe::egui::Context::default();
        let mut sources = BrowserSources::default();
        let item = BrowserItem { url: "https://example.com".into(), ..BrowserItem::default() };
        sources.sync(&[(1, item.clone()), (2, item.clone())], &ctx);
        assert_eq!(sources.running(), [1, 2]);
        let first = sources.workers[&1].shared.clone();
        // Refresh: the same layer, a new browser; the old one is told to close.
        let refreshed = BrowserItem { reload_seq: 1, ..item.clone() };
        sources.sync(&[(1, refreshed), (2, item.clone())], &ctx);
        assert!(first.stopped());
        assert!(!Arc::ptr_eq(&first, &sources.workers[&1].shared));
        // Hidden (no longer wanted): closed.
        let second = sources.workers[&2].shared.clone();
        sources.sync(&[], &ctx);
        assert!(second.stopped() && sources.running().is_empty());
        assert_eq!(sources.status(2), None);
        assert!(sources.bitmap(1).is_none());
    }
}
