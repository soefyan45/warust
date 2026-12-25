//! Chats and messages of one session, kept in memory as a [`Book`] and on disk
//! as JSON Lines (`data/chats/<session>.jsonl`, one record per line, replayed
//! at start). WhatsApp sends the history only once, at pairing, so it has to
//! be kept here.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use whatsapp_rust::serde_json::{self, Value, json};

#[derive(Clone, Debug, PartialEq)]
pub enum Delivery {
    /// Incoming message.
    Received,
    /// Waiting in the send queue.
    Queued,
    Sent,
    Delivered,
    Read,
    Failed(String),
}

impl Delivery {
    pub fn code(&self) -> String {
        match self {
            Self::Received => "received".into(),
            Self::Queued => "queued".into(),
            Self::Sent => "sent".into(),
            Self::Delivered => "delivered".into(),
            Self::Read => "read".into(),
            Self::Failed(reason) => format!("failed:{reason}"),
        }
    }

    fn parse(code: &str) -> Self {
        match code {
            "received" => Self::Received,
            // Still queued after a restart: the session sends it again (or
            // marks it failed) once it connects; see `session::restore_queue`.
            "queued" => Self::Queued,
            "sent" => Self::Sent,
            "delivered" => Self::Delivered,
            "read" => Self::Read,
            other => Self::Failed(other.strip_prefix("failed:").unwrap_or(other).to_owned()),
        }
    }

