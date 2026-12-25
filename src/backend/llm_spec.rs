//! A compact spec of the REST API and the webhook, written for an LLM that has
//! to build an integration with warust. The README carries the same text in its
//! "Copy for LLM" section and the Webhook & API page copies it with the real
//! port; a test keeps the README in step with [`SPEC`].

/// The base URL as it reads in [`SPEC`] and the README.
const BASE_URL: &str = "http://127.0.0.1:<port>";

/// The spec, with `<port>` and `<API key>` as placeholders.
pub const SPEC: &str = r##"# warust REST API and webhook: spec for writing an integration

warust is a WhatsApp client (desktop app or headless server). Other apps use it
through a local REST API and receive events through a webhook. Only the fields
below exist; do not assume others.

## Basics
- Base URL: http://127.0.0.1:<port> (listens on 127.0.0.1 only).
- Auth: every endpoint except GET /healthz needs the header
  Authorization: Bearer <API key>
- Request bodies are JSON (Content-Type: application/json). Answers are always JSON.
- Actions WhatsApp carries out later (send, pair, logout, delete, mark read,
  archive, pin, react) answer 202 Accepted right away. The result follows in a
  GET or a webhook event.
- A linked number is a "session" with an id like "s1762591234".
- A chat is a JID: "628123456789@s.whatsapp.net" (person), "120363...@g.us" (group).
  Where a body takes "to", a phone number with country code also works
  ("628123456789", "+62 812-3456-789"); a number starting with 0 is refused.
- Timestamps are Unix seconds.

## Errors
Every error: {"error": {"code": "<code>", "message": "<text>"}} with this HTTP status:
- 400: invalid_to, invalid_phone, invalid_text, invalid_name, invalid_device_name,
  invalid_device_type, invalid_url, invalid_duration, invalid_emoji, no_file,
  file_not_found, not_forwardable
- 401: unauthorized (API key wrong or missing)
- 403: cold_contact (see Sending rules)
- 404: not_found (no such endpoint), session_not_found, chat_not_found,
  message_not_found, reply_not_found
- 409: not_connected (the message says the status), already_linked, reply_not_sent,
  not_sent_yet, not_downloaded
- 413: too_large
- 500: internal
- 502: check_failed, fetch_failed
- 503: backend_stopped (warust is shutting down)
- 504: check_timeout

## Endpoints
GET /healthz
  No API key. 200 {"ok": true, "version": "<warust version>"}

GET /sessions
  200 {"sessions": [Session, ...]}
  Session = {"id", "name", "device_name", "device_type", "phone" (masked, null until
  linked), "phone_full" (digits only, e.g. "6281212344410", null until linked),
  "status", "detail", "has_qr", "pair_code", "queue" (messages waiting to send),
  "incoming_today", "sent_today", "webhook_url"}
  status: starting | pairing | connected | reconnecting | logged_out | banned |
  replaced | locked | failed. "detail" explains banned and failed.

GET /sessions/{id}
  200 Session

POST /sessions
  Body (all optional): {"name": "Sales", "device_name": "Warust",
  "device_type": "desktop" | "chrome" | "firefox" | "safari" | "edge"}
  201 {"id", "name", "device_name", "device_type", "status": "starting", "next"}
  The id works with every other endpoint as soon as this answers.

PATCH /sessions/{id}
  Body {"name": "New name"}. 200 {"id", "name"}

DELETE /sessions/{id}
  Unlinks and deletes the number with its chats. 202 {"status": "removing"}

GET /sessions/{id}/qr
  200 {"status", "qr", "qr_expires_in", "pair_code"}. While status is "pairing",
  "qr" is the QR text to draw and scan (WhatsApp > Linked devices > Link a
  device) and "qr_expires_in" the whole seconds until it is replaced: read
  again when it runs out. Both are null without a code to scan: before the
  first one, once its time is over, and as soon as the phone has scanned it
  (status stays "pairing" for the few seconds until "connected").
  "pair_code" is set after POST .../pair-code.

POST /sessions/{id}/pair-code
  Body {"phone": "628123456789"} (the number being linked, with country code).
  202 {"status": "requested", "next"}; the 8-character code then shows as
  "pair_code" in GET .../qr.

POST /sessions/{id}/logout
  Unlinks from the phone, keeps the number in the list. 202 {"status": "logging_out"}

PUT /sessions/{id}/webhook
  Body {"url": "https://example.com/hook"} sends this number's events there;
  {"url": null} or "" goes back to the global URL.
  200 {"session", "override", "webhook_url"}

GET /sessions/{id}/numbers/{phone}
  Does {phone} use WhatsApp. Waits up to 15 seconds.
  200 {"number": "628987654321", "on_whatsapp": true, "jid": "628987654321@s.whatsapp.net"}
  (on_whatsapp false and jid null when not). Check before writing to a number.

