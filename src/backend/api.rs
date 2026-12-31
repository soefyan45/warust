//! Local REST API (see README, "REST API"), on 127.0.0.1 only. Every route but
//! `/healthz` needs `Authorization: Bearer <API key>`. Requests become the same
//! [`Command`]s the UI sends, so API sends go through the same anti-ban queue,
//! and answers are read from the shared snapshot. Errors are always
//! `{"error": {"code": "...", "message": "..."}}`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinHandle;
use whatsapp_rust::serde_json::{Value, json};

use super::session::{Body, reply_body};
use super::{ApiState, Backend, Book, Command, SessionView, Shared, Status, Updater, media, store};

#[derive(Clone)]
pub struct Context {
    pub commands: UnboundedSender<Command>,
    pub shared: Arc<Mutex<Shared>>,
    pub data_dir: PathBuf,
}

/// Starts the server when the settings turn it on; `None` when it is off.
pub fn start(context: &Context, state: &Updater) -> Option<JoinHandle<()>> {
    let api = state.settings().api.clone();
    if !api.enabled {
        state.set_api(ApiState::Off);
        return None;
    }
    let (context, state) = (context.clone(), state.clone());
    Some(tokio::spawn(async move {
        let address = format!("127.0.0.1:{}", api.port);
        let listener = match tokio::net::TcpListener::bind(&address).await {
            Ok(listener) => listener,
            Err(e) => {
                log::warn!("REST API cannot listen on {address}: {e}");
                state.set_api(ApiState::Failed(crate::trf!("Port {} cannot be used: {e}", "Port {} tidak bisa dipakai: {e}", api.port)));
                return;
            }
        };
        log::info!("REST API listening on http://{address}");
        state.set_api(ApiState::Listening(format!("http://{address}")));
        if let Err(e) = axum::serve(listener, router(context)).await {
            state.set_api(ApiState::Failed(e.to_string()));
        }
    }))
}

fn router(context: Context) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/sessions", get(list_sessions).post(create_session))
        .route("/sessions/{id}", get(get_session).patch(rename_session).delete(delete_session))
        .route("/sessions/{id}/qr", get(get_qr))
        .route("/sessions/{id}/pair-code", post(pair_code))
        .route("/sessions/{id}/logout", post(logout))
        .route("/sessions/{id}/numbers/{phone}", get(check_number))
        .route("/sessions/{id}/watch", post(watch_chat))
        .route("/sessions/{id}/chats", get(list_chats))
        .route("/sessions/{id}/chats/{jid}/read", post(mark_read))
        .route("/sessions/{id}/chats/{jid}/archive", post(archive_chat))
        .route("/sessions/{id}/statuses", get(list_statuses))
        .route("/sessions/{id}/messages/text", post(send_text))
        .route("/sessions/{id}/messages/media", post(send_media))
        .route("/sessions/{id}/messages/{msg_id}", get(get_message))
        .route("/sessions/{id}/messages/{msg_id}/media", get(get_media))
        .route("/sessions/{id}/messages/{msg_id}/forward", post(forward_message))
        .route("/sessions/{id}/messages/{msg_id}/pin", post(pin_message))
        .route("/sessions/{id}/messages/{msg_id}/react", post(react_message))
        .route("/sessions/{id}/webhook", put(put_webhook))
        .fallback(|| async { error(StatusCode::NOT_FOUND, "not_found", "Endpoint not found") })
        .with_state(context)
}

fn error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": { "code": code, "message": message.into() } }))).into_response()
}

type Answer = Result<Response, Response>;

/// Proof that the request carried the API key.
struct Authed;

impl FromRequestParts<Context> for Authed {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, context: &Context) -> Result<Self, Self::Rejection> {
        let key = context.shared.lock().map(|s| s.settings.api.key.clone()).unwrap_or_default();
        let given = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .unwrap_or_default();
        // Compare every byte so the time taken says nothing about the key.
        let same = !key.is_empty()
            && given.len() == key.len()
            && given.bytes().zip(key.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0;
        if same {
            Ok(Authed)
        } else {
            Err(error(StatusCode::UNAUTHORIZED, "unauthorized", "API key is wrong or missing (Authorization: Bearer <key>)"))
        }
    }
}

fn session(context: &Context, id: &str) -> Result<SessionView, Response> {
    let shared = context.shared.lock().map_err(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "internal", "state"))?;
    shared
        .sessions
        .iter()
        .find(|s| s.id == id)
        .cloned()
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "session_not_found", format!("Session {id} not found")))
}

fn session_json(view: &SessionView, shared_webhook: Option<&str>) -> Value {
    let (status, detail) = view.status.code();
    json!({
        "id": view.id,
        "name": view.name,
        "device_name": view.device.name,
        "device_type": view.device.kind.code(),
        "phone": view.phone,
        // API only: the UI shows the masked one.
        "phone_full": view.own_number,
        "status": status,
        "detail": detail,
        "has_qr": view.live_qr(std::time::Instant::now()).is_some(),
        "pair_code": view.pair_code,
        "queue": view.queue,
        "incoming_today": view.incoming_today(),
        "sent_today": view.sent_today(),
        "webhook_url": shared_webhook,
    })
}

fn send(context: &Context, command: Command) -> Result<(), Response> {
    context
        .commands
        .send(command)
        .map_err(|_| error(StatusCode::SERVICE_UNAVAILABLE, "backend_stopped", "Backend stopped"))
}

async fn healthz() -> Response {
    Json(json!({ "ok": true, "version": env!("CARGO_PKG_VERSION") })).into_response()
}

async fn list_sessions(_: Authed, State(context): State<Context>) -> Response {
    let shared = context.shared.lock().map(|s| s.clone()).unwrap_or_default();
    let list: Vec<Value> = shared
        .sessions
        .iter()
        .map(|v| session_json(v, shared.settings.webhook.url_for(&v.id)))
        .collect();
    Json(json!({ "sessions": list })).into_response()
}

async fn get_session(_: Authed, State(context): State<Context>, Path(id): Path<String>) -> Answer {
    let view = session(&context, &id)?;
    let settings = context.shared.lock().map(|s| s.settings.clone()).unwrap_or_default();
    Ok(Json(session_json(&view, settings.webhook.url_for(&id))).into_response())
}

#[derive(Deserialize, Default)]
struct CreateSession {
    name: Option<String>,
    /// How the number shows on the phone's Linked devices list (#82).
    device_name: Option<String>,
    device_type: Option<String>,
}

async fn create_session(_: Authed, State(context): State<Context>, body: Option<Json<CreateSession>>) -> Answer {
    let body = body.map(|Json(b)| b).unwrap_or_default();
    let mut device = super::Device::default();
    if let Some(raw) = body.device_name.as_deref() {
        device.name = super::clean_name(raw).map_err(|why| error(StatusCode::BAD_REQUEST, "invalid_device_name", why))?;
    }
    if let Some(code) = body.device_type.as_deref() {
        device.kind = super::DeviceKind::parse(code)
            .ok_or_else(|| error(StatusCode::BAD_REQUEST, "invalid_device_type", "device_type must be desktop, chrome, firefox, safari or edge"))?;
    }
    // The number goes into the snapshot here, under the lock that picks its id:
    // the other endpoints know the id as soon as this answers, and two requests
    // in one second cannot get the same one. The backend replaces the view when
    // it runs `Add`, which may be a while if it is busy starting another number.
    let (id, name) = {
        let mut shared = context.shared.lock().map_err(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "internal", "state"))?;
        let mut id = Backend::new_id();
        // Ids are per second; never reuse one.
        while shared.sessions.iter().any(|v| v.id == id) {
            id.push('b');
        }
        let name = body
            .name
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| crate::trf!("Number {}", "Nomor {}", shared.sessions.len() + 1));
        let mut view = SessionView::new(&id, &name);
        view.device = device.clone();
        shared.sessions.push(view);
        (id, name)
    };
    if let Err(stopped) = send(&context, Command::Add { id: id.clone(), name: name.clone(), device: device.clone() }) {
        if let Ok(mut shared) = context.shared.lock() {
            shared.sessions.retain(|v| v.id != id);
        }
        return Err(stopped);
    }
    let next = format!("GET /sessions/{id}/qr for the QR, or POST /sessions/{id}/pair-code");
    Ok((StatusCode::CREATED, Json(json!({ "id": id, "name": name, "device_name": device.name, "device_type": device.kind.code(), "status": "starting", "next": next }))).into_response())
}