    /// Receipts only move forward: a late "delivered" never hides "read".
    fn rank(&self) -> u8 {
        match self {
            Self::Received => 0,
            Self::Queued => 1,
            Self::Failed(_) => 2,
            Self::Sent => 3,
            Self::Delivered => 4,
            Self::Read => 5,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ChatMsg {
    pub id: String,
    pub from_me: bool,
    /// Sender JID (group member, or the chat itself in a 1:1 chat).
    pub sender: String,
    pub text: String,
    /// Unix seconds.
    pub ts: i64,
    pub status: Delivery,
    pub media: Option<Media>,
    /// What this message replies to; for now only our replies to a status.
    pub quote: Option<Quote>,
    /// JIDs it mentions, as WhatsApp sent them (`…@s.whatsapp.net` or
    /// `…@lid`); the text holds `@<user part>` for each. Record key `men`.
    pub mentions: Vec<String>,
    /// An incoming group message that mentions this number. Record key `mme`.
    pub mentions_me: bool,
    /// Shown as "Diteruskan": it came in forwarded, or we forwarded it.
    pub forwarded: bool,
    /// Deleted for everyone by its sender: its content is gone (#72).
    pub deleted: bool,
    /// Its text or caption was edited after it was sent (#73).
    pub edited: bool,
    /// The preview of the link in its text (#203). Record key `lnk`.
    pub link: Option<LinkPreview>,
    /// Emoji reactions, one per person (#212); a taken-back one stays with
    /// an empty emoji so an older one cannot come back.
    pub reactions: Vec<Reaction>,
}

/// One person's emoji reaction on a message (#212).
#[derive(Clone, Debug, PartialEq)]
pub struct Reaction {
    /// Who reacted, as WhatsApp sent it (bare JID); unused for our own.
    pub sender: String,
    pub from_me: bool,
    /// Empty when it was taken back.
    pub emoji: String,
    /// When it was made, Unix milliseconds.
    pub ts: i64,
}

/// A link's title, description and picture, as a message carries it (#203).
#[derive(Clone, Debug, PartialEq)]
pub struct LinkPreview {
    /// The link as it is written in the text.
    pub url: String,
    pub title: String,
    pub description: Option<String>,
    /// The small picture, written to disk.
    pub thumb: Option<PathBuf>,
}

impl LinkPreview {
    fn parse(raw: &Value) -> Option<Self> {
        let text = |key: &str| raw.get(key).and_then(Value::as_str).map(str::to_owned);
        Some(Self { url: text("url")?, title: text("title").unwrap_or_default(), description: text("desc"), thumb: text("thumb").map(PathBuf::from) })
    }
}

impl ChatMsg {
    /// Stage 1 of forwarding: plain text only. Media, locations and
    /// contacts are only a label here, not something to send again.
    /// Media with a file that can go on as forwarded (#6 stage 2): not a call
    /// line; `downloaded` tells whether the file is here yet.
    pub fn forwardable_media(&self) -> Option<bool> {
        let media = self.media.as_ref().filter(|m| !self.deleted && m.kind != "call" && m.kind != "location")?;
        Some(media.file.as_ref().is_some_and(|f| f.is_file()))
    }

    pub fn forwardable(&self) -> bool {
        !self.deleted && self.media.is_none() && !self.text.trim().is_empty() && self.text != "[Lokasi]" && !self.text.starts_with("[Kontak]")
    }

    /// Reactions that show, oldest first.
    pub fn shown_reactions(&self) -> impl Iterator<Item = &Reaction> {
        self.reactions.iter().filter(|r| !r.emoji.is_empty())
    }

    /// Each emoji with how many chose it, the most chosen first (ties: the
    /// earliest first).
    pub fn reaction_counts(&self) -> Vec<(&str, usize)> {
        let mut counts: Vec<(&str, usize)> = Vec::new();
        for r in self.shown_reactions() {
            match counts.iter_mut().find(|(e, _)| *e == r.emoji) {
                Some((_, n)) => *n += 1,
                None => counts.push((&r.emoji, 1)),
            }
        }
        counts.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        counts
    }
}

/// Puts one person's reaction on a message: it replaces theirs unless it is
/// older. LID and phone-number senders count as one person.
fn put_reaction(list: &mut Vec<Reaction>, new: Reaction, lids: &HashMap<String, String>) {
    let who = |r: &Reaction| (!r.from_me).then(|| normalize_with(lids, &r.sender));
    let key = who(&new);
    match list.iter_mut().find(|r| who(r) == key) {
        Some(old) if old.ts > new.ts => {}
        Some(old) => *old = new,
        None => list.push(new),
    }
}

/// Prefers the phone-number JID of a LID once it is known.
fn normalize_with(lids: &HashMap<String, String>, jid: &str) -> String {
    let bare = bare(jid);
    if bare.ends_with("@lid")
        && let Some(pn) = lids.get(&bare)
    {
        return pn.clone();
    }
    bare
}

/// The phone number in a JID, as digits with the country code; none for a
/// LID, a group or anything else that is not a number.
pub fn phone_of(jid: &str) -> Option<String> {
    let (user, server) = jid.split_once('@')?;
    let user = user.split(':').next().unwrap_or(user);
    (server == "s.whatsapp.net" && !user.is_empty() && user.bytes().all(|b| b.is_ascii_digit())).then(|| user.to_owned())
}

/// The number of the other side of a private chat, for a webhook: the chat's
/// own JID when it is a number; for a LID, `alt` (the number a message or
/// receipt of that chat came with) or the number `book` knows it by. Never a
/// LID's digits, and none for a group, a channel or the status feed.
pub fn chat_phone(book: Option<&Book>, chat: &str, alt: Option<&str>) -> Option<String> {
    if let Some(phone) = phone_of(chat) {
        return Some(phone);
    }
    if !bare(chat).ends_with("@lid") {
        return None;
    }
    alt.and_then(phone_of).or_else(|| book.and_then(|b| phone_of(&b.normalize(chat))))
}

/// The message a reply quotes.
#[derive(Clone, Debug)]
pub struct Quote {
    pub id: String,
    /// Its text or caption, for the quote box.
    pub text: String,
    /// It is a status update (a comment or reaction on someone's status).
    pub status: bool,
}

/// A photo, video, sticker, voice note or document in a message.
#[derive(Clone, Debug)]
pub struct Media {
    /// `image`, `video`, `sticker`, `audio` or `document`.
    pub kind: String,
    pub name: Option<String>,
    pub size: Option<u64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Small inline preview that came with the message.
    pub thumb: Option<PathBuf>,
    /// The downloaded file, or the original for files sent from here.
    pub file: Option<PathBuf>,
    /// Voice notes: length in seconds and the waveform (0 to 100 per bar)
    /// the message carries, so the bubble draws before the file is here.
    pub seconds: Option<u32>,
    pub waveform: Vec<u8>,
    /// A voice note (push to talk), not another audio file.
    pub voice: bool,
    /// The stored record, which `media::download` reads.
    pub raw: Value,
}

impl Media {
    fn parse(raw: &Value) -> Option<Self> {
        let text = |key: &str| raw.get(key).and_then(Value::as_str).map(str::to_owned);
        let number = |key: &str| raw.get(key).and_then(Value::as_u64);
        Some(Self {
            kind: text("k")?,
            name: text("name"),
            size: number("size"),
            width: number("w").map(|n| n as u32),
            height: number("h").map(|n| n as u32),
            thumb: text("thumb").map(PathBuf::from),
            file: text("file").map(PathBuf::from),
            seconds: number("secs").map(|n| n as u32),
            waveform: text("wave").map(|h| unhex(&h)).unwrap_or_default(),
            voice: raw.get("ptt").and_then(Value::as_bool).unwrap_or(false)
                || text("mime").is_some_and(|m| m.contains("opus") || m.starts_with("audio/ogg")),
            raw: raw.clone(),
        })
    }

    /// A shared place (#191): its latitude and longitude.
    pub fn place(&self) -> Option<(f64, f64)> {
        if self.kind != "location" {
            return None;
        }
        Some((self.raw.get("lat")?.as_f64()?, self.raw.get("lng")?.as_f64()?))
    }

    /// Whether it can be downloaded from WhatsApp's servers.
    pub fn downloadable(&self) -> bool {
        self.raw.get("dl").is_some_and(|d| !d.is_null())
    }
}

#[derive(Clone, Debug)]
pub struct Chat {
    /// Normalized JID: phone-number form when the LID mapping is known.
    pub jid: String,
    pub unread: u32,
    pub messages: Vec<ChatMsg>,
    /// When the chat was marked done (Unix seconds); a later incoming message
    /// makes it need a reply again.
    pub done_at: Option<i64>,
    /// Archived (here or on the phone): hidden from the main list. New
    /// messages do not bring it back, as in WhatsApp.
    pub archived: bool,
    /// Pinned messages, oldest pin first; may include expired ones.
    pub pins: Vec<Pin>,
    /// Muted until this time (Unix seconds; `i64::MAX` for always), here or
    /// on the phone: no notification while it lasts (#87).
    pub muted_until: Option<i64>,
    /// Pinned on the phone: when (Unix seconds). Pinned chats head All.
    pub pinned_at: Option<i64>,
}

/// How long a pinned message stays pinned (the choices WhatsApp offers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinLength {
    Hours24,
    Days7,
    Days30,
}

impl PinLength {
    pub fn secs(self) -> i64 {
        match self {
            Self::Hours24 => 86_400,
            Self::Days7 => 604_800,
            Self::Days30 => 2_592_000,
        }
    }

    /// The API name: `24h`, `7d` or `30d`.
    pub fn code(self) -> &'static str {
        match self {
            Self::Hours24 => "24h",
            Self::Days7 => "7d",
            Self::Days30 => "30d",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        match code {
            "24h" => Some(Self::Hours24),
            "7d" => Some(Self::Days7),
            "30d" => Some(Self::Days30),
            _ => None,
        }
    }

    /// Nearest choice for a duration that came in a pin message from the phone.
    pub fn from_secs(secs: i64) -> Self {
        match secs {
            s if s <= 0 => Self::Days7,
            s if s <= Self::Hours24.secs() => Self::Hours24,
            s if s <= Self::Days7.secs() => Self::Days7,
            _ => Self::Days30,
        }
    }
}

/// A pinned message.
#[derive(Clone, Debug, PartialEq)]
pub struct Pin {
    pub id: String,
    /// When it was pinned (Unix seconds).
    pub ts: i64,
    /// When the pin lapses (Unix seconds).
    pub expires: i64,
}

impl Chat {
    /// Whether the chat is muted at `now` (Unix seconds).
    pub fn is_muted(&self, now: i64) -> bool {
        self.muted_until.is_some_and(|until| until > now)
    }

    /// Pins that have not lapsed at `now`, oldest pin first (the last is the latest).
    pub fn active_pins(&self, now: i64) -> Vec<&Pin> {
        self.pins.iter().filter(|p| p.expires > now).collect()
    }

    pub fn is_pinned(&self, msg_id: &str, now: i64) -> bool {
        self.pins.iter().any(|p| p.id == msg_id && p.expires > now)
    }

    /// Time of the contact's latest message, 0 when there is none.
    pub fn last_incoming_ts(&self) -> i64 {
        self.messages.iter().rev().find(|m| !m.from_me).map(|m| m.ts).unwrap_or(0)
    }

    /// Marked done, and nothing came in since.
    pub fn is_done(&self) -> bool {
        self.done_at.is_some_and(|at| at >= self.last_incoming_ts())
    }

    /// A private chat whose last message is from the contact and that is not
    /// marked done ("Perlu balas"); a group only while `mention_pending`.
    pub fn needs_reply(&self) -> bool {
        if self.is_group() {
            return self.mention_pending();
        }
        self.messages.last().is_some_and(|m| !m.from_me) && !self.is_done()
    }

    /// A group message mentioning this number came after our last message in
    /// the chat and after it was marked done (the `@` badge).
    pub fn mention_pending(&self) -> bool {
        if !self.is_group() {
            return false;
        }
        // Newest first: stop at our own message or at anything already done.
        let done_at = self.done_at.unwrap_or(0);
        for m in self.messages.iter().rev() {
            if m.from_me || m.ts <= done_at {
                return false;
            }
            if m.mentions_me {
                return true;
            }
        }
        false
    }

    pub fn last_ts(&self) -> i64 {
        self.messages.last().map(|m| m.ts).unwrap_or(0)
    }

    pub fn is_group(&self) -> bool {
        self.jid.ends_with("@g.us")
    }
}

/// The chat id WhatsApp uses for everyone's status updates.
pub const STATUS_CHAT: &str = "status@broadcast";

/// Status updates last a day.
pub const STATUS_LIFETIME: i64 = 24 * 3600;

/// One status update (text, photo or video) from a contact or from this number.
#[derive(Clone, Debug)]
pub struct StatusPost {
    pub id: String,
    /// Poster JID as WhatsApp sent it (needed for the "seen" receipt).
    pub sender: String,
    pub from_me: bool,
    pub text: String,
    pub ts: i64,
    pub media: Option<Media>,
    /// ARGB of a text status's background and text.
    pub background: Option<u32>,
    pub text_color: Option<u32>,
    /// A "seen" receipt went out for it.
    pub seen: bool,
}

impl StatusPost {
    /// The text without the `[Gambar]`-style label a picture already shows.
    pub fn caption(&self) -> String {
        if self.media.is_some() && self.text.starts_with('[') {
            self.text.split_once(']').map(|(_, rest)| rest.trim().to_owned()).unwrap_or_default()
        } else {
            self.text.clone()
        }
    }
}

/// All chats of a session, newest first.
#[derive(Clone, Default)]
pub struct Book {
    /// Chats with at least one message.
    pub chats: Vec<Chat>,
    /// Contact names from the phone and group subjects.
    names: HashMap<String, String>,
    /// Names people set for themselves; used when there is no contact name.
    push_names: HashMap<String, String>,
    /// LID user → phone-number JID, from history sync and incoming messages.
    lid_to_pn: HashMap<String, String>,
    /// Queued id → the id WhatsApp gave the message once sent.
    pub aliases: HashMap<String, String>,
    /// Business accounts' verified names and their level (`high` for an
    /// official account), by normalized JID (#195).
    biz: HashMap<String, (String, Option<String>)>,
    /// Status updates, oldest first; kept apart from the chats.
    pub statuses: Vec<StatusPost>,
    /// Archived chats (normalized JIDs), also those without messages yet, so
    /// an archive record that comes before the history still counts.
    archived: HashSet<String>,
    /// Muted chats (normalized JIDs) and until when, like `archived`.
    muted: HashMap<String, i64>,
    /// Pinned chats (normalized JIDs) and when, like `archived`.
    pinned: HashMap<String, i64>,
    /// The phone's chat pins were read in full once, like `mutes_synced`.
    pub pins_synced: bool,
    /// The phone's mutes were read in full once (#87): a number linked
    /// before warust read mutes gets them on its next connection.
    pub mutes_synced: bool,
    /// Contacts whose status updates are muted (normalized JIDs, #101), and
    /// whether those were read in full once like `mutes_synced`.
    status_muted: HashSet<String>,
    pub status_mutes_synced: bool,
    /// The phone's saved contacts were read in full once (#115), like
    /// `mutes_synced`.
    pub contacts_synced: bool,
    /// Messages deleted for me: history repeating them does not bring them back.
    hidden: HashSet<String>,
    /// Messages read on the phone before they reached warust (#8): a
    /// `readto` for them came first, so it waits for them here.
    read_early: HashSet<String>,
    /// Reactions that came before their message (history order, #212).
    reactions_early: HashMap<String, Vec<Reaction>>,
}

impl Book {
    /// Prefer the phone-number JID so a contact seen as LID and as number is one chat.
    pub fn normalize(&self, jid: &str) -> String {
        normalize_with(&self.lid_to_pn, jid)
    }

    /// Whether `chat` already has the message `id`.
    pub fn holds(&self, chat: &str, id: &str) -> bool {
        let chat = self.normalize(chat);
        self.chats.iter().find(|c| c.jid == chat).is_some_and(|c| c.messages.iter().rev().any(|m| m.id == id))
    }

    /// Phone contacts with a name (JID, name), by name: what a contact card
    /// can be made of.
    pub fn contacts(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .names
            .iter()
            .filter(|(jid, name)| jid.ends_with("@s.whatsapp.net") && !name.trim().is_empty())
            .map(|(jid, name)| (jid.clone(), name.clone()))
            .collect();
        out.sort_by_key(|(_, name)| name.to_lowercase());
        out
    }

    /// Whether `jid`'s status updates are muted (#101).
    pub fn status_muted(&self, jid: &str) -> bool {
        self.status_muted.contains(&self.normalize(jid))
    }

    /// Contact name or group subject, else the person's own push name.
    pub fn name_of(&self, jid: &str) -> Option<&str> {
        let jid = self.normalize(jid);
        // A name that shows nothing counts as none (#168).
        let shown = |n: &&String| !blank_name(n);
        self.names
            .get(&jid)
            .filter(shown)
            .or_else(|| self.biz.get(&jid).map(|(name, _)| name).filter(shown))
            .or_else(|| self.push_names.get(&jid).filter(shown))
            .map(String::as_str)
    }

    /// A business account's verified name and level, as last recorded (#195).
    pub fn biz_of(&self, jid: &str) -> Option<(&str, Option<&str>)> {
        self.biz.get(&self.normalize(jid)).map(|(name, level)| (name.as_str(), level.as_deref()))
    }

    /// An official business account: verified at level `high` (#195).
    pub fn official(&self, jid: &str) -> bool {
        self.biz_of(jid).is_some_and(|(_, level)| level == Some("high"))
    }

    /// `text` with each `@<user part>` of `mentions` shown as `@<name>`. A
    /// token only counts at a word boundary on both sides (`@6281` is not in
    /// `@62812`); a mention with no known name shows the masked number.
    pub fn with_mention_names(&self, text: &str, mentions: &[String]) -> String {
        if mentions.is_empty() || !text.contains('@') {
            return text.to_owned();
        }
        let user = |jid: &str| {
            let u = jid.split('@').next().unwrap_or(jid);
            u.split(':').next().unwrap_or(u).to_owned()
        };
        let named: Vec<(String, String)> = mentions
            .iter()
            .map(|jid| (user(jid), self.name_of(jid).filter(|n| !n.is_empty()).map(str::to_owned).unwrap_or_else(|| short_jid(jid))))
            .filter(|(token, _)| !token.is_empty())
            .collect();
        let mut out = String::with_capacity(text.len());
        let mut prev: Option<char> = None;
        let mut rest = text;
        while let Some(c) = rest.chars().next() {
            let hit = (c == '@' && prev.is_none_or(|p| !p.is_alphanumeric()))
                .then(|| {
                    named
                        .iter()
                        .filter(|(token, _)| {
                            rest[1..].strip_prefix(token.as_str()).is_some_and(|after| after.chars().next().is_none_or(|n| !n.is_alphanumeric()))
                        })
                        .max_by_key(|(token, _)| token.len())
                })
                .flatten();
            match hit {
                Some((token, name)) => {
                    out.push('@');
                    out.push_str(name);
                    prev = name.chars().next_back();
                    rest = &rest[1 + token.len()..];
                }
                None => {
                    out.push(c);
                    prev = Some(c);
                    rest = &rest[c.len_utf8()..];
                }
            }
        }
        out
    }

    /// Status updates of the last 24 hours by poster (normalized JID, or
    /// `None` for this number), newest poster first; posts oldest first.
    pub fn status_feed(&self, now: i64) -> Vec<(Option<String>, Vec<&StatusPost>)> {
        let mut feed: Vec<(Option<String>, Vec<&StatusPost>)> = Vec::new();
        for post in self.statuses.iter().filter(|s| now - s.ts < STATUS_LIFETIME) {
            let poster = (!post.from_me).then(|| self.normalize(&post.sender));
            match feed.iter_mut().find(|(p, _)| *p == poster) {
                Some((_, posts)) => posts.push(post),
                None => feed.push((poster, vec![post])),
            }
        }
        feed.sort_by_key(|(poster, posts)| {
            (poster.is_some(), std::cmp::Reverse(posts.last().map(|p| p.ts).unwrap_or(0)))
        });
        feed
    }

    /// The media of a message or a status update.
    pub fn media_of(&self, msg_id: &str) -> Option<&Media> {
        self.chats
            .iter()
            .flat_map(|c| &c.messages)
            .find(|m| m.id == msg_id)
            .and_then(|m| m.media.as_ref())
            .or_else(|| self.statuses.iter().find(|s| s.id == msg_id).and_then(|s| s.media.as_ref()))
    }

    fn chat_mut(&mut self, jid: &str) -> &mut Chat {
        if let Some(i) = self.chats.iter().position(|c| c.jid == jid) {
            return &mut self.chats[i];
        }
        self.chats.push(Chat {
            jid: jid.to_owned(),
            unread: 0,
            messages: Vec::new(),
            done_at: None,
            archived: self.archived.contains(jid),
            pins: Vec::new(),
            muted_until: self.muted.get(jid).copied(),
            pinned_at: self.pinned.get(jid).copied(),
        });
        self.chats.last_mut().expect("just pushed")
    }

    fn sort(&mut self) {
        self.chats.sort_by_key(|c| std::cmp::Reverse(c.last_ts()));
    }

    /// Every LID in the book (#192): 1:1 chats, senders, mentions and status
    /// posters, each once, whether or not a number is known for it.
    pub fn lids(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        let chats = self.chats.iter().flat_map(|c| {
            std::iter::once(c.jid.as_str()).chain(c.messages.iter().flat_map(|m| std::iter::once(m.sender.as_str()).chain(m.mentions.iter().map(String::as_str))))
        });
        chats
            .chain(self.statuses.iter().map(|s| s.sender.as_str()))
            .map(bare)
            .filter(|jid| jid.ends_with("@lid") && seen.insert(jid.clone()))
            .collect()
    }

    /// A LID mapping learned after messages came under the LID (#192): that
    /// chat joins the number's, with its messages (each once), unread count
    /// and names, so one person is one chat.
    fn merge_lid_chat(&mut self, lid: &str, pn: &str) {
        for names in [&mut self.names, &mut self.push_names] {
            if let Some(name) = names.remove(lid) {
                names.entry(pn.to_owned()).or_insert(name);
            }
        }
        let Some(at) = self.chats.iter().position(|c| c.jid == lid) else { return };
        let mut old = self.chats.remove(at);
        let Some(chat) = self.chats.iter_mut().find(|c| c.jid == pn) else {
            old.jid = pn.to_owned();
            old.archived |= self.archived.contains(pn);
            old.muted_until = old.muted_until.or_else(|| self.muted.get(pn).copied());
            old.pinned_at = old.pinned_at.or_else(|| self.pinned.get(pn).copied());
            self.chats.push(old);
            return;
        };
        for message in old.messages {
            if !chat.messages.iter().any(|m| m.id == message.id) {
                let at = chat.messages.partition_point(|m| m.ts <= message.ts);
                chat.messages.insert(at, message);
            }
        }
        chat.unread += old.unread;
        chat.archived |= old.archived;
        chat.done_at = chat.done_at.max(old.done_at);
        chat.muted_until = chat.muted_until.or(old.muted_until);
        chat.pinned_at = chat.pinned_at.or(old.pinned_at);
        for pin in old.pins {
            if !chat.pins.iter().any(|p| p.id == pin.id) {
                chat.pins.push(pin);
            }
        }
    }

    pub(super) fn apply(&mut self, record: &Value) {
        let text = |key: &str| record.get(key).and_then(Value::as_str).map(str::to_owned);
        match record.get("t").and_then(Value::as_str) {
            Some("lid") => {
                if let (Some(lid), Some(pn)) = (text("lid"), text("pn")) {
                    let (lid, pn) = (bare(&lid), bare(&pn));
                    // An archive record may have come before this mapping.
                    if self.archived.remove(&lid) {
                        self.archived.insert(pn.clone());
                        if let Some(c) = self.chats.iter_mut().find(|c| c.jid == pn) {
                            c.archived = true;
                        }
                    }
                    // A pin too.
                    if let Some(at) = self.pinned.remove(&lid) {
                        self.pinned.insert(pn.clone(), at);
                        if let Some(c) = self.chats.iter_mut().find(|c| c.jid == pn) {
                            c.pinned_at = Some(at);
                        }
                    }
                    if let Some(until) = self.muted.remove(&lid) {
                        self.muted.entry(pn.clone()).or_insert(until);
                    }
                    self.merge_lid_chat(&lid, &pn);
                    self.lid_to_pn.insert(lid, pn);
                }
            }
            Some("name") => {
                if let (Some(chat), Some(name)) = (text("chat"), text("name")) {
                    self.names.insert(self.normalize(&chat), name);
                }
            }
            // A contact no longer saved on the phone (#115): its push name shows again.
            Some("unname") => {
                if let Some(chat) = text("chat") {
                    self.names.remove(&self.normalize(&chat));
                }
            }
            // A business account's verified name; a record without a level
            // (from the history) keeps the one known (#195).
            Some("biz") => {
                if let (Some(jid), Some(name)) = (text("jid"), text("name").filter(|n| !blank_name(n))) {
                    let jid = self.normalize(&jid);
                    let level = text("lvl").or_else(|| self.biz.get(&jid).and_then(|(_, level)| level.clone()));
                    self.biz.insert(jid, (name, level));
                }
            }
            Some("push") => {
                // A push name that shows nothing is no name (#168).
                if let (Some(jid), Some(name)) = (text("jid"), text("name").filter(|n| !blank_name(n))) {
                    self.push_names.insert(self.normalize(&jid), name);
                }
            }
            Some("msg") => {
                let (Some(chat), Some(id)) = (text("chat"), text("id")) else {
                    return;
                };
                if chat == STATUS_CHAT {
                    let post = StatusPost {
                        id,
                        sender: text("from").unwrap_or_default(),
                        from_me: record.get("me").and_then(Value::as_bool).unwrap_or(false),
                        text: text("text").unwrap_or_default(),
                        ts: record.get("ts").and_then(Value::as_i64).unwrap_or(0),
                        media: record.get("media").and_then(Media::parse),
                        background: record.get("bg").and_then(Value::as_u64).map(|n| n as u32),
                        text_color: record.get("fg").and_then(Value::as_u64).map(|n| n as u32),
                        seen: false,
                    };
                    if !self.statuses.iter().any(|s| s.id == post.id) {
                        let at = self.statuses.partition_point(|s| s.ts <= post.ts);
                        self.statuses.insert(at, post);
                    }
                    return;
                }
                if self.hidden.contains(&id) {
                    return;
                }
                let jid = self.normalize(&chat);
                let mut message = ChatMsg {
                    id,
                    from_me: record.get("me").and_then(Value::as_bool).unwrap_or(false),
                    sender: text("from").unwrap_or_default(),
                    text: text("text").unwrap_or_default(),
                    ts: record.get("ts").and_then(Value::as_i64).unwrap_or(0),
                    status: Delivery::parse(&text("s").unwrap_or_default()),
                    media: record.get("media").and_then(Media::parse),
                    quote: record.get("q").and_then(|q| {
                        Some(Quote {
                            id: q.get("id")?.as_str()?.to_owned(),
                            text: q.get("text").and_then(Value::as_str).unwrap_or_default().to_owned(),
                            status: q.get("st").and_then(Value::as_bool).unwrap_or(false),
                        })
                    }),
                    mentions: record
                        .get("men")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(|j| j.as_str().map(str::to_owned)).collect())
                        .unwrap_or_default(),
                    mentions_me: record.get("mme").and_then(Value::as_bool).unwrap_or(false),
                    forwarded: record.get("fw").and_then(Value::as_bool).unwrap_or(false),
                    deleted: false,
                    edited: false,
                    link: record.get("lnk").and_then(LinkPreview::parse),
                    reactions: Vec::new(),
                };
                for reaction in self.reactions_early.remove(&message.id).unwrap_or_default() {
                    put_reaction(&mut message.reactions, reaction, &self.lid_to_pn);
                }
                let unread = record.get("unread").and_then(Value::as_bool).unwrap_or(false);
                let read_early = self.read_early.remove(&message.id);
                let chat = self.chat_mut(&jid);
                if let Some(existing) = chat.messages.iter_mut().find(|m| m.id == message.id) {
                    // History may repeat a message we already have.
                    if message.status.rank() > existing.status.rank() {
                        existing.status = message.status;
                    }
                    if existing.media.is_none() && !existing.deleted {
                        existing.media = message.media;
                    }
                    if existing.link.is_none() && !existing.deleted {
                        existing.link = message.link;
                    }
                    return;
                }
                if unread {
                    chat.unread += 1;
                }
                let at = chat.messages.partition_point(|m| m.ts <= message.ts);
                chat.messages.insert(at, message);
                // Read on the phone already: only what came after it is unread.
                if read_early {
                    chat.unread = chat.unread.min(chat.messages[at + 1..].iter().filter(|m| !m.from_me).count() as u32);
                }
            }
            Some("status") => {
                if let (Some(id), Some(code)) = (text("id"), text("s")) {
                    let status = Delivery::parse(&code);
                    for chat in &mut self.chats {
                        if let Some(m) = chat.messages.iter_mut().find(|m| m.id == id) {
                            // Failures may replace "queued", and a retry puts a failed
                            // message back in the queue; receipts only move forward.
                            let retry = matches!(status, Delivery::Queued) && matches!(m.status, Delivery::Failed(_));
                            if status.rank() > m.status.rank() || matches!(status, Delivery::Failed(_)) || retry {
                                m.status = status;
                            }
                            return;
                        }
                    }
                }
            }
            Some("hide") => {
                // Deleted for me: the message leaves the chat for good.
                if let Some(id) = text("id") {
                    for chat in &mut self.chats {
                        chat.messages.retain(|m| m.id != id);
                    }
                    self.chats.retain(|c| !c.messages.is_empty());
                    self.hidden.insert(id);
                }
            }
            Some("edit") => {
                // A new text, or a new caption under the media's "[Gambar]"-style label.
                if let (Some(id), Some(new)) = (text("id"), text("text")) {
                    for chat in &mut self.chats {
                        if let Some(m) = chat.messages.iter_mut().find(|m| m.id == id && !m.deleted) {
                            m.text = match (&m.media, m.text.split_once(']')) {
                                (Some(_), Some((label, _))) if m.text.starts_with('[') => format!("{label}] {new}").trim_end().to_owned(),
                                _ => new,
                            };
                            // An edit that takes the link out takes its preview too.
                            if m.link.as_ref().is_some_and(|l| !m.text.contains(&l.url)) {
                                m.link = None;
                            }
                            m.edited = true;
                            return;
                        }
                    }
                }
            }
            Some("del") => {
                // Deleted for everyone: keep the bubble, drop what it said.
                if let Some(id) = text("id") {
                    for chat in &mut self.chats {
                        if let Some(m) = chat.messages.iter_mut().find(|m| m.id == id) {
                            m.deleted = true;
                            m.text.clear();
                            m.media = None;
                            m.link = None;
                            m.quote = None;
                            m.mentions.clear();
                            m.mentions_me = false;
                            m.reactions.clear();
                            return;
                        }
                    }
                }
            }
            // An emoji reaction, or one taken back (#212).
            Some("react") => {
                let (Some(id), Some(emoji)) = (text("id"), text("emoji")) else {
                    return;
                };
                let reaction = Reaction {
                    sender: text("from").map(|f| bare(&f)).unwrap_or_default(),
                    from_me: record.get("me").and_then(Value::as_bool).unwrap_or(false),
                    emoji,
                    ts: record.get("ts").and_then(Value::as_i64).unwrap_or(0),
                };
                let lids = &self.lid_to_pn;
                match self.chats.iter_mut().flat_map(|c| c.messages.iter_mut()).find(|m| m.id == id) {
                    Some(m) if !m.deleted => put_reaction(&mut m.reactions, reaction, lids),
                    Some(_) => {}
                    None => put_reaction(self.reactions_early.entry(id).or_default(), reaction, lids),
                }
            }
            Some("rekey") => {
                // A queued message got its real id from the server.
                if let (Some(old), Some(new)) = (text("old"), text("new")) {
                    self.aliases.insert(old.clone(), new.clone());
                    for chat in &mut self.chats {
                        if let Some(m) = chat.messages.iter_mut().find(|m| m.id == old) {
                            m.id = new;
                            return;
                        }
                    }
                }
            }
            Some("file") => {
                // A received file was downloaded.
                if let (Some(id), Some(path)) = (text("id"), text("path")) {
                    if let Some(media) = self.statuses.iter_mut().find(|s| s.id == id).and_then(|s| s.media.as_mut()) {
                        media.file = Some(PathBuf::from(path));
                        return;
                    }
                    for chat in &mut self.chats {
                        if let Some(media) = chat.messages.iter_mut().find(|m| m.id == id).and_then(|m| m.media.as_mut()) {
                            media.file = Some(PathBuf::from(path));
                            return;
                        }
                    }
                }
            }
            Some("done") => {
                // ts 0 takes the mark off again.
                if let Some(chat) = text("chat") {
                    let jid = self.normalize(&chat);
                    let at = record.get("ts").and_then(Value::as_i64).unwrap_or(0);
                    if let Some(c) = self.chats.iter_mut().find(|c| c.jid == jid) {
                        c.done_at = (at > 0).then_some(at);
                    }
                }
            }
            // Only marks written once the collection really synced count
            // (#169); older ones were written even when it had not.
            Some("mutesync") if synced_mark(record) => self.mutes_synced = true,
            Some("smutesync") if synced_mark(record) => self.status_mutes_synced = true,
            Some("csync") if synced_mark(record) => self.contacts_synced = true,
            Some("pinsync") if synced_mark(record) => self.pins_synced = true,
            Some("chatpin") => {
                // `v` is when it was pinned; none (or null) unpins it.
                if let Some(chat) = text("chat") {
                    let jid = self.normalize(&chat);
                    let at = record.get("v").and_then(Value::as_i64);
                    match at {
                        Some(at) => self.pinned.insert(jid.clone(), at),
                        None => self.pinned.remove(&jid),
                    };
                    if let Some(c) = self.chats.iter_mut().find(|c| c.jid == jid) {
                        c.pinned_at = at;
                    }
                }
            }
            Some("smute") => {
                if let Some(jid) = text("jid") {
                    let jid = self.normalize(&jid);
                    if record.get("v").and_then(Value::as_bool).unwrap_or(true) {
                        self.status_muted.insert(jid);
                    } else {
                        self.status_muted.remove(&jid);
                    }
                }
            }
            Some("mute") => {
                // `until` 0 (or missing) unmutes.
                if let Some(chat) = text("chat") {
                    let jid = self.normalize(&chat);
                    let until = record.get("until").and_then(Value::as_i64).filter(|t| *t > 0);
                    match until {
                        Some(t) => self.muted.insert(jid.clone(), t),
                        None => self.muted.remove(&jid),
                    };
                    if let Some(c) = self.chats.iter_mut().find(|c| c.jid == jid) {
                        c.muted_until = until;
                    }
                }
            }
            Some("archive") => {
                // A missing `v` means archived; `false` takes it out again.
                if let Some(chat) = text("chat") {
                    let jid = self.normalize(&chat);
                    let on = record.get("v").and_then(Value::as_bool).unwrap_or(true);
                    if on {
                        self.archived.insert(jid.clone());
                    } else {
                        self.archived.remove(&jid);
                    }
                    if let Some(c) = self.chats.iter_mut().find(|c| c.jid == jid) {
                        c.archived = on;
                    }
                }
            }
            Some("unread") => {
                // Local "Tandai belum dibaca": at least one unread until opened.
                if let Some(chat) = text("chat") {
                    let jid = self.normalize(&chat);
                    if let Some(c) = self.chats.iter_mut().find(|c| c.jid == jid) {
                        c.unread = c.unread.max(1);
                    }
                }
            }
            Some("pin") => {
                // Only for chats we already have; a pin never creates an empty chat.
                if let (Some(chat), Some(id)) = (text("chat"), text("id")) {
                    let jid = self.normalize(&chat);
                    let ts = record.get("ts").and_then(Value::as_i64).unwrap_or(0);
                    let expires = record.get("exp").and_then(Value::as_i64).unwrap_or(ts + PinLength::Days7.secs());
                    if let Some(c) = self.chats.iter_mut().find(|c| c.jid == jid) {
                        c.pins.retain(|p| p.id != id);
                        c.pins.push(Pin { id, ts, expires });
                        c.pins.sort_by_key(|p| p.ts);
                    }
                }
            }
            Some("unpin") => {
                if let (Some(chat), Some(id)) = (text("chat"), text("id")) {
                    let jid = self.normalize(&chat);
                    if let Some(c) = self.chats.iter_mut().find(|c| c.jid == jid) {
                        c.pins.retain(|p| p.id != id);
                    }
                }
            }
            Some("stseen") => {
                if let Some(id) = text("id") {
                    if let Some(post) = self.statuses.iter_mut().find(|s| s.id == id) {
                        post.seen = true;
                    }
                }
            }
            // Read on the phone (#8): what came in after the newest message
            // it read stays unread. Ids we don't have change nothing.
            Some("readto") => {
                let ids: Vec<&str> = record.get("ids").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
                if let Some(chat) = text("chat") {
                    let jid = self.normalize(&chat);
                    let found = self.chats.iter_mut().find(|c| c.jid == jid).and_then(|c| {
                        let at = c.messages.iter().rposition(|m| ids.contains(&m.id.as_str()))?;
                        let after = c.messages[at + 1..].iter().filter(|m| !m.from_me).count() as u32;
                        c.unread = c.unread.min(after);
                        Some(())
                    });
                    // None of them here yet (#8): they count as read once they come.
                    if found.is_none() {
                        self.read_early.extend(ids.iter().map(|id| (*id).to_owned()));
                    }
                }
            }
            Some("seen") => {
                if let Some(chat) = text("chat") {
                    let jid = self.normalize(&chat);
                    if let Some(c) = self.chats.iter_mut().find(|c| c.jid == jid) {
                        c.unread = 0;
                    }
                }
            }
            _ => {}
        }
    }
}

/// Whether `name` shows nothing: only whitespace and invisible format
/// characters such as a left-to-right mark or a zero-width space (#168).
pub fn blank_name(name: &str) -> bool {
    name.chars().all(|c| c.is_whitespace() || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}' | '\u{180E}' | '\u{3164}' | '\u{115F}' | '\u{1160}'))
}

/// Short, masked form of a JID for small labels; never a full number.
pub fn short_jid(jid: &str) -> String {
    let jid = bare(jid);
    let jid = jid.as_str();
    let user = jid.split('@').next().unwrap_or(jid);
    let tail: String = user.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    if jid.ends_with("@s.whatsapp.net") {
        super::session::mask_phone(jid)
    } else if jid.ends_with("@g.us") {
        crate::trf!("group …{tail}", "grup …{tail}")
    } else {
        format!("lid …{tail}")
    }
}

/// `user:device@server` → `user@server`.
pub fn bare(jid: &str) -> String {
    match jid.split_once('@') {
        Some((user, server)) => format!("{}@{server}", user.split(':').next().unwrap_or(user)),
        None => jid.to_owned(),
    }
}

/// Appends records to the session's JSON Lines file and applies them to the book.
pub struct Store {
    file: Option<File>,
}

impl Store {
    pub fn path(data_dir: &Path, session: &str) -> PathBuf {
        data_dir.join("chats").join(format!("{session}.jsonl"))
    }