POST /sessions/{id}/watch
  Body {"to": "628987654321" (or a private chat's JID, ...@s.whatsapp.net or
  ...@lid), "seconds": 60}. For an inbox that has this chat open: for that
  long the number shows as online and warust is told when the contact types,
  which it passes on as the chat.typing webhook. seconds defaults to 60 and
  is kept between 10 and 300.
  200 {"status": "watching", "seconds": 60}. Call it again before it runs out
  (every 30-45 seconds while the chat is open) to keep watching; there is no
  call to stop: left alone the watch ends, and when no chat of the number is
  watched any more the number goes offline again, so the phone notifies as
  usual. While a number is online its phone may not ring for new messages.
  "status": "off" when "show when I am online" is turned off for warust: the
  number then stays offline and no chat.typing follows.
  Nothing is sent to the contact. Errors: 400 invalid_to (also for a group),
  409 not_connected.

GET /sessions/{id}/chats?limit=50
  limit defaults to 50, at most 500.
  200 {"chats": [{"jid", "name" (or null), "is_group", "unread", "archived",
  "last_timestamp", "last_text"}]}

POST /sessions/{id}/chats/{jid}/read
  Body optional: {"read": true} (default) or {"read": false} to mark unread.
  202 {"session", "chat", "read"}

POST /sessions/{id}/chats/{jid}/archive
  Body {"archived": true | false}. 202 {"session", "chat", "archived"}

GET /sessions/{id}/statuses
  Status updates of the last 24 hours, by poster.
  200 {"statuses": [{"from", "mine", "name", "updates": [{"id", "text",
  "timestamp", "seen", "media": {"kind", "name", "size"} or null}]}]}

POST /sessions/{id}/messages/text
  Body {"to": "628987654321", "text": "Hello", "reply_to": "<msg id in the same chat>",
  "allow_cold": false, "typing": true}. to and text required; text up to 64 KB.
  202 {"id": "api-1762591300123456789", "status": "queued", "next"}

POST /sessions/{id}/messages/media
  Body {"to", "path": "/local/file" or "url": "https://...", "caption": "",
  "as_sticker": false, "allow_cold": false, "typing": true}.
  Photos, videos (MP4/MOV), documents of any type, up to 64 MB. as_sticker sends
  a picture as a sticker. 202 like text.

GET /sessions/{id}/messages/{msg_id}
  msg_id is the "api-..." id a send returned, or a WhatsApp message id.
  200 {"id", "local_id", "chat", "from_me", "text", "deleted", "timestamp",
  "status", "error"}
  Once sent, "id" is the WhatsApp id and "local_id" the api-... id; both work.
  status: queued > sent > delivered > read, or failed (reason in "error");
  "received" for an incoming message.