async fn get_qr(_: Authed, State(context): State<Context>, Path(id): Path<String>) -> Answer {
    let view = session(&context, &id)?;
    let (status, _) = view.status.code();
    let qr = view.live_qr(std::time::Instant::now());
    Ok(Json(json!({
        "status": status,
        "qr": qr.map(|(code, _)| code),
        // Whole seconds until this code is replaced; null without a code.
        "qr_expires_in": qr.map(|(_, seconds)| seconds),
        "pair_code": view.pair_code,
    }))
    .into_response())
}

#[derive(Deserialize)]
struct PairCode {
    phone: String,
}

async fn pair_code(_: Authed, State(context): State<Context>, Path(id): Path<String>, Json(body): Json<PairCode>) -> Answer {
    let view = session(&context, &id)?;
    if view.status == Status::Connected {
        return Err(error(StatusCode::CONFLICT, "already_linked", "This number is already linked"));
    }
    let phone: String = body.phone.chars().filter(char::is_ascii_digit).collect();
    if phone.len() < 8 || phone.starts_with('0') {
        return Err(error(StatusCode::BAD_REQUEST, "invalid_phone", "The number must include the country code, e.g. 628123456789"));
    }
    send(&context, Command::PairCode { id: id.clone(), phone })?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "status": "requested", "next": format!("GET /sessions/{id}/qr → pair_code") })))
        .into_response())
}

/// How long `GET …/numbers/{phone}` waits for WhatsApp's answer.
const NUMBER_CHECK_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

/// Whether a phone number uses WhatsApp (#208), asked through this number.
async fn check_number(_: Authed, State(context): State<Context>, Path((id, phone)): Path<(String, String)>) -> Answer {
    let view = session(&context, &id)?;
    if view.status != Status::Connected {
        let (status, _) = view.status.code();
        return Err(error(StatusCode::CONFLICT, "not_connected", format!("Session is not connected ({status})")));
    }
    let number: String = phone.chars().filter(char::is_ascii_digit).collect();
    if number.starts_with('0') || !(8..=15).contains(&number.len()) {
        return Err(error(StatusCode::BAD_REQUEST, "invalid_phone", "The number must include the country code, e.g. 628123456789"));
    }
    // Marked as being checked here, so an older answer is not read back.
    let key = super::Typing::key(&id, &number);
    if let Ok(mut shared) = context.shared.lock() {
        Arc::make_mut(&mut shared.number_checks).insert(key.clone(), super::NumberCheck::Checking);
    }
    send(&context, Command::CheckNumber { id, number: number.clone() })?;
    let started = std::time::Instant::now();
    loop {
        let check = context.shared.lock().ok().and_then(|s| s.number_checks.get(&key).cloned());
        match check {
            Some(super::NumberCheck::OnWhatsApp(jid)) => return Ok(Json(json!({ "number": number, "on_whatsapp": true, "jid": jid })).into_response()),
            Some(super::NumberCheck::Not) => return Ok(Json(json!({ "number": number, "on_whatsapp": false, "jid": null })).into_response()),
            Some(super::NumberCheck::Failed(why)) => return Err(error(StatusCode::BAD_GATEWAY, "check_failed", why)),
            Some(super::NumberCheck::Checking) | None if started.elapsed() < NUMBER_CHECK_WAIT => {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            _ => return Err(error(StatusCode::GATEWAY_TIMEOUT, "check_timeout", "WhatsApp did not answer in time")),
        }
    }
}

async fn logout(_: Authed, State(context): State<Context>, Path(id): Path<String>) -> Answer {
    session(&context, &id)?;
    send(&context, Command::Logout { id })?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "status": "logging_out" }))).into_response())
}

#[derive(Deserialize)]
struct RenameSession {
    name: String,
}

async fn rename_session(_: Authed, State(context): State<Context>, Path(id): Path<String>, Json(body): Json<RenameSession>) -> Answer {
    session(&context, &id)?;
    let name = super::registry::clean_name(&body.name).map_err(|why| error(StatusCode::BAD_REQUEST, "invalid_name", why))?;
    send(&context, Command::Rename { id: id.clone(), name: name.clone() })?;
    Ok(Json(json!({ "id": id, "name": name })).into_response())
}

async fn delete_session(_: Authed, State(context): State<Context>, Path(id): Path<String>) -> Answer {
    session(&context, &id)?;
    send(&context, Command::Remove { id })?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "status": "removing" }))).into_response())
}

#[derive(Deserialize)]
struct ChatQuery {
    limit: Option<usize>,
}

async fn list_chats(
    _: Authed,
    State(context): State<Context>,
    Path(id): Path<String>,
    Query(query): Query<ChatQuery>,
) -> Answer {
    let view = session(&context, &id)?;
    let book = &view.book;
    let chats: Vec<Value> = book
        .chats
        .iter()
        .take(query.limit.unwrap_or(50).min(500))
        .map(|c| {
            let last = c.messages.last();
            json!({
                "jid": c.jid,
                "name": book.name_of(&c.jid),
                "is_group": c.is_group(),
                "unread": c.unread,
                "archived": c.archived,
                "last_timestamp": c.last_ts(),
                "last_text": last.map(|m| &m.text),
            })
        })
        .collect();
    Ok(Json(json!({ "chats": chats })).into_response())
}

/// The chat in the session's book, for the actions that need a connection.
fn known_chat(view: &SessionView, jid: &str) -> Result<String, Response> {
    if view.status != Status::Connected {
        let (status, _) = view.status.code();
        return Err(error(StatusCode::CONFLICT, "not_connected", format!("Session is not connected ({status})")));
    }
    let chat = view.book.normalize(jid);
    if view.book.chats.iter().any(|c| c.jid == chat) {
        Ok(chat)
    } else {
        Err(error(StatusCode::NOT_FOUND, "chat_not_found", format!("Chat {jid} not found")))
    }
}

#[derive(Deserialize, Default)]
struct MarkRead {
    /// `false` marks the chat unread; the default is read.
    read: Option<bool>,
}

/// Sends read receipts and syncs "read" (or "unread") to the phone.
async fn mark_read(
    _: Authed,
    State(context): State<Context>,
    Path((id, jid)): Path<(String, String)>,
    body: Option<Json<MarkRead>>,
) -> Answer {
    let view = session(&context, &id)?;
    let chat = known_chat(&view, &jid)?;
    let read = body.and_then(|Json(b)| b.read).unwrap_or(true);
    let command = if read { Command::Seen { id: id.clone(), chat: chat.clone() } } else { Command::MarkUnread { id: id.clone(), chat: chat.clone() } };
    send(&context, command)?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "session": id, "chat": chat, "read": read }))).into_response())
}

