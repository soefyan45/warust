//! One WhatsApp session: device store, bot, and its events turned into
//! [`SessionView`] updates and chat records. Built like the Phase 0 spike
//! (src/bin/spike.rs).

use std::collections::HashSet;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use whatsapp_rust::PinDuration;
use whatsapp_rust::pair_code::PairCodeOptions;
use whatsapp_rust::prelude::*;
use whatsapp_rust::serde_json::{Value, json};
use whatsapp_rust::wacore::history_sync::{HistorySyncStream, MAX_DECOMPRESSED};
use whatsapp_rust::wacore::proto_helpers::build_quote_context_with_info;
use whatsapp_rust::wacore::store::DevicePropsOverride;
use whatsapp_rust::wacore::types::events::{EventInterest, EventKind, Subscription};
use whatsapp_rust::wacore::types::message::AddressingMode;
use whatsapp_rust::wacore_binary::JidExt;
use whatsapp_rust::features::PresencePolicy;
use whatsapp_rust::wacore::types::presence::{ChatActivity, PresenceStatus, ReceiptType};

use super::link;
use super::media;
use crate::i18n::tr;
use super::registry::Registry;
use super::store::{self, Book, Delivery, Store};
use super::watch::{Act, Activity, Watching};
use super::{Status, Updater};

/// What WhatsApp is told this device is, for the phone's Linked devices list.
fn platform(kind: super::registry::DeviceKind) -> wa::device_props::PlatformType {
    use super::registry::DeviceKind;
    use wa::device_props::PlatformType;
    match kind {
        DeviceKind::Desktop => PlatformType::DESKTOP,
        DeviceKind::Chrome => PlatformType::CHROME,
        DeviceKind::Firefox => PlatformType::FIREFOX,
        DeviceKind::Safari => PlatformType::SAFARI,
        DeviceKind::Edge => PlatformType::EDGE,
    }
}


/// Messages asked for per "load older" click.
const OLDER_BATCH: i32 = 50;

struct Outgoing {
    local_id: String,
    chat: String,
    body: Body,
    /// Sent the way a person would (#208): online, reading, typing first.
    human: bool,
}

/// What one queued message carries.
pub enum Body {
    /// A file, photo, video, voice note or sticker sent on as forwarded
    /// (#6 stage 2): the inner body, marked "Forwarded".
    Forwarded(Box<Body>),
    Text(String),
    /// A photo or document; `caption` may be empty.
    File { path: PathBuf, caption: String },
    Sticker(PathBuf),
    /// A voice note recorded in the composer (Ogg Opus), sent push-to-talk.
    Voice(PathBuf),
    /// A comment or reaction on a contact's status, quoting it (sent to the
    /// poster's chat, as WhatsApp does).
    StatusReply { text: String, status: store::StatusPost },
    /// Text that mentions group members (`mentions` are their JIDs, the text
    /// holds `@<user part>` for each).
    Mention { text: String, mentions: Vec<String> },
    /// A text that quotes an earlier message of the same chat, and may
    /// mention group members like `Mention`.
    Reply { text: String, quote: ReplyQuote, mentions: Vec<String> },
    /// A forwarded text message (stage 1: no media).
    Forward(String),
    /// A contact card: the name and the phone number (digits only) (#71).
    Contact { name: String, number: String },
    /// A pin or unpin (`None`). Not a chat message: it shows no bubble, is
    /// never stored as queued, and so is lost if the app closes before it goes out.
    Pin { target: PinTarget, length: Option<store::PinLength> },
    /// Delete a message for everyone (our own messages only), or for me (this
    /// account's devices). Like a pin it shows no bubble of its own.
    Delete { target: PinTarget, everyone: bool },
    /// A new text for one of our own sent text messages (#73).
    Edit { target: PinTarget, text: String },
    /// Our emoji reaction on a message, or (empty) taking it back (#212).
    React { target: PinTarget, emoji: String },
}

/// The message a `Body::Reply` quotes.
#[derive(Clone, Debug, PartialEq)]
pub struct ReplyQuote {
    /// Id of the quoted message.
    pub id: String,
    /// Who wrote it, as WhatsApp sent it; `None` for our own message.
    pub participant: Option<String>,
    /// Its text or caption, for the quote box.
    pub text: String,
    /// The group it was said in, when the reply goes to a private chat
    /// ("Reply privately", #136); `None` for a quote from the same chat.
    pub remote: Option<String>,
}

/// Builds the reply body for `text` quoting message `reply_to` (a real or
/// local id) of `chat`; `None` when that chat has no such message. A private
/// chat may also quote a group message, which then keeps its group (#136).
pub fn reply_body(book: &store::Book, chat: &str, text: String, reply_to: &str, mentions: Vec<String>) -> Option<Body> {
    let real = book.aliases.get(reply_to).map(String::as_str).unwrap_or(reply_to);
    let (owner, quoted) = book.chats.iter().find_map(|c| c.messages.iter().find(|m| m.id == real || m.id == reply_to).map(|m| (c.jid.as_str(), m)))?;
    let remote = quote_remote(&book.normalize(chat), owner)?;
    Some(Body::Reply { text, quote: reply_quote(quoted, remote), mentions })
}

/// Where a quote from chat `owner` may go in chat `chat`: the same chat
/// (`Some(None)`), or a private chat quoting a group (`Some(Some(group))`).
fn quote_remote(chat: &str, owner: &str) -> Option<Option<String>> {
    if owner == chat {
        Some(None)
    } else if owner.ends_with("@g.us") && !chat.ends_with("@g.us") {
        Some(Some(owner.to_owned()))
    } else {
        None
    }
}

fn reply_quote(m: &store::ChatMsg, remote: Option<String>) -> ReplyQuote {
    ReplyQuote { id: m.id.clone(), participant: (!m.from_me).then(|| m.sender.clone()), text: m.text.clone(), remote }
}

/// The message to pin or unpin. `sender` is its author as stored, `None` for
/// our own messages (groups need the author to address a message).
/// A message addressed for a pin or a delete.
pub struct PinTarget {
    pub chat: String,
    pub msg_id: String,
    pub sender: Option<String>,
}

pub struct Running {
    handle: BotHandle,
    client: Arc<Client>,
    queue: UnboundedSender<Outgoing>,
    avatars: UnboundedSender<String>,
    /// The chats an API client watches for typing, and why the number is online.
    watching: Arc<Watching>,
    /// The lifecycle events' own mailbox; dropping it ends the subscription.
    _lifecycle: (Arc<CallbackEventHandler>, Subscription),
    _lock: File,
}

/// The events that say what state a number is in. The library drops the newest
/// event when a handler's mailbox is full, and a first link sends one
/// `ContactUpdate` per saved contact right before `Connected`: on the mailbox
/// they shared, a phone with a few hundred contacts lost `Connected` and the
/// number stayed "pairing" for good. These get a mailbox of their own, which a
/// burst of anything else cannot fill.
const LIFECYCLE: [EventKind; 11] = [
    EventKind::PairingQrCode,
    EventKind::PairingCode,
    EventKind::PairingQrCodesExhausted,
    EventKind::PairingCodeError,
    EventKind::PairSuccess,
    EventKind::Connected,
    EventKind::Disconnected,
    EventKind::LoggedOut,
    EventKind::StreamReplaced,
    EventKind::TemporaryBan,
    EventKind::ConnectFailure,
];

fn is_lifecycle(kind: EventKind) -> bool {
    LIFECYCLE.contains(&kind)
}

/// Waiting lifecycle events; a session sees a handful of them at a time.
const LIFECYCLE_MAILBOX: usize = 256;

/// Sends the lifecycle events of `client` to `callback` through a mailbox of
/// their own: one worker, in the order they were accepted.
fn subscribe_lifecycle<F, Fut>(client: &Arc<Client>, callback: F) -> (Arc<CallbackEventHandler>, Subscription)
where
    F: Fn(Arc<Event>, Arc<Client>) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let handler = CallbackEventHandler::from_callback(
        client,
        EventInterest::of(&LIFECYCLE),
        EventDelivery::Ordered { capacity: LIFECYCLE_MAILBOX },
        callback,
    );
    let subscription = client.subscribe_handler(handler.clone());
    (handler, subscription)
}

/// Waiting events of every other kind. The library's 256 was less than one
/// address book; this holds the contact burst of a large one. A slot is three
/// words, so the mailbox itself is under half a megabyte per number.
const EVENT_MAILBOX: usize = 16_384;

/// What the event handlers of one start of a number remember between events.
#[derive(Default)]
struct Flags {
    /// The queue left by the last run was put back.
    restored: std::sync::atomic::AtomicBool,
    /// The phone accepted the link: codes still arriving are not shown.
    paired: std::sync::atomic::AtomicBool,
    /// The chats an API client watches, shared with `Running`.
    watching: Arc<Watching>,
}

impl Running {
    pub fn is_linked(&self) -> bool {
        self.client.pn().is_some()
    }

    pub async fn stop(self) {
        self.handle.shutdown().await;
    }

    /// Unlinks this device from the phone, then stops.
    pub async fn logout(self) {
        let report = self.client.logout().await;
        log::info!("logout: {report:?}");
        self.handle.shutdown().await;
    }

    /// Asks the phone for up to `OLDER_BATCH` messages before the given one; they
    /// arrive later as an on-demand `Event::HistorySync` and are stored like any history.
    pub fn fetch_older(&self, id: &str, chat: &str, msg_id: &str, from_me: bool, ts: i64) {
        let Ok(jid) = chat.parse::<Jid>() else {
            return;
        };
        let (client, id, msg_id) = (self.client.clone(), id.to_owned(), msg_id.to_owned());
        tokio::spawn(async move {
            // The field is named "ms" but takes Unix seconds (as whatsmeow sends).
            match client.fetch_message_history(&jid, &msg_id, from_me, ts, OLDER_BATCH).await {
                Ok(request) => log::info!("session {id}: asked the phone for older messages ({request})"),
                Err(e) => log::warn!("session {id}: older messages request failed: {e}"),
            }
        });
    }

    /// Downloads a received file in the background; progress and failures go
    /// to `Shared::downloads`, the finished file into the chat store.
    pub fn download(&self, id: &str, msg_id: String, media: Value, state: &Updater, store: Arc<Mutex<Store>>) {
        state.set_download(&msg_id, Some(None));
        let (client, id, state) = (self.client.clone(), id.to_owned(), state.clone());
        tokio::spawn(async move {
            let dir = media::dir(&state.data_dir, &id);
            match media::download(&client, &media, &dir, &msg_id).await {
                Ok(path) => {
                    state.record(&id, &store, &[store::file_record(&msg_id, &path)]);
                    state.set_download(&msg_id, None);
                }
                Err(e) => {
                    log::warn!("session {id}: download failed: {e}");
                    state.set_download(&msg_id, Some(Some(e.to_string())));
                }
            }
        });
    }

    /// Like `download`, into the stream cache and not kept with the number's
    /// files: a video played on a click (#167).
    pub fn stream(&self, id: &str, msg_id: String, media: Value, state: &Updater) {
        state.set_download(&msg_id, Some(None));
        let (client, id, state) = (self.client.clone(), id.to_owned(), state.clone());
        tokio::spawn(async move {
            let dir = media::stream_dir(&state.data_dir);
            match media::download(&client, &media, &dir, &msg_id).await {
                Ok(path) => {
                    state.set_download(&msg_id, None);
                    state.set_streamed(&msg_id, path);
                }
                Err(e) => {
                    log::warn!("session {id}: stream failed: {e}");
                    state.set_download(&msg_id, Some(Some(e.to_string())));
                }
            }
        });
    }

    /// Subscribes to the contact's presence, so their typing reaches us.
    pub fn watch_presence(&self, id: &str, chat: &str) {
        let Ok(jid) = chat.parse::<Jid>() else {
            return;
        };
        let (client, id) = (self.client.clone(), id.to_owned());
        tokio::spawn(async move {
            if let Err(e) = client.presence().subscribe(jid).await {
                log::debug!("session {id}: presence subscribe failed: {e}");
            }
        });
    }

    /// Watches a private chat for `seconds` for an API client: the number
    /// shows online and the chat's presence is asked for, so the contact's
    /// typing reaches the webhook as `chat.typing`. Asked again while it
    /// runs, it only runs longer.
    pub fn watch(&self, id: &str, chat: &str, seconds: u64, state: &Updater) {
        // Known by the address it was asked by and the one the book has.
        let asked = store::bare(chat);
        let chat = state.book(id).map_or_else(|| asked.clone(), |book| book.normalize(chat));
        let now = Instant::now();
        let names = if asked == chat { vec![chat.clone()] } else { vec![chat.clone(), asked] };
        let (acts, start) = self.watching.watch(&chat, names, now + Duration::from_secs(seconds), now, state.online_wanted());
        self.watching.changed.notify_one();
        let (id, client, state, watching) = (id.to_owned(), self.client.clone(), state.clone(), self.watching.clone());
        if start {
            tokio::spawn(end_watches(id.clone(), client.clone(), state.clone(), watching.clone()));
        }
        if !acts.is_empty() {
            tokio::spawn(async move { carry_out(&id, &client, &state, &watching, acts).await });
        }
    }

    /// Shows this number as online, or (with `false`) offline, to contacts.
    /// Best effort: before the connection is up it fails, and `Connected`
    /// announces it again. Once "online" is out, the UI is told to ask for
    /// its open chats' presence: asked earlier, WhatsApp would not answer.
    pub fn set_online(&self, id: &str, online: bool, state: &Updater) {
        // A chat an API client watches keeps this number online; the end of
        // that watch takes it offline.
        if !online && self.watching.watching(Instant::now()) {
            return;
        }
        let (client, id, state) = (self.client.clone(), id.to_owned(), state.clone());
        tokio::spawn(async move {
            let sent = if online { client.presence().set_available().await } else { client.presence().set_unavailable().await };
            match sent {
                Ok(()) if online => state.presence_ready(),
                Ok(()) => {}
                Err(e) => log::debug!("session {id}: presence not sent: {e}"),
            }
        });
    }

    /// Tells the chat we are typing, or (with `false`) that we stopped. Best
    /// effort: a lost indicator only means the dots do not show.
    pub fn chat_state(&self, id: &str, chat: &str, typing: bool) {
        let Ok(jid) = chat.parse::<Jid>() else {
            return;
        };
        let (client, id) = (self.client.clone(), id.to_owned());
        tokio::spawn(async move {
            let jid = chatstate_jid(&client, &jid).await;
            let sent = if typing { client.chatstate().send_composing(&jid).await } else { client.chatstate().send_paused(&jid).await };
            if let Err(e) = sent {
                log::debug!("session {id}: typing indicator not sent: {e}");
            }
        });
    }

    /// "Recording audio" (or stopped) for `chat`, as WhatsApp shows while a
    /// voice note is recorded.
    pub fn recording_state(&self, id: &str, chat: &str, on: bool) {
        let Ok(jid) = chat.parse::<Jid>() else {
            return;
        };
        let (client, id) = (self.client.clone(), id.to_owned());
        tokio::spawn(async move {
            let jid = chatstate_jid(&client, &jid).await;
            let sent = if on { client.chatstate().send_recording(&jid).await } else { client.chatstate().send_paused(&jid).await };
            if let Err(e) = sent {
                log::debug!("session {id}: recording indicator not sent: {e}");
            }
        });
    }

    /// Sends the "seen" receipt for a contact's status update, as opening it
    /// on the phone does; the poster sees this number among the viewers.
    pub fn mark_status_seen(&self, id: &str, sender: &str, msg_id: String, state: &Updater, store: Arc<Mutex<Store>>) {
        let Ok(sender) = sender.parse::<Jid>() else {
            return;
        };
        let (client, id, state) = (self.client.clone(), id.to_owned(), state.clone());
        tokio::spawn(async move {
            match client.mark_as_read(&Jid::status_broadcast(), Some(&sender), &[msg_id.as_str()]).await {
                Ok(()) => state.record(&id, &store, &[store::status_seen_record(&msg_id)]),
                Err(e) => log::warn!("session {id}: status seen receipt failed: {e}"),
            }
        });
    }