GET /sessions/{id}/messages/{msg_id}/media
  The file of a message (photo, video, voice note, document, sticker),
  incoming or written on the phone; msg_id as in message.received and
  message.sent. 200 with the decrypted file as the body, Content-Type the
  type the message names (application/octet-stream when it names none; it is
  the sender's word, not checked) and Content-Length.
  A file already on disk is served even when the number is not connected.
  Else warust downloads it first, which needs the number connected and may
  take a while for a large file; it then keeps the file 3 days for later
  requests. Requests for the same file share one download.
  Errors: 404 message_not_found; 404 no_media (text, a location, a deleted
  message, or nothing to download it with); 409 not_connected; 410 media_gone
  (WhatsApp no longer keeps it); 413 too_large (over 100 MB); 502
  download_failed (anything else: ask again later).

POST /sessions/{id}/messages/{msg_id}/forward
  Body {"to": ["628111...", "628222..."], "allow_cold": false, "typing": true},
  1 to 5 recipients. A file forwards only once downloaded in warust.
  202 {"messages": [{"to", "id", "status": "queued", "next"}]}

POST /sessions/{id}/messages/{msg_id}/pin
  Body {"pinned": true, "duration": "24h" | "7d" | "30d"} (duration defaults to
  7d, ignored when unpinning).
  202 {"status": "pinning" | "unpinning", "id", "chat", "duration"}

POST /sessions/{id}/messages/{msg_id}/react
  Body {"emoji": "👍"}; an empty or missing emoji takes this number's reaction
  back. Works on incoming and own messages, goes through the send queue.
  202 {"status": "reacting" | "unreacting", "id", "chat", "emoji"}

## Sending rules
- Send queue: one queue per number, one message at a time, at least 4 seconds
  plus 0-2 random seconds between messages. The API still answers 202 right
  away; "queue" in GET /sessions/{id} counts waiting messages. Queued messages
  survive a restart.
- Cold contacts: a message to a number that never wrote to this number is
  refused with 403 cold_contact unless the body says "allow_cold": true.
  Groups are not checked.
- Human-like sending (messages/text, messages/media, forward), after the queue
  gap: the number comes online (if the user's privacy settings allow), marks
  the chat's unread messages read, shows "typing..." (if enabled) for as long
  as the text takes to type (1.5 to 25 seconds), then sends. "typing": false
  skips these steps. The message.status webhook says when it was sent.
- Check a number with GET .../numbers/{phone} before writing to it, and do not
  send bulk messages to people who do not know the number: both get numbers
  banned.

## Webhook
warust POSTs JSON to your URL:
  {"event": "message.received", "session": "s1762591234",
   "delivery_id": "d1762591300-17", "timestamp": 1762591300, "data": {...}}
Headers: X-Warust-Event, X-Warust-Delivery, X-Warust-Signature: sha256=<hex>.
Answer any 2xx. Other answers are retried after 5 s, 30 s, 2 min and 10 min.
Signature: "sha256=" + hex(HMAC-SHA256(webhook secret, raw request body)).
Compare it in constant time, against the raw body before parsing it.

Events and their data:
- message.received: {"id", "chat", "from" (sender JID), "phone", "push_name",
  "is_group", "text", "timestamp", "media"}. "chat" and "from" may be a
  ...@lid address, which holds no phone number: "phone" is the other side's
  number of a private chat as digits with the country code ("628123456789"),
  null when warust does not know it yet, and null for a group.
- message.sent: a message this number wrote on the phone or another linked
  device; same data as message.received, with "from" this number, "phone"
  the recipient and "push_name" null. Not sent for a message warust sent
  itself (API or app): message.status tells of those.
- message.status: {"id", "status", "phone"} (sent | delivered | read | failed);
  "phone" as above, for the chat the message is in. A send from warust also
  has "local_id" (the api-... id), "chat", "error"
- message.edited: {"id", "chat", "text" (the new text)}
- message.deleted: {"id", "chat"} (deleted for everyone)
- message.reaction: {"id" (the message reacted to), "chat", "from", "from_me",
  "emoji" (empty when the reaction was taken back)}
- chat.typing: {"chat", "phone" (as in message.received), "state": "typing" |
  "recording" | "paused"}. Only for a private chat watched with POST
  .../watch. Sent when the state changes, and typing or recording again at
  most every 10 seconds while it goes on; take it as over when nothing came
  for 25 seconds. A message from the contact ends it with "paused". Tried
  once: a delivery that fails is not sent again.
- status.received: {"id", "from", "push_name", "text", "timestamp", "media"}
- session.status: {"status", "detail"} (as in Session)
- webhook.test: {"message"}, with "session": "test" (the app's Send test button)
media is null for text, else {"kind", "name", "mime", "size", "width", "height"}
with kind image | video | audio | document | sticker | location; width and
height are pixels, null when the sender gave none; text then starts with a
label in brackets, such as "[Gambar]", followed by the caption.
"##;

/// [`SPEC`] for this machine: `port` in the base URL, the key left as a placeholder.
pub fn for_port(port: &str) -> String {
    SPEC.replace(BASE_URL, &format!("http://127.0.0.1:{port}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fenced block under the README's "Copy for LLM" heading.
    fn readme_block() -> String {
        // A Windows checkout may turn the README's line endings into CRLF.
        let readme = include_str!("../../README.md").replace("\r\n", "\n");
        let section = readme.split("\n## Copy for LLM\n").nth(1).expect("README has a ## Copy for LLM section");
        let start = section.find("```text\n").expect("the section has a ```text block") + "```text\n".len();
        let end = section[start..].find("\n```").expect("the block is closed");
        section[start..start + end].to_owned()
    }

    #[test]
    fn readme_matches_the_spec() {
        assert_eq!(readme_block(), SPEC.trim_end(), "README's Copy for LLM block and llm_spec::SPEC differ: copy SPEC into the README");
    }

    #[test]
    fn port_is_filled_in() {
        let spec = for_port("9000");
        assert!(spec.contains("Base URL: http://127.0.0.1:9000 "));
        assert!(!spec.contains("<port>"));
        assert!(spec.contains("Authorization: Bearer <API key>"));
    }

    #[test]
    fn every_route_is_in_the_spec() {
        let api = include_str!("api.rs");
        for line in api.lines().filter(|l| l.trim_start().starts_with(".route(\"")) {
            let path = line.split('"').nth(1).unwrap();
            assert!(SPEC.contains(&format!("{path}\n")) || SPEC.contains(&format!("{path}?")), "{path} is missing from the spec");
        }
    }
}