#[derive(Deserialize)]
struct ArchiveBody {
    archived: bool,
}

async fn archive_chat(
    _: Authed,
    State(context): State<Context>,
    Path((id, jid)): Path<(String, String)>,
    Json(body): Json<ArchiveBody>,
) -> Answer {
    let view = session(&context, &id)?;
    let chat = known_chat(&view, &jid)?;
    send(&context, Command::Archive { id: id.clone(), chat: chat.clone(), archived: body.archived })?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "session": id, "chat": chat, "archived": body.archived }))).into_response())
}

/// Status updates of the last 24 hours, by poster.
async fn list_statuses(_: Authed, State(context): State<Context>, Path(id): Path<String>) -> Answer {
    let view = session(&context, &id)?;
    let book = &view.book;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let feed: Vec<Value> = book
        .status_feed(now)
        .iter()
        .map(|(poster, posts)| {
            json!({
                "from": poster,
                "mine": poster.is_none(),
                "name": poster.as_ref().and_then(|p| book.name_of(p)),
                "updates": posts.iter().map(|s| json!({
                    "id": s.id,
                    "text": s.text,
                    "timestamp": s.ts,
                    "seen": s.seen,
                    "media": s.media.as_ref().map(|m| json!({ "kind": m.kind, "name": m.name, "size": m.size })),
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    Ok(Json(json!({ "statuses": feed })).into_response())
}

/// `628123456789`, `+62 812-3456-789` or a full JID → a JID.
fn to_jid(to: &str) -> Result<String, Response> {
    let to = to.trim();
    if to.contains('@') {
        return Ok(to.to_owned());
    }
    let digits: String = to.chars().filter(char::is_ascii_digit).collect();
    if digits.starts_with('0') || !(8..=15).contains(&digits.len()) {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "invalid_to",
            "`to` must be a number with country code (e.g. 628123456789) or a full JID",
        ));
    }
    Ok(format!("{digits}@s.whatsapp.net"))
}

/// Anti-ban: only chats that have written to this number, unless
/// the caller says `allow_cold: true`.
fn check_target(view: &SessionView, jid: &str, allow_cold: bool) -> Result<String, Response> {
    if view.status != Status::Connected {
        let (status, _) = view.status.code();
        return Err(error(StatusCode::CONFLICT, "not_connected", format!("Session is not connected ({status})")));
    }
    let book: &Book = &view.book;
    let chat = book.normalize(jid);
    let known = book.chats.iter().any(|c| c.jid == chat && c.messages.iter().any(|m| !m.from_me));
    if !known && !allow_cold && !chat.ends_with("@g.us") {
        return Err(error(
            StatusCode::FORBIDDEN,
            "cold_contact",
            "This number has never messaged your number. Send `allow_cold: true` if that is intended.",
        ));
    }
    Ok(chat)
}

fn new_local_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("api-{nanos}")
}

fn queued(local_id: &str, id: &str) -> Response {
    (
        StatusCode::ACCEPTED,
        Json(json!({ "id": local_id, "status": "queued", "next": format!("GET /sessions/{id}/messages/{local_id}") })),
    )
        .into_response()
}

#[derive(Deserialize)]
struct SendText {
    to: String,
    text: String,
    /// Id of a message in the same chat to quote.
    reply_to: Option<String>,
    #[serde(default)]
    allow_cold: bool,
    /// Online, reading and typing before it goes out (#208); `false` skips it.
    #[serde(default = "yes")]
    typing: bool,
}

fn yes() -> bool {
    true
}

async fn send_text(_: Authed, State(context): State<Context>, Path(id): Path<String>, Json(body): Json<SendText>) -> Answer {
    let view = session(&context, &id)?;
    if body.text.trim().is_empty() || body.text.len() > 65_536 {
        return Err(error(StatusCode::BAD_REQUEST, "invalid_text", "`text` is empty or too long"));
    }
    let chat = check_target(&view, &to_jid(&body.to)?, body.allow_cold)?;
    let message = match body.reply_to.as_deref().filter(|r| !r.is_empty()) {
        None => Body::Text(body.text),
        Some(reply_to) => {
            let real = view.book.aliases.get(reply_to).map(String::as_str).unwrap_or(reply_to);
            if real.starts_with("local-") {
                return Err(error(StatusCode::CONFLICT, "reply_not_sent", "`reply_to` is still queued, not sent yet"));
            }
            reply_body(&view.book, &chat, body.text, reply_to, Vec::new())
                .ok_or_else(|| error(StatusCode::NOT_FOUND, "reply_not_found", "`reply_to` not found in this chat"))?
        }
    };
    let local_id = new_local_id();
    send(&context, Command::Enqueue { id: id.clone(), chat, body: message, local_id: local_id.clone(), human: body.typing })?;
    Ok(queued(&local_id, &id))
}

#[derive(Deserialize)]
struct SendMedia {
    to: String,
    /// A file on this computer.
    path: Option<String>,
    /// Or a file to fetch first (http/https).
    url: Option<String>,
    #[serde(default)]
    caption: String,
    #[serde(default)]
    as_sticker: bool,
    #[serde(default)]
    allow_cold: bool,
    #[serde(default = "yes")]
    typing: bool,
}

/// Fetches a URL into `data/uploads/`, at most `media::MAX_BYTES`.
fn fetch(url: &str, dir: &std::path::Path) -> Result<PathBuf, String> {
    let mut response = ureq::get(url).call().map_err(|e| format!("Failed to fetch the URL: {e}"))?;
    let bytes = response
        .body_mut()
        .with_config()
        .limit(media::MAX_BYTES)
        .read_to_vec()
        .map_err(|e| format!("Failed to read the URL: {e}"))?;
    let name = url
        .split(['?', '#'])
        .next()
        .and_then(|u| u.rsplit('/').next())
        .filter(|n| !n.is_empty())
        .unwrap_or("file")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' })
        .collect::<String>();
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{}-{name}", new_local_id()));
    std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
    Ok(path)
}

async fn send_media(_: Authed, State(context): State<Context>, Path(id): Path<String>, Json(body): Json<SendMedia>) -> Answer {
    let view = session(&context, &id)?;
    let chat = check_target(&view, &to_jid(&body.to)?, body.allow_cold)?;
    let path = match (body.path, body.url) {
        (Some(path), _) => {
            let path = PathBuf::from(path);
            if !path.is_file() {
                return Err(error(StatusCode::BAD_REQUEST, "file_not_found", "`path` is not an existing file"));
            }
            path
        }
        (None, Some(url)) if url.starts_with("http://") || url.starts_with("https://") => {
            let dir = context.data_dir.join("uploads");
            tokio::task::spawn_blocking(move || fetch(&url, &dir))
                .await
                .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string()))?
                .map_err(|e| error(StatusCode::BAD_GATEWAY, "fetch_failed", e))?
        }
        _ => return Err(error(StatusCode::BAD_REQUEST, "no_file", "Provide `path` (local file) or `url` (http/https)")),
    };
    if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > media::MAX_BYTES {
        return Err(error(StatusCode::PAYLOAD_TOO_LARGE, "too_large", format!("File is larger than {} MB", media::MAX_BYTES / 1024 / 1024)));
    }
    let message = if body.as_sticker { Body::Sticker(path) } else { Body::File { path, caption: body.caption } };
    let local_id = new_local_id();
    send(&context, Command::Enqueue { id: id.clone(), chat, body: message, local_id: local_id.clone(), human: body.typing })?;
    Ok(queued(&local_id, &id))
}

async fn get_message(_: Authed, State(context): State<Context>, Path((id, msg_id)): Path<(String, String)>) -> Answer {
    let view = session(&context, &id)?;
    let book = &view.book;
    let real = book.aliases.get(&msg_id).cloned().unwrap_or_else(|| msg_id.clone());
    let found = book
        .chats
        .iter()
        .find_map(|c| c.messages.iter().find(|m| m.id == real || m.id == msg_id).map(|m| (c, m)));
    let Some((chat, m)) = found else {
        return Err(error(StatusCode::NOT_FOUND, "message_not_found", "Message not found"));
    };
    let code = m.status.code();
    let (status, failure) = match code.split_once(':') {
        Some(("failed", reason)) => ("failed".to_owned(), Some(reason.to_owned())),
        _ => (code, None),
    };
    Ok(Json(json!({
        "id": m.id,
        "local_id": (msg_id != m.id).then_some(&msg_id),
        "chat": chat.jid,
        "from_me": m.from_me,
        "text": m.text,
        "deleted": m.deleted,
        "timestamp": m.ts,
        "status": status,
        "error": failure,
    }))
    .into_response())
}

#[derive(Deserialize)]
struct Watch {
    to: String,
    seconds: Option<u64>,
}

/// Watches a private chat for a while, for an inbox that has it open: the
/// number shows online and the contact's typing reaches the webhook as
/// `chat.typing`. Asked again before it runs out, it runs longer; left
/// alone, it ends and the number goes offline again. Nothing is sent to the
/// contact, so a chat that never wrote here may be watched too.
async fn watch_chat(_: Authed, State(context): State<Context>, Path(id): Path<String>, Json(body): Json<Watch>) -> Answer {
    let view = session(&context, &id)?;
    let chat = super::watch::private_chat(&to_jid(&body.to)?)
        .ok_or_else(|| error(StatusCode::BAD_REQUEST, "invalid_to", "`to` must be a number with country code or the JID of a private chat"))?;
    if view.status != Status::Connected {
        let (status, _) = view.status.code();
        return Err(error(StatusCode::CONFLICT, "not_connected", format!("Session is not connected ({status})")));
    }
    let seconds = super::watch::seconds(body.seconds);
    // "Show when I am online" turned off is kept: the number does not come
    // online for a watch, and WhatsApp then tells nothing of the chat.
    let share = context.shared.lock().map(|s| s.settings.share_online).unwrap_or(false);
    if share {
        send(&context, Command::Watch { id, chat, seconds })?;
    }
    Ok(Json(json!({ "status": if share { "watching" } else { "off" }, "seconds": seconds })).into_response())
}

/// Whether `path` is a file inside `dir`, links and `..` followed.
fn file_inside(path: &std::path::Path, dir: &std::path::Path) -> bool {
    match (path.canonicalize(), dir.canonicalize()) {
        (Ok(path), Ok(dir)) => path.is_file() && path.starts_with(dir),
        _ => false,
    }
}

/// The body of a file, read a piece at a time: a large video is never whole
/// in memory, however many are asked for at once.
fn file_response(path: &std::path::Path, mime: Option<&str>) -> Answer {
    use std::io::Read;
    let gone = |_| error(StatusCode::NOT_FOUND, "no_media", "The file is no longer on disk; ask again");
    let mut file = std::fs::File::open(path).map_err(gone)?;
    let size = file.metadata().map_err(gone)?.len();
    let (pieces, body) = async_channel::bounded::<std::io::Result<axum::body::Bytes>>(4);
    tokio::task::spawn_blocking(move || {
        loop {
            let mut piece = vec![0u8; 64 * 1024];
            let sent = match file.read(&mut piece) {
                Ok(0) => break,
                Ok(read) => {
                    piece.truncate(read);
                    pieces.send_blocking(Ok(piece.into()))
                }
                Err(e) => pieces.send_blocking(Err(e)).and(Err(async_channel::SendError(Ok(axum::body::Bytes::new())))),
            };
            // A failed read, or nobody reading any more, ends it.
            if sent.is_err() {
                break;
            }
        }
    });
    // What the sender said it is; it is not checked against the content.
    let mime = mime.and_then(|m| header::HeaderValue::from_str(m.trim()).ok()).filter(|m| !m.is_empty());
    let mime = mime.unwrap_or(header::HeaderValue::from_static("application/octet-stream"));
    Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, size)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(axum::body::Body::from_stream(body))
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string()))
}