    /// Fetches a group's members into `Shared::members` and teaches the book
    /// the LID <-> phone mappings it learns on the way, so `@lid` mentions
    /// resolve to names. Runs in the background; failures only log.
    pub fn group_members(&self, id: &str, chat: &str, state: &Updater, store: Arc<Mutex<Store>>) {
        let Ok(group) = chat.parse::<Jid>() else {
            return;
        };
        let (client, id, state) = (self.client.clone(), id.to_owned(), state.clone());
        tokio::spawn(async move {
            let mut meta = match client.groups().fetch_metadata(&group).await {
                Ok(meta) => meta,
                Err(e) => {
                    log::warn!("session {id}: group members failed: {e:?}");
                    return;
                }
            };
            client.groups().resolve_participant_addresses(&mut meta).await;
            let own = own_users(&client);
            let book = state.book(&id);
            let mut members = Vec::new();
            let mut everyone = Vec::new();
            let mut records = Vec::new();
            for p in &meta.participants {
                let phone = p.phone_number.clone().or_else(|| (!p.jid.is_lid()).then(|| p.jid.clone()));
                let lid = p.lid.clone().or_else(|| p.jid.is_lid().then(|| p.jid.clone()));
                let is_own = [Some(&p.jid), phone.as_ref(), lid.as_ref()].into_iter().flatten().any(|j| own.iter().any(|o| o == user_part(&j.to_string())));
                use whatsapp_rust::wacore::iq::groups::ParticipantType;
                let role = match p.participant_type {
                    ParticipantType::SuperAdmin => super::MemberRole::Owner,
                    ParticipantType::Admin => super::MemberRole::Admin,
                    _ => super::MemberRole::Member,
                };
                let shown = phone.as_ref().map(|j| store::bare(&j.to_string())).unwrap_or_else(|| store::bare(&p.jid.to_string()));
                everyone.push(super::GroupMember { jid: shown, role, me: is_own });
                if is_own {
                    continue;
                }
                let (jid, phone) = (store::bare(&p.jid.to_string()), phone.map(|j| store::bare(&j.to_string())));
                if let (Some(lid), Some(pn)) = (&lid, &phone) {
                    let lid = store::bare(&lid.to_string());
                    // Only what the book does not know yet.
                    if book.as_ref().is_some_and(|b| b.normalize(&lid) == lid) {
                        records.push(store::lid_record(&lid, pn));
                    }
                }
                members.push(super::Member { jid, phone });
            }
            state.record(&id, &store, &records);
            // Owners, then admins, then us, then everyone else.
            everyone.sort_by_key(|m| (m.role, !m.me));
            let info = super::GroupInfo {
                description: meta.description.clone().filter(|d| !d.trim().is_empty()),
                creator: meta.creator_pn.as_ref().or(meta.creator.as_ref()).map(|j| store::bare(&j.to_string())),
                created: meta.creation_time.map(|t| t as i64),
                members: everyone,
            };
            state.set_members(&id, &group.to_string(), members, info);
        });
    }

    /// Read receipts (blue ticks) for incoming messages, given as
    /// `(sender JID, message id)`, plus the app-state "read" flag so the phone
    /// clears (or sets) its badge. `receipts` is false for "mark unread".
    pub fn mark_chat_read(&self, id: &str, chat: &str, messages: Vec<(String, String)>, read: bool, receipts: bool) {
        let Ok(chat) = chat.parse::<Jid>() else {
            return;
        };
        let group = chat.to_string().ends_with("@g.us");
        let (client, id) = (self.client.clone(), id.to_owned());
        tokio::spawn(async move {
            if receipts && read {
                // One receipt per sender: in a group each member is its own author.
                let mut by_sender: Vec<(Option<Jid>, Vec<String>)> = Vec::new();
                for (sender, msg_id) in messages {
                    let sender = group.then(|| sender.parse::<Jid>().ok()).flatten();
                    match by_sender.iter_mut().find(|(s, _)| *s == sender) {
                        Some((_, ids)) => ids.push(msg_id),
                        None => by_sender.push((sender, vec![msg_id])),
                    }
                }
                for (sender, ids) in by_sender {
                    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
                    if let Err(e) = client.mark_as_read(&chat, sender.as_ref(), &ids).await {
                        log::warn!("session {id}: read receipt failed: {e}");
                    }
                }
            }
            if let Err(e) = client.chat_actions().mark_chat_as_read(&chat, read, None).await {
                log::warn!("session {id}: mark chat as read failed: {e}");
            }
        });
    }

    /// Mutes or unmutes a contact's status updates on the phone's app state (#101).
    pub fn set_status_muted(&self, id: &str, jid: &str, muted: bool) {
        let Ok(jid) = jid.parse::<Jid>() else {
            return;
        };
        let (client, id) = (self.client.clone(), id.to_owned());
        tokio::spawn(async move {
            if let Err(e) = client.chat_actions().set_user_status_mute(&jid, muted).await {
                log::warn!("session {id}: status mute sync failed: {e}");
            }
        });
    }

    /// Mutes (until a time, or always) or unmutes a chat on the phone's app state.
    pub fn set_muted(&self, id: &str, chat: &str, until: Option<i64>) {
        let Ok(chat) = chat.parse::<Jid>() else {
            return;
        };
        let (client, id) = (self.client.clone(), id.to_owned());
        tokio::spawn(async move {
            let actions = client.chat_actions();
            let result = match until {
                None => actions.unmute_chat(&chat).await,
                Some(i64::MAX) => actions.mute_chat(&chat).await,
                Some(until) => actions.mute_chat_until(&chat, until.saturating_mul(1000)).await,
            };
            if let Err(e) = result {
                log::warn!("session {id}: mute sync failed: {e}");
            }
        });
    }

    /// Archives or unarchives a chat on the phone's app state.
    pub fn set_archived(&self, id: &str, chat: &str, archived: bool) {
        let Ok(chat) = chat.parse::<Jid>() else {
            return;
        };
        let (client, id) = (self.client.clone(), id.to_owned());
        tokio::spawn(async move {
            let actions = client.chat_actions();
            let result = if archived { actions.archive_chat(&chat, None).await } else { actions.unarchive_chat(&chat, None).await };
            if let Err(e) = result {
                log::warn!("session {id}: archive sync failed: {e}");
            }
        });
    }

    /// Queues a pin (`Some(length)`) or unpin (`None`) for everyone. It waits
    /// in the same paced queue as messages, so pinning in a row keeps the
    /// anti-ban gap. The chat store only changes once WhatsApp accepted it.
    pub fn pin(&self, target: PinTarget, length: Option<store::PinLength>) {
        let chat = target.chat.clone();
        let _ = self.queue.send(Outgoing { local_id: String::new(), chat, body: Body::Pin { target, length }, human: false });
    }

    /// Deletes a message. For me it leaves this chat at once and the phone
    /// follows through the app state; for everyone it changes once WhatsApp
    /// took the revoke. Both wait in the paced queue like a send.
    pub fn delete(&self, id: &str, target: PinTarget, everyone: bool, state: &Updater, store: &Mutex<Store>) {
        if !everyone {
            remove_media_file(state, id, &target.msg_id);
            state.record(id, store, &[store::hidden_record(&target.msg_id)]);
            // A message that never went out is only here: nothing to tell the phone.
            if target.msg_id.starts_with("local-") {
                return;
            }
        }
        let chat = target.chat.clone();
        let _ = self.queue.send(Outgoing { local_id: String::new(), chat, body: Body::Delete { target, everyone }, human: false });
    }

    /// Queues a new text for one of our own messages; the bubble changes once
    /// WhatsApp took the edit.
    pub fn edit(&self, target: PinTarget, text: String) {
        let chat = target.chat.clone();
        let _ = self.queue.send(Outgoing { local_id: String::new(), chat, body: Body::Edit { target, text }, human: false });
    }

    /// Queues our reaction on a message (empty takes it back); the bubble
    /// shows it once WhatsApp took it (#212).
    pub fn react(&self, target: PinTarget, emoji: String) {
        let chat = target.chat.clone();
        let _ = self.queue.send(Outgoing { local_id: String::new(), chat, body: Body::React { target, emoji }, human: false });
    }

    /// The WhatsApp client, for calls placed from a chat.
    pub fn client(&self) -> Arc<Client> {
        self.client.clone()
    }

    pub fn request_avatar(&self, jid: String) {
        let _ = self.avatars.send(jid);
    }

    /// Shows the message as queued right away; the send worker sends it later.
    pub fn enqueue(&self, id: &str, chat: String, body: Body, state: &Updater, store: &Mutex<Store>) {
        self.enqueue_as(id, chat, body, format!("local-{}", unix_nanos()), false, state, store);
    }

    /// Like `enqueue`, under an id the caller already handed out (the REST
    /// API); `human` sends it the way a person would (#208).
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_as(&self, id: &str, chat: String, body: Body, local_id: String, human: bool, state: &Updater, store: &Mutex<Store>) {
        if matches!(body, Body::Pin { .. } | Body::Delete { .. } | Body::Edit { .. } | Body::React { .. }) {
            return log::warn!("session {id}: pins, deletes, edits and reactions go through `pin`, `delete`, `edit` and `react`, not the message queue");
        }
        let forwarded = matches!(body, Body::Forward(_) | Body::Forwarded(_));
        // A forwarded file shows (and is described) as the file itself.
        let shown_body = match &body {
            Body::Forwarded(inner) => inner.as_ref(),
            other => other,
        };
        let shown = match shown_body {
            Body::Text(text) => text.clone(),
            Body::File { path, caption } => media::label(path, caption),
            Body::Sticker(_) => "[Stiker]".to_owned(),
            Body::Voice(_) => "[Pesan suara]".to_owned(),
            Body::Contact { name, .. } => format!("[Kontak] {name}"),
            Body::StatusReply { text, .. } | Body::Mention { text, .. } | Body::Reply { text, .. } | Body::Forward(text) => text.clone(),
            Body::Pin { .. } | Body::Delete { .. } | Body::Edit { .. } | Body::React { .. } | Body::Forwarded(_) => String::new(),
        };
        let media = match shown_body {
            Body::Text(_) | Body::StatusReply { .. } | Body::Mention { .. } | Body::Reply { .. } | Body::Forward(_) | Body::Contact { .. } => None,
            Body::File { path, .. } => Some(media::describe_sent(path)),
            Body::Sticker(path) => Some(media::describe_sent_sticker(path)),
            Body::Voice(path) => Some(media::describe_sent_voice(path)),
            Body::Pin { .. } | Body::Delete { .. } | Body::Edit { .. } | Body::React { .. } | Body::Forwarded(_) => None,
        };
        let record = store::msg_record(&chat, &local_id, true, "", &shown, unix_secs(), &Delivery::Queued, false);
        let mut record = store::with_media(record, media);
        record = store::with_forwarded(record, forwarded);
        if let Body::Mention { mentions, .. } | Body::Reply { mentions, .. } = &body {
            record = store::with_mentions(record, mentions, false);
        }
        // The link preview its composer card showed (#203); the send worker
        // reads it back from the record, so a retry sends it too.
        if let Body::Text(text) | Body::Mention { text, .. } | Body::Reply { text, .. } = &body {
            record = store::with_link(record, link::for_sending(text).as_ref().map(link::record));
        }
        if let Body::StatusReply { status, .. } = &body {
            let text = if status.media.is_some() && status.caption().is_empty() { status.text.clone() } else { status.caption() };
            record = store::with_quote(record, &store::Quote { id: status.id.clone(), text, status: true });
        }
        if let Body::Reply { quote, .. } = &body {
            record = store::with_quote(record, &store::Quote { id: quote.id.clone(), text: quote.text.clone(), status: false });
        }
        state.record(id, store, &[record]);
        state.update(id, |v| v.queue += 1);
        let _ = self.queue.send(Outgoing { local_id, chat, body, human });
    }

    /// Puts a message that failed back in the send queue, under its own id,
    /// the way queued messages go out again after a restart.
    pub fn retry(&self, id: &str, msg_id: &str, state: &Updater, store: &Mutex<Store>) {
        let Some(book) = state.book(id) else { return };
        let found = book.chats.iter().find_map(|c| c.messages.iter().find(|m| m.id == msg_id).map(|m| (c.jid.clone(), m)));
        let Some((chat, m)) = found.filter(|(_, m)| m.from_me && matches!(m.status, Delivery::Failed(_))) else {
            return log::warn!("session {id}: retry: no failed message {msg_id}");
        };
        let Some(body) = queued_body(&book, m) else {
            let why = tr("Cannot be resent: the file or the original status is gone", "Tidak bisa dikirim ulang: file atau status aslinya sudah tidak ada");
            return state.record(id, store, &[store::status_record(msg_id, &Delivery::Failed(why.to_owned()))]);
        };
        state.record(id, store, &[store::status_record(msg_id, &Delivery::Queued)]);
        state.update(id, |v| v.queue += 1);
        let _ = self.queue.send(Outgoing { local_id: msg_id.to_owned(), chat, body, human: false });
    }
}

/// The link preview recorded with a queued message (#203).
fn queued_link(state: &Updater, id: &str, local_id: &str) -> Option<store::LinkPreview> {
    let book = state.book(id)?;
    book.chats.iter().flat_map(|c| &c.messages).find(|m| m.id == local_id)?.link.clone()
}

fn unix_nanos() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
}

fn unix_secs() -> i64 {
    (unix_nanos() / 1_000_000_000) as i64
}

/// Messages queued longer than this when the app closed are not sent later.
const QUEUE_LIFETIME: i64 = 24 * 3600;

/// Messages still queued when the app last closed go back into the queue, in
/// their old order, once the number connects. Ones older than a day, or whose
/// file or status is gone, are marked failed so nothing stale goes out.
fn restore_queue(id: &str, queue: &UnboundedSender<Outgoing>, state: &Updater, store: &Mutex<Store>) {
    let Some(book) = state.book(id) else {
        return;
    };
    let now = unix_secs();
    let mut pending = Vec::new();
    let mut failed = Vec::new();
    for chat in &book.chats {
        for m in chat.messages.iter().filter(|m| m.from_me && matches!(m.status, Delivery::Queued)) {
            let why = if now - m.ts > QUEUE_LIFETIME {
                Some(tr("Expired: still queued for more than 24 hours when the app was closed", "Kedaluwarsa: masih antre lebih dari 24 jam saat aplikasi ditutup"))
            } else {
                match queued_body(&book, m) {
                    Some(body) => {
                        pending.push((m.ts, Outgoing { local_id: m.id.clone(), chat: chat.jid.clone(), body, human: false }));
                        None
                    }
                    None => Some(tr("Cannot be resent: the file or the original status is gone", "Tidak bisa dikirim ulang: file atau status aslinya sudah tidak ada")),
                }
            };
            if let Some(why) = why {
                failed.push(store::status_record(&m.id, &Delivery::Failed(why.to_owned())));
            }
        }
    }
    if !failed.is_empty() {
        state.record(id, store, &failed);
    }
    if pending.is_empty() {
        return;
    }
    log::info!("session {id}: {} queued message(s) from the last run go out again", pending.len());
    pending.sort_by_key(|(ts, _)| *ts);
    state.update(id, |v| v.queue += pending.len());
    for (_, message) in pending {
        let _ = queue.send(message);
    }
}

/// What a stored queued message sends: its text (with mentions), file, sticker, or a reply to a status or message.
fn queued_body(book: &store::Book, m: &store::ChatMsg) -> Option<Body> {
    if let Some(quote) = m.quote.as_ref().filter(|q| q.status) {
        let status = book.statuses.iter().find(|s| s.id == quote.id)?.clone();
        return Some(Body::StatusReply { text: m.text.clone(), status });
    }
    let Some(media) = &m.media else {
        if m.forwarded {
            return Some(Body::Forward(m.text.clone()));
        }
        if let Some(quote) = &m.quote {
            // A reply: the quoted message must still be in the book (it gives the participant).
            let real = book.aliases.get(&quote.id).unwrap_or(&quote.id);
            let (owner, quoted) = book.chats.iter().find_map(|c| c.messages.iter().find(|q| q.id == *real || q.id == quote.id).map(|q| (c.jid.as_str(), q)))?;
            let chat = book.chats.iter().find(|c| c.messages.iter().any(|x| x.id == m.id)).map_or(owner, |c| c.jid.as_str());
            let remote = quote_remote(chat, owner)?;
            return Some(Body::Reply { text: m.text.clone(), quote: reply_quote(quoted, remote), mentions: m.mentions.clone() });
        }
        if !m.mentions.is_empty() {
            return Some(Body::Mention { text: m.text.clone(), mentions: m.mentions.clone() });
        }
        // A contact card keeps only its label here: it cannot go out again.
        if m.text.starts_with("[Kontak]") {
            return None;
        }
        return Some(Body::Text(m.text.clone()));
    };
    let path = media.file.clone().filter(|p| p.is_file())?;
    let body = if media.kind == "sticker" {
        Body::Sticker(path)
    } else if media.kind == "audio" {
        Body::Voice(path)
    } else {
        // The text is the label plus the caption ("[Gambar] caption").
        let label = media::label(&path, "");
        let caption = m.text.strip_prefix(&label).unwrap_or("").trim().to_owned();
        Body::File { path, caption }
    };
    // A forwarded file stays forwarded when it goes out after a restart.
    Some(if m.forwarded { Body::Forwarded(Box::new(body)) } else { body })
}

