//! Watched chats (`POST /sessions/{id}/watch`). While an API client watches a
//! private chat, the number shows as online and the chat's presence is
//! subscribed, so the contact's typing reaches the webhook as `chat.typing`.
//! A watch is a lease that runs out by itself; when the last one of a number
//! does, the number goes offline again, unless a window in front or the
//! online window after a human-like send (#208) still keeps it online.
//!
//! This is the bookkeeping only, per number and in memory: what to send to
//! WhatsApp comes back as [`Act`]s, which `session` carries out.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::store;

/// `typing` and `recording` are told again at most this often while WhatsApp
/// keeps sending them; a change is told at once.
pub const TYPING_REPEAT: Duration = Duration::from_secs(10);
/// The seconds a watch may ask for, and what it gets when it names none.
pub const WATCH_SECS: (u64, u64, u64) = (10, 60, 300);

/// What the contact of a chat is doing, as `chat.typing` names it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Activity {
    Typing,
    Recording,
    Paused,
}

impl Activity {
    pub fn code(self) -> &'static str {
        match self {
            Self::Typing => "typing",
            Self::Recording => "recording",
            Self::Paused => "paused",
        }
    }
}

/// Something to send to WhatsApp, in the order given.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    /// Show the number as online.
    Available,
    /// Ask for the presence of this chat (its key).
    Subscribe(String),
    /// Show the number as offline again.
    Unavailable,
}

struct Lease {
    until: Instant,
    /// The bare JIDs this chat goes by: as it was asked for, as the book
    /// knows it, and as it was subscribed (its LID).
    names: Vec<String>,
    /// What the webhook heard last, and when.
    told: Option<(Activity, Instant)>,
}

#[derive(Default)]
struct Holds {
    /// By the chat's JID as the book knows it.
    leases: HashMap<String, Lease>,
    /// Online since a human-like send, until then (#208).
    sending_until: Option<Instant>,
    /// The task that ends leases is running.
    timer: bool,
}

impl Holds {
    fn watching(&self, now: Instant) -> bool {
        self.leases.values().any(|l| l.until > now)
    }

    fn sending(&self, now: Instant) -> bool {
        self.sending_until.is_some_and(|until| until > now)
    }

    fn lease_of(&mut self, names: &[&str], now: Instant) -> Option<&mut Lease> {
        self.leases.values_mut().find(|l| l.until > now && l.names.iter().any(|n| names.contains(&n.as_str())))
    }
}

/// The watched chats of one number, and why it is online.
#[derive(Default)]
pub struct Watching {
    holds: Mutex<Holds>,
    /// Wakes the task that ends leases when one was added.
    pub changed: tokio::sync::Notify,
    /// One at a time talks to WhatsApp about this number's presence, so an
    /// "offline" never lands after the "online" of a newer watch.
    pub talking: tokio::sync::Mutex<()>,
}