/// The file of a message (photo, video, voice note, document, sticker),
/// decrypted. From disk when it is there: downloaded in the app, sent from
/// here, or fetched for an earlier request. Else it is downloaded now into
/// the API's own cache, which needs the number connected.
async fn get_media(_: Authed, State(context): State<Context>, Path((id, msg_id)): Path<(String, String)>) -> Answer {
    let view = session(&context, &id)?;
    let book = &view.book;
    // Only this number's messages are looked at, and the id as the book has
    // it names the file: nothing of the request's text reaches a path.
    let real = book.aliases.get(&msg_id).cloned().unwrap_or_else(|| msg_id.clone());
    let found = book.chats.iter().flat_map(|c| &c.messages).find(|m| m.id == real || m.id == msg_id);
    let Some(message) = found else {
        return Err(error(StatusCode::NOT_FOUND, "message_not_found", "Message not found"));
    };
    let no_media = || error(StatusCode::NOT_FOUND, "no_media", "This message has no file");
    let media = message.media.as_ref().filter(|_| !message.deleted).ok_or_else(no_media)?;
    let mime = media.raw.get("mime").and_then(Value::as_str);
    let fetched = media::fetched_dir(&context.data_dir, &id);
    let kept = media::dir(&context.data_dir, &id);
    let on_disk = media
        .file
        .iter()
        .find(|file| [&kept, &fetched, &context.data_dir.join("uploads")].iter().any(|dir| file_inside(file, dir)))
        .cloned()
        .or_else(|| Some(media::file_path(&fetched, &message.id, &media.raw)).filter(|file| file_inside(file, &fetched)));
    if let Some(file) = on_disk {
        return file_response(&file, mime);
    }
    if media.size.unwrap_or(0) > media::MAX_DOWNLOAD {
        return Err(media_error(&media::DownloadError::TooLarge));
    }
    if media.raw.get("dl").is_none_or(Value::is_null) {
        return Err(no_media());
    }
    if view.status != Status::Connected {
        return Err(media_error(&media::DownloadError::NotConnected));
    }
    let (reply, answer) = tokio::sync::oneshot::channel();
    send(&context, Command::FetchMedia { id: id.clone(), msg_id: message.id.clone(), reply })?;
    match answer.await {
        Ok(Ok(file)) => file_response(&file, mime),
        Ok(Err(e)) => Err(media_error(&e)),
        Err(_) => Err(error(StatusCode::SERVICE_UNAVAILABLE, "backend_stopped", "Backend stopped")),
    }
}

