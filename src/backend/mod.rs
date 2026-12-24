//! WhatsApp sessions, running in the same process as the UI on their own
//! tokio thread. The UI sends [`Command`]s and reads a
//! [`Shared`] snapshot every frame; the backend asks egui to repaint when the
//! snapshot changes.

mod api;
pub mod call;
pub mod guard;
pub mod video;
pub mod update;
pub mod movie;
mod avatars;
pub mod link;
pub mod llm_spec;
mod media;
mod notify;
mod registry;
pub mod rules;
mod session;
mod watch;
pub mod settings;
pub mod store;
pub mod player;
pub mod voice;
pub mod webhook;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use registry::Registry;
use session::{Body, Running};
pub use media::{MAX_BYTES as MAX_FILE_BYTES, make_sticker, stream_dir};
pub use registry::{DEFAULT_DEVICE_NAME, Device, DeviceKind, NAME_MAX, clean_name};
pub use session::mask_phone;
pub use settings::Settings;
pub use store::{Book, Chat, ChatMsg, Delivery, Media, StatusPost, short_jid};
use store::Store;
use webhook::Delivery as HookDelivery;

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Starting,
    /// Not linked yet: showing a QR code or a pair code.
    Pairing,
    Connected,
    Reconnecting,
    /// Unlinked from the phone, or logged out here.
    LoggedOut,
    Banned(String),
    /// Another connection with the same keys took over.
    Replaced,
    /// Another process holds this session.
    Locked,
    Failed(String),
}

#[derive(Clone)]
pub struct SessionView {
    pub id: String,
    pub name: String,
    /// Masked, e.g. `+62 812-****-4410`.
    pub phone: Option<String>,
    /// The full number, digits only; for triggers, never shown in the UI.
    pub own_number: Option<String>,
    /// The LID user part, digits only; groups that mention by LID use it.
    pub own_lid: Option<String>,
    pub status: Status,
    /// Current QR payload and when it rotates.
    pub qr: Option<(String, Instant)>,
    pub pair_code: Option<String>,
    pub incoming: Vec<Instant>,
    /// Messages sent from this app, for "sent today".
    pub sent: Vec<Instant>,
    /// Messages waiting in the send queue.
    pub queue: usize,
    pub last_activity: Option<Instant>,
    /// Chats and messages; shared with the UI without copying.
    pub book: Arc<Book>,
    /// The name and type it pairs under, for the phone's Linked devices list (#82).
    pub device: registry::Device,
}

impl SessionView {
    /// The QR to show at `now` and the whole seconds until it is replaced,
    /// rounded up; `None` without a code or once its time is over, since the
    /// phone refuses a code past its deadline.
    pub fn live_qr(&self, now: Instant) -> Option<(&str, u64)> {
        let (code, until) = self.qr.as_ref()?;
        let left = until.checked_duration_since(now).filter(|left| !left.is_zero())?;
        Some((code, left.as_millis().div_ceil(1000) as u64))
    }

    pub(crate) fn new(id: &str, name: &str) -> Self {
        Self {
            device: registry::Device::default(),
            id: id.to_owned(),
            name: name.to_owned(),
            phone: None,
            own_number: None,
            own_lid: None,
            status: Status::Starting,
            qr: None,
            pair_code: None,
            incoming: Vec::new(),
            sent: Vec::new(),
            queue: 0,
            last_activity: None,
            book: Arc::new(Book::default()),
        }
    }

    /// Messages sent from this app in the last 24 hours.
    pub fn sent_today(&self) -> usize {
        let day = Duration::from_secs(24 * 3600);
        self.sent.iter().filter(|t| t.elapsed() < day).count()
    }

    /// Incoming messages in the last 24 hours.
    pub fn incoming_today(&self) -> usize {
        let day = Duration::from_secs(24 * 3600);
        self.incoming.iter().filter(|t| t.elapsed() < day).count()
    }
}

/// Whether a phone number clicked in a message uses WhatsApp (#162).
#[derive(Clone, Debug, PartialEq)]
pub enum NumberCheck {
    Checking,
    /// Its chat JID.
    OnWhatsApp(String),
    Not,
    Failed(String),
}

#[derive(Clone, Default)]
pub struct Shared {
    pub sessions: Vec<SessionView>,
    /// Profile pictures by normalized JID: a cached file, or `None` for no picture.
    pub avatars: Arc<HashMap<String, Option<PathBuf>>>,
    /// The latest release check (#93).
    pub update: update::UpdateState,
    /// Full-size profile pictures asked for the photo viewer (#92), by JID.
    pub full_avatars: Arc<HashMap<String, Option<PathBuf>>>,
    /// Phone numbers clicked in messages and whether they use WhatsApp
    /// (#162), by `session|digits`.
    pub number_checks: Arc<HashMap<String, NumberCheck>>,
    /// Downloads by message id: `None` while running, else why it failed.
    /// Finished downloads leave the map and show as the message's file.
    pub downloads: Arc<HashMap<String, Option<String>>>,
    /// Videos fetched to be played without keeping them (#167), by message
    /// id: the file in the stream cache.
    pub streamed: Arc<HashMap<String, PathBuf>>,
    pub settings: Arc<Settings>,
    /// Latest webhook deliveries, newest first.
    pub webhooks: Arc<Vec<HookDelivery>>,
    pub api: ApiState,
    /// Trigger id → (local day, times it fired that day).
    pub rule_hits: Arc<HashMap<String, (i64, u32)>>,
    /// The chat (session id, JID) on screen in a focused window: it gets no
    /// notification.
    pub viewing: Option<(String, String)>,
    /// A clicked notification asks the UI to open this chat.
    pub open_chat: Option<(String, String)>,
    /// Contacts typing now, by `session|chat` (normalized JID).
    pub typing: Arc<HashMap<String, Typing>>,
    /// Contacts' online state, by the same key (private chats only).
    pub presence: Arc<HashMap<String, Presence>>,
    /// A warust window is in front (and not locked): the numbers are "online".
    pub active: bool,
    /// Goes up each time a number has announced itself online. WhatsApp tells
    /// who is online only from then on, so the UI asks again for the chats
    /// it has open.
    pub presence_epoch: u64,
    /// Group members by `session|group` (normalized JID), from `Command::GroupMembers`.
    pub members: Arc<HashMap<String, Vec<Member>>>,
    /// A group's details for the contact panel (#91), by the same key.
    pub groups: Arc<HashMap<String, GroupInfo>>,
    /// The voice call ringing or in progress (#39).
    pub call: Option<call::CallView>,
}

/// A group member, for the `@` mention picker.
#[derive(Clone, Debug)]
pub struct Member {
    /// The JID to mention, as the group addresses it (`…@lid` in LID groups).
    /// Its user part is what goes after `@` in the sent text.
    pub jid: String,
    /// Phone-number JID when known: for `Book::name_of` and display.
    pub phone: Option<String>,
}

/// Shows what a check found; a new release that may install by itself is
/// downloaded and checked first (#93 stage 2), off the async workers.
fn fetch_update(state: &Updater, found: update::UpdateState) {
    let update::UpdateState::Available(release) = found else {
        state.set_update(found);
        return;
    };
    if !(state.settings().updates.auto_install && update::installable()) {
        state.set_update(update::UpdateState::Available(release));
        return;
    }
    state.set_update(update::UpdateState::Downloading(release.clone()));
    let state = state.clone();
    std::thread::spawn(move || match update::download(&release) {
        Ok(()) => state.set_update(update::UpdateState::Ready(release)),
        Err(e) => {
            log::warn!("update {}: {e}", release.version);
            state.set_update(update::UpdateState::Available(release));
        }
    });
}