/// Opens the store and connects. Returns `None` when the session cannot run
/// here (locked by another process, or the store fails to open).
pub async fn start(id: &str, registry: &Registry, state: &Updater, chats: Arc<Mutex<Store>>) -> Option<Running> {
    let lock = match registry.lock(id) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            state.update(id, |v| v.status = Status::Locked);
            return None;
        }
        Err(e) => {
            state.update(id, |v| v.status = Status::Failed(crate::trf!("Session lock failed: {e}", "Kunci sesi gagal: {e}")));
            return None;
        }
    };
    let path = registry.db_path(id);
    let device = match SqliteStore::open(&path.to_string_lossy()).await {
        Ok(store) => store,
        Err(e) => {
            state.update(id, |v| v.status = Status::Failed(crate::trf!("Device store could not be opened: {e}", "Device store gagal dibuka: {e}")));
            return None;
        }
    };

    // Made before the bot, so its first "connected" can refill the queue.
    let (queue, outgoing) = unbounded_channel();
    let watching: Arc<Watching> = Arc::default();
    let flags = Arc::new(Flags { watching: watching.clone(), ..Flags::default() });
    let events = (state.clone(), id.to_owned(), chats.clone(), queue.clone(), flags);
    let lifecycle = events.clone();
    // Groups whose subject was already asked for, so it is fetched once.
    let asked: Arc<Mutex<HashSet<String>>> = Arc::default();
    let messages = (state.clone(), id.to_owned(), chats.clone(), asked, watching.clone());
    // Sent while pairing: the name and type the phone lists this device under (#82).
    let shown = registry.device(id);
    let bot = Bot::builder()
        .with_backend(device)
        // warust says when the number is online: while a window is in front
        // (`Command::Active`). The library's own announcement on connect would
        // leave it online around the clock, which also keeps the phone from
        // notifying.
        .with_presence_policy(PresencePolicy::Manual)
        .with_device_props(
            DevicePropsOverride::new()
                // A browser type is listed as "<Browser> (<OS>)": give it the real OS.
                .with_os(if shown.kind.named() { shown.name.as_str() } else { super::registry::this_os() })
                .with_platform_type(platform(shown.kind)),
        )
        .with_event_delivery(EventDelivery::BoundedConcurrent { capacity: EVENT_MAILBOX, max_concurrency: 16 })
        .on_event(move |event, client| {
            let (state, id, chats, queue, flags) = events.clone();
            async move {
                // Those come through their own mailbox, below.
                if !is_lifecycle(event.kind()) {
                    on_event(&state, &id, &chats, &queue, &flags, event, &client).await
                }
            }
        })
        .on_message(move |ctx| {
            let (state, id, chats, asked, watching) = messages.clone();
            async move { on_message(&state, &id, &chats, &asked, &watching, &ctx) }
        })
        .build()
        .await;
    match bot {
        Ok(bot) => {
            // Subscribed before the bot runs, so the first QR is not missed.
            // One worker, in order: a code is never handled after the link
            // that used it.
            let client = bot.client();
            let (handler, subscription) = subscribe_lifecycle(&client, move |event, client| {
                let (state, id, chats, queue, flags) = lifecycle.clone();
                async move { on_event(&state, &id, &chats, &queue, &flags, event, &client).await }
            });
            let handle = bot.spawn();
            tokio::spawn(send_worker(id.to_owned(), client.clone(), state.clone(), chats, outgoing, watching.clone()));
            let (avatars, requests) = unbounded_channel();
            tokio::spawn(super::avatars::worker(client.clone(), state.data_dir.clone(), state.clone(), requests));
            Some(Running { handle, client, queue, avatars, watching, _lifecycle: (handler, subscription), _lock: lock })
        }
        Err(e) => {
            state.update(id, |v| v.status = Status::Failed(crate::trf!("Failed to start: {e}", "Gagal memulai: {e}")));
            None
        }
    }
}

/// What a message shows in the chat list and bubbles. `None` for messages
/// without anything to show (protocol messages, reactions, ...).
fn body(message: &wa::Message) -> Option<String> {
    if let Some(text) = message.text_content() {
        return Some(text.to_owned());
    }
    let base = message.get_base_message();
    let caption = |c: Option<&String>| c.filter(|c| !c.is_empty()).map(|c| format!(" {c}")).unwrap_or_default();
    if let Some(m) = base.image_message.as_option() {
        return Some(format!("[Gambar]{}", caption(m.caption.as_ref())));
    }
    if let Some(m) = base.video_message.as_option() {
        return Some(format!("[Video]{}", caption(m.caption.as_ref())));
    }
    if let Some(m) = base.document_message.as_option() {
        return Some(format!("[Dokumen] {}", m.file_name.clone().unwrap_or_default()));
    }
    if base.audio_message.as_option().is_some() {
        return Some("[Pesan suara]".to_owned());
    }
    if base.sticker_message.as_option().is_some() {
        return Some("[Stiker]".to_owned());
    }
    // With the place's name when it has one (#191), for the chat list.
    if let Some(m) = base.location_message.as_option() {
        let name = m.name.as_deref().map(str::trim).filter(|n| !n.is_empty());
        return Some(name.map_or_else(|| "[Lokasi]".to_owned(), |n| format!("[Lokasi] {n}")));
    }
    if let Some(card) = base.contact_message.as_option() {
        let name = card.display_name.as_deref().map(str::trim).filter(|n| !n.is_empty());
        return Some(name.map_or_else(|| "[Kontak]".to_owned(), |n| format!("[Kontak] {n}")));
    }
    None
}

/// JIDs the message mentions, from the first `ContextInfo` it carries
/// (extended text, or an image, video or document caption).
fn mentions_of(message: &wa::Message) -> Vec<String> {
    message.context_info().map(|c| c.mentioned_jid.clone()).unwrap_or_default()
}

/// The message a reply quotes, from the same `ContextInfo`: its id and what
/// it shows. `None` for a message that quotes nothing we can show.
fn quote_of(message: &wa::Message) -> Option<store::Quote> {
    let context = message.context_info()?;
    let id = context.stanza_id.clone().filter(|id| !id.is_empty())?;
    let text = body(context.quoted_message.as_option()?)?;
    let status = context.remote_jid.as_deref() == Some(store::STATUS_CHAT);
    Some(store::Quote { id, text, status })
}

/// The msg record with what `message` quotes, when it is a reply.
fn with_quote_of(record: Value, message: &wa::Message) -> Value {
    match quote_of(message) {
        Some(quote) => store::with_quote(record, &quote),
        None => record,
    }
}

/// User part of a JID, without device and server: `123:5@lid` -> `123`.
fn user_part(jid: &str) -> &str {
    let user = jid.split('@').next().unwrap_or(jid);
    user.split(':').next().unwrap_or(user)
}

/// This number's user parts: phone number and LID (either may be unknown).
/// Read from the device each time, so it is right before `Connected` too.
fn own_users(client: &Client) -> Vec<String> {
    [client.pn(), client.lid()].into_iter().flatten().map(|j| user_part(&j.to_string()).to_owned()).collect()
}

/// An incoming group message that mentions one of `own` (user parts).
fn mentions_me(group: bool, from_me: bool, mentions: &[String], own: &[String]) -> bool {
    group && !from_me && mentions.iter().any(|m| own.iter().any(|o| !o.is_empty() && o == user_part(m)))
}

/// The pin/unpin a `pinInChatMessage` stands for. The pin lasts for the
/// duration in its context info (7 days when absent), counted from `ts`.
fn pin_record_of(message: &wa::Message, chat: &str, ts: i64) -> Option<Value> {
    use wa::message::pin_in_chat_message::Type;
    let base = message.get_base_message();
    let pin = base.pin_in_chat_message.as_option()?;
    let target = pin.key.as_option()?.id.as_deref()?;
    match pin.r#type {
        Some(Type::PinForAll) => {
            let secs = base
                .message_context_info
                .as_option()
                .and_then(|c| c.message_add_on_duration_in_secs)
                .map_or(0, i64::from);
            Some(store::pin_record(chat, target, ts, store::PinLength::from_secs(secs).secs()))
        }
        Some(Type::UnpinForAll) => Some(store::unpin_record(chat, target)),
        _ => None,
    }
}

/// The id of the message an edit changes, and its new text or caption.
fn edited(message: &wa::Message) -> Option<(String, String)> {
    use wa::message::protocol_message::Type;
    let protocol = message.get_base_message().protocol_message.as_option()?;
    if protocol.r#type != Some(Type::MESSAGE_EDIT) {
        return None;
    }
    let target = protocol.key.as_option()?.id.clone().filter(|id| !id.is_empty())?;
    let new = protocol.edited_message.as_option()?;
    let text = new.text_content().or_else(|| new.get_caption())?.to_owned();
    Some((target, text))
}

/// An edit from the contact or from our phone: the bubble shows the new text.
fn on_edit(state: &Updater, id: &str, chats: &Arc<Mutex<Store>>, chat: &str, target: &str, text: &str) {
    let Some(book) = state.book(id) else { return };
    if !book.chats.iter().flat_map(|c| &c.messages).any(|m| m.id == target) {
        return log::info!("session {id}: edited message {target} is not here");
    }
    state.record(id, chats, &[store::edit_record(target, text)]);
    state.emit(id, "message.edited", json!({ "id": target, "chat": chat, "text": text }));
}

/// A reaction: the id of the message it is on, its emoji (empty when taken
/// back) and when it was made in milliseconds, if the message says (#212).
fn reaction_of(message: &wa::Message) -> Option<(String, String, Option<i64>)> {
    let reaction = message.get_base_message().reaction_message.as_option()?;
    let target = reaction.key.as_option()?.id.clone().filter(|id| !id.is_empty())?;
    Some((target, reaction.text.clone().unwrap_or_default(), reaction.sender_timestamp_ms))
}

/// A reaction from the contact or from our phone: the bubble shows it under
/// it, and the webhook hears of it.
fn on_reaction(state: &Updater, id: &str, chats: &Arc<Mutex<Store>>, ctx: &MessageContext, target: &str, emoji: &str, at: Option<i64>) {
    let source = &ctx.info.source;
    let (chat, sender) = (source.chat.to_string(), source.sender.to_string());
    let ts = at.unwrap_or_else(|| ctx.info.timestamp.timestamp_millis());
    state.record(id, chats, &[store::reaction_record(target, &sender, source.is_from_me, emoji, ts)]);
    state.emit(id, "message.reaction", json!({
        "id": target,
        "chat": chat,
        "from": store::bare(&sender),
        "from_me": source.is_from_me,
        "emoji": emoji,
    }));
}

/// Removes the downloaded file of a message that is being deleted.
fn remove_media_file(state: &Updater, id: &str, msg_id: &str) {
    let file = state.book(id).and_then(|book| book.media_of(msg_id).and_then(|m| m.file.clone()));
    if let Some(file) = file {
        let _ = std::fs::remove_file(file);
    }
}

/// Reads every chat's mute from the phone once (#87). The phone only sends
/// changes, and a number linked before warust read mutes never got the
/// ones already set; replaying the collection that holds them brings each
/// back as a `MuteUpdate`.
fn sync_mutes_once(state: &Updater, id: &str, chats: &Arc<Mutex<Store>>, client: Arc<Client>) {
    // Status mutes (#101) live in the same collection: a number that read
    // chat mutes before warust knew them reads it once more.
    if state.book(id).is_none_or(|book| book.mutes_synced && book.status_mutes_synced) {
        return;
    }
    let (state, id, chats) = (state.clone(), id.to_owned(), chats.clone());
    tokio::spawn(async move {
        match client.resync_app_state_collection(whatsapp_rust::WAPatchName::RegularHigh).await {
            Ok(report) if synced(&id, "mutes", &report, whatsapp_rust::WAPatchName::RegularHigh) => {
                state.record(&id, &chats, &[store::mutes_synced_record(), store::status_mutes_synced_record()])
            }
            Ok(_) => {}
            Err(e) => log::warn!("session {id}: reading mutes from the phone failed: {e}"),
        }
    });
}

/// Reads the phone's saved contacts once (#115), like the mutes: a number
/// linked before warust read them never got the names saved long ago;
/// replaying their collection brings each back as a `ContactUpdate`.
fn sync_contacts_once(state: &Updater, id: &str, chats: &Arc<Mutex<Store>>, client: Arc<Client>) {
    if state.book(id).is_none_or(|book| book.contacts_synced) {
        return;
    }
    let (state, id, chats) = (state.clone(), id.to_owned(), chats.clone());
    tokio::spawn(async move {
        match client.resync_app_state_collection(whatsapp_rust::WAPatchName::CriticalUnblockLow).await {
            Ok(report) if synced(&id, "contacts", &report, whatsapp_rust::WAPatchName::CriticalUnblockLow) => {
                state.record(&id, &chats, &[store::contacts_synced_record()])
            }
            Ok(_) => {}
            Err(e) => log::warn!("session {id}: reading contacts from the phone failed: {e}"),
        }
    });
}

/// Whether a resync really read collection `name` (#169). `Ok` alone does
/// not say so: right after linking, before the phone sent the keys, the
/// report lists it as one to try again, and the mark must wait for that.
fn synced(id: &str, what: &str, report: &whatsapp_rust::AppStateResyncReport, name: whatsapp_rust::WAPatchName) -> bool {
    let done = report.synced.contains(&name);
    if !done {
        log::warn!("session {id}: {what} not read from the phone yet ({report:?}); trying again on the next connect");
    }
    done
}

/// Reads the phone's chat pins once, like the mutes: a number linked
/// before warust read pins never got the ones already set; replaying their
/// collection brings each back as a `PinUpdate`.
fn sync_pins_once(state: &Updater, id: &str, chats: &Arc<Mutex<Store>>, client: Arc<Client>) {
    if state.book(id).is_none_or(|book| book.pins_synced) {
        return;
    }
    let (state, id, chats) = (state.clone(), id.to_owned(), chats.clone());
    tokio::spawn(async move {
        match client.resync_app_state_collection(whatsapp_rust::WAPatchName::RegularLow).await {
            Ok(report) if synced(&id, "chat pins", &report, whatsapp_rust::WAPatchName::RegularLow) => {
                state.record(&id, &chats, &[store::pins_synced_record()])
            }
            Ok(_) => {}
            Err(e) => log::warn!("session {id}: reading chat pins from the phone failed: {e}"),
        }
    });
}

/// The LID ↔ number pairs whatsapp-rust already knows (from pairing, usync
/// and messages) for `lids` the book still shows as LIDs (#192), recorded so
/// their chats, senders and mentions show the person's name.
fn learn_lids(state: &Updater, id: &str, chats: &Arc<Mutex<Store>>, client: Arc<Client>, lids: Vec<String>) {
    if lids.is_empty() {
        return;
    }
    let (state, id, chats) = (state.clone(), id.to_owned(), chats.clone());
    tokio::spawn(async move {
        let mut records = Vec::new();
        for lid in lids {
            let Ok(jid) = lid.parse::<whatsapp_rust::prelude::Jid>() else { continue };
            match client.get_lid_pn_entry(&jid).await {
                Ok(Some(entry)) => records.push(store::lid_record(&lid, &format!("{}@s.whatsapp.net", entry.phone_number))),
                Ok(None) => {}
                Err(e) => log::debug!("session {id}: no number for a LID: {e}"),
            }
        }
        state.record(&id, &chats, &records);
    });
}

/// This account's LID ↔ number pair and its push name (#192), when the book
/// does not have them yet.
fn own_records(book: Option<&Book>, client: &Client) -> Vec<Value> {
    let Some(pn) = client.pn().map(|jid| store::bare(&jid.to_string())) else { return Vec::new() };
    let mut records = Vec::new();
    if let Some(lid) = client.lid().map(|jid| store::bare(&jid.to_string())) {
        if book.is_none_or(|b| b.normalize(&lid) != pn) {
            records.push(store::lid_record(&lid, &pn));
        }
    }
    let name = client.push_name();
    let name = name.trim();
    if !store::blank_name(name) && book.is_none_or(|b| b.name_of(&pn) != Some(name)) {
        records.push(store::push_record(&pn, name));
    }
    records
}