    /// Opens (or creates) the file and replays it into a new book.
    pub fn open(path: &Path) -> (Self, Book) {
        let mut book = Book::default();
        if let Ok(file) = File::open(path) {
            for line in BufReader::new(file).lines().map_while(Result::ok) {
                if let Ok(record) = serde_json::from_str::<Value>(&line) {
                    book.apply(&record);
                }
            }
        }
        book.sort();
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| log::error!("cannot open {}: {e}", path.display()))
            .ok();
        (Self { file }, book)
    }

    pub fn write(&mut self, book: &mut Book, records: &[Value]) {
        let mut lines = String::new();
        for record in records {
            book.apply(record);
            lines.push_str(&record.to_string());
            lines.push('\n');
        }
        book.sort();
        if let Some(file) = &mut self.file {
            if let Err(e) = file.write_all(lines.as_bytes()) {
                log::error!("cannot write chat store: {e}");
            }
        }
    }
}

pub fn msg_record(chat: &str, id: &str, from_me: bool, from: &str, text: &str, ts: i64, status: &Delivery, unread: bool) -> Value {
    json!({ "t": "msg", "chat": chat, "id": id, "me": from_me, "from": from, "text": text, "ts": ts, "s": status.code(), "unread": unread })
}

/// Adds the media part (from `media::describe`) to a msg record.
pub fn with_media(mut record: Value, media: Option<Value>) -> Value {
    if let (Some(media), Some(object)) = (media, record.as_object_mut()) {
        object.insert("media".to_owned(), media);
    }
    record
}