/// What the contact panel shows about a group (#91).
#[derive(Clone, Debug, Default)]
pub struct GroupInfo {
    pub description: Option<String>,
    /// Who created it (phone-number JID when known) and when (Unix seconds).
    pub creator: Option<String>,
    pub created: Option<i64>,
    /// Everyone in it, this number included (`me`), owners and admins first.
    pub members: Vec<GroupMember>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GroupMember {
    /// Phone-number JID when known, else the group's own address for them.
    pub jid: String,
    pub role: MemberRole,
    pub me: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MemberRole {
    Owner,
    Admin,
    Member,
}

/// A contact's availability, as WhatsApp reports it for a chat we watch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Presence {
    pub online: bool,
    /// Unix seconds, when the contact shares it.
    pub last_seen: Option<i64>,
}

/// Whether the numbers announce "online": the setting allows it and a window
/// is in front.
/// The numbers saved in `data_dir` as (id, name), without starting them.
pub fn saved_sessions(data_dir: &std::path::Path) -> Vec<(String, String)> {
    Registry::load(data_dir).entries.into_iter().map(|e| (e.id, e.name)).collect()
}

pub fn online_wanted(share: bool, active: bool) -> bool {
    share && active
}

/// How long the windows must stay out of front before the numbers go
/// offline. Shorter absences (a file dialog, a glance at another app) would
/// have contacts see online/offline flips.
const AWAY_DELAY: Duration = Duration::from_secs(2);

/// Holds back "offline" until the windows have been away for `AWAY_DELAY`.
/// Each time they come to the front or leave it is a turn; a leave settles
/// only if no other turn followed it.
#[derive(Default)]
struct Away {
    turn: u64,
}

impl Away {
    /// A window came to the front: a leave still waiting is void.
    fn front(&mut self) {
        self.turn += 1;
    }

    /// The windows left the front: the turn to settle after the delay.
    fn left(&mut self) -> u64 {
        self.turn += 1;
        self.turn
    }

    /// Whether the leave of `turn` still stands.
    fn settled(&self, turn: u64) -> bool {
        self.turn == turn
    }
}

/// A contact typing (or recording a voice note) in a chat.
#[derive(Clone, Debug)]
pub struct Typing {
    /// Who, in a group (normalized JID); `None` in a private chat.
    pub who: Option<String>,
    pub recording: bool,
    pub since: Instant,
}

impl Typing {
    /// WhatsApp repeats "typing" while it goes on and says "paused" when it
    /// stops; this long without news counts as stopped.
    pub const STALE: Duration = Duration::from_secs(25);

    pub fn key(session: &str, chat: &str) -> String {
        format!("{session}|{chat}")
    }

    pub fn fresh(&self) -> bool {
        self.since.elapsed() < Self::STALE
    }
}

/// The local REST API server.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ApiState {
    #[default]
    Off,
    Listening(String),
    Failed(String),
}

impl Status {
    /// Stable name for the API and webhooks, with the detail when there is one.
    pub fn code(&self) -> (&'static str, Option<&str>) {
        match self {
            Status::Starting => ("starting", None),
            Status::Pairing => ("pairing", None),
            Status::Connected => ("connected", None),
            Status::Reconnecting => ("reconnecting", None),
            Status::LoggedOut => ("logged_out", None),
            Status::Banned(d) => ("banned", Some(d)),
            Status::Replaced => ("replaced", None),
            Status::Locked => ("locked", None),
            Status::Failed(d) => ("failed", Some(d)),
        }
    }
}

pub enum Command {
    Add { id: String, name: String, device: registry::Device },
    /// The name and type a session not linked yet pairs under; its QR code
    /// starts over so the phone gets the new ones (#82).
    SetDevice { id: String, device: registry::Device },
    /// Ask for an 8-character code for this phone number instead of the QR.
    PairCode { id: String, phone: String },
    /// Forget the keys and pair again.
    Relink { id: String },
    /// Unlink the device from the phone, keep the entry.
    Logout { id: String },
    /// Unlink (if linked) and delete the session.
    Remove { id: String },
    /// A new name for a number (already checked with `registry::clean_name`).
    Rename { id: String, name: String },
    /// Queue a text message. `chat` is a JID from the session's book.
    /// `mentions` are member JIDs (`Member::jid`) whose `@<user part>` is in `text`.
    Send { id: String, chat: String, text: String, mentions: Vec<String> },
    /// Fetch a group's members into `Shared::members` (and learn their LID ↔
    /// phone mappings). Sent when a group chat is opened.
    GroupMembers { id: String, chat: String },
    /// Queue a text that quotes message `reply_to` of `chat`, mentioning
    /// `mentions` like `Send`.
    Reply { id: String, chat: String, text: String, reply_to: String, mentions: Vec<String> },
    /// Queue a photo or document with an optional caption.
    SendFile { id: String, chat: String, path: PathBuf, caption: String },
    /// The user opened a chat: clear its unread count and, unless "Kirim
    /// tanda dibaca" is off, send read receipts and sync "read" to the phone.
    Seen { id: String, chat: String },
    /// Ask to be told when this contact types or comes online (as WhatsApp
    /// Web does when a chat is opened).
    WatchPresence { id: String, chat: String },
    /// Show (or stop showing) "sedang mengetik" in the chat on the contact's side.
    Typing { id: String, chat: String, typing: bool },
    /// A warust window came to the front (or the last one left it): the
    /// numbers go online (or offline), if the settings share it.
    Active { active: bool },
    /// From inside the backend: `AWAY_DELAY` has passed since the windows
    /// left the front on turn `turn` (see `Away`).
    AwaySettled { turn: u64 },
    /// Show (or stop showing) "recording audio" on the contact's side while a
    /// voice note is recorded for this chat.
    RecordingAudio { id: String, chat: String, on: bool },
    /// The ringing call: answer or decline it (#39).
    AnswerCall,
    DeclineCall,
    /// Hang up the call in progress (or cancel ours before it is answered).
    EndCall,
    /// Call the contact of a 1:1 chat from its number (#39 stage 2, #55).
    PlaceCall { id: String, chat: String, video: bool },
    /// Mute our microphone, or silence the caller on our speaker.
    MuteCall(bool),
    SpeakerOff(bool),
    /// Video in the call (#55): our camera off or on, turn a voice call into
    /// video, or answer the caller's request to.
    CameraCall(bool),
    /// Share the screen instead of the camera, or go back to it (#121).
    ShareScreen(bool),
    StartVideo,
    AcceptVideo,
    DeclineVideo,
    /// "Tandai belum dibaca": a local unread marker, also synced to the phone.
    MarkUnread { id: String, chat: String },
    /// Archive a chat, or take it out of the archive; synced to the phone.
    Archive { id: String, chat: String, archived: bool },
    /// Mute a chat until a time (Unix seconds, `i64::MAX` for always), or
    /// unmute it with `None`; synced with the phone (#87).
    MuteChat { id: String, chat: String, until: Option<i64> },
    /// Mute or unmute a contact's status updates; synced with the phone (#101).
    MuteStatus { id: String, jid: String, muted: bool },
    /// "Tandai selesai" (or, with `done: false`, back to "Perlu balas").
    MarkDone { id: String, chat: String, done: bool },
    /// Ask the phone for messages older than the oldest one we have in `chat`.
    LoadOlder { id: String, chat: String },
    /// Fetch (or load from cache) the profile picture of a chat shown on screen.
    Avatar { id: String, jid: String },
    /// Fetch (or load from cache) the full-size profile picture, for the viewer.
    AvatarFull { id: String, jid: String },
    /// Whether the phone number `number` (digits with the country code) uses
    /// WhatsApp, asked through number `id` (#162).
    CheckNumber { id: String, number: String },
    /// Queue a sticker (any picture; converted to 512×512 WebP when needed).
    SendSticker { id: String, chat: String, path: PathBuf },
    /// Queue a voice note recorded in the composer (an Ogg Opus file).
    SendVoice { id: String, chat: String, path: PathBuf },
    /// Share a phone contact as a contact card (#71). `number` is its digits.
    SendContact { id: String, chat: String, name: String, number: String },
    /// Download a received photo, video, sticker, voice note or document.
    Download { id: String, msg_id: String },
    /// Fetch a video into the stream cache to play it, without keeping it
    /// with the number's files (#167).
    Stream { id: String, msg_id: String },
    /// Watch a private chat for an API client (`POST …/watch`): online and
    /// told of the contact's typing for `seconds`, or that much longer.
    Watch { id: String, chat: String, seconds: u64 },
    /// Fetch a received file for the REST API into its own cache and answer
    /// with where it is. The API asks only for what is not on disk yet.
    FetchMedia { id: String, msg_id: String, reply: tokio::sync::oneshot::Sender<media::Fetched> },
    /// Send a message that failed again (#70).
    Retry { id: String, msg_id: String },
    /// Send the "seen" receipt for a status update shown in the viewer.
    StatusSeen { id: String, msg_id: String },
    /// Comment or react (one emoji) on a contact's status, from the number
    /// that saw it; goes to the poster's chat through the paced queue.
    StatusReply { id: String, msg_id: String, text: String },
    /// Queue a forwarded text message to each chat (paced like any send).
    Forward { id: String, chats: Vec<String>, msg_id: String },
    /// Queue a message from the REST API under an id chosen by the caller;
    /// `human` sends it the way a person would (#208).
    Enqueue { id: String, chat: String, body: session::Body, local_id: String, human: bool },
    /// Pin a message for everyone (for `length`), or unpin it. `msg_id` is a real
    /// WhatsApp id from `chat`'s messages.
    Pin { id: String, chat: String, msg_id: String, pinned: bool, length: store::PinLength },
    /// Delete a message for everyone (only our own) or just for me (#72).
    DeleteMessage { id: String, chat: String, msg_id: String, everyone: bool },
    /// Give one of our own sent text messages a new text (#73).
    EditMessage { id: String, chat: String, msg_id: String, text: String },
    /// React to a message with an emoji, or (empty) take our reaction back (#212).
    React { id: String, chat: String, msg_id: String, emoji: String },
    /// Save new settings; restarts the API server when its part changed.
    SaveSettings(Settings),
    /// Look for a new release now ("Check now" in Settings).
    CheckUpdate,
    /// Install the downloaded update now (the app is idle) and restart.
    InstallUpdate,
    /// Send a `webhook.test` event to the global webhook URL.
    TestWebhook,
}

