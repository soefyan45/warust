//! `warust --headless …`: warust on a server without a screen (#208). The
//! backend the desktop app runs starts here with no window, tray or desktop
//! notifications; other apps use it through the REST API and webhooks.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use crate::backend::{self, Backend, Command, Device, Settings, Status};

const USAGE: &str = "warust --headless <command>

Commands:
  run                         Keep every number connected, with the REST API
                              and webhooks, until SIGINT or SIGTERM.
  pair <name> [--phone 62…]   Add a number and link it: by an 8-character code
                              for that phone number, or by a QR code drawn here.
  sessions                    List the saved numbers.
  api enable [--port N]       Turn the REST API on (127.0.0.1) and print its key.
  api disable                 Turn the REST API off.
  api key                     Print the API address and key.

Data lives in WARUST_DATA when set, else in ./data when it holds warust
data, else in the user's data folder. A running `run` picks up `api enable`
and `api disable` within a second.";

/// How long `pair` waits for the phone before giving up.
const PAIR_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// After linking, `pair` stays a little so the first sync is saved.
const SETTLE: Duration = Duration::from_secs(10);

/// Runs one command; returns the process exit code.
pub fn main(args: &[String]) -> i32 {
    crate::platform::set_headless();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["run"] => run(),
        ["pair", name, rest @ ..] => match rest {
            [] => pair(name, None),
            ["--phone", phone] => pair(name, Some(phone)),
            _ => usage(),
        },
        ["sessions"] => sessions(),
        ["api", "enable"] => api_enable(None),
        ["api", "enable", "--port", port] => match port.parse::<u16>() {
            Ok(port) if port > 0 => api_enable(Some(port)),
            _ => fail("--port must be a number from 1 to 65535"),
        },
        ["api", "disable"] => api_disable(),
        ["api", "key"] => api_key(),
        ["help" | "--help" | "-h"] => {
            println!("{USAGE}");
            0
        }
        _ => usage(),
    }
}

fn usage() -> i32 {
    eprintln!("{USAGE}");
    2
}

fn fail(why: &str) -> i32 {
    eprintln!("warust: {why}");
    1
}

fn start() -> Backend {
    Backend::start(egui::Context::default(), crate::platform::data_dir().to_path_buf())
}

/// A channel that gets a message on Ctrl-C or SIGTERM.
fn stop_signal() -> Receiver<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("signals".to_owned())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("signal runtime");
            runtime.block_on(async {
                #[cfg(unix)]
                {
                    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
                    tokio::select! {
                        _ = tokio::signal::ctrl_c() => {}
                        _ = term.recv() => {}
                    }
                }
                #[cfg(not(unix))]
                let _ = tokio::signal::ctrl_c().await;
            });
            let _ = tx.send(());
        })
        .expect("signal thread");
    rx
}

/// Waits `wait` for a stop signal; true when one came.
fn stopped(signal: &Receiver<()>, wait: Duration) -> bool {
    !matches!(signal.recv_timeout(wait), Err(RecvTimeoutError::Timeout))
}

/// A number's state as one log line.
fn describe(status: &Status) -> String {
    match status.code() {
        (code, Some(detail)) => format!("{code}: {detail}"),
        (code, None) => code.to_owned(),
    }
}

fn run() -> i32 {
    let signal = stop_signal();
    let backend = start();
    log::info!("headless: started; Ctrl-C or SIGTERM stops it");
    let mut said: HashMap<String, String> = HashMap::new();
    let mut api_said = None;
    let mut api_asked = None;
    while !stopped(&signal, Duration::from_secs(1)) {
        let shared = backend.snapshot();
        // `api enable`/`disable` from another shell: the API follows the file.
        let on_disk = Settings::load(crate::platform::data_dir()).api;
        if on_disk != shared.settings.api && api_asked.as_ref() != Some(&on_disk) {
            let mut settings = (*shared.settings).clone();
            settings.api = on_disk.clone();
            backend.send(Command::SaveSettings(settings));
            api_asked = Some(on_disk);
        } else if on_disk == shared.settings.api {
            api_asked = None;
        }
        for s in &shared.sessions {
            let mut line = describe(&s.status);
            if s.status == Status::Pairing {
                line.push_str(" (not linked: run `warust --headless pair` for a new number, or relink it on the desktop)");
            }
            if said.get(&s.id) != Some(&line) {
                log::info!("headless: {} ({}) {}", s.name, s.phone.as_deref().unwrap_or(&s.id), line);
                said.insert(s.id.clone(), line);
            }
        }
        if api_said.as_ref() != Some(&shared.api) {
            match &shared.api {
                backend::ApiState::Off => log::info!("headless: REST API off (`warust --headless api enable` turns it on)"),
                backend::ApiState::Listening(at) => log::info!("headless: REST API on {at}"),
                backend::ApiState::Failed(why) => log::error!("headless: REST API failed: {why}"),
            }
            api_said = Some(shared.api.clone());
        }
    }
    log::info!("headless: stopping");
    // Videos played without keeping them go with warust (#167), as on quit.
    let _ = std::fs::remove_dir_all(backend::stream_dir(crate::platform::data_dir()));
    0
}