/// Adds who the message mentions (`men`) and whether it mentions this number
/// (`mme`); keys are left out when empty/false so old files stay the same.
pub fn with_mentions(mut record: Value, mentions: &[String], mentions_me: bool) -> Value {
    if let Some(object) = record.as_object_mut() {
        if !mentions.is_empty() {
            object.insert("men".to_owned(), json!(mentions));
        }
        if mentions_me {
            object.insert("mme".to_owned(), true.into());
        }
    }
    record
}

/// Marks a msg record as forwarded (absent means not).
pub fn with_forwarded(mut record: Value, forwarded: bool) -> Value {
    if let (true, Some(object)) = (forwarded, record.as_object_mut()) {
        object.insert("fw".to_owned(), true.into());
    }
    record
}

/// Adds the preview of its link (`lnk`, from `link::record`) to a msg record.
pub fn with_link(mut record: Value, link: Option<Value>) -> Value {
    if let (Some(link), Some(object)) = (link, record.as_object_mut()) {
        object.insert("lnk".to_owned(), link);
    }
    record
}

/// Adds what the message quotes to its msg record.
pub fn with_quote(mut record: Value, quote: &Quote) -> Value {
    if let Some(object) = record.as_object_mut() {
        object.insert("q".to_owned(), json!({ "id": quote.id, "text": quote.text, "st": quote.status }));
    }
    record
}