#[derive(Clone)]
pub struct Backend {
    commands: UnboundedSender<Command>,
    shared: Arc<Mutex<Shared>>,
}

impl Backend {
    pub fn start(ctx: egui::Context, data_dir: PathBuf) -> Self {
        let (commands, receiver) = unbounded_channel();
        let settings = Settings::load(&data_dir);
        crate::i18n::set(&settings.language);
        let shared = Arc::new(Mutex::new(Shared { settings: Arc::new(settings), ..Shared::default() }));
        let (hooks, hook_events) = unbounded_channel();
        let state = Updater { shared: shared.clone(), ctx, data_dir: data_dir.clone(), hooks, commands: commands.clone() };
        notify::init(&state);
        let api_commands = commands.clone();
        std::thread::Builder::new()
            .name("whatsapp".to_owned())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
                    .expect("tokio runtime");
                runtime.spawn(webhook::dispatcher(hook_events, state.clone()));
    // New releases (#93): on start, then once a day, while the setting is on.
    // A failed automatic check stays quiet.
    let watcher = state.clone();
    runtime.spawn(async move {
        loop {
            // A server is updated by its admin, not by warust (#208).
            if watcher.settings().updates.auto_check && !crate::platform::headless() {
                let found = tokio::task::spawn_blocking(update::check).await.unwrap_or_default();
                if !matches!(found, update::UpdateState::Failed(_)) {
                    fetch_update(&watcher, found);
                }
            }
            tokio::time::sleep(update::EVERY).await;
        }
    });
                runtime.block_on(run(data_dir, state, receiver, api_commands));
            })
            .expect("whatsapp thread");
        Self { commands, shared }
    }

    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    pub fn snapshot(&self) -> Shared {
        self.shared.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// Tells the notifier which chat the user is looking at, if any.
    pub fn set_viewing(&self, viewing: Option<(String, String)>) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.viewing = viewing;
        }
    }

    /// The chat a clicked notification wants opened, once.
    pub fn take_open_chat(&self) -> Option<(String, String)> {
        self.shared.lock().ok()?.open_chat.take()
    }

    /// Closes the notifications still waiting for a click (on quit).
    pub fn close_notifications(&self) {
        notify::close_all();
    }

    /// A new, unique session id like `s1762591234`.
    pub fn new_id() -> String {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!("s{secs}")
    }
}

/// Writes into the shared snapshot and repaints the UI.
#[derive(Clone)]
pub(crate) struct Updater {
    shared: Arc<Mutex<Shared>>,
    ctx: egui::Context,
    pub(crate) data_dir: PathBuf,
    hooks: UnboundedSender<webhook::Event>,
    commands: UnboundedSender<Command>,
}

impl Updater {
    /// Numbers that could not start because another process holds their lock.
    fn connected(&self, id: &str) -> bool {
        self.shared.lock().is_ok_and(|shared| shared.sessions.iter().any(|s| s.id == id && s.status == Status::Connected))
    }

    fn locked(&self) -> Vec<String> {
        let Ok(shared) = self.shared.lock() else {
            return Vec::new();
        };
        shared.sessions.iter().filter(|s| s.status == Status::Locked).map(|s| s.id.clone()).collect()
    }

    pub(crate) fn update(&self, id: &str, change: impl FnOnce(&mut SessionView)) {
        let mut changed = None;
        if let Ok(mut shared) = self.shared.lock() {
            if let Some(view) = shared.sessions.iter_mut().find(|s| s.id == id) {
                let before = view.status.clone();
                change(view);
                if view.status != before {
                    changed = Some(view.status.clone());
                }
            }
        }
        if let Some(status) = changed {
            let (code, detail) = status.code();
            self.emit(id, "session.status", whatsapp_rust::serde_json::json!({ "status": code, "detail": detail }));
        }
        self.ctx.request_repaint();
    }