fn pair(name: &str, phone: Option<&str>) -> i32 {
    let name = match backend::clean_name(name) {
        Ok(name) => name,
        Err(why) => return fail(why),
    };
    let phone = match phone.map(|p| p.chars().filter(char::is_ascii_digit).collect::<String>()) {
        Some(digits) if !(8..=15).contains(&digits.len()) => return fail("--phone takes the number with its country code, e.g. 62812…"),
        other => other,
    };
    let signal = stop_signal();
    let backend = start();
    let id = Backend::new_id();
    backend.send(Command::Add { id: id.clone(), name: name.clone(), device: Device::default() });
    println!("Adding \"{name}\" ({id}). On the phone: WhatsApp → Linked devices → Link a device.");
    let started = Instant::now();
    let (mut asked, mut shown) = (false, String::new());
    while !stopped(&signal, Duration::from_millis(500)) {
        if started.elapsed() > PAIR_TIMEOUT {
            return fail(&format!("not linked after {} minutes; the number stays saved as {id}, run `pair` again or relink it on the desktop", PAIR_TIMEOUT.as_secs() / 60));
        }
        let Some(view) = backend.snapshot().sessions.into_iter().find(|s| s.id == id) else { continue };
        match &view.status {
            Status::Connected => {
                println!("Linked: {name} {}. Finishing the first sync…", view.phone.as_deref().unwrap_or(""));
                stopped(&signal, SETTLE);
                println!("Done. Start `warust --headless run` to keep it connected.");
                return 0;
            }
            Status::Pairing => {
                if let Some(phone) = &phone {
                    if !asked {
                        backend.send(Command::PairCode { id: id.clone(), phone: phone.clone() });
                        asked = true;
                    }
                    if let Some(code) = view.pair_code.filter(|c| *c != shown) {
                        println!("Pairing code: {code}  (Link with phone number instead → enter this code)");
                        shown = code;
                    }
                } else if let Some((payload, _)) = view.qr.filter(|(q, _)| *q != shown) {
                    print_qr(&payload);
                    println!("Scan this QR code. It changes every few seconds; a new one prints here.");
                    shown = payload;
                }
            }
            Status::Starting | Status::Reconnecting => {}
            other => return fail(&format!("pairing stopped: {}", describe(other))),
        }
    }
    fail(&format!("cancelled; the number stays saved as {id}"))
}

/// The QR code in half-height blocks, light on a dark terminal.
fn print_qr(payload: &str) {
    use qrcode::render::unicode::Dense1x2;
    match qrcode::QrCode::new(payload.as_bytes()) {
        Ok(code) => println!("{}", code.render::<Dense1x2>().dark_color(Dense1x2::Light).light_color(Dense1x2::Dark).quiet_zone(true).build()),
        Err(e) => eprintln!("warust: QR code could not be drawn: {e}"),
    }
}

fn sessions() -> i32 {
    let saved = backend::saved_sessions(crate::platform::data_dir());
    if saved.is_empty() {
        println!("No numbers yet: `warust --headless pair <name>` adds one.");
    }
    for (id, name) in saved {
        println!("{id}\t{name}");
    }
    0
}

fn api_enable(port: Option<u16>) -> i32 {
    let dir = crate::platform::data_dir();
    let mut settings = Settings::load(dir);
    settings.api.enabled = true;
    if let Some(port) = port {
        settings.api.port = port;
    }
    settings.save(dir);
    println!("REST API on (a running `run` turns it on within a second).");
    api_key()
}

fn api_disable() -> i32 {
    let dir = crate::platform::data_dir();
    let mut settings = Settings::load(dir);
    settings.api.enabled = false;
    settings.save(dir);
    println!("REST API off (a running `run` turns it off within a second).");
    0
}

fn api_key() -> i32 {
    let api = Settings::load(crate::platform::data_dir()).api;
    println!("Address: http://127.0.0.1:{}{}", api.port, if api.enabled { "" } else { " (off)" });
    println!("Header:  Authorization: Bearer {}", api.key);
    0
}