/// Adds a text status's colours to its msg record.
pub fn with_colors(mut record: Value, background: Option<u32>, text: Option<u32>) -> Value {
    if let Some(object) = record.as_object_mut() {
        if let Some(bg) = background {
            object.insert("bg".to_owned(), bg.into());
        }
        if let Some(fg) = text {
            object.insert("fg".to_owned(), fg.into());
        }
    }
    record
}

pub fn status_seen_record(id: &str) -> Value {
    json!({ "t": "stseen", "id": id })
}

pub fn file_record(id: &str, path: &Path) -> Value {
    json!({ "t": "file", "id": id, "path": path.to_string_lossy() })
}

pub fn status_record(id: &str, status: &Delivery) -> Value {
    json!({ "t": "status", "id": id, "s": status.code() })
}

pub fn name_record(chat: &str, name: &str) -> Value {
    json!({ "t": "name", "chat": chat, "name": name })
}

/// `chat` is no longer a saved contact on the phone (#115).
pub fn unname_record(chat: &str) -> Value {
    json!({ "t": "unname", "chat": chat })
}

/// The version of a "read in full" mark that counts (#169): a mark without
/// it was written when the read had not really happened, so it is read again.
const SYNCED_MARK: u64 = 2;

fn synced_mark(record: &Value) -> bool {
    record.get("v").and_then(Value::as_u64).is_some_and(|v| v >= SYNCED_MARK)
}

/// The phone's saved contacts were read in full (#115).
pub fn contacts_synced_record() -> Value {
    json!({ "t": "csync", "v": SYNCED_MARK })
}

/// The phone's chat pins were read in full.
pub fn pins_synced_record() -> Value {
    json!({ "t": "pinsync", "v": SYNCED_MARK })
}

/// A chat pinned on the phone at `at` (Unix seconds), or (with `None`)
/// unpinned.
pub fn chat_pin_record(chat: &str, at: Option<i64>) -> Value {
    json!({ "t": "chatpin", "chat": chat, "v": at })
}

/// A business account's verified name and, from a live message, its level (#195).
pub fn biz_record(jid: &str, name: &str, level: Option<&str>) -> Value {
    let mut record = json!({ "t": "biz", "jid": jid, "name": name });
    if let Some(level) = level {
        record["lvl"] = json!(level);
    }
    record
}

pub fn push_record(jid: &str, name: &str) -> Value {
    json!({ "t": "push", "jid": jid, "name": name })
}

pub fn lid_record(lid: &str, pn: &str) -> Value {
    json!({ "t": "lid", "lid": lid, "pn": pn })
}

pub fn rekey_record(old: &str, new: &str) -> Value {
    json!({ "t": "rekey", "old": old, "new": new })
}

/// Marks a chat done at `ts`, or (with 0) needing a reply again.
pub fn done_record(chat: &str, ts: i64) -> Value {
    json!({ "t": "done", "chat": chat, "ts": ts })
}

/// Pins message `id` at `ts` for `secs` seconds.
pub fn pin_record(chat: &str, id: &str, ts: i64, secs: i64) -> Value {
    json!({ "t": "pin", "chat": chat, "id": id, "ts": ts, "exp": ts + secs })
}

/// The message `id` was deleted for everyone.
pub fn deleted_record(id: &str) -> Value {
    json!({ "t": "del", "id": id })
}

/// The message `id` now says `text` (a caption for media).
pub fn edit_record(id: &str, text: &str) -> Value {
    json!({ "t": "edit", "id": id, "text": text })
}

/// A reaction on the message `id`, or (with an empty `emoji`) one taken
/// back; `ts` in milliseconds (#212).
pub fn reaction_record(id: &str, from: &str, from_me: bool, emoji: &str, ts: i64) -> Value {
    json!({ "t": "react", "id": id, "from": bare(from), "me": from_me, "emoji": emoji, "ts": ts })
}

/// The message `id` was deleted for me.
pub fn hidden_record(id: &str) -> Value {
    json!({ "t": "hide", "id": id })
}

pub fn unpin_record(chat: &str, id: &str) -> Value {
    json!({ "t": "unpin", "chat": chat, "id": id })
}

/// The phone read `chat` up to the messages `ids` (#8).
pub fn read_to_record(chat: &str, ids: &[String]) -> Value {
    json!({ "t": "readto", "chat": chat, "ids": ids })
}

pub fn seen_record(chat: &str) -> Value {
    json!({ "t": "seen", "chat": chat })
}

/// Archives a chat, or (with `false`) takes it out of the archive.
/// The phone's mutes were read in full.
pub fn mutes_synced_record() -> Value {
    json!({ "t": "mutesync", "v": SYNCED_MARK })
}

/// The phone's status mutes were read in full (#101).
pub fn status_mutes_synced_record() -> Value {
    json!({ "t": "smutesync", "v": SYNCED_MARK })
}

/// `jid`'s status updates muted, or unmuted again.
pub fn status_mute_record(jid: &str, muted: bool) -> Value {
    json!({ "t": "smute", "jid": jid, "v": muted })
}

/// Mutes a chat until `until` (Unix seconds, `i64::MAX` for always), or
/// unmutes it with `None`.
pub fn mute_record(chat: &str, until: Option<i64>) -> Value {
    json!({ "t": "mute", "chat": chat, "until": until.unwrap_or(0) })
}

pub fn archive_record(chat: &str, archived: bool) -> Value {
    json!({ "t": "archive", "chat": chat, "v": archived })
}

/// Marks a chat unread again (at least one unread message).
pub fn unread_record(chat: &str) -> Value {
    json!({ "t": "unread", "chat": chat })
}