impl Watching {
    fn with<T>(&self, read: impl FnOnce(&mut Holds) -> T) -> T {
        read(&mut self.holds.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Starts watching `chat` until `until`, or keeps watching it at least
    /// that long. `online` says the number is shown online already (a window
    /// in front). A watch that only goes on sends nothing. The second value
    /// says the task that ends leases must be started.
    pub fn watch(&self, chat: &str, names: Vec<String>, until: Instant, now: Instant, online: bool) -> (Vec<Act>, bool) {
        self.with(|holds| {
            let start = !std::mem::replace(&mut holds.timer, true);
            if let Some(lease) = holds.leases.get_mut(chat).filter(|l| l.until > now) {
                lease.until = lease.until.max(until);
                return (Vec::new(), start);
            }
            let mut acts = Vec::new();
            if !online && !holds.watching(now) && !holds.sending(now) {
                acts.push(Act::Available);
            }
            acts.push(Act::Subscribe(chat.to_owned()));
            holds.leases.insert(chat.to_owned(), Lease { until, names, told: None });
            (acts, start)
        })
    }

    /// The chat was subscribed under `name` too (its LID): its presence may
    /// come addressed that way.
    pub fn known_as(&self, chat: &str, name: &str) {
        self.with(|holds| {
            if let Some(lease) = holds.leases.get_mut(chat).filter(|l| !l.names.iter().any(|n| n == name)) {
                lease.names.push(name.to_owned());
            }
        });
    }

    /// Ends the leases that ran out. With the last one gone the number goes
    /// offline, unless something else keeps it online.
    pub fn expire(&self, now: Instant, online_wanted: bool) -> Vec<Act> {
        self.with(|holds| {
            let before = holds.leases.len();
            holds.leases.retain(|_, l| l.until > now);
            let last_ended = before > 0 && holds.leases.is_empty();
            if last_ended && !online_wanted && !holds.sending(now) { vec![Act::Unavailable] } else { Vec::new() }
        })
    }

    /// When the next lease ends. With none left, the task that asked stops.
    pub fn next_end(&self) -> Option<Instant> {
        self.with(|holds| {
            let next = holds.leases.values().map(|l| l.until).min();
            holds.timer = next.is_some();
            next
        })
    }

    /// Whether a watch keeps the number online now.
    pub fn watching(&self, now: Instant) -> bool {
        self.with(|holds| holds.watching(now))
    }

    /// A human-like send brought the number online until `until`.
    pub fn sending_until(&self, until: Instant) {
        self.with(|holds| holds.sending_until = Some(until));
    }

    /// That online window is over. Whether the number goes offline now.
    pub fn sending_over(&self, now: Instant, online_wanted: bool) -> bool {
        self.with(|holds| {
            holds.sending_until = None;
            !online_wanted && !holds.watching(now)
        })
    }

    /// A new connection knows nothing of the last one: with chats still
    /// watched, the number is announced again and each chat asked for again.
    /// `online` says the connection announced it already.
    pub fn reconnected(&self, now: Instant, online: bool) -> Vec<Act> {
        self.with(|holds| {
            holds.leases.retain(|_, l| l.until > now);
            if holds.leases.is_empty() {
                return Vec::new();
            }
            // What was heard on the old connection says nothing now.
            holds.leases.values_mut().for_each(|l| l.told = None);
            let chats = holds.leases.keys().cloned().map(Act::Subscribe);
            (!online).then_some(Act::Available).into_iter().chain(chats).collect()
        })
    }

    /// The contact of the chat that goes by one of `names` is doing
    /// `activity`. When the webhook is to hear of it: the phone number of
    /// the chat as far as its watch knows it. None for a chat nobody
    /// watches, and for typing or recording told less than `TYPING_REPEAT` ago.
    pub fn heard(&self, names: &[&str], activity: Activity, now: Instant) -> Option<Option<String>> {
        self.with(|holds| {
            let lease = holds.lease_of(names, now)?;
            let again = match lease.told {
                Some((last, at)) if last == activity => activity != Activity::Paused && now.duration_since(at) >= TYPING_REPEAT,
                // Nothing was told yet: not typing is no news.
                None => activity != Activity::Paused,
                Some(_) => true,
            };
            if !again {
                return None;
            }
            lease.told = Some((activity, now));
            Some(lease.names.iter().find_map(|n| store::phone_of(n)))
        })
    }

    /// A message came in from that chat, which ends its typing.
    pub fn message_from(&self, names: &[&str], now: Instant) -> Option<Option<String>> {
        let typing = self.with(|holds| holds.lease_of(names, now).is_some_and(|l| matches!(l.told, Some((Activity::Typing | Activity::Recording, _)))));
        if typing { self.heard(names, Activity::Paused, now) } else { None }
    }
}

/// The private chat a watch is for, as a bare JID: a number or a LID. None
/// for a group, a channel, the status feed or anything that is not a JID.
pub fn private_chat(jid: &str) -> Option<String> {
    let jid = store::bare(jid.trim());
    let (user, server) = jid.split_once('@')?;
    let digits = !user.is_empty() && user.len() <= 20 && user.bytes().all(|b| b.is_ascii_digit());
    (digits && matches!(server, "s.whatsapp.net" | "lid")).then_some(jid)
}

/// The seconds a watch runs, from what the request asked for.
pub fn seconds(asked: Option<u64>) -> u64 {
    asked.unwrap_or(WATCH_SECS.1).clamp(WATCH_SECS.0, WATCH_SECS.2)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PN: &str = "628123456789@s.whatsapp.net";
    const LID: &str = "111222333444555@lid";
    const OTHER: &str = "628999000111@s.whatsapp.net";

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn watch(w: &Watching, chat: &str, now: Instant, for_secs: u64, online: bool) -> Vec<Act> {
        w.watch(chat, vec![chat.to_owned()], now + secs(for_secs), now, online).0
    }

    #[test]
    fn the_last_lease_ending_takes_the_number_offline() {
        let (w, t) = (Watching::default(), Instant::now());
        assert_eq!(watch(&w, PN, t, 60, false), [Act::Available, Act::Subscribe(PN.to_owned())]);
        // A second chat of an online number is only asked for.
        assert_eq!(watch(&w, OTHER, t + secs(5), 20, false), [Act::Subscribe(OTHER.to_owned())]);
        assert_eq!(w.next_end(), Some(t + secs(25)));
        // One ends, one is left: still online.
        assert_eq!(w.expire(t + secs(30), false), []);
        assert!(w.watching(t + secs(30)));
        assert_eq!(w.next_end(), Some(t + secs(60)));
        assert_eq!(w.expire(t + secs(59), false), []);
        // The last one ends.
        assert_eq!(w.expire(t + secs(60), false), [Act::Unavailable]);
        assert!(!w.watching(t + secs(60)));
        // Told once: nothing more to end, and the task stops.
        assert_eq!(w.expire(t + secs(61), false), []);
        assert_eq!(w.next_end(), None);
        // A window in front keeps it online; so it is not taken offline here.
        assert_eq!(watch(&w, PN, t + secs(70), 10, true), [Act::Subscribe(PN.to_owned())]);
        assert_eq!(w.expire(t + secs(80), true), []);
    }

    #[test]
    fn asking_again_extends_and_sends_nothing() {
        let (w, t) = (Watching::default(), Instant::now());
        let (acts, start) = w.watch(PN, vec![PN.to_owned()], t + secs(60), t, false);
        assert_eq!((acts.len(), start), (2, true));
        // Every 20 seconds for two minutes, as a client with the chat open does.
        for n in 1..=6 {
            let now = t + secs(20 * n);
            assert_eq!(w.watch(PN, vec![PN.to_owned()], now + secs(60), now, false), (Vec::new(), false), "{n}");
            assert_eq!(w.expire(now, false), []);
        }
        assert_eq!(w.next_end(), Some(t + secs(180)));
        // A shorter one does not cut it short.
        assert_eq!(watch(&w, PN, t + secs(121), 10, false), []);
        assert_eq!(w.next_end(), Some(t + secs(180)));
        assert_eq!(w.expire(t + secs(180), false), [Act::Unavailable]);
        // After it ran out it starts from the beginning.
        assert_eq!(watch(&w, PN, t + secs(200), 60, false), [Act::Available, Act::Subscribe(PN.to_owned())]);
    }

    #[test]
    fn a_watch_and_the_online_window_of_a_send_do_not_end_each_other() {
        let (w, t) = (Watching::default(), Instant::now());
        // The send's window ends first: the watch keeps the number online.
        watch(&w, PN, t, 60, false);
        w.sending_until(t + secs(20));
        assert!(!w.sending_over(t + secs(20), false));
        assert_eq!(w.expire(t + secs(60), false), [Act::Unavailable]);
        // The watch ends first: the window keeps it online, and ends it later.
        w.sending_until(t + secs(100));
        assert_eq!(watch(&w, PN, t + secs(70), 10, false), [Act::Subscribe(PN.to_owned())], "already online for the send");
        assert_eq!(w.expire(t + secs(80), false), []);
        assert!(w.sending_over(t + secs(100), false));
        // A window in front outlasts both.
        w.sending_until(t + secs(130));
        assert!(!w.sending_over(t + secs(130), true));
        // A window that ran out without being closed does not count.
        w.sending_until(t + secs(140));
        assert_eq!(watch(&w, PN, t + secs(150), 10, false), [Act::Available, Act::Subscribe(PN.to_owned())]);
    }

    #[test]
    fn each_number_has_its_own_watches() {
        let (first, second, t) = (Watching::default(), Watching::default(), Instant::now());
        watch(&first, PN, t, 60, false);
        assert!(first.watching(t) && !second.watching(t));
        // Nothing to end, nothing to say, nothing heard on the other number.
        assert_eq!(second.expire(t + secs(60), false), []);
        assert_eq!(second.reconnected(t, false), []);
        assert_eq!(second.heard(&[PN], Activity::Typing, t), None);
        assert!(second.sending_over(t, false), "the other number may go offline");
        assert!(!first.sending_over(t, false));
    }

    #[test]
    fn a_new_connection_announces_and_asks_again() {
        let (w, t) = (Watching::default(), Instant::now());
        watch(&w, PN, t, 60, false);
        watch(&w, OTHER, t, 20, false);
        assert_eq!(w.heard(&[PN], Activity::Typing, t), Some(Some("628123456789".to_owned())));
        // One lease ran out while the connection was down.
        let mut acts = w.reconnected(t + secs(30), false);
        assert_eq!(acts.remove(0), Act::Available);
        assert_eq!(acts, [Act::Subscribe(PN.to_owned())]);
        // Typing heard before the break is told again on the new one.
        assert!(w.heard(&[PN], Activity::Typing, t + secs(31)).is_some());
        // Announced by the connection itself (a window in front): only asked.
        assert_eq!(w.reconnected(t + secs(32), true), [Act::Subscribe(PN.to_owned())]);
        // Nothing watched any more: a new connection stays quiet.
        assert_eq!(w.reconnected(t + secs(60), false), []);
    }

    #[test]
    fn only_a_watched_chat_is_told_and_under_either_address() {
        let (w, t) = (Watching::default(), Instant::now());
        assert_eq!(w.heard(&[PN], Activity::Typing, t), None, "nothing watched");
        // Asked for by number; WhatsApp answers under the LID it was subscribed by.
        watch(&w, PN, t, 60, false);
        assert_eq!(w.heard(&[LID], Activity::Typing, t), None, "a LID nobody connected to the number yet");
        w.known_as(PN, LID);
        w.known_as(PN, LID);
        assert_eq!(w.heard(&[LID], Activity::Typing, t), Some(Some("628123456789".to_owned())));
        // Under the number too, and as the same chat: no second "typing".
        assert_eq!(w.heard(&[PN], Activity::Typing, t + secs(1)), None);
        assert_eq!(w.heard(&[OTHER], Activity::Typing, t), None);
        assert_eq!(w.heard(&[OTHER, "120363000000000001@g.us"], Activity::Recording, t), None);
        // Asked for by LID with no number known: told, without a phone.
        let by_lid = Watching::default();
        watch(&by_lid, LID, t, 60, false);
        assert_eq!(by_lid.heard(&[LID], Activity::Recording, t), Some(None));
        // A watch that ran out is not told any more.
        assert_eq!(w.heard(&[PN], Activity::Recording, t + secs(60)), None);
    }

    #[test]
    fn typing_is_told_on_a_change_and_again_every_ten_seconds() {
        let (w, t) = (Watching::default(), Instant::now());
        watch(&w, PN, t, 300, false);
        let told = |at: u64, activity| w.heard(&[PN], activity, t + Duration::from_millis(at)).is_some();
        assert!(!told(0, Activity::Paused), "not typing is no news at first");
        assert!(told(100, Activity::Typing));
        // WhatsApp repeats it every few seconds: told again only after ten.
        assert!(!told(3_000, Activity::Typing) && !told(9_000, Activity::Typing) && !told(10_099, Activity::Typing));
        assert!(told(10_100, Activity::Typing));
        assert!(!told(15_000, Activity::Typing));
        // A change is told at once, whichever way.
        assert!(told(15_100, Activity::Recording));
        assert!(!told(16_000, Activity::Recording));
        assert!(told(16_100, Activity::Paused));
        assert!(!told(40_000, Activity::Paused), "paused is said once");
        assert!(told(40_100, Activity::Typing));
        // A message from them ends it; one from somebody not typing says nothing.
        assert_eq!(w.message_from(&[PN], t + secs(41)), Some(Some("628123456789".to_owned())));
        assert_eq!(w.message_from(&[PN], t + secs(42)), None);
        assert_eq!(w.message_from(&[OTHER], t + secs(42)), None);
        assert!(told(43_000, Activity::Typing));
    }

    #[test]
    fn a_watch_is_for_a_private_chat_and_ten_seconds_to_five_minutes() {
        assert_eq!(private_chat(PN).as_deref(), Some(PN));
        assert_eq!(private_chat(" 628123456789:7@s.whatsapp.net ").as_deref(), Some(PN));
        assert_eq!(private_chat(LID).as_deref(), Some(LID));
        for not in ["120363000000000001@g.us", "status@broadcast", "120363111111111111@newsletter", "628123456789", "@lid", "abc@s.whatsapp.net", "62812@evil.example", ""] {
            assert_eq!(private_chat(not), None, "{not}");
        }
        assert_eq!((seconds(None), seconds(Some(0)), seconds(Some(10)), seconds(Some(45)), seconds(Some(301)), seconds(Some(u64::MAX))), (60, 10, 10, 45, 300, 300));
    }
}