    /// Queues a command from inside the backend (trigger replies).
    pub(crate) fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    pub(crate) fn count_rule(&self, rule: &str) {
        let today = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64 / 86400).unwrap_or(0);
        if let Ok(mut shared) = self.shared.lock() {
            let hits = Arc::make_mut(&mut shared.rule_hits);
            let entry = hits.entry(rule.to_owned()).or_insert((today, 0));
            if entry.0 != today {
                *entry = (today, 0);
            }
            entry.1 += 1;
        }
        self.ctx.request_repaint();
    }

    pub(crate) fn settings(&self) -> Arc<Settings> {
        self.shared.lock().map(|s| s.settings.clone()).unwrap_or_default()
    }

    /// Hands an event to the webhook dispatcher.
    pub(crate) fn emit(&self, session: &str, event: &'static str, data: whatsapp_rust::serde_json::Value) {
        let _ = self.hooks.send(webhook::Event { session: session.to_owned(), event, data, forced: false });
    }

    fn log_delivery(&self, delivery: &HookDelivery) {
        if let Ok(mut shared) = self.shared.lock() {
            let log = Arc::make_mut(&mut shared.webhooks);
            match log.iter_mut().find(|d| d.id == delivery.id) {
                Some(entry) => *entry = delivery.clone(),
                None => {
                    log.insert(0, delivery.clone());
                    log.truncate(webhook::LOG_SIZE);
                }
            }
        }
        self.ctx.request_repaint();
    }

    fn set_api(&self, api: ApiState) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.api = api;
        }
        self.ctx.request_repaint();
    }

    pub(crate) fn set_number_check(&self, key: &str, check: NumberCheck) {
        if let Ok(mut shared) = self.shared.lock() {
            Arc::make_mut(&mut shared.number_checks).insert(key.to_owned(), check);
        }
        self.ctx.request_repaint();
    }

    pub(crate) fn set_full_avatar(&self, jid: &str, picture: Option<PathBuf>) {
        if let Ok(mut shared) = self.shared.lock() {
            Arc::make_mut(&mut shared.full_avatars).insert(jid.to_owned(), picture);
        }
        self.ctx.request_repaint();
    }

    pub(crate) fn update_state(&self) -> update::UpdateState {
        self.shared.lock().map(|s| s.update.clone()).unwrap_or_default()
    }

    pub(crate) fn set_update(&self, update: update::UpdateState) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.update = update;
        }
        self.ctx.request_repaint();
    }

    pub(crate) fn set_avatar(&self, jid: &str, picture: Option<PathBuf>) {
        if let Ok(mut shared) = self.shared.lock() {
            Arc::make_mut(&mut shared.avatars).insert(jid.to_owned(), picture);
        }
        self.ctx.request_repaint();
    }

    pub(crate) fn set_download(&self, msg_id: &str, state: Option<Option<String>>) {
        if let Ok(mut shared) = self.shared.lock() {
            let downloads = Arc::make_mut(&mut shared.downloads);
            match state {
                Some(state) => downloads.insert(msg_id.to_owned(), state),
                None => downloads.remove(msg_id),
            };
        }
        self.ctx.request_repaint();
    }

    pub(crate) fn set_streamed(&self, msg_id: &str, file: PathBuf) {
        if let Ok(mut shared) = self.shared.lock() {
            Arc::make_mut(&mut shared.streamed).insert(msg_id.to_owned(), file);
        }
        self.ctx.request_repaint();
    }

    pub(crate) fn downloading(&self, msg_id: &str) -> bool {
        self.shared.lock().is_ok_and(|s| matches!(s.downloads.get(msg_id), Some(None)))
    }

    pub(crate) fn own_number(&self, id: &str) -> Option<String> {
        let shared = self.shared.lock().ok()?;
        shared.sessions.iter().find(|s| s.id == id)?.own_number.clone()
    }

    /// Whether the numbers should be "online" now.
    pub(crate) fn online_wanted(&self) -> bool {
        self.shared.lock().map(|s| online_wanted(s.settings.share_online, s.active)).unwrap_or(false)
    }

    /// A number has just announced itself online: has the UI ask again for
    /// the presence of its open chats.
    pub(crate) fn presence_ready(&self) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.presence_epoch += 1;
        }
        self.ctx.request_repaint();
    }

    /// Records a contact's online state in a chat.
    pub(crate) fn set_presence(&self, session: &str, chat: &str, presence: Presence) {
        if let Ok(mut shared) = self.shared.lock() {
            let key = Typing::key(session, chat);
            if shared.presence.get(&key) == Some(&presence) {
                return;
            }
            Arc::make_mut(&mut shared.presence).insert(key, presence);
        }
        self.ctx.request_repaint();
    }

    /// Forgets the online states of one number (`Some`) or of all: WhatsApp
    /// stops telling us while we are disconnected or offline ourselves.
    pub(crate) fn clear_presence(&self, session: Option<&str>) {
        if let Ok(mut shared) = self.shared.lock() {
            if shared.presence.is_empty() {
                return;
            }
            let map = Arc::make_mut(&mut shared.presence);
            match session {
                Some(id) => {
                    let prefix = Typing::key(id, "");
                    map.retain(|key, _| !key.starts_with(&prefix));
                }
                None => map.clear(),
            }
        }
        self.ctx.request_repaint();
    }

    /// Records (or, with `None`, clears) a contact typing in a chat.
    pub(crate) fn set_typing(&self, session: &str, chat: &str, typing: Option<Typing>) {
        if let Ok(mut shared) = self.shared.lock() {
            let key = Typing::key(session, chat);
            let map = Arc::make_mut(&mut shared.typing);
            map.retain(|_, t| t.fresh());
            match typing {
                Some(t) => {
                    map.insert(key, t);
                }
                None => {
                    if map.remove(&key).is_none() {
                        return;
                    }
                }
            }
        }
        self.ctx.request_repaint();
    }

    /// Stores a group's members for the mention picker, and its details.
    pub(crate) fn set_members(&self, session: &str, group: &str, members: Vec<Member>, info: GroupInfo) {
        let key = {
            let book = self.book(session);
            let jid = book.map(|b| b.normalize(group)).unwrap_or_else(|| store::bare(group));
            Typing::key(session, &jid)
        };
        if let Ok(mut shared) = self.shared.lock() {
            Arc::make_mut(&mut shared.members).insert(key.clone(), members);
            Arc::make_mut(&mut shared.groups).insert(key, info);
        }
        self.ctx.request_repaint();
    }

    pub(crate) fn viewing(&self) -> Option<(String, String)> {
        self.shared.lock().ok()?.viewing.clone()
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn request_open(&self, session: &str, jid: &str) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.open_chat = Some((session.to_owned(), jid.to_owned()));
        }
        self.ctx.request_repaint();
    }

    /// The session's name, and whether there are several numbers.
    pub(crate) fn session_name(&self, id: &str) -> Option<(String, bool)> {
        let shared = self.shared.lock().ok()?;
        let name = shared.sessions.iter().find(|s| s.id == id)?.name.clone();
        Some((name, shared.sessions.len() > 1))
    }

    /// Something a video thread can call to have a new frame drawn.
    pub(crate) fn repaint_handle(&self) -> Arc<dyn Fn() + Send + Sync> {
        let ctx = self.ctx.clone();
        Arc::new(move || ctx.request_repaint())
    }

    /// The call the UI shows (from `call`).
    pub(crate) fn set_call(&self, call: Option<call::CallView>) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.call = call;
        }
        self.ctx.request_repaint();
    }

    pub(crate) fn book(&self, id: &str) -> Option<Arc<Book>> {
        let shared = self.shared.lock().ok()?;
        shared.sessions.iter().find(|s| s.id == id).map(|s| s.book.clone())
    }

    /// Writes chat records to the session's store and applies them to its book.
    pub(crate) fn record(&self, id: &str, store: &Mutex<Store>, records: &[whatsapp_rust::serde_json::Value]) {
        if records.is_empty() {
            return;
        }
        self.update(id, |v| {
            if let Ok(mut store) = store.lock() {
                store.write(Arc::make_mut(&mut v.book), records);
            }
        });
    }

    fn insert(&self, view: SessionView) {
        if let Ok(mut shared) = self.shared.lock() {
            // The REST API lists a new number before `Add` runs: keep its place.
            match shared.sessions.iter_mut().find(|s| s.id == view.id) {
                Some(listed) => *listed = view,
                None => shared.sessions.push(view),
            }
        }
        self.ctx.request_repaint();
    }

    fn remove(&self, id: &str) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.sessions.retain(|s| s.id != id);
        }
        self.ctx.request_repaint();
    }
}