/// Bytes from lowercase or uppercase hex; bad digits end it.
fn unhex(text: &str) -> Vec<u8> {
    text.as_bytes()
        .chunks(2)
        .map_while(|pair| std::str::from_utf8(pair).ok().and_then(|p| u8::from_str_radix(p, 16).ok()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Replays records through a real file, as a restart does.
    fn reopen(records: &[Value]) -> Book {
        let dir = std::env::temp_dir().join(format!("warust-store-{}-{:?}", std::process::id(), std::thread::current().id()));
        let path = dir.join("s.jsonl");
        let _ = fs::remove_dir_all(&dir);
        {
            let (mut store, mut book) = Store::open(&path);
            store.write(&mut book, records);
        }
        let (_, book) = Store::open(&path);
        let _ = fs::remove_dir_all(&dir);
        book
    }

    #[test]
    fn archive_state_round_trips_and_survives_new_messages() {
        let chat = "628111000002@s.whatsapp.net";
        let msg = |id: &str, ts: i64| msg_record(chat, id, false, chat, "x", ts, &Delivery::Received, true);
        // Old files have no archive records: not archived.
        assert!(!reopen(&[msg("a", 1)]).chats[0].archived);
        let b = reopen(&[msg("a", 1), archive_record(chat, true), msg("b", 2)]);
        assert!(b.chats[0].archived, "a new message keeps it archived");
        let b = reopen(&[msg("a", 1), archive_record(chat, true), archive_record(chat, false)]);
        assert!(!b.chats[0].archived);
        // The phone may archive before the history brings the chat.
        let b = reopen(&[archive_record(chat, true), msg("a", 1)]);
        assert!(b.chats[0].archived);
    }

    #[test]
    fn archive_before_lid_mapping_moves_to_the_number() {
        let (lid, pn) = ("111222@lid", "628111000003@s.whatsapp.net");
        let msg = msg_record(pn, "a", false, pn, "x", 1, &Delivery::Received, true);
        let b = reopen(&[archive_record(lid, true), lid_record(lid, pn), msg]);
        assert_eq!(b.chats.len(), 1);
        assert!(b.chats[0].archived);
    }

    #[test]
    fn a_lid_chat_joins_the_number_once_the_mapping_is_known() {
        let (lid, pn) = ("105845224431711@lid", "628130000001@s.whatsapp.net");
        let msg = |chat: &str, id: &str, ts: i64, unread: bool| msg_record(chat, id, false, chat, "x", ts, &Delivery::Received, unread);
        let b = reopen(&[
            msg(pn, "a", 1, false),
            push_record(lid, "Buk Mega"),
            msg(lid, "b", 2, true),
            msg(lid, "c", 3, true),
            lid_record(lid, pn),
            // The same message again, now under the number: kept once.
            msg(pn, "c", 3, true),
        ]);
        assert_eq!(b.chats.len(), 1, "one person, one chat");
        let chat = &b.chats[0];
        assert_eq!(chat.jid, pn);
        assert_eq!(chat.messages.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
        assert_eq!(chat.unread, 2);
        assert_eq!(b.name_of(pn), Some("Buk Mega"));
        assert_eq!(b.name_of(lid), Some("Buk Mega"));
        // A LID chat alone takes the number as its JID.
        let b = reopen(&[msg(lid, "b", 2, true), lid_record(lid, pn)]);
        assert_eq!((b.chats.len(), b.chats[0].jid.as_str()), (1, pn));
    }

    #[test]
    fn an_old_synced_mark_does_not_count() {
        let old = |t: &str| json!({ "t": t });
        let b = reopen(&[old("pinsync"), old("mutesync"), old("smutesync"), old("csync")]);
        assert!(!b.pins_synced && !b.mutes_synced && !b.status_mutes_synced && !b.contacts_synced, "read again (#169)");
        let b = reopen(&[pins_synced_record(), mutes_synced_record(), status_mutes_synced_record(), contacts_synced_record()]);
        assert!(b.pins_synced && b.mutes_synced && b.status_mutes_synced && b.contacts_synced);
    }

    #[test]
    fn a_business_shows_its_verified_name_and_official_level() {
        let jid = "628110000088@s.whatsapp.net";
        let b = reopen(&[push_record(jid, "push"), biz_record(jid, "Biznet", Some("high"))]);
        assert_eq!(b.name_of(jid), Some("Biznet"), "the verified name before the push name");
        assert!(b.official(jid));
        // A history record without a level keeps the level known.
        let b = reopen(&[biz_record(jid, "Biznet", Some("high")), biz_record(jid, "Biznet Networks", None)]);
        assert_eq!((b.name_of(jid), b.official(jid)), (Some("Biznet Networks"), true));
        // A contact saved on the phone still wins; a low level is no badge.
        let b = reopen(&[biz_record(jid, "Biznet", Some("low")), name_record(jid, "ISP kantor")]);
        assert_eq!((b.name_of(jid), b.official(jid)), (Some("ISP kantor"), false));
    }

    #[test]
    fn a_read_from_the_phone_before_its_message_still_counts() {
        let (lid, pn) = ("138104757317672@lid", "628230000002@s.whatsapp.net");
        let incoming = |id: &str, ts: i64| msg_record(lid, id, false, lid, "x", ts, &Delivery::Received, true);
        // The phone's read comes first, on reconnect, then the messages.
        let b = reopen(&[lid_record(lid, pn), read_to_record(lid, &["b".to_owned()]), incoming("a", 1), incoming("b", 2)]);
        assert_eq!(b.chats[0].unread, 0, "read up to b on the phone");
        // A message after the one read stays unread.
        let b = reopen(&[read_to_record(lid, &["a".to_owned()]), incoming("a", 1), incoming("b", 2)]);
        assert_eq!(b.chats[0].unread, 1);
        // The usual order still works.
        let b = reopen(&[incoming("a", 1), incoming("b", 2), read_to_record(lid, &["a".to_owned()])]);
        assert_eq!(b.chats[0].unread, 1);
    }

    #[test]
    fn chat_pin_round_trips_and_follows_the_lid_mapping() {
        let chat = "628111000004@s.whatsapp.net";
        let msg = |id: &str, ts: i64| msg_record(chat, id, false, chat, "x", ts, &Delivery::Received, true);
        assert_eq!(reopen(&[msg("a", 1)]).chats[0].pinned_at, None);
        let b = reopen(&[msg("a", 1), chat_pin_record(chat, Some(50)), msg("b", 2)]);
        assert_eq!(b.chats[0].pinned_at, Some(50), "a new message keeps it pinned");
        let b = reopen(&[msg("a", 1), chat_pin_record(chat, Some(50)), chat_pin_record(chat, None)]);
        assert_eq!(b.chats[0].pinned_at, None);
        // The phone may pin under the LID before the mapping comes.
        let lid = "111333@lid";
        let b = reopen(&[chat_pin_record(lid, Some(60)), lid_record(lid, chat), msg("a", 1)]);
        assert_eq!(b.chats.len(), 1);
        assert_eq!(b.chats[0].pinned_at, Some(60));
    }

    #[test]
    fn unread_marker_stays_until_seen() {
        let chat = "628111000003@s.whatsapp.net";
        let read = msg_record(chat, "a", false, chat, "x", 1, &Delivery::Received, false);
        let b = reopen(&[read.clone(), unread_record(chat)]);
        assert_eq!(b.chats[0].unread, 1);
        let b = reopen(&[read.clone(), unread_record(chat), seen_record(chat)]);
        assert_eq!(b.chats[0].unread, 0);
        let more = msg_record(chat, "b", false, chat, "y", 2, &Delivery::Received, true);
        let b = reopen(&[read, more, unread_record(chat)]);
        assert_eq!(b.chats[0].unread, 1, "the marker never lowers a real count");
    }

    #[test]
    fn status_reply_keeps_its_quote() {
        let quote = Quote { id: "ST1".to_owned(), text: "Pesanan katering".to_owned(), status: true };
        let record = with_quote(msg_record("628111@s.whatsapp.net", "R1", true, "", "👍", 10, &Delivery::Queued, false), &quote);
        let b = book(&[record]);
        let m = &b.chats[0].messages[0];
        let q = m.quote.as_ref().expect("quote kept");
        assert_eq!((q.id.as_str(), q.text.as_str(), q.status), ("ST1", "Pesanan katering", true));
    }

    #[test]
    fn forwarded_flag_round_trips_and_old_records_read_false() {
        let chat = "628111@s.whatsapp.net";
        let plain = msg_record(chat, "a", false, chat, "halo", 10, &Delivery::Received, false);
        assert!(plain.get("fw").is_none(), "absent when not forwarded");
        let fw = with_forwarded(msg_record(chat, "b", false, chat, "info", 20, &Delivery::Received, false), true);
        let b = book(&[plain, fw]);
        let flags: Vec<bool> = b.chats[0].messages.iter().map(|m| m.forwarded).collect();
        assert_eq!(flags, [false, true]);
        assert!(b.chats[0].messages[1].forwardable());
    }

    #[test]
    fn done_until_the_contact_writes_again() {
        let chat = "628111000001@s.whatsapp.net";
        let msg = |id: &str, me: bool, ts: i64| msg_record(chat, id, me, chat, "x", ts, &Delivery::Received, false);
        let b = book(&[msg("a", false, 10)]);
        assert!(b.chats[0].needs_reply() && !b.chats[0].is_done());
        let b = book(&[msg("a", false, 10), done_record(chat, 20)]);
        assert!(!b.chats[0].needs_reply() && b.chats[0].is_done());
        let b = book(&[msg("a", false, 10), done_record(chat, 20), msg("b", false, 30)]);
        assert!(b.chats[0].needs_reply() && !b.chats[0].is_done(), "a new message reopens it");
        let b = book(&[msg("a", false, 10), msg("b", true, 15)]);
        assert!(!b.chats[0].needs_reply(), "answered");
        let b = book(&[msg("a", false, 10), done_record(chat, 20), done_record(chat, 0)]);
        assert!(b.chats[0].needs_reply(), "unmarked");
    }

    #[test]
    fn mentions_round_trip_and_old_records_load() {
        let chat = "123@g.us";
        let men = vec!["628111@s.whatsapp.net".to_owned(), "99@lid".to_owned()];
        let rec = with_mentions(msg_record(chat, "a", false, "5@lid", "@628111 @99", 10, &Delivery::Received, false), &men, true);
        let b = book(&[rec, msg_record(chat, "b", false, "5@lid", "plain", 11, &Delivery::Received, false)]);
        let (a, plain) = (&b.chats[0].messages[0], &b.chats[0].messages[1]);
        assert_eq!(a.mentions, men);
        assert!(a.mentions_me);
        assert!(plain.mentions.is_empty() && !plain.mentions_me);
        let bare_rec = with_mentions(msg_record(chat, "c", true, "", "x", 1, &Delivery::Sent, false), &[], false);
        assert!(bare_rec.get("men").is_none() && bare_rec.get("mme").is_none());
    }

    #[test]
    fn mention_pending_until_we_reply_or_mark_done() {
        let chat = "123@g.us";
        let m = |id: &str, ts: i64| with_mentions(msg_record(chat, id, false, "5@lid", "@me", ts, &Delivery::Received, false), &[], true);
        let other = |id: &str, ts: i64| msg_record(chat, id, false, "5@lid", "obrolan", ts, &Delivery::Received, false);
        let mine = |id: &str, ts: i64| msg_record(chat, id, true, "", "ok", ts, &Delivery::Sent, false);
        let b = book(&[other("o", 5), m("a", 10), other("o2", 12)]);
        assert!(b.chats[0].mention_pending() && b.chats[0].needs_reply());
        let b = book(&[other("o", 5)]);
        assert!(!b.chats[0].mention_pending() && !b.chats[0].needs_reply(), "plain group chatter is not a reply");
        let b = book(&[m("a", 10), mine("r", 15)]);
        assert!(!b.chats[0].mention_pending(), "we replied");
        let b = book(&[m("a", 10), done_record(chat, 10)]);
        assert!(!b.chats[0].mention_pending(), "done at the mention's time");
        let b = book(&[m("a", 10), done_record(chat, 20), m("b", 30)]);
        assert!(b.chats[0].mention_pending(), "a newer mention reopens it");
        let b = book(&[m("a", 10), mine("r", 15), m("b", 20)]);
        assert!(b.chats[0].mention_pending());
        // A mention that mentions_me only counts when incoming.
        let own = with_mentions(msg_record(chat, "x", true, "", "@me", 40, &Delivery::Sent, false), &[], true);
        assert!(!book(&[own]).chats[0].mention_pending());
    }

    #[test]
    fn private_chat_ignores_mentions() {
        let chat = "628111000001@s.whatsapp.net";
        let rec = with_mentions(msg_record(chat, "a", false, chat, "x", 10, &Delivery::Received, false), &[], true);
        let b = book(&[rec]);
        assert!(!b.chats[0].mention_pending());
        assert!(b.chats[0].needs_reply(), "private rule unchanged");
    }

    #[test]
    fn pins_expire_and_unpin() {
        let chat = "628111@s.whatsapp.net";
        let msg = |id: &str, ts: i64| msg_record(chat, id, false, chat, "x", ts, &Delivery::Received, false);
        let b = book(&[
            msg("a", 1),
            msg("b", 2),
            pin_record(chat, "a", 100, PinLength::Hours24.secs()),
            pin_record(chat, "b", 200, PinLength::Days7.secs()),
        ]);
        let c = &b.chats[0];
        let ids = |now| c.active_pins(now).iter().map(|p| p.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(300), vec!["a", "b"]);
        assert_eq!(ids(100 + 86_400), vec!["b"], "24h pin lapsed");
        assert!(ids(200 + 604_800).is_empty());
        assert!(c.is_pinned("b", 300) && !c.is_pinned("zzz", 300));
        // Re-pin replaces rather than duplicates, and a pin without a chat is ignored.
        let b = book(&[
            msg("a", 1),
            pin_record(chat, "a", 100, 1000),
            pin_record(chat, "a", 150, 5000),
            pin_record("999@s.whatsapp.net", "q", 1, 10),
        ]);
        assert_eq!(b.chats.len(), 1);
        assert_eq!(b.chats[0].pins, vec![Pin { id: "a".into(), ts: 150, expires: 5150 }]);
        let b = book(&[msg("a", 1), pin_record(chat, "a", 100, 1000), unpin_record(chat, "a")]);
        assert!(b.chats[0].pins.is_empty());
    }

    #[test]
    fn pin_lengths_round_trip() {
        for l in [PinLength::Hours24, PinLength::Days7, PinLength::Days30] {
            assert_eq!(PinLength::parse(l.code()), Some(l));
            assert_eq!(PinLength::from_secs(l.secs()), l);
        }
        assert_eq!(PinLength::parse("1h"), None);
    }

    #[test]
    fn old_records_without_pins_still_load() {
        let b = book(&[msg_record("1@s.whatsapp.net", "x", true, "", "t", 1, &Delivery::Sent, false)]);
        assert!(b.chats[0].pins.is_empty());
    }

    fn book(records: &[Value]) -> Book {
        let mut book = Book::default();
        for r in records {
            book.apply(r);
        }
        book.sort();
        book
    }

    #[test]
    fn lid_and_number_are_one_chat() {
        let b = book(&[
            lid_record("111@lid", "628100@s.whatsapp.net"),
            msg_record("111:5@lid", "a", false, "111@lid", "halo", 10, &Delivery::Received, true),
            msg_record("628100@s.whatsapp.net", "b", true, "", "hai", 20, &Delivery::Sent, false),
        ]);
        assert_eq!(b.chats.len(), 1);
        assert_eq!(b.chats[0].jid, "628100@s.whatsapp.net");
        assert_eq!(b.chats[0].messages.len(), 2);
        assert_eq!(b.chats[0].unread, 1);
    }

    #[test]
    fn names_do_not_create_chats_and_contact_names_win() {
        let b = book(&[
            push_record("9@s.whatsapp.net", "Budi HP"),
            name_record("7@s.whatsapp.net", "Tanpa pesan"),
            msg_record("9@s.whatsapp.net", "m", false, "9@s.whatsapp.net", "hai", 1, &Delivery::Received, false),
            name_record("9@s.whatsapp.net", "Budi Kantor"),
        ]);
        assert_eq!(b.chats.len(), 1);
        assert_eq!(b.name_of("9@s.whatsapp.net"), Some("Budi Kantor"));
        assert_eq!(b.name_of("9:2@s.whatsapp.net"), Some("Budi Kantor"));
    }

    #[test]
    fn saved_names_win_over_push_names_until_removed() {
        let b = book(&[
            push_record("9@s.whatsapp.net", "Ud4 Ibrahim"),
            msg_record("9@s.whatsapp.net", "m", false, "9@s.whatsapp.net", "hai", 1, &Delivery::Received, false),
            lid_record("77@lid", "9@s.whatsapp.net"),
            name_record("77@lid", "Ibrahim Kantor"),
            contacts_synced_record(),
        ]);
        assert_eq!(b.name_of("9@s.whatsapp.net"), Some("Ibrahim Kantor"));
        assert!(b.contacts_synced);
        let b = book(&[
            push_record("9@s.whatsapp.net", "Ud4 Ibrahim"),
            name_record("9@s.whatsapp.net", "Ibrahim Kantor"),
            unname_record("9@s.whatsapp.net"),
        ]);
        assert_eq!(b.name_of("9@s.whatsapp.net"), Some("Ud4 Ibrahim"));
    }

    #[test]
    fn read_on_the_phone_keeps_what_came_after() {
        let c = "9@s.whatsapp.net";
        let mut records = vec![
            msg_record(c, "a", false, c, "1", 1, &Delivery::Received, true),
            msg_record(c, "b", false, c, "2", 2, &Delivery::Received, true),
            msg_record(c, "c", false, c, "3", 3, &Delivery::Received, true),
        ];
        records.push(read_to_record(c, &["b".to_owned()]));
        assert_eq!(book(&records).chats[0].unread, 1);
        records.push(read_to_record(c, &["unknown".to_owned()]));
        assert_eq!(book(&records).chats[0].unread, 1);
        records.push(read_to_record(c, &["a".to_owned(), "c".to_owned()]));
        assert_eq!(book(&records).chats[0].unread, 0);
    }

    #[test]
    fn an_invisible_name_is_no_name() {
        let b = book(&[
            push_record("9@s.whatsapp.net", "\u{200e}"),
            msg_record("9@s.whatsapp.net", "m", false, "9@s.whatsapp.net", "Iya benar", 1, &Delivery::Received, false),
            name_record("7@s.whatsapp.net", " \u{200b} "),
            push_record("7@s.whatsapp.net", "Budi"),
            push_record("8@s.whatsapp.net", "\u{200f}Ani"),
        ]);
        assert_eq!(b.name_of("9@s.whatsapp.net"), None, "falls back to the number");
        assert_eq!(b.name_of("7@s.whatsapp.net"), Some("Budi"), "a blank contact name gives way to the push name");
        assert_eq!(b.name_of("8@s.whatsapp.net"), Some("\u{200f}Ani"), "a real name keeps its mark");
        assert!(blank_name("\u{200e}") && blank_name(" ") && !blank_name("A"));
    }

    #[test]
    fn mention_tokens_become_names() {
        let b = book(&[push_record("6281@s.whatsapp.net", "Budi"), push_record("6282@s.whatsapp.net", "Ani")]);
        let men = vec!["6281@s.whatsapp.net".to_owned()];
        assert_eq!(b.with_mention_names("halo @6281 apa", &men), "halo @Budi apa");
        assert_eq!(b.with_mention_names("@6281", &men), "@Budi");
        let two = vec!["6281@s.whatsapp.net".to_owned(), "6282@s.whatsapp.net".to_owned()];
        assert_eq!(b.with_mention_names("@6281 @6282 cek", &two), "@Budi @Ani cek");
    }

    #[test]
    fn mention_names_respect_word_boundaries() {
        let b = book(&[push_record("6281@s.whatsapp.net", "Budi")]);
        let men = vec!["6281@s.whatsapp.net".to_owned()];
        assert_eq!(b.with_mention_names("@62812 dan a@6281", &men), "@62812 dan a@6281");
        assert_eq!(b.with_mention_names("@6281, ok", &men), "@Budi, ok");
    }

    #[test]
    fn unknown_mention_name_is_masked() {
        let b = book(&[push_record("6281@s.whatsapp.net", "Budi")]);
        let men = vec!["628121234410@s.whatsapp.net".to_owned(), "6281@s.whatsapp.net".to_owned()];
        let out = b.with_mention_names("@628121234410 @6281", &men);
        assert_eq!(out, "@+62 812-****-4410 @Budi");
        assert!(!out.contains("628121234410"));
        assert_eq!(b.with_mention_names("tanpa mention", &men), "tanpa mention");
    }

    #[test]
    fn receipts_only_move_forward_and_duplicates_merge() {
        let b = book(&[
            msg_record("1@s.whatsapp.net", "x", true, "", "t", 1, &Delivery::Sent, false),
            status_record("x", &Delivery::Read),
            status_record("x", &Delivery::Delivered),
            msg_record("1@s.whatsapp.net", "x", true, "", "t", 1, &Delivery::Sent, false),
        ]);
        assert_eq!(b.chats[0].messages.len(), 1);
        assert_eq!(b.chats[0].messages[0].status, Delivery::Read);
    }

    #[test]
    fn a_location_is_a_place_not_a_file_to_forward() {
        let raw = whatsapp_rust::serde_json::json!({ "k": "location", "lat": -0.5071, "lng": 101.4478, "name": "Ci Cafe Corner" });
        let media = Media::parse(&raw).expect("parsed");
        assert_eq!(media.place(), Some((-0.5071, 101.4478)));
        assert!(!media.downloadable());
        let record = with_media(msg_record("1@s.whatsapp.net", "x", false, "1@s.whatsapp.net", "[Lokasi] Ci Cafe Corner", 1, &Delivery::Received, false), Some(raw));
        let m = &book(&[record]).chats[0].messages[0];
        assert_eq!(m.forwardable_media(), None);
        assert!(!m.forwardable());
    }

    #[test]
    fn a_deleted_message_keeps_its_place_but_not_its_content() {
        let b = book(&[
            msg_record("1@s.whatsapp.net", "x", false, "1@s.whatsapp.net", "secret", 1, &Delivery::Received, false),
            deleted_record("x"),
            // History repeating the message does not bring the text back.
            msg_record("1@s.whatsapp.net", "x", false, "1@s.whatsapp.net", "secret", 1, &Delivery::Received, false),
        ]);
        let m = &b.chats[0].messages[0];
        assert_eq!(b.chats[0].messages.len(), 1);
        assert!(m.deleted);
        assert!(m.text.is_empty());
        assert!(!m.forwardable());
    }

    #[test]
    fn an_edit_replaces_the_text_and_keeps_it() {
        let b = book(&[
            msg_record("1@s.whatsapp.net", "x", false, "1@s.whatsapp.net", "old", 1, &Delivery::Received, false),
            edit_record("x", "new"),
            // History repeating the original does not bring the old text back.
            msg_record("1@s.whatsapp.net", "x", false, "1@s.whatsapp.net", "old", 1, &Delivery::Received, false),
        ]);
        let m = &b.chats[0].messages[0];
        assert_eq!(m.text, "new");
        assert!(m.edited);
    }

    #[test]
    fn a_reaction_is_replaced_taken_back_and_never_overwritten_by_an_older_one() {
        let chat = "1@s.whatsapp.net";
        let msg = |id: &str| msg_record(chat, id, true, "me@s.whatsapp.net", "hi", 1, &Delivery::Sent, false);
        let b = book(&[
            msg("x"),
            reaction_record("x", chat, false, "👍", 2_000),
            reaction_record("x", chat, false, "❤️", 3_000),
            // History repeating the first one later changes nothing.
            reaction_record("x", chat, false, "👍", 2_000),
            reaction_record("x", "me@s.whatsapp.net", true, "😂", 2_500),
        ]);
        let m = &b.chats[0].messages[0];
        let shown: Vec<_> = m.shown_reactions().map(|r| (r.from_me, r.emoji.as_str())).collect();
        assert_eq!(shown, [(false, "❤️"), (true, "😂")]);
        let b = book(&[msg("x"), reaction_record("x", chat, false, "👍", 2_000), reaction_record("x", chat, false, "", 3_000), reaction_record("x", chat, false, "👍", 2_000)]);
        assert_eq!(b.chats[0].messages[0].shown_reactions().count(), 0);
    }

    #[test]
    fn a_reaction_before_its_message_waits_for_it_and_survives_a_restart() {
        let chat = "5@g.us";
        let records = [
            reaction_record("x", "7@s.whatsapp.net", false, "🙏", 2_000),
            msg_record(chat, "x", false, "9@s.whatsapp.net", "hi", 1, &Delivery::Received, false),
            reaction_record("x", "8@s.whatsapp.net", false, "🙏", 2_100),
            reaction_record("x", "9@s.whatsapp.net", false, "👍", 2_200),
        ];
        let m = &reopen(&records).chats[0].messages[0];
        assert_eq!(m.reaction_counts(), [("🙏", 2), ("👍", 1)]);
    }

    #[test]
    fn a_member_seen_as_lid_and_as_number_reacts_once() {
        let chat = "5@g.us";
        let b = book(&[
            lid_record("77@lid", "7@s.whatsapp.net"),
            msg_record(chat, "x", false, "9@s.whatsapp.net", "hi", 1, &Delivery::Received, false),
            reaction_record("x", "77@lid", false, "👍", 2_000),
            reaction_record("x", "7@s.whatsapp.net", false, "🔥", 3_000),
        ]);
        let shown: Vec<_> = b.chats[0].messages[0].shown_reactions().map(|r| r.emoji.as_str()).collect();
        assert_eq!(shown, ["🔥"]);
    }

    #[test]
    fn a_message_deleted_for_everyone_loses_its_reactions() {
        let chat = "1@s.whatsapp.net";
        let b = book(&[
            msg_record(chat, "x", false, chat, "hi", 1, &Delivery::Received, false),
            reaction_record("x", chat, true, "👍", 2_000),
            deleted_record("x"),
            reaction_record("x", chat, false, "👍", 3_000),
        ]);
        assert!(b.chats[0].messages[0].reactions.is_empty());
    }

    #[test]
    fn a_message_deleted_for_me_stays_gone() {
        let b = book(&[
            msg_record("1@s.whatsapp.net", "a", true, "", "keep", 1, &Delivery::Sent, false),
            msg_record("1@s.whatsapp.net", "x", false, "1@s.whatsapp.net", "gone", 2, &Delivery::Received, false),
            hidden_record("x"),
            msg_record("1@s.whatsapp.net", "x", false, "1@s.whatsapp.net", "gone", 2, &Delivery::Received, false),
        ]);
        assert_eq!(b.chats[0].messages.len(), 1);
        assert_eq!(b.chats[0].messages[0].id, "a");
    }

    #[test]
    fn a_retry_puts_a_failed_message_back_in_the_queue() {
        let b = book(&[
            msg_record("1@s.whatsapp.net", "local-1", true, "", "t", 1, &Delivery::Queued, false),
            status_record("local-1", &Delivery::Failed("offline".into())),
            status_record("local-1", &Delivery::Queued),
        ]);
        assert_eq!(b.chats[0].messages[0].status, Delivery::Queued);
        // A sent message never goes back to queued.
        let b = book(&[
            msg_record("1@s.whatsapp.net", "x", true, "", "t", 1, &Delivery::Sent, false),
            status_record("x", &Delivery::Queued),
        ]);
        assert_eq!(b.chats[0].messages[0].status, Delivery::Sent);
    }

    #[test]
    fn status_mutes_come_and_go() {
        let b = book(&[status_mute_record("1@s.whatsapp.net", true), status_mute_record("2@s.whatsapp.net", true), status_mute_record("2@s.whatsapp.net", false)]);
        assert!(b.status_muted("1@s.whatsapp.net"));
        assert!(!b.status_muted("2@s.whatsapp.net"));
        assert!(!b.status_muted("3@s.whatsapp.net"));
    }

    #[test]
    fn mutes_come_and_go_and_wait_for_their_chat() {
        let b = book(&[
            // Muted before the chat had any message (as the phone's sync does).
            mute_record("1@s.whatsapp.net", Some(i64::MAX)),
            msg_record("1@s.whatsapp.net", "x", false, "1@s.whatsapp.net", "hi", 1, &Delivery::Received, false),
            mute_record("2@s.whatsapp.net", Some(100)),
            msg_record("2@s.whatsapp.net", "y", false, "2@s.whatsapp.net", "hi", 2, &Delivery::Received, false),
        ]);
        let chat = |jid: &str| b.chats.iter().find(|c| c.jid == jid).unwrap();
        assert!(chat("1@s.whatsapp.net").is_muted(1_000_000));
        // A mute that ended counts as not muted.
        assert!(chat("2@s.whatsapp.net").is_muted(50));
        assert!(!chat("2@s.whatsapp.net").is_muted(200));
        let b = book(&[
            msg_record("1@s.whatsapp.net", "x", false, "1@s.whatsapp.net", "hi", 1, &Delivery::Received, false),
            mute_record("1@s.whatsapp.net", Some(i64::MAX)),
            mute_record("1@s.whatsapp.net", None),
        ]);
        assert!(!b.chats[0].is_muted(0));
    }

    #[test]
    fn queued_becomes_real_id_and_newest_chat_first() {
        let b = book(&[
            msg_record("1@s.whatsapp.net", "old", true, "", "a", 5, &Delivery::Sent, false),
            msg_record("2@s.whatsapp.net", "local-1", true, "", "b", 9, &Delivery::Queued, false),
            rekey_record("local-1", "3EB0"),
            status_record("3EB0", &Delivery::Sent),
        ]);
        assert_eq!(b.chats[0].jid, "2@s.whatsapp.net");
        assert_eq!(b.chats[0].messages[0].id, "3EB0");
        assert_eq!(b.chats[0].messages[0].status, Delivery::Sent);
        // A message only queued so far stays queued, also after a restart.
        let b = book(&[msg_record("2@s.whatsapp.net", "local-2", true, "", "c", 9, &Delivery::Queued, false)]);
        assert_eq!(b.chats[0].messages[0].status, Delivery::Queued);
    }

    #[test]
    fn statuses_stay_out_of_chats() {
        let mut b = Book::default();
        let now = 100_000;
        let records = [
            with_colors(msg_record(STATUS_CHAT, "s1", false, "111@lid", "pagi", now - 60, &Delivery::Received, false), Some(0xff_25_d3_66), None),
            msg_record(STATUS_CHAT, "s2", false, "222@s.whatsapp.net", "", now - 30, &Delivery::Received, false),
            msg_record(STATUS_CHAT, "old", false, "222@s.whatsapp.net", "", now - STATUS_LIFETIME - 1, &Delivery::Received, false),
            msg_record(STATUS_CHAT, "mine", true, "", "aku", now - 10, &Delivery::Sent, false),
            status_seen_record("s1"),
        ];
        for r in &records {
            b.apply(r);
        }
        assert!(b.chats.is_empty());
        let feed = b.status_feed(now);
        // Own updates first, then the poster with the newest update.
        assert_eq!(feed.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>(), vec![
            None,
            Some("222@s.whatsapp.net".to_owned()),
            Some("111@lid".to_owned()),
        ]);
        assert_eq!(feed[1].1.len(), 1, "expired updates are left out");
        assert!(feed[2].1[0].seen);
        assert_eq!(feed[2].1[0].background, Some(0xff_25_d3_66));
    }
}