/// The LIDs of a message (its 1:1 chat, sender and mentions) that `book`
/// does not know a number for yet (#192).
fn unknown_lids<'a>(book: Option<&Book>, jids: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for jid in jids {
        let jid = store::bare(jid);
        let known = book.is_some_and(|b| b.normalize(&jid) != jid);
        if jid.ends_with("@lid") && !known && !out.contains(&jid) {
            out.push(jid);
        }
    }
    out
}

/// Asks WhatsApp for the verified business name of 1:1 chats that show only
/// a number (#195): a business that sends no push name gets its name before
/// its next message. Its level (the official badge) comes with a message.
fn fetch_business_names(state: &Updater, id: &str, chats: &Arc<Mutex<Store>>, client: Arc<Client>) {
    let Some(book) = state.book(id) else { return };
    let unnamed: Vec<whatsapp_rust::prelude::Jid> = book
        .chats
        .iter()
        .filter(|c| c.jid.ends_with("@s.whatsapp.net") && book.name_of(&c.jid).is_none())
        .take(200)
        .filter_map(|c| c.jid.parse().ok())
        .collect();
    if unnamed.is_empty() {
        return;
    }
    let (state, id, chats) = (state.clone(), id.to_owned(), chats.clone());
    tokio::spawn(async move {
        let mut records = Vec::new();
        for batch in unnamed.chunks(50) {
            match client.contacts().get_user_info(batch).await {
                Ok(found) => {
                    for (jid, info) in found {
                        let name = info.verified_name.as_ref().and_then(|v| v.name.as_deref()).map(str::trim).filter(|n| !store::blank_name(n));
                        if let Some(name) = name {
                            records.push(store::biz_record(&store::bare(&jid.to_string()), name, None));
                        }
                    }
                }
                Err(e) => log::warn!("session {id}: asking for business names failed: {e}"),
            }
        }
        state.record(&id, &chats, &records);
    });
}

/// A contact saved on the phone (#115): the LID ↔ number pair it carries
/// first, then its name under every JID it goes by, so the chat finds it
/// whichever one it uses.
fn contact_records(jid: &str, action: &wa::sync_action_value::ContactAction) -> Vec<Value> {
    let name = [&action.full_name, &action.first_name].into_iter().flatten().map(|n| n.trim()).find(|n| !n.is_empty());
    let mut records = Vec::new();
    if let (Some(lid), Some(pn)) = (&action.lid_jid, &action.pn_jid) {
        records.push(store::lid_record(lid, pn));
    }
    if let Some(name) = name {
        for jid in std::iter::once(jid).chain(action.pn_jid.as_deref()).chain(action.lid_jid.as_deref()) {
            records.push(store::name_record(jid, name));
        }
    }
    records
}

/// The id of the message a "delete for everyone" takes back.
fn revoked(message: &wa::Message) -> Option<String> {
    use wa::message::protocol_message::Type;
    let protocol = message.get_base_message().protocol_message.as_option()?;
    if protocol.r#type != Some(Type::REVOKE) {
        return None;
    }
    protocol.key.as_option()?.id.clone().filter(|id| !id.is_empty())
}

/// A message deleted for everyone: its downloaded file goes, the bubble
/// stays as "This message was deleted", and the webhook hears of it.
fn on_revoke(state: &Updater, id: &str, chats: &Arc<Mutex<Store>>, chat: &str, target: &str) {
    let Some(book) = state.book(id) else { return };
    if !book.chats.iter().flat_map(|c| &c.messages).any(|m| m.id == target) {
        return log::info!("session {id}: deleted message {target} is not here");
    }
    remove_media_file(state, id, target);
    state.record(id, chats, &[store::deleted_record(target)]);
    state.emit(id, "message.deleted", json!({ "id": target, "chat": chat }));
}

/// Background and text colour of a text status.
fn status_colors(message: &wa::Message) -> (Option<u32>, Option<u32>) {
    match message.get_base_message().extended_text_message.as_option() {
        Some(m) => (m.background_argb, m.text_argb),
        None => (None, None),
    }
}

/// The file of a message as the webhook tells of it, from its stored record.
fn media_summary(media: &Value) -> Value {
    json!({
        "kind": media.get("k"),
        "name": media.get("name"),
        "mime": media.get("mime"),
        "size": media.get("size"),
        "width": media.get("w"),
        "height": media.get("h"),
    })
}

/// A status update: stored apart from the chats, sent to the webhook.
fn on_status(state: &Updater, id: &str, chats: &Arc<Mutex<Store>>, ctx: &MessageContext) {
    let source = &ctx.info.source;
    // Revokes, reactions and other protocol messages have nothing to show.
    let Some(text) = body(&ctx.message) else {
        return;
    };
    let msg_id = ctx.info.id.to_string();
    let sender = source.sender.to_string();
    let mut records = Vec::new();
    let push_name = ctx.info.push_name.to_string();
    if !source.is_from_me && !push_name.is_empty() {
        records.push(store::push_record(&store::bare(&sender), &push_name));
    }
    let media = media::describe(&ctx.message, &media::dir(&state.data_dir, id), &msg_id);
    let summary = media.as_ref().map(media_summary);
    let status = if source.is_from_me { Delivery::Sent } else { Delivery::Received };
    let ts = ctx.info.timestamp.timestamp();
    let record = store::msg_record(store::STATUS_CHAT, &msg_id, source.is_from_me, &sender, &text, ts, &status, false);
    let (background, color) = status_colors(&ctx.message);
    records.push(store::with_colors(store::with_media(record, media), background, color));
    state.record(id, chats, &records);
    if !source.is_from_me {
        state.emit(id, "status.received", json!({
            "id": msg_id,
            "from": store::bare(&sender),
            "push_name": (!push_name.is_empty()).then_some(&push_name),
            "text": text,
            "timestamp": ts,
            "media": summary,
        }));
    }
}

/// A message as the webhook tells of it.
struct Heard<'a> {
    id: &'a str,
    chat: &'a str,
    /// Bare JID of who wrote it.
    from: &'a str,
    /// The number a LID-addressed private chat came with: the sender's, or
    /// the recipient's for a message of our own.
    alt: Option<&'a str>,
    from_me: bool,
    is_group: bool,
    push_name: &'a str,
    text: &'a str,
    timestamp: i64,
    media: &'a Option<Value>,
}

/// The webhook event of a message: `message.received`, or `message.sent` for
/// one this number wrote on the phone or another linked device. None for an
/// own message that is `known` already: warust sent that one itself and tells
/// of it with `message.status`.
fn message_event(book: Option<&Book>, heard: &Heard, known: bool) -> Option<(&'static str, Value)> {
    if heard.from_me && known {
        return None;
    }
    // In a private chat the chat is the other side, whoever wrote.
    let phone = if heard.is_group { None } else { store::chat_phone(book, heard.chat, heard.alt) };
    let data = json!({
        "id": heard.id,
        "chat": heard.chat,
        "from": heard.from,
        "phone": phone,
        "push_name": (!heard.push_name.is_empty()).then_some(heard.push_name),
        "is_group": heard.is_group,
        "text": heard.text,
        "timestamp": heard.timestamp,
        "media": heard.media,
    });
    Some((if heard.from_me { "message.sent" } else { "message.received" }, data))
}

/// The number of the private chat a delivery or read receipt belongs to.
fn receipt_phone(book: Option<&Book>, source: &whatsapp_rust::wacore::types::message::MessageSource) -> Option<String> {
    if source.is_group || source.chat.is_group() {
        return None;
    }
    let chat = source.chat.to_string();
    // The receipt comes from the other side, so its alternate JID is theirs.
    let alt = source.sender_alt.as_ref().filter(|_| !source.is_from_me).map(|pn| pn.to_string());
    store::chat_phone(book, &chat, alt.as_deref())
}

fn on_message(
    state: &Updater,
    id: &str,
    chats: &Arc<Mutex<Store>>,
    asked: &Mutex<HashSet<String>>,
    watching: &Watching,
    ctx: &MessageContext,
) {
    let source = &ctx.info.source;
    let chat = source.chat.to_string();
    if chat == store::STATUS_CHAT {
        on_status(state, id, chats, ctx);
        return;
    }
    if chat.starts_with("status@") {
        return;
    }
    // A message from the contact ends their typing.
    if !source.is_from_me {
        if let Some(book) = state.book(id) {
            state.set_typing(id, &book.normalize(&chat), None);
            if !source.is_group {
                let alt = source.sender_alt.as_ref().map(|pn| pn.to_string());
                tell_typing(state, id, &book, watching, &chat, alt.as_deref(), None);
            }
        }
    }
    // A pin or unpin (from the phone or the contact) updates the chat's pins;
    // it has no bubble of its own.
    if let Some(record) = pin_record_of(&ctx.message, &chat, ctx.info.timestamp.timestamp()) {
        state.record(id, chats, &[record]);
        return;
    }
    if let Some(target) = revoked(&ctx.message) {
        on_revoke(state, id, chats, &chat, &target);
        return;
    }
    if let Some((target, text)) = edited(&ctx.message) {
        on_edit(state, id, chats, &chat, &target, &text);
        return;
    }
    if let Some((target, emoji, at)) = reaction_of(&ctx.message) {
        on_reaction(state, id, chats, ctx, &target, &emoji, at);
        return;
    }
    let Some(text) = body(&ctx.message) else {
        return;
    };
    let mut records: Vec<Value> = Vec::new();
    // A 1:1 chat addressed by LID tells us the phone number too.
    let alt = if source.is_from_me { &source.recipient_alt } else { &source.sender_alt };
    let alt = alt.as_ref().filter(|_| !source.is_group).map(|pn| pn.to_string());
    if let (true, Some(pn)) = (chat.ends_with("@lid"), &alt) {
        records.push(store::lid_record(&chat, pn));
    }
    let push_name = ctx.info.push_name.to_string();
    if !source.is_from_me && !push_name.is_empty() {
        records.push(store::push_record(&store::bare(&source.sender.to_string()), &push_name));
    }
    // A business account's verified name and level (#195), when it changed.
    let verified = ctx.info.verified_name.as_ref().and_then(|v| v.name.as_deref()).map(str::trim).filter(|n| !store::blank_name(n));
    if let (false, Some(name)) = (source.is_from_me, verified) {
        let (jid, level) = (store::bare(&source.sender.to_string()), ctx.info.verified_level.as_deref());
        if state.book(id).is_none_or(|b| b.biz_of(&jid) != Some((name, level))) {
            records.push(store::biz_record(&jid, name, level));
        }
    }
    if source.is_group && state.book(id).is_some_and(|b| b.name_of(&chat).is_none()) {
        let first_time = asked.lock().map(|mut a| a.insert(chat.clone())).unwrap_or(false);
        if first_time {
            fetch_group_name(state, id, chats, ctx.client.clone(), source.chat.clone());
        }
    }
    let status = if source.is_from_me { Delivery::Sent } else { Delivery::Received };
    let msg_id = ctx.info.id.to_string();
    // Sent through warust (or delivered twice) when the book has it already.
    let known = source.is_from_me && state.book(id).is_some_and(|b| b.holds(&chat, &msg_id));
    let media = media::describe(&ctx.message, &media::dir(&state.data_dir, id), &msg_id);
    let record = store::msg_record(
        &chat,
        &msg_id,
        source.is_from_me,
        &source.sender.to_string(),
        &text,
        ctx.info.timestamp.timestamp(),
        &status,
        !source.is_from_me,
    );
    let summary = media.as_ref().map(media_summary);
    let mentions = mentions_of(&ctx.message);
    let mentioned = mentions_me(source.is_group, source.is_from_me, &mentions, &own_users(&ctx.client));
    let record = store::with_mentions(record, &mentions, mentioned);
    let record = store::with_forwarded(record, ctx.message.is_forwarded());
    let record = with_quote_of(record, &ctx.message);
    let record = store::with_link(record, link::describe(&ctx.message, &media::dir(&state.data_dir, id), &msg_id));
    records.push(store::with_media(record, media));
    state.record(id, chats, &records);
    let sender = source.sender.to_string();
    let lids = unknown_lids(state.book(id).as_deref(), [chat.as_str(), sender.as_str()].into_iter().chain(mentions.iter().map(String::as_str)));
    learn_lids(state, id, chats, ctx.client.clone(), lids);
    let heard = Heard {
        id: &msg_id,
        chat: &chat,
        from: &store::bare(&sender),
        alt: alt.as_deref(),
        from_me: source.is_from_me,
        is_group: source.is_group,
        push_name: &push_name,
        text: &text,
        timestamp: ctx.info.timestamp.timestamp(),
        media: &summary,
    };
    if let Some((event, data)) = message_event(state.book(id).as_deref(), &heard, known) {
        state.emit(id, event, data);
    }
    if !source.is_from_me {
        let kind = summary.as_ref().and_then(|m| m["kind"].as_str()).unwrap_or("text").to_owned();
        let caption = if kind != "text" && text.starts_with('[') {
            text.split_once(']').map(|(_, rest)| rest.trim().to_owned()).unwrap_or_default()
        } else {
            text.clone()
        };
        let book = state.book(id);
        let sender = store::bare(&source.sender.to_string());
        let name = book
            .as_ref()
            .and_then(|b| b.name_of(&sender).map(str::to_owned))
            .unwrap_or_else(|| push_name.clone());
        let own_number = state.own_number(id).unwrap_or_default();
        super::webhook::fire_rules(state, &super::rules::Incoming {
            session: id.to_owned(),
            own_number,
            id: msg_id.clone(),
            chat: chat.clone(),
            sender_jid: sender,
            sender_name: name,
            text: caption,
            kind,
            is_group: source.is_group,
            timestamp: ctx.info.timestamp.timestamp(),
        });
        if let Some(book) = &book {
            let shown = book.with_mention_names(&text, &mentions);
            super::notify::incoming(state, id, book, &chat, &store::bare(&source.sender.to_string()), &push_name, &shown, source.is_group, mentioned);
        }
    }
    if !source.is_from_me {
        state.update(id, |v| {
            let now = Instant::now();
            v.incoming.push(now);
            v.last_activity = Some(now);
        });
    }
}