/// Opens the session's chat store and shows its saved chats right away.
fn open_store(data_dir: &std::path::Path, id: &str, name: &str, device: &registry::Device, state: &Updater) -> Arc<Mutex<Store>> {
    let (store, book) = Store::open(&Store::path(data_dir, id));
    let mut view = SessionView::new(id, name);
    view.book = Arc::new(book);
    view.device = device.clone();
    state.insert(view);
    Arc::new(Mutex::new(store))
}

/// `(sender, message id)` of the incoming messages that make up the chat's
/// unread count (the latest ones; at least one when the chat carries an unread marker).
fn unread_incoming(book: &Book, chat: &str) -> Vec<(String, String)> {
    let Some(chat) = book.chats.iter().find(|c| c.jid == book.normalize(chat)) else {
        return Vec::new();
    };
    let mut ids: Vec<(String, String)> = chat
        .messages
        .iter()
        .rev()
        .filter(|m| !m.from_me && !m.id.starts_with("local-"))
        .take(chat.unread as usize)
        .map(|m| (m.sender.clone(), m.id.clone()))
        .collect();
    ids.reverse();
    ids
}

/// Tells every running number to be online or offline, as the settings and
/// the windows now ask. Going offline also drops what we knew of contacts.
fn announce_online(state: &Updater, running: &HashMap<String, Running>) {
    let online = state.online_wanted();
    for (id, r) in running {
        r.set_online(id, online, state);
    }
    if !online {
        state.clear_presence(None);
    }
}

/// Records whether a window is in front and, when that changed, announces it.
fn set_active(state: &Updater, running: &HashMap<String, Running>, active: bool) {
    let changed = state.shared.lock().map(|mut s| std::mem::replace(&mut s.active, active) != active).unwrap_or(false);
    if changed {
        announce_online(state, running);
    }
}

/// How often a number locked by another process is tried again.
const LOCK_RETRY: Duration = Duration::from_secs(5);