fn media_error(e: &media::DownloadError) -> Response {
    use media::DownloadError as E;
    let (status, code) = match e {
        E::TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "too_large"),
        E::NoData(_) => (StatusCode::NOT_FOUND, "no_media"),
        E::Gone(_) => (StatusCode::GONE, "media_gone"),
        E::NotConnected => (StatusCode::CONFLICT, "not_connected"),
        E::Failed(_) => (StatusCode::BAD_GATEWAY, "download_failed"),
    };
    let message = match e {
        E::Gone(_) => "WhatsApp no longer keeps this file".to_owned(),
        E::NotConnected => "Number is not connected".to_owned(),
        other => other.to_string(),
    };
    error(status, code, message)
}

/// WhatsApp forwards to at most this many chats at once.
const MAX_FORWARD_TARGETS: usize = 5;

#[derive(Deserialize)]
struct Forward {
    to: Vec<String>,
    #[serde(default)]
    allow_cold: bool,
    #[serde(default = "yes")]
    typing: bool,
}

/// Forwards a stored text message to other chats through the paced queue.
/// Media messages are refused for now.
async fn forward_message(
    _: Authed,
    State(context): State<Context>,
    Path((id, msg_id)): Path<(String, String)>,
    Json(body): Json<Forward>,
) -> Answer {
    let view = session(&context, &id)?;
    if body.to.is_empty() || body.to.len() > MAX_FORWARD_TARGETS {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "invalid_to",
            format!("`to` must contain 1 to {MAX_FORWARD_TARGETS} targets"),
        ));
    }
    let real = view.book.aliases.get(&msg_id).cloned().unwrap_or_else(|| msg_id.clone());
    let found = view.book.chats.iter().flat_map(|c| &c.messages).find(|m| m.id == real || m.id == msg_id);
    let Some(message) = found else {
        return Err(error(StatusCode::NOT_FOUND, "message_not_found", "Message not found"));
    };
    // Text, or a file that is downloaded (#6 stage 2).
    if message.forwardable_media() == Some(false) {
        return Err(error(StatusCode::CONFLICT, "not_downloaded", "Download the file first (POST …/download), then forward it"));
    }
    if super::session::forward_body(message, &context.data_dir).is_none() {
        return Err(error(StatusCode::BAD_REQUEST, "not_forwardable", "This message cannot be forwarded"));
    }
    // Check every target first so a bad one queues nothing.
    let mut chats = Vec::new();
    for to in &body.to {
        let chat = check_target(&view, &to_jid(to)?, body.allow_cold)?;
        if !chats.contains(&chat) {
            chats.push(chat);
        }
    }
    let mut queued = Vec::new();
    for chat in chats {
        let local_id = new_local_id();
        send(
            &context,
            Command::Enqueue {
                id: id.clone(),
                chat: chat.clone(),
                body: super::session::forward_body(message, &context.data_dir).ok_or_else(|| error(StatusCode::BAD_REQUEST, "not_forwardable", "This message cannot be forwarded"))?,
                local_id: local_id.clone(),
                human: body.typing,
            },
        )?;
        queued.push(json!({ "to": chat, "id": local_id, "status": "queued", "next": format!("GET /sessions/{id}/messages/{local_id}") }));
    }
    Ok((StatusCode::ACCEPTED, Json(json!({ "messages": queued }))).into_response())
}

#[derive(Deserialize)]
struct PinBody {
    pinned: bool,
    /// `24h`, `7d` (default) or `30d`; only used when pinning.
    duration: Option<String>,
}

async fn pin_message(
    _: Authed,
    State(context): State<Context>,
    Path((id, msg_id)): Path<(String, String)>,
    Json(body): Json<PinBody>,
) -> Answer {
    let view = session(&context, &id)?;
    if view.status != Status::Connected {
        return Err(error(StatusCode::CONFLICT, "not_connected", "Number is not connected"));
    }
    let length = match body.duration.as_deref() {
        None => store::PinLength::Days7,
        Some(code) => store::PinLength::parse(code)
            .ok_or_else(|| error(StatusCode::BAD_REQUEST, "invalid_duration", "duration must be 24h, 7d or 30d"))?,
    };
    let real = view.book.aliases.get(&msg_id).cloned().unwrap_or_else(|| msg_id.clone());
    let Some(chat) = view.book.chats.iter().find(|c| c.messages.iter().any(|m| m.id == real)) else {
        return Err(error(StatusCode::NOT_FOUND, "message_not_found", "Message not found"));
    };
    if real.starts_with("local-") {
        return Err(error(StatusCode::CONFLICT, "not_sent_yet", "Message is still queued"));
    }
    let chat = chat.jid.clone();
    send(&context, Command::Pin { id: id.clone(), chat: chat.clone(), msg_id: real.clone(), pinned: body.pinned, length })?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "status": if body.pinned { "pinning" } else { "unpinning" },
            "id": real,
            "chat": chat,
            "duration": body.pinned.then_some(length.code()),
        })),
    )
        .into_response())
}

#[derive(Deserialize)]
struct ReactBody {
    /// One emoji; empty or null takes our reaction back.
    emoji: Option<String>,
}

/// Reacts to a message with an emoji, or takes our reaction back (#212).
#[allow(clippy::result_large_err)] // `Answer`, as in every other handler
async fn react_message(
    _: Authed,
    State(context): State<Context>,
    Path((id, msg_id)): Path<(String, String)>,
    Json(body): Json<ReactBody>,
) -> Answer {
    let view = session(&context, &id)?;
    if view.status != Status::Connected {
        return Err(error(StatusCode::CONFLICT, "not_connected", "Number is not connected"));
    }
    let emoji = body.emoji.map(|e| e.trim().to_owned()).unwrap_or_default();
    // One emoji, which may be a sequence (skin tone, ZWJ, flag); plain text is refused.
    if emoji.chars().count() > 16 || emoji.chars().any(char::is_whitespace) || (!emoji.is_empty() && emoji.is_ascii()) {
        return Err(error(StatusCode::BAD_REQUEST, "invalid_emoji", "emoji must be one emoji, or empty to take the reaction back"));
    }
    let real = view.book.aliases.get(&msg_id).cloned().unwrap_or_else(|| msg_id.clone());
    let Some(chat) = view.book.chats.iter().find(|c| c.messages.iter().any(|m| m.id == real && !m.deleted)) else {
        return Err(error(StatusCode::NOT_FOUND, "message_not_found", "Message not found"));
    };
    if real.starts_with("local-") {
        return Err(error(StatusCode::CONFLICT, "not_sent_yet", "Message is still queued"));
    }
    let chat = chat.jid.clone();
    send(&context, Command::React { id: id.clone(), chat: chat.clone(), msg_id: real.clone(), emoji: emoji.clone() })?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "status": if emoji.is_empty() { "unreacting" } else { "reacting" }, "id": real, "chat": chat, "emoji": emoji })),
    )
        .into_response())
}

#[derive(Deserialize)]
struct PutWebhook {
    /// Empty or null: use the global webhook again.
    url: Option<String>,
}