async fn on_event(
    state: &Updater,
    id: &str,
    chats: &Arc<Mutex<Store>>,
    queue: &UnboundedSender<Outgoing>,
    flags: &Flags,
    event: Arc<Event>,
    client: &Arc<Client>,
) {
    use std::sync::atomic::Ordering::Relaxed;
    match &*event {
        // A code that comes after the phone accepted the link is of no use and
        // would only make the number look unlinked again.
        Event::PairingQrCode(_) | Event::PairingCode(_) if flags.paired.load(Relaxed) => {}
        Event::PairingQrCode(qr) => state.update(id, |v| {
            v.status = Status::Pairing;
            v.qr = Some((qr.code.clone(), Instant::now() + qr.timeout));
        }),
        Event::PairingCode(code) => state.update(id, |v| {
            v.status = Status::Pairing;
            v.pair_code = Some(code.code.clone());
        }),
        // The phone took the code. `Connected` follows after a reconnect; until
        // then the number is still pairing, with nothing left to scan.
        Event::PairSuccess(_) => {
            flags.paired.store(true, Relaxed);
            state.update(id, |v| {
                v.qr = None;
                v.pair_code = None;
            });
        }
        Event::PairingQrCodesExhausted(_) => state.update(id, |v| {
            v.qr = None;
            v.status = Status::Failed(tr("QR expired, link again", "QR kedaluwarsa, tautkan ulang").to_owned());
        }),
        Event::PairingCodeError(e) => state.update(id, |v| {
            v.pair_code = None;
            v.status = Status::Failed(crate::trf!("Pairing code failed: {e:?}", "Kode pairing gagal: {e:?}"));
        }),
        Event::Connected(_) => {
            let online = state.online_wanted();
            if online {
                // A new connection knows nothing of what was asked on the
                // last one: the open chats' presence is asked again.
                match client.presence().set_available().await {
                    Ok(()) => state.presence_ready(),
                    Err(e) => log::debug!("session {id}: presence not sent: {e}"),
                }
            }
            // The same goes for the chats an API client watches.
            let acts = flags.watching.reconnected(Instant::now(), online);
            if !acts.is_empty() {
                let (id, client, state, watching) = (id.to_owned(), client.clone(), state.clone(), flags.watching.clone());
                tokio::spawn(async move { carry_out(&id, &client, &state, &watching, acts).await });
            }
            fetch_group_names(state, id, chats, client.clone());
            sync_mutes_once(state, id, chats, client.clone());
            sync_contacts_once(state, id, chats, client.clone());
            sync_pins_once(state, id, chats, client.clone());
            fetch_business_names(state, id, chats, client.clone());
            // Our own LID and push name (#192), so a mention of this account
            // shows our name; then every LID still shown as a LID.
            let book = state.book(id);
            state.record(id, chats, &own_records(book.as_deref(), client));
            let book = state.book(id);
            let lids = book.as_deref().map(Book::lids).unwrap_or_default();
            let lids = unknown_lids(book.as_deref(), lids.iter().map(String::as_str));
            learn_lids(state, id, chats, client.clone(), lids);
            let phone = client.pn().map(|jid| mask_phone(&jid.to_string()));
            let own_number = client.pn().map(|jid| store::bare(&jid.to_string()).split('@').next().unwrap_or_default().to_owned());
            let own_lid = client.lid().map(|jid| user_part(&jid.to_string()).to_owned());
            state.update(id, |v| {
                v.status = Status::Connected;
                v.qr = None;
                v.pair_code = None;
                v.last_activity = Some(Instant::now());
                if phone.is_some() {
                    v.phone = phone;
                    v.own_number = own_number;
                }
                if own_lid.is_some() {
                    v.own_lid = own_lid;
                }
            });
            // Once per start: what was still queued when the app closed.
            if !flags.restored.swap(true, Relaxed) {
                restore_queue(id, queue, state, chats);
            }
        }
        Event::Disconnected(_) => {
            state.clear_presence(Some(id));
            state.update(id, |v| {
                if v.status == Status::Connected {
                    v.status = Status::Reconnecting;
                }
            });
        }
        Event::Presence(update) => {
            let Some(book) = state.book(id) else {
                return;
            };
            let chat = book.normalize(&store::bare(&update.from.to_string()));
            let presence = super::Presence { online: update.status == PresenceStatus::Available, last_seen: update.last_seen.map(|at| at.timestamp()) };
            state.set_presence(id, &chat, presence);
        }
        Event::ChatPresence(update) => {
            let chat = update.source.chat.to_string();
            if chat.starts_with("status@") {
                return;
            }
            let Some(book) = state.book(id) else {
                return;
            };
            let typing = match update.state {
                ChatActivity::Idle => None,
                activity => Some(super::Typing {
                    who: update.source.is_group.then(|| book.normalize(&update.source.sender.to_string())),
                    recording: activity == ChatActivity::RecordingAudio,
                    since: Instant::now(),
                }),
            };
            state.set_typing(id, &book.normalize(&chat), typing);
            if !update.source.is_group {
                let activity = match update.state {
                    ChatActivity::Idle => Activity::Paused,
                    ChatActivity::RecordingAudio => Activity::Recording,
                    _ => Activity::Typing,
                };
                let alt = update.source.sender_alt.as_ref().map(|pn| pn.to_string());
                tell_typing(state, id, &book, &flags.watching, &chat, alt.as_deref(), Some(activity));
            }
        }
        Event::IncomingCall(call) => super::call::on_incoming(state, id, client, chats, call),
        Event::MissedCall(missed) => super::call::on_missed(state, id, chats, missed),
        Event::CallEndedElsewhere(ended) => super::call::on_elsewhere(state, ended),
        Event::LoggedOut(_) => {
            // A number linked again on this run shows its codes again.
            flags.paired.store(false, Relaxed);
            state.update(id, |v| v.status = Status::LoggedOut)
        }
        Event::StreamReplaced(_) => state.update(id, |v| v.status = Status::Replaced),
        Event::TemporaryBan(ban) => {
            log::error!("session {id}: temporary ban {ban:?}");
            state.update(id, |v| v.status = Status::Banned(format!("{:?}", ban.code)));
        }
        Event::ConnectFailure(f) => {
            log::warn!("session {id}: connect failure {f:?}");
            state.update(id, |v| v.status = Status::Failed(format!("{:?}", f.reason)));
        }
        Event::Receipt(receipt) => {
            // Read on the phone or another linked device (#8): opening a chat
            // there sends these, not a mark-as-read.
            if matches!(receipt.r#type, ReceiptType::ReadSelf | ReceiptType::PlayedSelf) {
                let chat = receipt.source.chat.to_string();
                let ids: Vec<String> = receipt.message_ids.iter().map(|m| m.to_string()).collect();
                let records: Vec<Value> = if chat == store::STATUS_CHAT {
                    ids.iter().map(|m| store::status_seen_record(m)).collect()
                } else {
                    vec![store::read_to_record(&chat, &ids)]
                };
                state.record(id, chats, &records);
                return;
            }
            let status = match receipt.r#type {
                ReceiptType::Delivered => Delivery::Delivered,
                ReceiptType::Read | ReceiptType::Played => Delivery::Read,
                _ => return,
            };
            let records: Vec<Value> = receipt
                .message_ids
                .iter()
                .map(|m| store::status_record(&m.to_string(), &status))
                .collect();
            state.record(id, chats, &records);
            let phone = receipt_phone(state.book(id).as_deref(), &receipt.source);
            for m in &receipt.message_ids {
                state.emit(id, "message.status", json!({ "id": m.to_string(), "status": status.code(), "phone": phone }));
            }
        }
        // Muted or unmuted on the phone (#87): `-1` (or no end) is always,
        // else the end in milliseconds.
        Event::MuteUpdate(update) => {
            let until = update.action.muted.unwrap_or(true).then(|| match update.action.mute_end_timestamp {
                Some(end) if end > 0 => end / 1000,
                _ => i64::MAX,
            });
            state.record(id, chats, &[store::mute_record(&update.jid.to_string(), until)]);
        }
        // Saved, renamed or deleted in the phone's address book (#115).
        Event::ContactUpdate(update) => {
            state.record(id, chats, &contact_records(&update.jid.to_string(), &update.action));
        }
        Event::ContactRemoved(update) => {
            state.record(id, chats, &[store::unname_record(&update.jid.to_string())]);
        }
        // A contact's status updates muted or unmuted on the phone (#101).
        Event::UserStatusMuteUpdate(update) => {
            state.record(id, chats, &[store::status_mute_record(&update.jid.to_string(), update.muted)]);
        }
        // A chat pinned or unpinned on the phone.
        Event::PinUpdate(update) => {
            let at = update.action.pinned.unwrap_or(true).then(|| update.timestamp.timestamp());
            state.record(id, chats, &[store::chat_pin_record(&update.jid.to_string(), at)]);
        }
        Event::ArchiveUpdate(update) => {
            let archived = update.action.archived.unwrap_or(true);
            state.record(id, chats, &[store::archive_record(&update.jid.to_string(), archived)]);
        }
        Event::MarkChatAsReadUpdate(update) => {
            let record = if update.action.read.unwrap_or(true) {
                store::seen_record(&update.jid.to_string())
            } else {
                store::unread_record(&update.jid.to_string())
            };
            state.record(id, chats, &[record]);
        }
        Event::HistorySync(lazy) => {
            let compressed = lazy.compressed_bytes().clone();
            // Decompressing and decoding can take a while; keep it off the event loop.
            let media_dir = media::dir(&state.data_dir, id);
            let own = own_users(client);
            let now = unix_secs();
            let records = tokio::task::spawn_blocking(move || history_records(&compressed, &media_dir, &own, now)).await;
            match records {
                Ok(Ok(records)) => {
                    log::info!("session {id}: stored {} history records", records.len());
                    state.record(id, chats, &records);
                }
                Ok(Err(e)) => log::warn!("session {id}: history chunk unreadable: {e}"),
                Err(e) => log::warn!("session {id}: history worker failed: {e}"),
            }
        }
        _ => {}
    }
}

/// Subjects of every group this number is in; asked once per connection.
fn fetch_group_names(state: &Updater, id: &str, chats: &Arc<Mutex<Store>>, client: Arc<Client>) {
    let (state, id, chats) = (state.clone(), id.to_owned(), chats.clone());
    tokio::spawn(async move {
        match client.groups().list_participating().await {
            Ok(groups) => {
                let records: Vec<Value> = groups
                    .iter()
                    .filter_map(|g| Some(store::name_record(&g.id.to_string(), g.subject.as_ref()?)))
                    .collect();
                state.record(&id, &chats, &records);
            }
            Err(e) => log::warn!("session {id}: group list failed: {e:?}"),
        }
    });
}

/// Subject of a group seen for the first time.
fn fetch_group_name(state: &Updater, id: &str, chats: &Arc<Mutex<Store>>, client: Arc<Client>, group: Jid) {
    let (state, id, chats) = (state.clone(), id.to_owned(), chats.clone());
    tokio::spawn(async move {
        match client.groups().fetch_metadata(&group).await {
            Ok(meta) => {
                if let Some(subject) = meta.subject {
                    state.record(&id, &chats, &[store::name_record(&group.to_string(), &subject)]);
                }
            }
            Err(e) => log::warn!("session {id}: group metadata failed: {e:?}"),
        }
    });
}

/// Mentions in history older than this are not "waiting for a reply".
const HISTORY_MENTION_WINDOW: i64 = 24 * 3600;

/// Whether a history message counts as a pending mention of us: a live
/// mention, and recent enough that a reply is still expected.
fn history_mentions_me(group: bool, from_me: bool, mentions: &[String], own: &[String], ts: i64, now: i64) -> bool {
    now - ts <= HISTORY_MENTION_WINDOW && mentions_me(group, from_me, mentions, own)
}

/// Turns one history-sync chunk into chat records: LID mappings, push names,
/// then conversations (their own names win over push names).
fn history_records(compressed: &[u8], media_dir: &Path, own: &[String], now: i64) -> Result<Vec<Value>, String> {
    let mut stream = HistorySyncStream::new(compressed, MAX_DECOMPRESSED);
    let mut conversations = Vec::new();
    while let Some(conversation) = stream.next_conversation().map_err(|e| e.to_string())? {
        conversations.push(conversation);
    }
    let remainder = stream.remainder().map_err(|e| e.to_string())?;
    let mut records = Vec::new();
    for m in &remainder.phone_number_to_lid_mappings {
        if let (Some(lid), Some(pn)) = (&m.lid_jid, &m.pn_jid) {
            records.push(store::lid_record(lid, pn));
        }
    }
    for p in &remainder.pushnames {
        if let (Some(jid), Some(name)) = (&p.id, &p.pushname) {
            records.push(store::push_record(jid, name));
        }
    }
    for conversation in conversations {
        let chat = conversation.id.clone();
        if chat.starts_with("status@") && chat != store::STATUS_CHAT {
            continue;
        }
        if let Some(name) = conversation.name.as_ref().filter(|n| !n.is_empty()) {
            records.push(store::name_record(&chat, name));
        }
        if let Some(at) = conversation.pinned.filter(|&at| at > 0) {
            records.push(store::chat_pin_record(&chat, Some(i64::from(at))));
        }
        let mut businesses: HashSet<String> = HashSet::new();
        for entry in &conversation.messages {
            let Some(info) = entry.message.as_option() else { continue };
            let Some(key) = info.key.as_option() else { continue };
            let Some(msg_id) = key.id.as_ref().filter(|i| !i.is_empty()) else { continue };
            let Some(message) = info.message.as_option() else { continue };
            let from_me = key.from_me.unwrap_or(false);
            let sender = key
                .participant
                .clone()
                .or_else(|| info.participant.clone())
                .unwrap_or_else(|| chat.clone());
            // A reaction kept as a message of its own (#212).
            if let Some((target, emoji, at)) = reaction_of(message) {
                let ts = at.unwrap_or_else(|| info.message_timestamp.unwrap_or(0) as i64 * 1000);
                records.push(store::reaction_record(&target, &sender, from_me, &emoji, ts));
                continue;
            }
            let Some(text) = body(message) else { continue };
            let status = if from_me { Delivery::Sent } else { Delivery::Received };
            let ts = info.message_timestamp.unwrap_or(0) as i64;
            let record = store::msg_record(&chat, msg_id, from_me, &sender, &text, ts, &status, false);
            let mentions = mentions_of(message);
            let record = store::with_mentions(record, &mentions, history_mentions_me(chat.ends_with("@g.us"), from_me, &mentions, own, ts, now));
            let record = store::with_media(record, media::describe(message, media_dir, msg_id));
            let record = store::with_link(record, link::describe(message, media_dir, msg_id));
            let record = store::with_forwarded(record, message.is_forwarded());
            let record = with_quote_of(record, message);
            let (background, color) = status_colors(message);
            records.push(store::with_colors(record, background, color));
            // The reactions on it, as the phone keeps them (#212).
            for reaction in &info.reactions {
                let Some(by) = reaction.key.as_option() else { continue };
                let by_me = by.from_me.unwrap_or(false);
                let who = by.participant.clone().or_else(|| by.remote_jid.clone()).unwrap_or_else(|| chat.clone());
                let ts = reaction.sender_timestamp_ms.unwrap_or(0);
                records.push(store::reaction_record(msg_id, &who, by_me, reaction.text.as_deref().unwrap_or_default(), ts));
            }
            // A business account's verified name (#195); its level comes live.
            if let (false, Some(name)) = (from_me, info.verified_biz_name.as_deref().map(str::trim).filter(|n| !store::blank_name(n)))
                && businesses.insert(store::bare(&sender))
            {
                records.push(store::biz_record(&store::bare(&sender), name, None));
            }
        }
    }
    Ok(records)
}

/// Sends queued messages one by one with the anti-ban gap between them.
async fn send_worker(
    id: String,
    client: Arc<Client>,
    state: Updater,
    chats: Arc<Mutex<Store>>,
    mut outgoing: UnboundedReceiver<Outgoing>,
    watching: Arc<Watching>,
) {
    let mut last: Option<Instant> = None;
    // Online since a human-like send, until this quiet deadline (#208).
    let mut online_until: Option<Instant> = None;
    loop {
        let message = match online_until {
            None => outgoing.recv().await,
            Some(at) => tokio::select! {
                message = outgoing.recv() => message,
                _ = tokio::time::sleep_until(tokio::time::Instant::from_std(at)) => {
                    online_until = None;
                    // A warust window in front keeps the number online, and
                    // so does a chat an API client still watches.
                    if watching.sending_over(Instant::now(), state.online_wanted()) {
                        carry_out(&id, &client, &state, &watching, vec![Act::Unavailable]).await;
                    }
                    continue;
                }
            },
        };
        let Some(message) = message else { break };
        // Anti-ban pacing: a minimum gap per number plus random jitter,
        // both from the settings.
        if let Some(last) = last {
            let sending = state.settings().sending.clone();
            let jitter_ms = sending.jitter().as_millis().max(1);
            let gap = sending.gap() + Duration::from_millis((unix_nanos() % jitter_ms) as u64);
            if last.elapsed() < gap {
                tokio::time::sleep(gap - last.elapsed()).await;
            }
        }
        let message = match message {
            Outgoing { body: Body::Pin { target, length }, .. } => {
                send_pin(&id, &client, &state, &chats, target, length).await;
                last = Some(Instant::now());
                continue;
            }
            Outgoing { body: Body::Delete { target, everyone }, .. } => {
                send_delete(&id, &client, &state, &chats, target, everyone).await;
                last = Some(Instant::now());
                continue;
            }
            Outgoing { body: Body::React { target, emoji }, .. } => {
                send_reaction(&id, &client, &state, &chats, target, emoji).await;
                last = Some(Instant::now());
                continue;
            }
            Outgoing { body: Body::Edit { target, text }, .. } => {
                send_edit(&id, &client, &state, &chats, target, text).await;
                last = Some(Instant::now());
                continue;
            }
            other => other,
        };
        if message.human
            && state.settings().sending.human
            && let Ok(jid) = message.chat.parse::<Jid>()
            && act_human(&id, &client, &state, &jid, &message.chat, &message.body, online_until.is_some() || watching.watching(Instant::now())).await
        {
            let until = Instant::now() + Duration::from_secs(pick(ONLINE_AFTER_SECS.0, ONLINE_AFTER_SECS.1));
            watching.sending_until(until);
            online_until = Some(until);
        }
        let outcome: Result<String, String> = match message.chat.parse::<Jid>() {
            Err(e) => Err(crate::trf!("Invalid JID: {e:?}", "JID tidak valid: {e:?}")),
            Ok(jid) => match prepare(&client, &jid, message.body).await {
                Err(e) => {
                    log::warn!("session {id}: file not sent: {e}");
                    Err(e)
                }
                Ok(mut prepared) => {
                    // Its link preview, as recorded when it was queued (#203).
                    if let Some(preview) = queued_link(&state, &id, &message.local_id) {
                        link::apply(&mut prepared, &preview);
                    }
                    match client.send_message(&jid, prepared).await {
                        Ok(result) => Ok(result.message_id.to_string()),
                        Err(e) => {
                            log::warn!("session {id}: send failed: {e}");
                            Err(e.to_string())
                        }
                    }
                }
            },
        };
        let records = match &outcome {
            Ok(real_id) => {
                state.update(&id, |v| v.sent.push(Instant::now()));
                vec![
                    store::rekey_record(&message.local_id, real_id),
                    store::status_record(real_id, &Delivery::Sent),
                ]
            }
            Err(e) => vec![store::status_record(&message.local_id, &Delivery::Failed(e.clone()))],
        };
        state.record(&id, &chats, &records);
        let (msg_id, status, error) = match &outcome {
            Ok(real_id) => (real_id.as_str(), "sent", None),
            Err(e) => (message.local_id.as_str(), "failed", Some(e.as_str())),
        };
        let phone = store::chat_phone(state.book(&id).as_deref(), &message.chat, None);
        state.emit(&id, "message.status", json!({
            "id": msg_id,
            "local_id": message.local_id,
            "chat": message.chat,
            "phone": phone,
            "status": status,
            "error": error,
        }));
        state.update(&id, |v| v.queue = v.queue.saturating_sub(1));
        last = Some(Instant::now());
    }
}