async fn run(
    data_dir: PathBuf,
    state: Updater,
    mut commands: UnboundedReceiver<Command>,
    api_commands: UnboundedSender<Command>,
) {
    let api_context = api::Context { commands: api_commands, shared: state.shared.clone(), data_dir: data_dir.clone() };
    let mut api_server = api::start(&api_context, &state);
    let mut registry = Registry::load(&data_dir);
    // Videos played last time without keeping them are not kept (#167).
    let _ = std::fs::remove_dir_all(media::stream_dir(&data_dir));
    // Files the REST API fetched go after a few days: now, then every hour.
    let fetches = media::Fetches::default();
    let fetched = media::fetched_root(&data_dir);
    let sweeper = tokio::spawn(async move {
        let mut hourly = tokio::time::interval(Duration::from_secs(60 * 60));
        loop {
            hourly.tick().await;
            let root = fetched.clone();
            match tokio::task::spawn_blocking(move || media::sweep_fetched(&root, media::FETCHED_KEEP)).await {
                Ok(0) | Err(_) => {}
                Ok(removed) => log::info!("removed {removed} files fetched for the API more than {} days ago", media::FETCHED_KEEP.as_secs() / 86_400),
            }
        }
    });
    let mut running: HashMap<String, Running> = HashMap::new();
    let mut stores: HashMap<String, Arc<Mutex<Store>>> = HashMap::new();
    // Dev aid: WARUST_OFFLINE=1 shows the saved chats without connecting.
    let offline = std::env::var_os("WARUST_OFFLINE").is_some();
    // Dev aid, offline only: WARUST_DEMO=6281200004410,6281900003307:down shows
    // the numbers, in order, as linked (or logged out) for screenshots.
    let demo: Vec<String> = std::env::var("WARUST_DEMO").map(|v| v.split(',').map(str::to_owned).collect()).unwrap_or_default();
    for (i, entry) in registry.entries.clone().into_iter().enumerate() {
        let store = open_store(&data_dir, &entry.id, &entry.name, &entry.device, &state);
        stores.insert(entry.id.clone(), store.clone());
        if offline {
            if let Some(number) = demo.get(i) {
                let (number, down) = number.split_once(':').map_or((number.as_str(), false), |(n, _)| (n, true));
                let phone = session::mask_phone(number);
                state.update(&entry.id, |v| {
                    v.status = if down { Status::LoggedOut } else { Status::Connected };
                    v.phone = Some(phone);
                    v.own_number = Some(number.to_owned());
                });
            }
            continue;
        }
        if let Some(r) = session::start(&entry.id, &registry, &state, store).await {
            running.insert(entry.id.clone(), r);
        }
    }

    // A number locked by another warust (one still closing, say) is tried
    // again until the lock frees, instead of staying "Dipakai proses lain".
    let mut retry = tokio::time::interval(LOCK_RETRY);
    retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Pictures asked for a number not running yet, sent once it runs (#116).
    let mut waiting_avatars: HashMap<String, Vec<String>> = HashMap::new();
    // Files asked for while their number was not connected, fetched once it
    // is (#167).
    let mut waiting_downloads: HashMap<String, Vec<String>> = HashMap::new();
    let mut away = Away::default();
    loop {
        waiting_avatars.retain(|id, jids| match running.get(id) {
            Some(r) => {
                jids.drain(..).for_each(|jid| r.request_avatar(jid));
                false
            }
            None => stores.contains_key(id),
        });
        waiting_downloads.retain(|id, msg_ids| match (running.get(id), stores.get(id)) {
            (Some(r), Some(store)) if state.connected(id) => {
                for msg_id in msg_ids.drain(..) {
                    if let Some(media) = state.book(id).and_then(|book| book.media_of(&msg_id).map(|m| m.raw.clone())) {
                        r.download(id, msg_id, media, &state, store.clone());
                    }
                }
                false
            }
            _ => stores.contains_key(id),
        });
        let command = tokio::select! {
            command = commands.recv() => match command {
                Some(command) => command,
                None => break,
            },
            _ = retry.tick() => {
                for id in state.locked() {
                    if !running.contains_key(&id)
                        && let Some(store) = stores.get(&id).cloned()
                        && let Some(r) = session::start(&id, &registry, &state, store).await
                    {
                        running.insert(id, r);
                    }
                }
                continue;
            }
        };
        match command {
            Command::Add { id, name, device } => {
                registry.add(&id, &name, device.clone());
                let store = open_store(&data_dir, &id, &name, &device, &state);
                stores.insert(id.clone(), store.clone());
                if let Some(r) = session::start(&id, &registry, &state, store).await {
                    running.insert(id, r);
                }
            }
            Command::SetDevice { id, device } => {
                if running.get(&id).is_some_and(|r| r.is_linked()) {
                    log::warn!("set device: session {id} is already linked; link it again to change its name on the phone");
                    continue;
                }
                registry.set_device(&id, device.clone());
                state.update(&id, |v| v.device = device);
                // A new QR code, so the phone pairs with the new name.
                if let Some(r) = running.remove(&id) {
                    r.stop().await;
                }
                state.update(&id, |v| {
                    v.qr = None;
                    v.pair_code = None;
                    v.status = Status::Starting;
                });
                if let Some(store) = stores.get(&id).cloned()
                    && let Some(r) = session::start(&id, &registry, &state, store).await
                {
                    running.insert(id, r);
                }
            }
            Command::PairCode { id, phone } => {
                if let Some(r) = running.get(&id) {
                    session::request_pair_code(r, &id, phone, &state);
                }
            }
            Command::Relink { id } => {
                // Unlink first, so the phone does not keep a dead "Warust" device.
                if let Some(r) = running.remove(&id) {
                    if r.is_linked() {
                        r.logout().await;
                    } else {
                        r.stop().await;
                    }
                }
                // Another warust may be using these keys: never delete them under it.
                if registry.in_use(&id) {
                    state.update(&id, |v| v.status = Status::Locked);
                    continue;
                }
                registry.delete_store(&id);
                // Chats stay: re-linking the same number brings the history again,
                // and duplicates merge by message id.
                state.update(&id, |v| {
                    let book = v.book.clone();
                    *v = SessionView::new(&v.id, &v.name);
                    v.book = book;
                });
                if let Some(store) = stores.get(&id).cloned()
                    && let Some(r) = session::start(&id, &registry, &state, store).await
                {
                    running.insert(id, r);
                }
            }
            Command::Logout { id } => {
                if let Some(r) = running.remove(&id) {
                    r.logout().await;
                }
                state.update(&id, |v| {
                    v.status = Status::LoggedOut;
                    v.qr = None;
                    v.pair_code = None;
                });
            }
            Command::Rename { id, name } => {
                registry.rename(&id, &name);
                state.update(&id, |v| v.name = name);
            }
            Command::Remove { id } => {
                if let Some(r) = running.remove(&id) {
                    if r.is_linked() {
                        r.logout().await;
                    } else {
                        r.stop().await;
                    }
                }
                if registry.in_use(&id) {
                    state.update(&id, |v| v.status = Status::Locked);
                    continue;
                }
                registry.remove(&id);
                stores.remove(&id);
                let _ = std::fs::remove_file(Store::path(&data_dir, &id));
                let _ = std::fs::remove_dir_all(media::fetched_dir(&data_dir, &id));
                state.remove(&id);
                // Its own wallpaper and the picture copied for it go too (#60).
                let mut settings = (*state.settings()).clone();
                let wall = settings.number_wallpapers.remove(&id);
                if let Some(wall) = &wall {
                    settings::forget_wallpaper(&data_dir, &wall.file);
                }
                // A removed main number leaves no main (#138).
                let was_main = settings.main_number.take_if(|main| *main == id).is_some();
                let had_look = settings.number_looks.remove(&id).is_some();
                if wall.is_some() || was_main || had_look {
                    settings.save(&data_dir);
                    if let Ok(mut shared) = state.shared.lock() {
                        shared.settings = Arc::new(settings);
                    }
                }
            }
            Command::Send { id, chat, text, mentions } => match (running.get(&id), stores.get(&id)) {
                (Some(r), Some(store)) => {
                    let body = if mentions.is_empty() { Body::Text(text) } else { Body::Mention { text, mentions } };
                    r.enqueue(&id, chat, body, &state, store)
                }
                _ => log::warn!("send: session {id} is not running"),
            },
            Command::Reply { id, chat, text, reply_to, mentions } => {
                // A quote that is gone (or never in this number's book) goes out without it.
                let quoted = state.book(&id).and_then(|book| session::reply_body(&book, &chat, text.clone(), &reply_to, mentions.clone()));
                if quoted.is_none() {
                    log::warn!("reply: session {id} has no message {reply_to} in {chat}; sending without the quote");
                }
                let body = quoted.unwrap_or(if mentions.is_empty() { Body::Text(text) } else { Body::Mention { text, mentions } });
                match (running.get(&id), stores.get(&id)) {
                    (Some(r), Some(store)) => r.enqueue(&id, chat, body, &state, store),
                    _ => log::warn!("reply: session {id} is not running"),
                }
            }
            Command::Forward { id, chats, msg_id } => {
                let message = state.book(&id).and_then(|book| book.chats.iter().flat_map(|c| &c.messages).find(|m| m.id == msg_id).cloned());
                match (running.get(&id), stores.get(&id), message) {
                    (Some(r), Some(store), Some(m)) => {
                        // Built for each chat: a body goes to one queue.
                        for chat in chats {
                            match session::forward_body(&m, &state.data_dir) {
                                Some(body) => r.enqueue(&id, chat, body, &state, store),
                                None => log::warn!("forward: message {msg_id} cannot be forwarded"),
                            }
                        }
                    }
                    _ => log::warn!("forward: session {id} is not running, or message {msg_id} is gone"),
                }
            }
            Command::SendFile { id, chat, path, caption } => match (running.get(&id), stores.get(&id)) {
                (Some(r), Some(store)) => r.enqueue(&id, chat, Body::File { path, caption }, &state, store),
                _ => log::warn!("send file: session {id} is not running"),
            },
            Command::LoadOlder { id, chat } => {
                let oldest = state.book(&id).and_then(|book| {
                    let chat = book.chats.iter().find(|c| c.jid == chat)?;
                    // Only messages the phone knows: not ones still queued here.
                    chat.messages
                        .iter()
                        .find(|m| !m.id.starts_with("local-"))
                        .map(|m| (chat.jid.clone(), m.id.clone(), m.from_me, m.ts))
                });
                match (running.get(&id), oldest) {
                    (Some(r), Some((jid, msg_id, from_me, ts))) => r.fetch_older(&id, &jid, &msg_id, from_me, ts),
                    _ => log::warn!("load older: nothing to anchor on in {chat}"),
                }
            }
            Command::Enqueue { id, chat, body, local_id, human } => match (running.get(&id), stores.get(&id)) {
                (Some(r), Some(store)) => r.enqueue_as(&id, chat, body, local_id, human, &state, store),
                _ => log::warn!("api send: session {id} is not running"),
            },
            Command::CheckUpdate => {
                state.set_update(update::UpdateState::Checking);
                let state = state.clone();
                tokio::task::spawn_blocking(move || fetch_update(&state, update::check()));
            }
            Command::InstallUpdate => {
                let release = match state.update_state() {
                    update::UpdateState::Ready(release) => release,
                    _ => continue,
                };
                state.set_update(update::UpdateState::Installing(release.clone()));
                let state = state.clone();
                tokio::task::spawn_blocking(move || match update::install() {
                    Ok(()) => state.set_update(update::UpdateState::Restarting),
                    Err(e) => {
                        log::warn!("update {}: install failed: {e}", release.version);
                        // The banner's Download is still there.
                        state.set_update(update::UpdateState::Available(release));
                    }
                });
            }
            Command::SaveSettings(settings) => {
                let old = state.settings();
                settings.save(&data_dir);
                let api_changed = old.api != settings.api;
                let online_changed = old.share_online != settings.share_online;
                if let Ok(mut shared) = state.shared.lock() {
                    shared.settings = Arc::new(settings);
                }
                if online_changed {
                    announce_online(&state, &running);
                }
                if api_changed {
                    if let Some(server) = api_server.take() {
                        server.abort();
                    }
                    api_server = api::start(&api_context, &state);
                }
                state.ctx.request_repaint();
            }
            Command::GroupMembers { id, chat } => {
                if let (Some(r), Some(store)) = (running.get(&id), stores.get(&id)) {
                    r.group_members(&id, &chat, &state, store.clone());
                }
            }
            Command::TestWebhook => {
                let _ = state.hooks.send(webhook::Event {
                    session: "test".to_owned(),
                    event: "webhook.test",
                    data: whatsapp_rust::serde_json::json!({ "message": "Tes webhook dari Warust" }),
                    forced: true,
                });
            }
            Command::SendSticker { id, chat, path } => match (running.get(&id), stores.get(&id)) {
                (Some(r), Some(store)) => r.enqueue(&id, chat, Body::Sticker(path), &state, store),
                _ => log::warn!("send sticker: session {id} is not running"),
            },
            Command::SendVoice { id, chat, path } => match (running.get(&id), stores.get(&id)) {
                (Some(r), Some(store)) => r.enqueue(&id, chat, Body::Voice(path), &state, store),
                _ => {
                    log::warn!("send voice note: session {id} is not running");
                    // Recorded for this send only: not kept when it cannot go out.
                    let _ = std::fs::remove_file(&path);
                }
            },
            Command::FetchMedia { id, msg_id, reply } => {
                let media = state.book(&id).and_then(|book| book.media_of(&msg_id).map(|m| m.raw.clone()));
                match (running.get(&id), media) {
                    (Some(r), Some(media)) if state.connected(&id) => {
                        let dir = media::fetched_dir(&data_dir, &id);
                        let size = media.get("size").and_then(|s| s.as_u64()).unwrap_or(0);
                        let client = r.client();
                        fetches.fetch(media::file_path(&dir, &msg_id, &media), size, reply, async move {
                            let fetched = media::download(&client, &media, &dir, &msg_id).await;
                            if let Err(e) = &fetched {
                                log::warn!("session {id}: fetching the file of {msg_id} for the API failed: {e}");
                            }
                            fetched
                        });
                    }
                    (_, None) => drop(reply.send(Err(media::DownloadError::NoData("This message has no file".to_owned())))),
                    _ => drop(reply.send(Err(media::DownloadError::NotConnected))),
                }
            }
            Command::Download { msg_id, .. } | Command::Stream { msg_id, .. } if state.downloading(&msg_id) => {}
            Command::Stream { id, msg_id } => {
                let media = state.book(&id).and_then(|book| book.media_of(&msg_id).map(|m| m.raw.clone()));
                match (running.get(&id), media) {
                    (Some(r), Some(media)) if state.connected(&id) => r.stream(&id, msg_id, media, &state),
                    (_, media) => {
                        let why = if media.is_none() { crate::i18n::tr("This file is no longer available", "File ini sudah tidak tersedia") } else { crate::i18n::tr("This number is not connected", "Nomor ini tidak tersambung") };
                        state.set_download(&msg_id, Some(Some(why.to_owned())));
                    }
                }
            }
            Command::StatusSeen { id, msg_id } => {
                let post = state.book(&id).and_then(|book| {
                    let post = book.statuses.iter().find(|s| s.id == msg_id)?;
                    (!post.seen && !post.from_me).then(|| post.sender.clone())
                });
                if let (Some(r), Some(store), Some(sender)) = (running.get(&id), stores.get(&id), post) {
                    r.mark_status_seen(&id, &sender, msg_id, &state, store.clone());
                }
            }
            Command::StatusReply { id, msg_id, text } => {
                let post = state.book(&id).and_then(|book| book.statuses.iter().find(|s| s.id == msg_id && !s.from_me).cloned());
                match (running.get(&id), stores.get(&id), post) {
                    (Some(r), Some(store), Some(post)) => {
                        let chat = store::bare(&post.sender);
                        r.enqueue(&id, chat, Body::StatusReply { text, status: post }, &state, store);
                    }
                    _ => log::warn!("status reply: session {id} is not running or the status is gone"),
                }
            }
            Command::SendContact { id, chat, name, number } => match (running.get(&id), stores.get(&id)) {
                (Some(r), Some(store)) => r.enqueue(&id, chat, Body::Contact { name, number }, &state, store),
                _ => log::warn!("send contact: session {id} is not running"),
            },
            Command::Retry { id, msg_id } => match (running.get(&id), stores.get(&id)) {
                (Some(r), Some(store)) => r.retry(&id, &msg_id, &state, store),
                _ => log::warn!("retry: session {id} is not running"),
            },
            Command::Download { id, msg_id } => {
                let media = state.book(&id).and_then(|book| book.media_of(&msg_id).map(|m| m.raw.clone()));
                match (running.get(&id), stores.get(&id), media) {
                    (Some(r), Some(store), Some(media)) if state.connected(&id) => r.download(&id, msg_id, media, &state, store.clone()),
                    // Kept as waiting (the screens stop asking) until the
                    // number connects, then fetched by itself.
                    (_, Some(_), Some(_)) => {
                        state.set_download(&msg_id, Some(Some(crate::i18n::tr("Waiting for this number to connect", "Menunggu nomor ini tersambung").to_owned())));
                        let waiting = waiting_downloads.entry(id).or_default();
                        if !waiting.contains(&msg_id) {
                            waiting.push(msg_id);
                        }
                    }
                    // Said once and kept as a failure, so a picture that loads
                    // by itself (#167) is not asked for again every frame.
                    (running_now, _, media) => {
                        log::warn!("download: nothing to download for message {msg_id} in {id}");
                        let why = if running_now.is_none() { crate::i18n::tr("This number is not connected", "Nomor ini tidak tersambung") } else if media.is_none() { crate::i18n::tr("This file is no longer available", "File ini sudah tidak tersedia") } else { crate::i18n::tr("Cannot download now", "Tidak bisa diunduh sekarang") };
                        state.set_download(&msg_id, Some(Some(why.to_owned())));
                    }
                }
            }
            Command::Avatar { id, jid } => match running.get(&id) {
                Some(r) => r.request_avatar(jid),
                None => waiting_avatars.entry(id).or_default().push(jid),
            },
            Command::AvatarFull { id, jid } => {
                if let Some(r) = running.get(&id) {
                    let (client, state) = (r.client(), state.clone());
                    tokio::spawn(async move {
                        let picture = avatars::full(&client, &jid).await;
                        state.set_full_avatar(&jid, picture);
                    });
                }
            }
            Command::CheckNumber { id, number } => {
                let key = Typing::key(&id, &number);
                match running.get(&id) {
                    Some(r) => {
                        state.set_number_check(&key, NumberCheck::Checking);
                        let (client, state) = (r.client(), state.clone());
                        tokio::spawn(async move {
                            let check = match format!("{number}@s.whatsapp.net").parse::<whatsapp_rust::prelude::Jid>() {
                                Ok(jid) => match client.contacts().is_on_whatsapp(std::slice::from_ref(&jid)).await {
                                    Ok(found) => match found.into_iter().find(|r| r.is_registered) {
                                        Some(user) => NumberCheck::OnWhatsApp(store::bare(&user.jid.to_string())),
                                        None => NumberCheck::Not,
                                    },
                                    Err(e) => NumberCheck::Failed(e.to_string()),
                                },
                                Err(e) => NumberCheck::Failed(format!("{e:?}")),
                            };
                            state.set_number_check(&key, check);
                        });
                    }
                    None => state.set_number_check(&key, NumberCheck::Failed(crate::i18n::tr("This number is not connected", "Nomor ini tidak tersambung").to_owned())),
                }
            }
            Command::Watch { id, chat, seconds } => {
                if let Some(r) = running.get(&id) {
                    r.watch(&id, &chat, seconds, &state);
                }
            }
            Command::WatchPresence { id, chat } => {
                if let Some(r) = running.get(&id) {
                    r.watch_presence(&id, &chat);
                }
            }
            Command::AnswerCall => call::answer(&state),
            Command::DeclineCall => call::decline(&state),
            Command::EndCall => call::end(&state),
            Command::PlaceCall { id, chat, video } => match (running.get(&id), stores.get(&id)) {
                (Some(r), Some(store)) => call::place(&state, &id, &r.client(), store, &chat, video),
                _ => log::warn!("call: session {id} is not running"),
            },
            Command::MuteCall(muted) => call::set_muted(&state, muted),
            Command::SpeakerOff(off) => call::set_speaker_off(&state, off),
            Command::CameraCall(on) => call::set_camera(&state, on),
            Command::ShareScreen(on) => call::set_screen(&state, on),
            Command::StartVideo => call::start_video(&state),
            Command::AcceptVideo => call::accept_video(&state),
            Command::DeclineVideo => call::decline_video(&state),
            Command::RecordingAudio { id, chat, on } => {
                if state.settings().typing {
                    if let Some(r) = running.get(&id) {
                        r.recording_state(&id, &chat, on);
                    }
                }
            }
            Command::Active { active: true } => {
                away.front();
                set_active(&state, &running, true);
            }
            Command::Active { active: false } => {
                let (turn, state) = (away.left(), state.clone());
                tokio::spawn(async move {
                    tokio::time::sleep(AWAY_DELAY).await;
                    state.send(Command::AwaySettled { turn });
                });
            }
            Command::AwaySettled { turn } => {
                if away.settled(turn) {
                    set_active(&state, &running, false);
                }
            }
            Command::Typing { id, chat, typing } => {
                if state.settings().typing {
                    if let Some(r) = running.get(&id) {
                        r.chat_state(&id, &chat, typing);
                    }
                }
            }
            Command::Pin { id, chat, msg_id, pinned, length } => {
                let found = state.book(&id).and_then(|book| {
                    let jid = book.normalize(&chat);
                    let c = book.chats.iter().find(|c| c.jid == jid)?;
                    let m = c.messages.iter().find(|m| m.id == msg_id)?;
                    Some((c.jid.clone(), m.from_me, m.sender.clone()))
                });
                match (running.get(&id), found) {
                    (Some(r), Some((chat, from_me, sender))) => {
                        let target = session::PinTarget { chat, msg_id, sender: (!from_me).then_some(sender) };
                        r.pin(target, pinned.then_some(length));
                    }
                    _ => log::warn!("pin: session {id} is not running or the message is gone"),
                }
            }
            Command::DeleteMessage { id, chat, msg_id, everyone } => {
                let found = state.book(&id).and_then(|book| {
                    let jid = book.normalize(&chat);
                    let c = book.chats.iter().find(|c| c.jid == jid)?;
                    let m = c.messages.iter().find(|m| m.id == msg_id)?;
                    Some((c.jid.clone(), m.from_me, m.sender.clone()))
                });
                match (running.get(&id), stores.get(&id), found) {
                    (Some(r), Some(store), Some((chat, from_me, sender))) if from_me || !everyone => {
                        let target = session::PinTarget { chat, msg_id, sender: (!from_me).then_some(sender) };
                        r.delete(&id, target, everyone, &state, store);
                    }
                    _ => log::warn!("delete: session {id} is not running, the message is gone, or it isn't ours to delete for everyone"),
                }
            }
            Command::EditMessage { id, chat, msg_id, text } => {
                let found = state.book(&id).and_then(|book| {
                    let jid = book.normalize(&chat);
                    let c = book.chats.iter().find(|c| c.jid == jid)?;
                    c.messages.iter().any(|m| m.id == msg_id && m.from_me && !m.deleted).then(|| c.jid.clone())
                });
                match (running.get(&id), found) {
                    (Some(r), Some(chat)) => r.edit(session::PinTarget { chat, msg_id, sender: None }, text),
                    _ => log::warn!("edit: session {id} is not running, or the message is gone or not ours"),
                }
            }
            Command::React { id, chat, msg_id, emoji } => {
                let found = state.book(&id).and_then(|book| {
                    let jid = book.normalize(&chat);
                    let c = book.chats.iter().find(|c| c.jid == jid)?;
                    let m = c.messages.iter().find(|m| m.id == msg_id && !m.deleted && !m.id.starts_with("local-"))?;
                    Some((c.jid.clone(), m.from_me, m.sender.clone()))
                });
                match (running.get(&id), found) {
                    (Some(r), Some((chat, from_me, sender))) => r.react(session::PinTarget { chat, msg_id, sender: (!from_me).then_some(sender) }, emoji),
                    _ => log::warn!("react: session {id} is not running, or the message is gone or not sent yet"),
                }
            }
            Command::Seen { id, chat } => {
                let unread = state.book(&id).map(|book| unread_incoming(&book, &chat)).unwrap_or_default();
                if let Some(store) = stores.get(&id) {
                    state.record(&id, store, &[store::seen_record(&chat)]);
                }
                // Nothing unread: no receipt and no app-state write, so merely
                // clicking through read chats stays silent.
                if state.settings().send_read
                    && !unread.is_empty()
                    && let Some(r) = running.get(&id)
                {
                    r.mark_chat_read(&id, &chat, unread, true, true);
                }
            }
            Command::MarkUnread { id, chat } => {
                if let Some(store) = stores.get(&id) {
                    state.record(&id, store, &[store::unread_record(&chat)]);
                }
                if state.settings().send_read
                    && let Some(r) = running.get(&id)
                {
                    r.mark_chat_read(&id, &chat, Vec::new(), false, false);
                }
            }
            Command::Archive { id, chat, archived } => {
                if let Some(store) = stores.get(&id) {
                    state.record(&id, store, &[store::archive_record(&chat, archived)]);
                }
                if let Some(r) = running.get(&id) {
                    r.set_archived(&id, &chat, archived);
                }
            }
            Command::MuteStatus { id, jid, muted } => {
                if let Some(store) = stores.get(&id) {
                    state.record(&id, store, &[store::status_mute_record(&jid, muted)]);
                }
                if let Some(r) = running.get(&id) {
                    r.set_status_muted(&id, &jid, muted);
                }
            }
            Command::MuteChat { id, chat, until } => {
                if let Some(store) = stores.get(&id) {
                    state.record(&id, store, &[store::mute_record(&chat, until)]);
                }
                if let Some(r) = running.get(&id) {
                    r.set_muted(&id, &chat, until);
                }
            }
            Command::MarkDone { id, chat, done } => {
                if let Some(store) = stores.get(&id) {
                    let at = if done { SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(1) } else { 0 };
                    state.record(&id, store, &[store::done_record(&chat, at)]);
                }
            }
        }
    }
    sweeper.abort();
}

#[cfg(test)]
mod tests {
    /// A QR is shown only while the phone would still take it (#api).
    #[test]
    fn live_qr_follows_the_deadline() {
        let now = Instant::now();
        let mut view = SessionView::new("s1", "Nomor 1");
        assert_eq!(view.live_qr(now), None);
        view.qr = Some(("2@abc".to_owned(), now + Duration::from_millis(19_200)));
        // Rounded up: a code is never announced as gone while it still works.
        assert_eq!(view.live_qr(now), Some(("2@abc", 20)));
        assert_eq!(view.live_qr(now + Duration::from_millis(19_199)), Some(("2@abc", 1)));
        assert_eq!(view.live_qr(now + Duration::from_millis(19_200)), None);
        assert_eq!(view.live_qr(now + Duration::from_secs(60)), None);
    }

    use super::*;

    #[test]
    fn a_short_absence_does_not_go_offline() {
        let mut away = Away::default();
        // A file dialog takes the front, then the window has it back.
        let left = away.left();
        away.front();
        assert!(!away.settled(left), "back before the delay ran out");
        // Left twice in a row: only the last leave counts.
        let first = away.left();
        away.front();
        let second = away.left();
        assert!(!away.settled(first));
        assert!(away.settled(second), "still away when the delay ran out");
    }
}