async fn put_webhook(_: Authed, State(context): State<Context>, Path(id): Path<String>, Json(body): Json<PutWebhook>) -> Answer {
    session(&context, &id)?;
    let url = body.url.map(|u| u.trim().to_owned()).filter(|u| !u.is_empty());
    if let Some(url) = &url {
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(error(StatusCode::BAD_REQUEST, "invalid_url", "URL must be http:// or https://"));
        }
    }
    let mut settings = context.shared.lock().map(|s| (*s.settings).clone()).unwrap_or_default();
    match &url {
        Some(url) => settings.webhook.overrides.insert(id.clone(), url.clone()),
        None => settings.webhook.overrides.remove(&id),
    };
    let effective = settings.webhook.url_for(&id).map(str::to_owned);
    send(&context, Command::SaveSettings(settings))?;
    Ok(Json(json!({ "session": id, "override": url, "webhook_url": effective })).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_sends_type_first_unless_told_not_to() {
        let parse = |body: &str| whatsapp_rust::serde_json::from_str::<SendText>(body).unwrap().typing;
        assert!(parse(r#"{"to":"628111","text":"halo"}"#));
        assert!(!parse(r#"{"to":"628111","text":"halo","typing":false}"#));
    }

    #[test]
    fn targets() {
        assert_eq!(to_jid("+62 812-3456-7890").ok(), Some("6281234567890@s.whatsapp.net".to_owned()));
        assert_eq!(to_jid("120363@g.us").ok(), Some("120363@g.us".to_owned()));
        assert!(to_jid("08123456789").is_err());
        assert!(to_jid("123").is_err());
    }

    fn call(method: &str, url: &str, key: Option<&str>, body: Option<&str>) -> (u16, Value) {
        let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
        let auth = key.map(|k| format!("Bearer {k}"));
        let response = match method {
            "GET" => {
                let mut r = agent.get(url);
                if let Some(a) = &auth {
                    r = r.header("Authorization", a);
                }
                r.call()
            }
            _ => {
                let r = if method == "PUT" { agent.put(url) } else { agent.post(url) };
                let mut r = r.header("Content-Type", "application/json");
                if let Some(a) = &auth {
                    r = r.header("Authorization", a);
                }
                r.send(body.unwrap_or("{}"))
            }
        };
        let mut response = response.unwrap();
        let status = response.status().as_u16();
        let text = response.body_mut().read_to_string().unwrap_or_default();
        (status, whatsapp_rust::serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    /// The real router on a free port: auth, listing, and the anti-ban checks.
    #[tokio::test(flavor = "multi_thread")]
    async fn serves_requests() {
        let mut shared = Shared::default();
        let key = shared.settings.api.key.clone();
        let mut connected = SessionView::new("s1", "Nomor 1");
        connected.status = Status::Connected;
        shared.sessions.push(connected);
        let (commands, mut sent) = tokio::sync::mpsc::unbounded_channel();
        let context = Context { commands, shared: Arc::new(Mutex::new(shared)), data_dir: std::env::temp_dir() };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router(context)).await });

        let key2 = key.clone();
        let results = tokio::task::spawn_blocking(move || {
            vec![
                call("GET", &format!("{base}/healthz"), None, None),
                call("GET", &format!("{base}/sessions"), None, None),
                call("GET", &format!("{base}/sessions"), Some("wr_wrong"), None),
                call("GET", &format!("{base}/sessions"), Some(&key2), None),
                call("GET", &format!("{base}/sessions/nope"), Some(&key2), None),
                call("POST", &format!("{base}/sessions/s1/messages/text"), Some(&key2), Some(r#"{"to":"6281234567890","text":"hai"}"#)),
                call("POST", &format!("{base}/sessions/s1/messages/text"), Some(&key2), Some(r#"{"to":"6281234567890","text":"hai","allow_cold":true}"#)),
            ]
        })
        .await
        .unwrap();
        assert_eq!(results[0].0, 200);
        assert_eq!(results[1].0, 401);
        assert_eq!(results[2].0, 401);
        assert_eq!(results[3].0, 200);
        assert_eq!(results[3].1["sessions"][0]["status"], "connected");
        assert_eq!(results[4].0, 404);
        assert_eq!(results[5].0, 403);
        assert_eq!(results[5].1["error"]["code"], "cold_contact");
        assert_eq!(results[6].0, 202);
        let id = results[6].1["id"].as_str().unwrap().to_owned();
        match sent.try_recv() {
            Ok(Command::Enqueue { chat, local_id, .. }) => {
                assert_eq!(chat, "6281234567890@s.whatsapp.net");
                assert_eq!(local_id, id);
            }
            _ => panic!("expected an Enqueue command"),
        }
    }

    /// A new number is known to the other endpoints as soon as `POST /sessions`
    /// answers, before the backend has run its `Add` (here it never does).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_created_session_is_found_at_once() {
        let mut shared = Shared::default();
        let key = shared.settings.api.key.clone();
        let mut linked = SessionView::new("s1", "Nomor 1");
        linked.status = Status::Connected;
        linked.phone = Some("+62 812-****-4410".to_owned());
        linked.own_number = Some("6281212344410".to_owned());
        shared.sessions.push(linked);
        let (commands, mut sent) = tokio::sync::mpsc::unbounded_channel();
        let state = Arc::new(Mutex::new(shared));
        let context = Context { commands, shared: state.clone(), data_dir: std::env::temp_dir() };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router(context)).await });

        let results = tokio::task::spawn_blocking(move || {
            let key = Some(key.as_str());
            // Two in the same second: the ids must differ.
            let first = call("POST", &format!("{base}/sessions"), key, Some(r#"{"name":"Sales","device_type":"chrome"}"#));
            let second = call("POST", &format!("{base}/sessions"), key, None);
            let (a, b) = (first.1["id"].as_str().unwrap().to_owned(), second.1["id"].as_str().unwrap().to_owned());
            vec![
                first,
                second,
                call("GET", &format!("{base}/sessions/{a}"), key, None),
                call("PUT", &format!("{base}/sessions/{a}/webhook"), key, Some(r#"{"url":"https://example.com/hook"}"#)),
                call("GET", &format!("{base}/sessions/{b}/qr"), key, None),
                call("GET", &format!("{base}/sessions"), key, None),
            ]
        })
        .await
        .unwrap();
        let (a, b) = (results[0].1["id"].as_str().unwrap(), results[1].1["id"].as_str().unwrap());
        assert_eq!((results[0].0, results[1].0), (201, 201));
        assert_ne!(a, b);
        assert_eq!(results[2].0, 200);
        assert_eq!(results[2].1["name"], "Sales");
        assert_eq!(results[2].1["device_type"], "chrome");
        assert_eq!(results[2].1["status"], "starting");
        assert_eq!(results[2].1["phone_full"], Value::Null);
        assert_eq!(results[3].0, 200);
        assert_eq!(results[4].0, 200);
        assert_eq!(results[4].1["status"], "starting");
        // The list keeps the order they were added in; the mask stays next to the full number.
        let list = results[5].1["sessions"].as_array().unwrap();
        assert_eq!(list.iter().map(|s| s["id"].as_str().unwrap()).collect::<Vec<_>>(), ["s1", a, b]);
        assert_eq!(list[0]["phone"], "+62 812-****-4410");
        assert_eq!(list[0]["phone_full"], "6281212344410");
        assert_eq!(list[2]["name"], "Number 3");
        // The backend still gets both, in order, then the webhook's settings.
        for id in [a, b] {
            assert!(matches!(sent.try_recv(), Ok(Command::Add { id: added, .. }) if added == id));
        }
        assert!(matches!(sent.try_recv(), Ok(Command::SaveSettings(_))));
        assert_eq!(state.lock().unwrap().sessions.len(), 3);
    }

    /// A QR is given out with the time it has left, and not at all once that
    /// time is over or the phone has scanned it.
    #[tokio::test]
    async fn qr_carries_its_deadline() {
        let (commands, _sent) = tokio::sync::mpsc::unbounded_channel();
        let mut pairing = SessionView::new("s1", "Nomor 1");
        pairing.status = Status::Pairing;
        pairing.qr = Some(("2@abc".to_owned(), std::time::Instant::now() + std::time::Duration::from_secs(20)));
        let mut shared = Shared::default();
        shared.sessions.push(pairing);
        let state = Arc::new(Mutex::new(shared));
        let context = Context { commands, shared: state.clone(), data_dir: std::env::temp_dir() };
        let read = |context: Context| async move {
            let response = get_qr(Authed, State(context), Path("s1".to_owned())).await.unwrap();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
            whatsapp_rust::serde_json::from_slice::<Value>(&bytes).unwrap()
        };

        let shown = read(context.clone()).await;
        assert_eq!((&shown["status"], &shown["qr"]), (&json!("pairing"), &json!("2@abc")));
        assert!(matches!(shown["qr_expires_in"].as_u64(), Some(19..=20)), "{shown}");
        assert_eq!(session_json(&state.lock().unwrap().sessions[0], None)["has_qr"], true);

        // Past its deadline, as when a rotation was missed.
        state.lock().unwrap().sessions[0].qr = Some(("2@abc".to_owned(), std::time::Instant::now()));
        let over = read(context.clone()).await;
        assert_eq!((&over["status"], &over["qr"], &over["qr_expires_in"]), (&json!("pairing"), &Value::Null, &Value::Null));
        assert_eq!(session_json(&state.lock().unwrap().sessions[0], None)["has_qr"], false);

        // Scanned: `PairSuccess` took the code away.
        state.lock().unwrap().sessions[0].qr = None;
        let scanned = read(context).await;
        assert_eq!((&scanned["qr"], &scanned["qr_expires_in"]), (&Value::Null, &Value::Null));
    }

    /// A data folder of its own, and a number in it with these chat records.
    fn number_with(dir: &std::path::Path, id: &str, status: Status, records: &[Value]) -> SessionView {
        let mut book = Book::default();
        for record in records {
            book.apply(record);
        }
        let mut view = SessionView::new(id, id);
        view.status = status;
        view.book = Arc::new(book);
        std::fs::create_dir_all(media::fetched_dir(dir, id)).unwrap();
        std::fs::create_dir_all(media::dir(dir, id)).unwrap();
        view
    }

    const CHAT: &str = "628123456789@s.whatsapp.net";

    fn message(id: &str, media: Option<Value>) -> Value {
        store::with_media(store::msg_record(CHAT, id, false, CHAT, "halo", 1_766_540_000, &store::Delivery::Received, true), media)
    }

    /// A received file that can still be downloaded.
    fn remote(kind: &str, mime: &str, size: u64, name: Option<&str>) -> Value {
        json!({ "k": kind, "mime": mime, "size": size, "name": name, "dl": { "p": "/v/t62/x", "key": "00", "enc": "00", "sha": "00" } })
    }

    fn fetch_raw(url: &str, key: Option<&str>) -> (u16, Option<String>, Option<String>, Vec<u8>) {
        let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
        let mut request = agent.get(url);
        if let Some(key) = key {
            request = request.header("Authorization", &format!("Bearer {key}"));
        }
        let mut response = request.call().unwrap();
        let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
        let (kind, length) = (header("content-type"), header("content-length"));
        (response.status().as_u16(), kind, length, response.body_mut().read_to_vec().unwrap_or_default())
    }

    /// What is on disk is served as it is, to a number that is not even
    /// connected; nothing else of the data folder or of another number is.
    #[tokio::test(flavor = "multi_thread")]
    async fn media_is_served_from_disk_and_from_this_number_only() {
        let dir = std::env::temp_dir().join(format!("warust-api-media-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.json"), b"secret").unwrap();
        // Larger than one piece of the body, so it arrives in several.
        let photo: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let kept_file = media::dir(&dir, "s1").join("DOC1-a.pdf");
        let outside = json!({ "k": "document", "name": "settings.json", "file": dir.join("settings.json").to_string_lossy() });
        let s1 = number_with(&dir, "s1", Status::Reconnecting, &[
            message("IMG1", Some(remote("image", "image/jpeg", photo.len() as u64, None))),
            message("DOC1", Some(json!({ "k": "document", "name": "a.pdf", "file": kept_file.to_string_lossy() }))),
            message("TXT1", None),
            message("OUT1", Some(outside)),
            message("NEW1", Some(remote("document", "application/pdf", 10, Some("../../settings.json")))),
            message("BIG1", Some(remote("video", "video/mp4", media::MAX_DOWNLOAD + 1, None))),
            message("ODD1", Some(remote("image", "image/jpeg\r\nX-Injected: 1", 3, None))),
        ]);
        let s2 = number_with(&dir, "s2", Status::Reconnecting, &[message("IMG2", Some(remote("image", "image/png", 3, None)))]);
        std::fs::write(media::fetched_dir(&dir, "s1").join("IMG1.jpg"), &photo).unwrap();
        std::fs::write(media::fetched_dir(&dir, "s1").join("ODD1.jpg"), b"odd").unwrap();
        std::fs::write(&kept_file, b"%PDF").unwrap();
        std::fs::write(media::fetched_dir(&dir, "s2").join("IMG2.jpg"), b"two").unwrap();

        let mut shared = Shared::default();
        let key = shared.settings.api.key.clone();
        shared.sessions.extend([s1, s2]);
        let (commands, mut sent) = tokio::sync::mpsc::unbounded_channel();
        let context = Context { commands, shared: Arc::new(Mutex::new(shared)), data_dir: dir.clone() };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router(context)).await });

        let photo_len = photo.len().to_string();
        tokio::task::spawn_blocking(move || {
            let key = Some(key.as_str());
            let media_of = |session: &str, id: &str| format!("{base}/sessions/{session}/messages/{id}/media");
            let code_of = |session: &str, id: &str| {
                let (status, body) = call("GET", &media_of(session, id), key, None);
                (status, body["error"]["code"].as_str().unwrap_or_default().to_owned())
            };
            // Fetched for an earlier request: the whole file, with what the message said it is.
            let (status, kind, length, body) = fetch_raw(&media_of("s1", "IMG1"), key);
            assert_eq!((status, kind.as_deref(), length.as_deref()), (200, Some("image/jpeg"), Some(photo_len.as_str())));
            assert!(body == photo);
            // Downloaded in the app; no type known.
            let (status, kind, length, body) = fetch_raw(&media_of("s1", "DOC1"), key);
            assert_eq!((status, kind.as_deref(), length.as_deref(), body.as_slice()), (200, Some("application/octet-stream"), Some("4"), &b"%PDF"[..]));
            // A type that is not a header value is not passed on.
            let (status, kind, _, body) = fetch_raw(&media_of("s1", "ODD1"), key);
            assert_eq!((status, kind.as_deref(), body.as_slice()), (200, Some("application/octet-stream"), &b"odd"[..]));

            assert_eq!(code_of("s1", "TXT1"), (404, "no_media".to_owned()));
            assert_eq!(code_of("s1", "NOPE"), (404, "message_not_found".to_owned()));
            assert_eq!(code_of("s9", "IMG1"), (404, "session_not_found".to_owned()));
            assert_eq!(fetch_raw(&media_of("s1", "IMG1"), None).0, 401);
            // Ids that are paths or pieces of one name no message.
            for id in ["..%2F..%2Fsettings.json", "%2E%2E", "IMG1.jpg", "IMG1%00", "..%2Fs2%2FIMG2", "%2Fetc%2Fpasswd", "IMG1%2F..%2FIMG1"] {
                let (status, _, _, body) = fetch_raw(&media_of("s1", id), key);
                assert!(status == 404 || status == 400, "{id}: {status}");
                assert!(!body.windows(6).any(|w| w == b"secret") && body != b"two", "{id}");
            }
            // Another number's message is not this number's.
            assert_eq!(code_of("s1", "IMG2"), (404, "message_not_found".to_owned()));
            assert_eq!(fetch_raw(&media_of("s2", "IMG2"), key).3, b"two");
            // A file a message points at outside the media folders is not handed out.
            assert_eq!(code_of("s1", "OUT1"), (404, "no_media".to_owned()));
            // To download, the number must be connected; a name cannot move the file.
            assert_eq!(code_of("s1", "NEW1"), (409, "not_connected".to_owned()));
            assert_eq!(code_of("s1", "BIG1"), (413, "too_large".to_owned()));
        })
        .await
        .unwrap();
        // None of it reached the backend.
        assert!(sent.try_recv().is_err());
        assert!(media::file_path(&media::fetched_dir(&dir, "s1"), "NEW1", &remote("document", "", 1, Some("../../settings.json"))).starts_with(media::fetched_dir(&dir, "s1")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file that is not on disk is asked of the backend, by the id the book
    /// has, and its answer decides the status.
    #[tokio::test]
    async fn media_not_on_disk_is_asked_of_the_backend() {
        use media::DownloadError as E;
        let dir = std::env::temp_dir().join(format!("warust-api-fetch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let view = number_with(&dir, "s1", Status::Connected, &[message("IMG1", Some(remote("image", "image/jpeg", 3, None)))]);
        let mut shared = Shared::default();
        shared.sessions.push(view);
        let (commands, mut sent) = tokio::sync::mpsc::unbounded_channel();
        let context = Context { commands, shared: Arc::new(Mutex::new(shared)), data_dir: dir.clone() };
        let fetched = media::fetched_dir(&dir, "s1").join("IMG1.jpg");

        let answers = [
            (Err(E::Gone("x".to_owned())), 410, "media_gone"),
            (Err(E::Failed("x".to_owned())), 502, "download_failed"),
            (Err(E::NoData("x".to_owned())), 404, "no_media"),
            (Err(E::NotConnected), 409, "not_connected"),
            (Err(E::TooLarge), 413, "too_large"),
            (Ok(fetched.clone()), 200, ""),
        ];
        for (answer, status, code) in answers {
            let asked = get_media(Authed, State(context.clone()), Path(("s1".to_owned(), "IMG1".to_owned())));
            let backend = async {
                let Some(Command::FetchMedia { id, msg_id, reply }) = sent.recv().await else { panic!("no fetch asked") };
                assert_eq!((id.as_str(), msg_id.as_str()), ("s1", "IMG1"));
                if answer.is_ok() {
                    std::fs::write(&fetched, b"jpg").unwrap();
                }
                let _ = reply.send(answer);
            };
            let (response, ()) = tokio::join!(asked, backend);
            let response = response.unwrap_or_else(|e| e);
            assert_eq!(response.status().as_u16(), status);
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
            match code {
                "" => assert_eq!(&bytes[..], b"jpg"),
                code => assert_eq!(whatsapp_rust::serde_json::from_slice::<Value>(&bytes).unwrap()["error"]["code"], code),
            }
        }
        // On disk now: served without asking again.
        let again = get_media(Authed, State(context.clone()), Path(("s1".to_owned(), "IMG1".to_owned()))).await.unwrap();
        assert_eq!(again.status(), StatusCode::OK);
        assert!(sent.try_recv().is_err());
        // A backend that is gone is said so.
        drop(sent);
        std::fs::remove_file(&fetched).unwrap();
        let stopped = get_media(Authed, State(context), Path(("s1".to_owned(), "IMG1".to_owned()))).await.unwrap_err();
        assert_eq!(stopped.status(), StatusCode::SERVICE_UNAVAILABLE);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A watch is asked of the backend for a private chat of a connected
    /// number, for 10 to 300 seconds; nothing else is.
    #[tokio::test]
    async fn a_watch_is_passed_on_for_a_private_chat() {
        let mut connected = SessionView::new("s1", "Nomor 1");
        connected.status = Status::Connected;
        let mut shared = Shared::default();
        shared.sessions.extend([connected, SessionView::new("s2", "Nomor 2")]);
        let (commands, mut sent) = tokio::sync::mpsc::unbounded_channel();
        let state = Arc::new(Mutex::new(shared));
        let context = Context { commands, shared: state.clone(), data_dir: std::env::temp_dir() };
        let ask = |session: &str, body: &str| {
            let body: Watch = whatsapp_rust::serde_json::from_str(body).unwrap();
            let asked = watch_chat(Authed, State(context.clone()), Path(session.to_owned()), Json(body));
            async move {
                let response = asked.await.unwrap_or_else(|e| e);
                let status = response.status().as_u16();
                let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
                (status, whatsapp_rust::serde_json::from_slice::<Value>(&bytes).unwrap())
            }
        };

        assert_eq!(ask("s1", r#"{"to":"+62 812-3456-789"}"#).await, (200, json!({ "status": "watching", "seconds": 60 })));
        assert!(matches!(sent.try_recv(), Ok(Command::Watch { id, chat, seconds: 60 }) if id == "s1" && chat == "628123456789@s.whatsapp.net"));
        // A LID as the webhook gave it, with a device part; the time is kept within bounds.
        assert_eq!(ask("s1", r#"{"to":"111222333444555:2@lid","seconds":3600}"#).await.1["seconds"], 300);
        assert!(matches!(sent.try_recv(), Ok(Command::Watch { chat, seconds: 300, .. }) if chat == "111222333444555@lid"));
        assert_eq!(ask("s1", r#"{"to":"628123456789","seconds":1}"#).await.1["seconds"], 10);
        assert!(matches!(sent.try_recv(), Ok(Command::Watch { seconds: 10, .. })));

        for to in ["120363000000000001@g.us", "status@broadcast", "0812", "x@s.whatsapp.net", "628123456789@evil.example"] {
            let (status, body) = ask("s1", &json!({ "to": to }).to_string()).await;
            assert_eq!((status, body["error"]["code"].as_str()), (400, Some("invalid_to")), "{to}");
        }
        let (status, body) = ask("s2", r#"{"to":"628123456789"}"#).await;
        assert_eq!((status, body["error"]["code"].as_str()), (409, Some("not_connected")));
        let (status, body) = ask("s9", r#"{"to":"628123456789"}"#).await;
        assert_eq!((status, body["error"]["code"].as_str()), (404, Some("session_not_found")));
        assert!(sent.try_recv().is_err());

        // "Show when I am online" off: the number is not brought online for it.
        Arc::make_mut(&mut state.lock().unwrap().settings).share_online = false;
        assert_eq!(ask("s1", r#"{"to":"628123456789"}"#).await, (200, json!({ "status": "off", "seconds": 60 })));
        assert!(sent.try_recv().is_err());
    }

    /// With the backend gone the number is not left in the list.
    #[tokio::test]
    async fn a_session_the_backend_cannot_take_is_not_listed() {
        let (commands, sent) = tokio::sync::mpsc::unbounded_channel();
        drop(sent);
        let state = Arc::new(Mutex::new(Shared::default()));
        let context = Context { commands, shared: state.clone(), data_dir: std::env::temp_dir() };
        let answer = create_session(Authed, State(context), None).await.unwrap_err();
        assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(state.lock().unwrap().sessions.is_empty());
    }
}