/// Typing speed in tenths of a character per second, picked per message.
const TYPING_SPEED: (u64, u64) = (30, 60);
/// Typing never shows shorter or longer than this (ms); WhatsApp drops the
/// dots after about 25 seconds without a new one.
const TYPING_MS: (u64, u64) = (1_500, 25_000);
/// "Typing" is sent again this often while it lasts.
const COMPOSE_REFRESH: Duration = Duration::from_secs(10);
/// A text longer than this gets a short pause halfway, as people do.
const LONG_TEXT: usize = 80;
/// How long a number stays online after a human-like send (s).
const ONLINE_AFTER_SECS: (u64, u64) = (30, 90);

/// A random number in `lo..=hi`, from the OS's random source.
fn pick(lo: u64, hi: u64) -> u64 {
    if hi <= lo {
        return lo;
    }
    let random = getrandom::u64().unwrap_or_else(|_| unix_nanos() as u64);
    lo + random % (hi - lo + 1)
}

async fn wait_ms(lo: u64, hi: u64) {
    tokio::time::sleep(Duration::from_millis(pick(lo, hi))).await;
}

/// What a person types for this message: a text, a caption, a status
/// comment. `None` for what is picked rather than typed (a file without a
/// caption, a sticker, a contact, a forward).
fn typed_text(body: &Body) -> Option<&str> {
    match body {
        Body::Text(text) | Body::Mention { text, .. } | Body::Reply { text, .. } | Body::StatusReply { text, .. } => Some(text),
        Body::File { caption, .. } if !caption.trim().is_empty() => Some(caption),
        _ => None,
    }
}

/// How long typing `chars` characters takes at `speed` tenths of a
/// character per second.
fn typing_time(chars: usize, speed: u64) -> Duration {
    let ms = chars as u64 * 10_000 / speed.max(1);
    Duration::from_millis(ms.clamp(TYPING_MS.0, TYPING_MS.1))
}

/// How long reading an incoming text of `chars` characters takes.
fn reading_time(chars: usize) -> Duration {
    Duration::from_millis((800 + chars as u64 * 40).min(4_000))
}

/// Sends what a change of the watched chats asks for (`watch::Act`), in
/// order and one batch at a time per number. Chats are asked for only once
/// "online" is out: asked earlier, WhatsApp does not answer.
async fn carry_out(id: &str, client: &Client, state: &Updater, watching: &Watching, acts: Vec<Act>) {
    let _one = watching.talking.lock().await;
    for act in acts {
        match act {
            Act::Available => match client.presence().set_available().await {
                Ok(()) => state.presence_ready(),
                Err(e) => {
                    log::debug!("session {id}: presence not sent: {e}");
                    return;
                }
            },
            // Decided a moment ago: a watch or a window may have come since.
            Act::Unavailable if watching.watching(Instant::now()) || state.online_wanted() => {}
            Act::Unavailable => {
                if let Err(e) = client.presence().set_unavailable().await {
                    log::debug!("session {id}: presence not sent: {e}");
                }
                state.clear_presence(Some(id));
            }
            Act::Subscribe(chat) => {
                let Ok(jid) = chat.parse::<Jid>() else { continue };
                // Under the LID when it is known, as chats are addressed now,
                // and under the address it was asked by.
                let lid = chatstate_jid(client, &jid).await;
                watching.known_as(&chat, &store::bare(&lid.to_string()));
                let both = if lid == jid { vec![jid] } else { vec![lid, jid] };
                for jid in both {
                    if let Err(e) = client.presence().subscribe(jid).await {
                        log::debug!("session {id}: presence subscribe failed: {e}");
                    }
                }
            }
        }
    }
}

/// Ends the watches of a number as they run out, until none is left.
async fn end_watches(id: String, client: Arc<Client>, state: Updater, watching: Arc<Watching>) {
    while let Some(next) = watching.next_end() {
        tokio::select! {
            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(next)) => {}
            // A watch was added: it may end before the one waited for.
            _ = watching.changed.notified() => continue,
        }
        let acts = watching.expire(Instant::now(), state.online_wanted());
        carry_out(&id, &client, &state, &watching, acts).await;
    }
}

/// Tells the webhook what the contact of a watched private chat is doing
/// (`chat.typing`); `None` for a message from them, which ends their typing.
fn tell_typing(state: &Updater, id: &str, book: &Book, watching: &Watching, chat: &str, alt: Option<&str>, activity: Option<Activity>) {
    let (bare, normal, now) = (store::bare(chat), book.normalize(chat), Instant::now());
    let names = [bare.as_str(), normal.as_str()];
    let heard = match activity {
        Some(activity) => watching.heard(&names, activity, now).map(|phone| (activity, phone)),
        None => watching.message_from(&names, now).map(|phone| (Activity::Paused, phone)),
    };
    if let Some((activity, phone)) = heard {
        let phone = store::chat_phone(Some(book), chat, alt).or(phone);
        state.emit(id, "chat.typing", json!({ "chat": bare, "phone": phone, "state": activity.code() }));
    }
}

/// Where "typing" goes for `jid`: a contact's LID when it is known, since
/// chats on WhatsApp are LID-addressed now and a phone may drop the
/// indicator sent to the number (#208); else `jid` itself.
async fn chatstate_jid(client: &Client, jid: &Jid) -> Jid {
    if !jid.server.is_pn_family() {
        return jid.clone();
    }
    match client.get_lid_pn_entry(jid).await {
        Ok(Some(entry)) => format!("{}@lid", entry.lid).parse::<Jid>().unwrap_or_else(|_| jid.clone()),
        _ => jid.clone(),
    }
}

/// Shows "typing" in `jid` for `length`, sent again every `COMPOSE_REFRESH`.
async fn compose(client: &Client, jid: &Jid, length: Duration, show: bool) {
    let mut left = length;
    while !left.is_zero() {
        if show && let Err(e) = client.chatstate().send_composing(jid).await {
            log::debug!("typing indicator not sent: {e}");
        }
        let step = left.min(COMPOSE_REFRESH);
        tokio::time::sleep(step).await;
        left -= step;
    }
}

/// Before a message from the API goes out (#208): come online, read what
/// came in, type it (or pick the file), stop typing. Every step is best
/// effort. `online` says a human-like send already brought the number
/// online; returns whether it is online that way now.
async fn act_human(id: &str, client: &Client, state: &Updater, jid: &Jid, chat: &str, body: &Body, online: bool) -> bool {
    let settings = state.settings();
    // Online only when the number shares it, as a person's phone would.
    // A warust window in front already keeps it online.
    let online = if online || state.online_wanted() || !settings.share_online {
        online
    } else {
        if let Err(e) = client.presence().set_available().await {
            log::debug!("session {id}: presence not sent: {e}");
        }
        wait_ms(600, 1_500).await;
        true
    };
    // Read the unread messages first, as a person opening the chat does.
    let unread = state.book(id).and_then(|book| {
        let c = book.chats.iter().find(|c| c.jid == chat).filter(|c| c.unread > 0)?;
        Some(c.messages.iter().rev().find(|m| !m.from_me).map_or(0, |m| m.text.chars().count()))
    });
    if let Some(chars) = unread {
        state.send(super::Command::Seen { id: id.to_owned(), chat: chat.to_owned() });
        tokio::time::sleep(reading_time(chars)).await;
        wait_ms(0, 800).await;
    }
    let Some(text) = typed_text(body) else {
        // Picking the file or the contact.
        wait_ms(1_000, 3_000).await;
        return online;
    };
    let jid = &chatstate_jid(client, jid).await;
    let chars = text.chars().count();
    let total = typing_time(chars, pick(TYPING_SPEED.0, TYPING_SPEED.1));
    if chars > LONG_TEXT {
        let first = total * pick(35, 65) as u32 / 100;
        compose(client, jid, first, settings.typing).await;
        if settings.typing && let Err(e) = client.chatstate().send_paused(jid).await {
            log::debug!("session {id}: typing indicator not sent: {e}");
        }
        wait_ms(1_000, 2_000).await;
        compose(client, jid, total - first, settings.typing).await;
    } else {
        compose(client, jid, total, settings.typing).await;
    }
    if settings.typing && let Err(e) = client.chatstate().send_paused(jid).await {
        log::debug!("session {id}: typing indicator not sent: {e}");
    }
    online
}

#[cfg(test)]
mod human_tests {
    use super::*;

    #[test]
    fn typing_takes_longer_for_longer_text_within_bounds() {
        // 20 characters at 4 per second: 5 seconds.
        assert_eq!(typing_time(20, 40), Duration::from_secs(5));
        assert_eq!(typing_time(1, 60), Duration::from_millis(TYPING_MS.0));
        assert_eq!(typing_time(5_000, 30), Duration::from_millis(TYPING_MS.1));
        assert!(typing_time(100, 60) < typing_time(100, 30));
    }

    #[test]
    fn reading_is_short_and_capped() {
        assert_eq!(reading_time(0), Duration::from_millis(800));
        assert_eq!(reading_time(10_000), Duration::from_secs(4));
    }

    #[test]
    fn only_written_words_are_typed() {
        assert_eq!(typed_text(&Body::Text("halo".into())), Some("halo"));
        let photo = |caption: &str| Body::File { path: PathBuf::from("a.jpg"), caption: caption.to_owned() };
        assert_eq!(typed_text(&photo("lihat ini")), Some("lihat ini"));
        assert_eq!(typed_text(&photo("  ")), None);
        assert_eq!(typed_text(&Body::Sticker(PathBuf::from("s.webp"))), None);
        assert_eq!(typed_text(&Body::Forward("teruskan".into())), None);
    }

    #[test]
    fn picks_stay_in_range() {
        for _ in 0..200 {
            assert!((30..=60).contains(&pick(30, 60)));
        }
        assert_eq!(pick(5, 5), 5);
        assert_eq!(pick(9, 3), 9);
    }
}

/// Sends one queued pin or unpin and, once WhatsApp accepted it, records it.
async fn send_pin(id: &str, client: &Client, state: &Updater, chats: &Mutex<Store>, target: PinTarget, length: Option<store::PinLength>) {
    let Ok(chat_jid) = target.chat.parse::<Jid>() else {
        return;
    };
    let sender_jid = target.sender.as_deref().and_then(|s| s.parse::<Jid>().ok());
    let from_me = target.sender.is_none();
    let PinTarget { chat, msg_id, .. } = target;
    let addressed = MessageId::new(msg_id.as_str()).and_then(|mid| MessageRef::new(&chat_jid, mid, sender_jid.as_ref(), from_me));
    let addressed = match addressed {
        Ok(addressed) => addressed,
        Err(e) => return log::warn!("session {id}: cannot address message {msg_id} to pin: {e}"),
    };
    let sent = match length {
        Some(length) => {
            let duration = match length {
                store::PinLength::Hours24 => PinDuration::Hours24,
                store::PinLength::Days7 => PinDuration::Days7,
                store::PinLength::Days30 => PinDuration::Days30,
            };
            client.pin_message(&addressed, duration).await
        }
        None => client.unpin_message(&addressed).await,
    };
    match sent {
        Ok(_) => {
            let record = match length {
                Some(length) => store::pin_record(&chat, &msg_id, unix_secs(), length.secs()),
                None => store::unpin_record(&chat, &msg_id),
            };
            state.record(id, chats, &[record]);
        }
        Err(e) => log::warn!("session {id}: pin failed: {e}"),
    }
}

/// Sends a delete: a revoke for everyone, or the phone's "delete for me".
async fn send_delete(id: &str, client: &Client, state: &Updater, chats: &Mutex<Store>, target: PinTarget, everyone: bool) {
    let Ok(chat_jid) = target.chat.parse::<Jid>() else {
        return;
    };
    let sender_jid = target.sender.as_deref().and_then(|s| s.parse::<Jid>().ok());
    let from_me = target.sender.is_none();
    let PinTarget { chat, msg_id, .. } = target;
    let addressed = match MessageId::new(msg_id.as_str()).and_then(|mid| MessageRef::new(&chat_jid, mid, sender_jid.as_ref(), from_me)) {
        Ok(addressed) => addressed,
        Err(e) => return log::warn!("session {id}: cannot address message {msg_id} to delete: {e}"),
    };
    if !everyone {
        if let Err(e) = client.chat_actions().delete_message_for_me(&addressed, true, None).await {
            log::warn!("session {id}: delete for me sync failed: {e}");
        }
        return;
    }
    match client.revoke_message(&addressed).await {
        Ok(_) => {
            remove_media_file(state, id, &msg_id);
            state.record(id, chats, &[store::deleted_record(&msg_id)]);
            state.emit(id, "message.deleted", json!({ "id": msg_id, "chat": chat }));
        }
        Err(e) => log::warn!("session {id}: delete for everyone failed: {e}"),
    }
}

/// Sends a new text for one of our own messages.
async fn send_edit(id: &str, client: &Client, state: &Updater, chats: &Mutex<Store>, target: PinTarget, text: String) {
    let Ok(chat_jid) = target.chat.parse::<Jid>() else {
        return;
    };
    let PinTarget { chat, msg_id, .. } = target;
    let addressed = match MessageId::new(msg_id.as_str()).and_then(|mid| MessageRef::new(&chat_jid, mid, None, true)) {
        Ok(addressed) => addressed,
        Err(e) => return log::warn!("session {id}: cannot address message {msg_id} to edit: {e}"),
    };
    match client.edit_message(whatsapp_rust::EditRequest::new(addressed, wa::Message::text(text.clone()))).await {
        Ok(_) => {
            state.record(id, chats, &[store::edit_record(&msg_id, &text)]);
            state.emit(id, "message.edited", json!({ "id": msg_id, "chat": chat, "text": text }));
        }
        Err(e) => log::warn!("session {id}: edit failed: {e}"),
    }
}

/// Sends our reaction (empty: takes it back); the bubble shows it once
/// WhatsApp took it (#212).
async fn send_reaction(id: &str, client: &Client, state: &Updater, chats: &Mutex<Store>, target: PinTarget, emoji: String) {
    let Ok(chat_jid) = target.chat.parse::<Jid>() else {
        return;
    };
    let sender_jid = target.sender.as_deref().and_then(|s| s.parse::<Jid>().ok());
    let from_me = target.sender.is_none();
    let PinTarget { chat, msg_id, .. } = target;
    let addressed = match MessageId::new(msg_id.as_str()).and_then(|mid| MessageRef::new(&chat_jid, mid, sender_jid.as_ref(), from_me)) {
        Ok(addressed) => addressed,
        Err(e) => return log::warn!("session {id}: cannot address message {msg_id} to react: {e}"),
    };
    match client.send_reaction(&addressed, &emoji).await {
        Ok(_) => {
            let own = client.pn().map(|pn| pn.to_string()).unwrap_or_default();
            let ts = (unix_nanos() / 1_000_000) as i64;
            state.record(id, chats, &[store::reaction_record(&msg_id, &own, true, &emoji, ts)]);
            state.emit(id, "message.reaction", json!({ "id": msg_id, "chat": chat, "from": store::bare(&own), "from_me": true, "emoji": emoji }));
        }
        Err(e) => log::warn!("session {id}: reaction failed: {e}"),
    }
}

/// A vCard 3.0 for one phone number, as WhatsApp sends contact cards; the
/// `waid` lets the card open the person's chat.
fn vcard(name: &str, number: &str) -> String {
    let name = name.replace(['\r', '\n'], " ").replace(';', "\\;").replace(',', "\\,");
    format!("BEGIN:VCARD\nVERSION:3.0\nN:;{name};;;\nFN:{name}\nTEL;type=CELL;type=VOICE;waid={number}:+{number}\nEND:VCARD")
}

/// Our own JID (no device part) as the author of a quoted message: the LID in
/// LID-addressed groups, else the phone number, like the crate's own add-on keys.
async fn own_author(client: &Client, chat: &Jid) -> Result<Jid, String> {
    let pn = client.pn().ok_or(tr("Number is not linked yet", "Nomor belum tertaut"))?;
    if chat.is_group()
        && let Ok(routing) = client.groups().routing_info(chat).await
        && routing.addressing_mode == AddressingMode::Lid
    {
        return Ok(client.lid().unwrap_or(pn).to_non_ad());
    }
    Ok(pn.to_non_ad())
}

async fn prepare(client: &Client, chat: &Jid, body: Body) -> Result<wa::Message, String> {
    match body {
        Body::Text(text) => Ok(wa::Message::text(text)),
        Body::Mention { text, mentions } => {
            let mut context = wa::ContextInfo::default();
            context.mentioned_jid = mentions;
            Ok(wa::Message::text_with_context(text, context))
        }
        Body::File { path, caption } => media::message(client, &path, &caption).await,
        Body::Sticker(path) => media::sticker_message(client, &path).await,
        Body::Voice(path) => media::voice_message(client, &path).await,
        Body::Contact { name, number } => {
            let mut card = wa::message::ContactMessage::default();
            card.display_name = Some(name.clone());
            card.vcard = Some(vcard(&name, &number));
            let mut message = wa::Message::default();
            message.contact_message = MessageField::some(card);
            Ok(message)
        }
        Body::StatusReply { text, status } => {
            let poster = status.sender.parse::<Jid>().map_err(|e| crate::trf!("Invalid status sender JID: {e:?}", "JID pengirim status tidak valid: {e:?}"))?;
            // remote_jid = status@broadcast marks the quote as a status, like WA Web.
            let context = build_quote_context_with_info(status.id.clone(), &poster, &Jid::status_broadcast(), chat, &quoted_status(&status));
            Ok(wa::Message::text_with_context(text, context))
        }
        Body::Reply { text, quote, mentions } => {
            let participant = match &quote.participant {
                Some(sender) => sender.parse::<Jid>().map_err(|e| crate::trf!("Invalid message sender JID: {e:?}", "JID pengirim pesan tidak valid: {e:?}"))?.to_non_ad(),
                None => own_author(client, chat).await?,
            };
            // Same chat: no remote_jid, like a reply in WA Web. A private
            // reply to a group message names the group (#136).
            let group = match &quote.remote {
                Some(group) => Some(group.parse::<Jid>().map_err(|e| crate::trf!("Invalid group JID: {e:?}", "JID grup tidak valid: {e:?}"))?),
                None => None,
            };
            let mut context = build_quote_context_with_info(quote.id, &participant, group.as_ref().unwrap_or(chat), chat, &wa::Message::text(quote.text));
            context.mentioned_jid = mentions;
            Ok(wa::Message::text_with_context(text, context))
        }
        // The original wa::Message is not kept, so the text is rebuilt with
        // the same markers `prepare_for_forward` sets (score 1: first hop).
        Body::Pin { .. } | Body::Delete { .. } | Body::Edit { .. } | Body::React { .. } => Err("a pin, delete, edit or reaction is not a message".to_owned()),
        Body::Forward(text) => {
            let mut context = wa::ContextInfo::default();
            context.is_forwarded = Some(true);
            context.forwarding_score = Some(1);
            Ok(wa::Message::text_with_context(text, context))
        }
        Body::Forwarded(inner) => {
            let mut message = Box::pin(prepare(client, chat, *inner)).await?;
            mark_forwarded(&mut message);
            Ok(message)
        }
    }
}

/// Marks the media in `message` as forwarded, like the text forward.
fn mark_forwarded(message: &mut wa::Message) {
    macro_rules! forwarded {
        ($($field:ident),*) => {$(
            if let Some(media) = message.$field.as_option_mut() {
                let context = media.context_info.get_or_insert_default();
                context.is_forwarded = Some(true);
                context.forwarding_score = Some(1);
            }
        )*};
    }
    forwarded!(image_message, video_message, document_message, audio_message, sticker_message);
    if let Some(wrapper) = message.document_with_caption_message.as_option_mut() {
        if let Some(inner) = wrapper.message.as_option_mut() {
            mark_forwarded(inner);
        }
    }
}

/// What forwarding message `m` sends (#6): a text again, or its downloaded
/// file, photo, video, voice note or sticker, marked forwarded. `None` when
/// it cannot go on: deleted, a call line, or its file not downloaded.
/// A document goes out under its own name, not the name it was saved as.
pub fn forward_body(m: &store::ChatMsg, data_dir: &Path) -> Option<Body> {
    if m.deleted {
        return None;
    }
    let Some(media) = &m.media else {
        return m.forwardable().then(|| Body::Forward(m.text.clone()));
    };
    let path = media.file.clone().filter(|p| p.is_file())?;
    let inner = match media.kind.as_str() {
        "call" => return None,
        "sticker" => Body::Sticker(path),
        "audio" if media.voice => Body::Voice(path),
        kind => {
            // Pictures and videos keep their caption ("[Gambar] caption").
            let caption = if matches!(kind, "image" | "video") {
                m.text.split_once(']').map(|(_, rest)| rest.trim().to_owned()).unwrap_or_default()
            } else {
                String::new()
            };
            let path = match media.name.as_deref().filter(|n| !n.is_empty() && Some(*n) != path.file_name().and_then(|f| f.to_str())) {
                Some(name) => {
                    let dir = data_dir.join("forward").join(&m.id);
                    let named = dir.join(name.replace(['/', '\\'], "_"));
                    std::fs::create_dir_all(&dir).and_then(|_| std::fs::copy(&path, &named)).map(|_| named).unwrap_or(path)
                }
                None => path,
            };
            Body::File { path, caption }
        }
    };
    Some(Body::Forwarded(Box::new(inner)))
}

/// The status as the quote shows it: its text with colours, or the photo's
/// or video's caption with the inline thumbnail. Enough for the quote box;
/// the update itself is not sent again.
fn quoted_status(post: &store::StatusPost) -> wa::Message {
    let mut message = wa::Message::default();
    let caption = Some(post.caption()).filter(|c| !c.is_empty());
    let thumb = post.media.as_ref().and_then(|m| m.thumb.as_ref()).and_then(|p| std::fs::read(p).ok());
    match post.media.as_ref().map(|m| m.kind.as_str()) {
        Some("image") => {
            let mut image = wa::message::ImageMessage::default();
            image.caption = caption;
            image.jpeg_thumbnail = thumb;
            image.mimetype = Some("image/jpeg".to_owned());
            message.image_message = MessageField::some(image);
        }
        Some("video") => {
            let mut video = wa::message::VideoMessage::default();
            video.caption = caption;
            video.jpeg_thumbnail = thumb;
            video.mimetype = Some("video/mp4".to_owned());
            message.video_message = MessageField::some(video);
        }
        _ => {
            let mut text = wa::message::ExtendedTextMessage::default();
            text.text = Some(post.text.clone());
            text.background_argb = post.background;
            text.text_argb = post.text_color;
            message.extended_text_message = MessageField::some(text);
        }
    }
    message
}

pub fn request_pair_code(running: &Running, id: &str, phone: String, state: &Updater) {
    let client = running.client.clone();
    let (state, id) = (state.clone(), id.to_owned());
    state.update(&id, |v| v.pair_code = None);
    tokio::spawn(async move {
        let options = PairCodeOptions {
            phone_number: phone,
            ..Default::default()
        };
        // Success also arrives as Event::PairingCode; set it here too in case.
        match client.pair_with_code(options).await {
            Ok(code) => state.update(&id, |v| v.pair_code = Some(code)),
            Err(e) => state.update(&id, |v| {
                v.status = Status::Failed(crate::trf!("Pairing code failed: {e:?}", "Kode pairing gagal: {e:?}"));
            }),
        }
    });
}

/// `628121234410@s.whatsapp.net` or `628121234410:5@s.whatsapp.net`
/// → `+62 812-****-4410`. Never show a full number in the UI.
pub fn mask_phone(jid: &str) -> String {
    let user = jid.split('@').next().unwrap_or(jid);
    let digits: String = user.split(':').next().unwrap_or(user).chars().filter(char::is_ascii_digit).collect();
    if digits.len() < 9 {
        return format!("+{digits}");
    }
    format!("+{} {}-****-{}", &digits[..2], &digits[2..5], &digits[digits.len() - 4..])
}

#[cfg(test)]
mod tests {
    use super::{Body, HISTORY_MENTION_WINDOW, ReplyQuote, history_mentions_me, mask_phone, mentions_me, queued_body, reply_body, vcard};
    use crate::backend::store::{self, Delivery, Quote, Store};

    /// A reply to message `id`, which was `quoted`, in chat or status `remote`.
    fn reply_to(id: &str, quoted: super::wa::Message, remote: Option<&str>) -> super::wa::Message {
        use whatsapp_rust::wacore::proto_helpers::MessageBuilderExt;
        let mut context = super::wa::ContextInfo::default();
        context.stanza_id = Some(id.to_owned());
        context.remote_jid = remote.map(str::to_owned);
        context.quoted_message = super::MessageField::some(quoted);
        super::wa::Message::text_with_context("oke", context)
    }

    #[test]
    fn a_reply_from_someone_keeps_what_it_quotes() {
        use super::wa;
        use whatsapp_rust::wacore::proto_helpers::MessageBuilderExt;
        // Text: the quote box shows the quoted text.
        let quote = super::quote_of(&reply_to("A1", wa::Message::text("kapan kirim?"), None)).expect("a quote");
        assert_eq!((quote.id.as_str(), quote.text.as_str(), quote.status), ("A1", "kapan kirim?", false));
        // A photo: its label and caption.
        let mut photo = wa::Message::default();
        let mut image = wa::message::ImageMessage::default();
        image.caption = Some("nota".to_owned());
        photo.image_message = super::MessageField::some(image);
        assert_eq!(super::quote_of(&reply_to("A2", photo, None)).expect("a quote").text, "[Gambar] nota");
        // A comment on a status says so.
        assert!(super::quote_of(&reply_to("ST1", wa::Message::text("promo"), Some(store::STATUS_CHAT))).expect("a quote").status);
        // No quote: a plain message, a context without the quoted message, an empty id.
        assert!(super::quote_of(&wa::Message::text("halo")).is_none());
        let mut bare = wa::ContextInfo::default();
        bare.stanza_id = Some("A3".to_owned());
        assert!(super::quote_of(&wa::Message::text_with_context("halo", bare)).is_none());
        assert!(super::quote_of(&reply_to("", wa::Message::text("x"), None)).is_none());
        // The record carries it, so the bubble draws the box.
        let chat = "628111@s.whatsapp.net";
        let record = store::msg_record(chat, "B1", false, chat, "oke", 100, &Delivery::Received, true);
        let record = super::with_quote_of(record, &reply_to("A1", wa::Message::text("kapan kirim?"), None));
        assert_eq!(record["q"]["id"], "A1");
        assert_eq!(record["q"]["text"], "kapan kirim?");
        let plain = store::msg_record(chat, "B2", false, chat, "halo", 101, &Delivery::Received, true);
        assert!(super::with_quote_of(plain, &wa::Message::text("halo")).get("q").is_none());
    }

    #[test]
    fn forwarding_sends_text_again_or_the_downloaded_file() {
        let dir = std::env::temp_dir().join(format!("warust-forward-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let photo = dir.join("3EB0.jpg");
        std::fs::write(&photo, b"jpg").unwrap();
        let chat = "628111000002@s.whatsapp.net";
        let r = |id: &str, text: &str| store::msg_record(chat, id, false, chat, text, 100, &Delivery::Received, false);
        let mut downloaded = super::media::describe_sent(&photo);
        downloaded["k"] = whatsapp_rust::serde_json::json!("image");
        let mut missing = super::media::describe_sent(&dir.join("gone.jpg"));
        missing["k"] = whatsapp_rust::serde_json::json!("image");
        let records = [
            r("t", "halo"),
            store::with_media(r("p", "[Gambar] lihat ini"), Some(downloaded)),
            store::with_media(r("m", "[Gambar]"), Some(missing)),
        ];
        let lines: String = records.iter().map(|r| format!("{r}\n")).collect();
        let path = dir.join("s.jsonl");
        std::fs::write(&path, lines).unwrap();
        let (_, book) = Store::open(&path);
        let message = |id: &str| book.chats.iter().flat_map(|c| &c.messages).find(|m| m.id == id).unwrap().clone();
        assert!(matches!(super::forward_body(&message("t"), &dir), Some(Body::Forward(t)) if t == "halo"));
        match super::forward_body(&message("p"), &dir) {
            Some(Body::Forwarded(inner)) => assert!(matches!(*inner, Body::File { ref caption, .. } if caption == "lihat ini")),
            _ => panic!("a downloaded photo goes on as a forwarded file"),
        }
        assert!(super::forward_body(&message("m"), &dir).is_none(), "not downloaded yet");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_contact_card_is_a_vcard_with_the_whatsapp_id() {
        let card = vcard("Budi; Santoso, Jr", "6281234567890");
        assert!(card.starts_with("BEGIN:VCARD\nVERSION:3.0\n"));
        assert!(card.contains("FN:Budi\\; Santoso\\, Jr\n"));
        assert!(card.contains("TEL;type=CELL;type=VOICE;waid=6281234567890:+6281234567890\n"));
        assert!(card.ends_with("END:VCARD"));
    }

    /// A stored queued message comes back as what it was: text, file with
    /// its caption, a reply to a status, a voice note; a file that is gone
    /// does not.
    #[test]
    fn queued_messages_rebuild_their_body() {
        let dir = std::env::temp_dir().join(format!("warust-queue-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let doc = dir.join("nota.pdf");
        std::fs::write(&doc, b"%PDF-1.4").unwrap();
        let note = dir.join("voice-1.ogg");
        std::fs::write(&note, b"OggS").unwrap();
        let chat = "628111000001@s.whatsapp.net";
        let q = |id: &str, text: &str| store::msg_record(chat, id, true, "", text, 100, &Delivery::Queued, false);
        let status = store::msg_record(store::STATUS_CHAT, "ST1", false, chat, "Promo", 90, &Delivery::Received, false);
        let records = [
            status,
            q("a", "halo"),
            store::with_media(q("b", "[Dokumen] nota.pdf tolong dicek"), Some(super::media::describe_sent(&doc))),
            store::with_media(q("c", "[Dokumen] hilang.pdf"), Some(super::media::describe_sent(&dir.join("hilang.pdf")))),
            store::with_quote(q("d", "👍"), &Quote { id: "ST1".to_owned(), text: "Promo".to_owned(), status: true }),
            store::with_forwarded(q("e", "info penting"), true),
            store::with_media(q("f", "[Pesan suara]"), Some(super::media::describe_sent_voice(&note))),
        ];
        let lines: String = records.iter().map(|r| format!("{r}\n")).collect();
        let path = dir.join("s.jsonl");
        std::fs::write(&path, lines).unwrap();
        let (_, book) = Store::open(&path);
        let body = |id: &str| queued_body(&book, book.chats[0].messages.iter().find(|m| m.id == id).unwrap());
        assert!(matches!(body("a"), Some(Body::Text(t)) if t == "halo"));
        assert!(matches!(body("b"), Some(Body::File { path, caption }) if path == doc && caption == "tolong dicek"));
        assert!(body("c").is_none());
        assert!(matches!(body("d"), Some(Body::StatusReply { text, status }) if text == "👍" && status.id == "ST1"));
        assert!(matches!(body("e"), Some(Body::Forward(t)) if t == "info penting"));
        assert!(matches!(body("f"), Some(Body::Voice(path)) if path == note));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A reply keeps its quote through a restart; the participant is the
    /// sender of the quoted message, or `None` for our own.
    #[test]
    fn queued_replies_rebuild_their_quote() {
        let dir = std::env::temp_dir().join(format!("warust-reply-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let group = "120363000000000001@g.us";
        let them = "628111000002@s.whatsapp.net";
        let incoming = store::msg_record(group, "IN1", false, them, "kapan kirim?", 90, &Delivery::Received, false);
        let own = store::msg_record(group, "OUT1", true, "", "besok", 95, &Delivery::Sent, false);
        let reply = |id: &str, to: &str, text: &str| {
            let record = store::msg_record(group, id, true, "", text, 100, &Delivery::Queued, false);
            store::with_quote(record, &Quote { id: to.to_owned(), text: "x".to_owned(), status: false })
        };
        let records = [incoming, own, reply("r1", "IN1", "jam 5"), reply("r2", "OUT1", "ok"), reply("r3", "GONE", "?")];
        let lines: String = records.iter().map(|r| format!("{r}\n")).collect();
        let path = dir.join("s.jsonl");
        std::fs::write(&path, lines).unwrap();
        let (_, book) = Store::open(&path);
        let body = |id: &str| queued_body(&book, book.chats[0].messages.iter().find(|m| m.id == id).unwrap());
        let quote = |id: &str, participant: Option<&str>, text: &str| ReplyQuote { id: id.to_owned(), participant: participant.map(str::to_owned), text: text.to_owned(), remote: None };
        assert!(matches!(body("r1"), Some(Body::Reply { text, quote: q, .. }) if text == "jam 5" && q == quote("IN1", Some(them), "kapan kirim?")));
        assert!(matches!(body("r2"), Some(Body::Reply { quote: q, .. }) if q == quote("OUT1", None, "besok")));
        assert!(body("r3").is_none());
        // The REST/UI path builds the same quote; an unknown id gives nothing.
        assert!(matches!(reply_body(&book, group, "hai".to_owned(), "IN1", Vec::new()), Some(Body::Reply { quote: q, .. }) if q == quote("IN1", Some(them), "kapan kirim?")));
        assert!(reply_body(&book, group, "hai".to_owned(), "NOPE", Vec::new()).is_none());
        assert!(reply_body(&book, "other@g.us", "hai".to_owned(), "IN1", Vec::new()).is_none());
        // "Reply privately" (#136): a private chat quotes the group message,
        // which keeps its group.
        let private = reply_body(&book, "628222@s.whatsapp.net", "hai".to_owned(), "IN1", Vec::new());
        assert!(matches!(private, Some(Body::Reply { quote: q, .. }) if q.remote.as_deref() == Some(group) && q.id == "IN1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_history_mentions_are_not_pending() {
        let men = vec!["99@lid".to_owned()];
        let own = vec!["99".to_owned()];
        let now = 1_000_000;
        assert!(history_mentions_me(true, false, &men, &own, now - 60, now));
        assert!(history_mentions_me(true, false, &men, &own, now - HISTORY_MENTION_WINDOW, now));
        assert!(!history_mentions_me(true, false, &men, &own, now - HISTORY_MENTION_WINDOW - 1, now));
        assert!(!history_mentions_me(false, false, &men, &own, now, now), "not a group");
    }

    #[test]
    fn queued_mention_comes_back_as_mention() {
        let dir = std::env::temp_dir().join(format!("warust-mention-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let chat = "123@g.us";
        let men = vec!["99@lid".to_owned(), "628111@s.whatsapp.net".to_owned()];
        let rec = store::with_mentions(store::msg_record(chat, "m", true, "", "@99 @628111 halo", 100, &Delivery::Queued, false), &men, false);
        let path = dir.join("s.jsonl");
        std::fs::write(&path, format!("{rec}\n")).unwrap();
        let (_, book) = Store::open(&path);
        let msg = &book.chats[0].messages[0];
        assert!(matches!(queued_body(&book, msg), Some(Body::Mention { text, mentions }) if text == "@99 @628111 halo" && mentions == men));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mentions_me_matches_number_or_lid_ignoring_device() {
        let own = vec!["628111".to_owned(), "99".to_owned()];
        let m = |j: &str| vec![j.to_owned()];
        assert!(mentions_me(true, false, &m("628111@s.whatsapp.net"), &own));
        assert!(mentions_me(true, false, &m("99:3@lid"), &own));
        assert!(!mentions_me(true, false, &m("55@lid"), &own));
        assert!(!mentions_me(false, false, &m("99@lid"), &own), "not a group");
        assert!(!mentions_me(true, true, &m("99@lid"), &own), "from us");
        assert!(!mentions_me(true, false, &m("@lid"), &["".to_owned()]));
    }

    #[test]
    fn masks_the_middle_of_a_number() {
        assert_eq!(mask_phone("6281212344410@s.whatsapp.net"), "+62 812-****-4410");
        assert_eq!(mask_phone("6285200001234:12@s.whatsapp.net"), "+62 852-****-1234");
        assert_eq!(mask_phone("12345"), "+12345");
    }
}

#[cfg(test)]
mod webhook_message_tests {
    use super::*;

    const LID: &str = "111222333444555@lid";

    fn heard<'a>(chat: &'a str, from: &'a str, from_me: bool, media: &'a Option<Value>) -> Heard<'a> {
        Heard { id: "3EB0A1", chat, from, alt: None, from_me, is_group: chat.ends_with("@g.us"), push_name: "Budi", text: "halo", timestamp: 1_766_540_000, media }
    }

    fn book(records: &[Value]) -> Book {
        let mut book = Book::default();
        for record in records {
            book.apply(record);
        }
        book
    }

    #[test]
    fn a_lid_chat_carries_the_number_when_it_is_known() {
        let (none, empty) = (None, Book::default());
        // From the message itself.
        let with_alt = Heard { alt: Some("628123456789@s.whatsapp.net"), ..heard(LID, LID, false, &none) };
        let (event, data) = message_event(Some(&empty), &with_alt, false).unwrap();
        assert_eq!((event, &data["phone"]), ("message.received", &json!("628123456789")));
        // The addressing is left as it came.
        assert_eq!((&data["chat"], &data["from"], &data["is_group"]), (&json!(LID), &json!(LID), &json!(false)));
        // From the book, and with a device part on the number.
        let known = book(&[store::lid_record(LID, "628123456789:12@s.whatsapp.net")]);
        let (_, data) = message_event(Some(&known), &heard(LID, LID, false, &none), false).unwrap();
        assert_eq!(data["phone"], "628123456789");
        // A chat addressed by number needs neither.
        let (_, data) = message_event(None, &heard("628123456789@s.whatsapp.net", "628123456789@s.whatsapp.net", false, &none), false).unwrap();
        assert_eq!(data["phone"], "628123456789");
    }

    #[test]
    fn an_unknown_lid_gives_no_number() {
        let none = None;
        for book in [None, Some(&Book::default())] {
            let (event, data) = message_event(book, &heard(LID, LID, false, &none), false).unwrap();
            assert_eq!((event, &data["phone"], &data["chat"]), ("message.received", &Value::Null, &json!(LID)));
        }
        // An alternate JID that is itself a LID is not a number either.
        let lid_alt = Heard { alt: Some("999888777666@lid"), ..heard(LID, LID, false, &none) };
        assert_eq!(message_event(None, &lid_alt, false).unwrap().1["phone"], Value::Null);
    }

    #[test]
    fn a_group_has_no_number() {
        let none = None;
        let known = book(&[store::lid_record(LID, "628123456789@s.whatsapp.net")]);
        // The sender's number is known both ways, and still is not the chat's.
        let group = Heard { alt: Some("628123456789@s.whatsapp.net"), ..heard("120363000000000001@g.us", LID, false, &none) };
        let (event, data) = message_event(Some(&known), &group, false).unwrap();
        assert_eq!((event, &data["phone"], &data["is_group"], &data["from"]), ("message.received", &Value::Null, &json!(true), &json!(LID)));
        // Nor do a channel and the status feed, whatever came with them.
        for chat in ["120363111111111111@newsletter", "status@broadcast"] {
            assert_eq!(store::chat_phone(Some(&known), chat, Some("628123456789@s.whatsapp.net")), None, "{chat}");
        }
    }

    #[test]
    fn an_own_message_is_sent_with_the_recipients_number() {
        let media = Some(json!({ "kind": "image", "name": null, "mime": "image/jpeg", "size": 1024 }));
        let own = "628111000111@s.whatsapp.net";
        let typed = Heard { alt: Some("628123456789@s.whatsapp.net"), push_name: "", ..heard(LID, own, true, &media) };
        let (event, data) = message_event(Some(&Book::default()), &typed, false).unwrap();
        assert_eq!(event, "message.sent");
        assert_eq!((&data["phone"], &data["chat"], &data["from"], &data["push_name"]), (&json!("628123456789"), &json!(LID), &json!(own), &Value::Null));
        assert_eq!(data["media"]["kind"], "image");
        // The same fields as an incoming one.
        let (_, incoming) = message_event(None, &heard(LID, LID, false, &media), false).unwrap();
        let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        assert_eq!(keys(&data), keys(&incoming));
        // One warust sent itself is in the book already and has `message.status`.
        assert!(message_event(Some(&Book::default()), &typed, true).is_none());
        // An incoming one is told of whatever the book holds.
        assert!(message_event(None, &heard(LID, LID, false, &media), true).is_some());
    }

    #[test]
    fn a_file_is_told_of_with_its_size_in_pixels() {
        let photo = json!({ "k": "image", "mime": "image/jpeg", "size": 1024, "w": 900, "h": 1600, "dl": { "key": "00" } });
        let told = json!({ "kind": "image", "name": null, "mime": "image/jpeg", "size": 1024, "width": 900, "height": 1600 });
        // What it is downloaded with stays here.
        assert_eq!(media_summary(&photo), told);
        // A document has none.
        let paper = media_summary(&json!({ "k": "document", "name": "a.pdf", "w": null, "h": null }));
        assert_eq!((&paper["name"], &paper["width"], &paper["height"]), (&json!("a.pdf"), &Value::Null, &Value::Null));
    }

    /// What `known` is read from: a queued send keeps its place in the book
    /// under the id the server gave it.
    #[test]
    fn the_book_knows_what_warust_sent() {
        let chat = "628123456789@s.whatsapp.net";
        let mut sent = book(&[
            store::lid_record(LID, chat),
            store::msg_record(chat, "api-1", true, "", "halo", 1_766_540_000, &Delivery::Queued, false),
        ]);
        assert!(!sent.holds(chat, "3EB0A1"));
        sent.apply(&store::rekey_record("api-1", "3EB0A1"));
        // Under either address of the chat.
        assert!(sent.holds(chat, "3EB0A1") && sent.holds(LID, "3EB0A1"));
        assert!(!sent.holds(chat, "3EB0FF") && !sent.holds("628999@s.whatsapp.net", "3EB0A1"));
    }

    #[test]
    fn a_receipt_names_the_private_chat_only() {
        let known = book(&[store::lid_record(LID, "628123456789@s.whatsapp.net")]);
        assert_eq!(store::chat_phone(Some(&known), LID, None).as_deref(), Some("628123456789"));
        assert_eq!(store::chat_phone(None, LID, None), None);
        assert_eq!(store::chat_phone(Some(&known), "120363000000000001@g.us", None), None);
        assert_eq!(store::phone_of("628123456789:3@s.whatsapp.net").as_deref(), Some("628123456789"));
        assert_eq!(store::phone_of(LID), None);
    }
}

#[cfg(test)]
mod typing_tests {
    use super::*;

    const PN: &str = "628123456789@s.whatsapp.net";
    const LID: &str = "111222333444555@lid";

    /// A watched chat's typing goes to the webhook, with the chat as WhatsApp
    /// addressed it and its number; anything else stays here.
    #[tokio::test]
    async fn a_watched_chat_tells_the_webhook() {
        let (hooks, mut told) = unbounded_channel();
        let (commands, _commands) = unbounded_channel();
        let state = Updater { shared: Arc::default(), ctx: egui::Context::default(), data_dir: std::env::temp_dir(), hooks, commands };
        let mut book = Book::default();
        book.apply(&store::lid_record(LID, PN));
        let (watching, now) = (Watching::default(), Instant::now());
        let mut next = move || told.try_recv().ok().map(|e: super::super::webhook::Event| (e.event, e.session, e.data));

        // Nobody watches: nothing is told.
        tell_typing(&state, "s1", &book, &watching, LID, None, Some(Activity::Typing));
        assert!(next().is_none());

        // Watched by number, heard under the LID the book knows it by.
        watching.watch(PN, vec![PN.to_owned()], now + Duration::from_secs(60), now, false);
        tell_typing(&state, "s1", &book, &watching, "111222333444555:3@lid", None, Some(Activity::Typing));
        let (event, session, data) = next().expect("typing is told");
        assert_eq!((event, session.as_str()), ("chat.typing", "s1"));
        assert_eq!(data, json!({ "chat": LID, "phone": "628123456789", "state": "typing" }));
        // Told again right away it is not news; a voice note being recorded is.
        tell_typing(&state, "s1", &book, &watching, LID, None, Some(Activity::Typing));
        assert!(next().is_none());
        tell_typing(&state, "s1", &book, &watching, PN, None, Some(Activity::Recording));
        assert_eq!(next().unwrap().2, json!({ "chat": PN, "phone": "628123456789", "state": "recording" }));
        // Their message ends it, once.
        tell_typing(&state, "s1", &book, &watching, LID, None, None);
        assert_eq!(next().unwrap().2["state"], "paused");
        tell_typing(&state, "s1", &book, &watching, LID, None, None);
        assert!(next().is_none());
        // Another chat of the same number is not watched.
        tell_typing(&state, "s1", &book, &watching, "628999000111@s.whatsapp.net", None, Some(Activity::Typing));
        assert!(next().is_none());

        // A LID the book cannot name: the number comes from the watch.
        let (unknown, empty) = (Watching::default(), Book::default());
        unknown.watch(PN, vec![PN.to_owned()], now + Duration::from_secs(60), now, false);
        unknown.known_as(PN, LID);
        tell_typing(&state, "s1", &empty, &unknown, LID, None, Some(Activity::Typing));
        assert_eq!(next().unwrap().2, json!({ "chat": LID, "phone": "628123456789", "state": "typing" }));
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use whatsapp_rust::wacore::types::events::{Connected, EventHandler, OfflineSyncCompleted};

    /// Every event `on_event` reads a number's state from is one of these;
    /// what floods in on a first link is not.
    #[test]
    fn lifecycle_kinds() {
        for kind in [EventKind::Connected, EventKind::PairSuccess, EventKind::PairingQrCode, EventKind::LoggedOut, EventKind::Disconnected] {
            assert!(is_lifecycle(kind), "{kind:?}");
        }
        for kind in [EventKind::ContactUpdate, EventKind::Messages, EventKind::Receipt, EventKind::HistorySync] {
            assert!(!is_lifecycle(kind), "{kind:?}");
        }
    }

    /// The bug: `Connected` right after one event per saved contact was the
    /// newest event on a full mailbox and was dropped. A burst far larger than
    /// that mailbox ever was must leave the lifecycle one untouched.
    #[tokio::test(flavor = "multi_thread")]
    async fn connected_survives_a_burst_of_other_events() {
        let path = std::env::temp_dir().join(format!("warust-lifecycle-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let device = SqliteStore::open(&path.to_string_lossy()).await.expect("store");
        // Built, never run: nothing connects.
        let bot = Bot::builder().with_backend(device).build().await.expect("bot");
        let client = bot.client();
        let (seen, mut kinds) = unbounded_channel();
        let (handler, _subscription) = subscribe_lifecycle(&client, move |event, _| {
            let seen = seen.clone();
            async move {
                let _ = seen.send(event.kind());
            }
        });

        for count in 0..20_000 {
            handler.handle_event(Arc::new(Event::OfflineSyncCompleted(OfflineSyncCompleted::builder().count(count).build())));
        }
        handler.handle_event(Arc::new(Event::Connected(Connected::builder().build())));

        let first = tokio::time::timeout(Duration::from_secs(10), kinds.recv()).await.expect("no event delivered");
        assert_eq!(first, Some(EventKind::Connected));
        assert_eq!(handler.stats().dropped_full, 0);
        let _ = std::fs::remove_file(&path);
    }
}
