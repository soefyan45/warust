<p align="center">
  <img src="assets/app/warust.svg" alt="warust logo" width="88" height="88">
</p>

<h1 align="center">warust</h1>

<p align="center"><strong>A WhatsApp gateway on your desktop: many numbers, one inbox.</strong></p>

<p align="center">
  A Rust + egui desktop app that links WhatsApp numbers as companion devices,
  with a local REST API, signed webhooks and automatic triggers. One process, no browser.
</p>

<p align="center"><strong>English</strong> · <a href="README.id.md">Bahasa Indonesia</a></p>

<p align="center">
  <a href="#features"><strong>Features</strong></a> ·
  <a href="#install"><strong>Install</strong></a> ·
  <a href="#link-a-number"><strong>Link a number</strong></a> ·
  <a href="#rest-api"><strong>REST API</strong></a> ·
  <a href="#webhook"><strong>Webhook</strong></a>
</p>

<p align="center">
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/built_with-Rust-1D5A3F" alt="Built with Rust"></a>
  <img src="https://img.shields.io/badge/platform-Linux%20%C2%B7%20macOS%20%C2%B7%20Windows-24292F" alt="Linux, macOS, Windows">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-3E6A12" alt="MIT license"></a>
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/inbox-dark.png">
  <img src="docs/screenshots/inbox.png" alt="warust inbox: three numbers in one chat list, a conversation open with a doodle wallpaper">
</picture>

<table>
  <tr>
    <td width="38%"><img src="docs/screenshots/status.png" alt="Status page with reactions and comments"></td>
    <td width="24%"><img src="docs/screenshots/phone.png" alt="Phone-sized window, Forest and Monochrome templates"></td>
    <td width="38%"><img src="docs/screenshots/webhook.png" alt="Webhook & API page"></td>
  </tr>
</table>

<p align="center"><sub>The combined inbox, the Status page, a phone-sized window (Forest and Monochrome), and Webhook & API.
All screenshots use sample data.</sub></p>

The interface is in English, with Bahasa Indonesia available in Settings.

## Features

<table>
  <tr>
    <td width="50%" valign="top"><strong>📥 Combined inbox</strong><br>Many numbers in one chat list. Replies always go out from the number that received the chat.</td>
    <td width="50%" valign="top"><strong>🟢 Status & reactions</strong><br>See contacts' statuses from all your numbers, and send reactions and comments as quoted replies.</td>
  </tr>
  <tr>
    <td valign="top"><strong>🔌 Local REST API</strong><br>Send text, photos, videos, documents and stickers over HTTP on 127.0.0.1, with a Bearer API key.</td>
    <td valign="top"><strong>🪝 Signed webhooks</strong><br>Incoming messages, delivery status and session status are sent as JSON with HMAC-SHA256 and retries.</td>
  </tr>
  <tr>
    <td valign="top"><strong>⚡ Automatic triggers</strong><br>Text or regex rules that call your API, then reply to the sender after a 2xx response.</td>
    <td valign="top"><strong>🛡️ Anti-ban queue</strong><br>Per-number delay and jitter; the queue is kept when the app is closed.</td>
  </tr>
</table>

Also: color emoji, sending photos/videos/documents/stickers, voice message recording, in-app PDF preview, ✓✓ delivery ticks,
desktop notifications (click to open the chat), two templates (Forest, and Classic dark/light), and a phone layout when the window
is shrunk below 1100 px.

Closing the window keeps warust running behind a tray icon (the menu bar on macOS), so numbers stay connected and the API,
webhooks and notifications keep working; the icon opens the window again or quits. Settings → Window turns this off. On a Linux
desktop without a tray (GNOME without the AppIndicator extension), closing the window quits as usual.

## Install

Download from [Releases](https://github.com/soefyan45/warust/releases/latest):

| OS | File | How to install |
|---|---|---|
| Linux (Debian/Ubuntu, x86_64) | `warust_<version>_amd64.deb` | `sudo apt install ./warust_<version>_amd64.deb`, then open **warust** from the application menu |
| Windows 10/11 (x86_64) | `warust-<version>-windows-x86_64.zip` | Extract, run `warust.exe` |
| macOS 11+ (Apple Silicon and Intel) | `warust-<version>-macos-universal.dmg` | Open it, drag **warust** to Applications |

The macOS build is signed with a Developer ID and notarized by Apple, so it opens right away.
The Windows build is not signed yet: in SmartScreen click **More info** → **Run anyway**.

Data (session keys, chats, media, settings, API key) is stored in a per-user folder:
`~/.local/share/warust` (Linux), `~/Library/Application Support/warust` (macOS), or
`%APPDATA%\warust` (Windows). Do not share that folder: it contains enough to sign in to the linked
WhatsApp account. You can pick another folder with the `WARUST_DATA` environment variable.
Recorded voice messages are stored in the `voice/` subfolder (Ogg Opus, about 4 KB per second) so they
can be reopened from the chat; warust never deletes them itself, so you can empty that folder if you
need the space.

Some features use tools built into the OS. On Linux, the .deb package suggests `zenity` (file dialogs),
`poppler-utils` (PDF preview), `libnotify-bin` and `gnome-session-canberra` (notifications and sound),
and `ffmpeg` (video thumbnails).
PDF preview on macOS uses the system's own renderer. On Windows it needs poppler (through Scoop); without it, PDFs can
still be opened in another app. Without ffmpeg, videos are still sent and can be played, just without a
thumbnail (on macOS, Quick Look is used instead).

### From source

You need [Rust](https://rustup.rs) (the version is pinned in `rust-toolchain.toml`), a C compiler for SQLite, and
CMake for libopus (voice messages). On Linux you also need the ALSA headers for the microphone (`sudo apt install cmake libasound2-dev`).

```bash
git clone https://github.com/soefyan45/warust && cd warust
cargo run --release
scripts/install-desktop.sh   # Linux, optional: dock and menu icon
```

When run from a project folder that already has a `data/` folder, that folder is used.

## Link a number

1. Open **Numbers → Add number**.
2. On your phone: **WhatsApp → Linked devices → Link a device**, then scan the QR code. You can also use
   a pairing code from the phone number.
3. The number connects. WhatsApp sends the chat history during pairing; other older messages can be
   loaded from the phone with "Load older messages from phone".

One number can be linked to several devices at once, so WhatsApp on your phone keeps working as
usual.

## REST API

Other apps (a CRM, a shop, a script) use warust through a small REST API on the same machine: add
and pair numbers, check numbers, send messages, and read chats. warust tells them what happens
through the [webhook](#webhook).
To have an LLM write the integration for you, give it the [Copy for LLM](#copy-for-llm) block.

### Turning it on

- Desktop app: **Webhook & API → REST API**. It shows the address and the API key.
- [Headless](#headless-server): `warust --headless api enable [--port 8787]` turns it on and prints
  the key; `api disable` turns it off and `api key` prints it again. A running `run` follows within
  a second.

The server listens on `http://127.0.0.1:8787` only (the port can be changed). To reach it from
another machine, put a reverse proxy with HTTPS in front of it.

### Requests and answers

- Every endpoint except `GET /healthz` needs the API key as `Authorization: Bearer <key>`;
  without it the answer is `401 unauthorized`.
- Request bodies are JSON (`Content-Type: application/json`); answers are always JSON.
- Actions that WhatsApp carries out later (sending, pairing, logging out, marking read) answer `202
  Accepted` right away. The result follows in a `GET` or a [webhook](#webhook) event.
- Errors always look like this, with the HTTP status that fits:

```json
{"error": {"code": "cold_contact", "message": "This number has never messaged your number. Send `allow_cold: true` if that is intended."}}
```

| Code | HTTP | Meaning |
|---|---|---|
| `unauthorized` | 401 | API key wrong or missing |
| `not_found` | 404 | No such endpoint |
| `session_not_found` | 404 | No number with this `{id}` |
| `chat_not_found` · `message_not_found` | 404 | Not in this number's chats |
| `not_connected` | 409 | The number is not connected (the message says its status) |
| `cold_contact` | 403 | The recipient never wrote to this number; see [cold contacts](#cold-contacts) |
| `invalid_to` · `invalid_phone` · `invalid_text` · `invalid_name` · … | 400 | A field is wrong; the message says which |
| `backend_stopped` | 503 | warust is shutting down |

**Ids.** A number is a *session* with an id like `s1762591234` (from `GET /sessions`). A chat is a
*JID*: `628123456789@s.whatsapp.net` for a person, `120363…@g.us` for a group. Where a body takes
`to`, a phone number with the country code works too (`628123456789`, `+62 812-3456-789`); a number
starting with `0` is refused.

### Quick start

```bash
KEY='wr_...'                      # the API key
API=http://127.0.0.1:8787
H=(-H "Authorization: Bearer $KEY" -H 'Content-Type: application/json')

# 1. Add a number and link it with a pairing code (or scan the QR from GET …/qr)
curl -s "${H[@]}" -X POST $API/sessions -d '{"name": "Sales"}'
#    → {"id": "s1762591234", "status": "starting", ...}
curl -s "${H[@]}" -X POST $API/sessions/s1762591234/pair-code -d '{"phone": "628123456789"}'
curl -s "${H[@]}" $API/sessions/s1762591234/qr
#    → {"status": "pairing", "qr": "2@...", "qr_expires_in": 20, "pair_code": "ABCD1234"}
#    Phone: WhatsApp → Linked devices → Link a device → Link with phone number instead

# 2. Wait until "status" is "connected"
curl -s "${H[@]}" $API/sessions/s1762591234

# 3. Check the recipient uses WhatsApp, then send
curl -s "${H[@]}" $API/sessions/s1762591234/numbers/628987654321
curl -s "${H[@]}" -X POST $API/sessions/s1762591234/messages/text \
  -d '{"to": "628987654321", "text": "Hello from warust"}'
#    → 202 {"id": "api-1762591300123456789", "status": "queued", "next": "GET /sessions/s1762591234/messages/api-..."}

# 4. Follow it: queued → sent → delivered → read (or the message.status webhook)
curl -s "${H[@]}" $API/sessions/s1762591234/messages/api-1762591300123456789
```

### Endpoints

| Endpoint | Purpose |
|---|---|
| [`GET /healthz`](#get-healthz) | Is the server up (no API key) |
| [`GET /sessions`](#get-sessions) · [`GET /sessions/{id}`](#get-sessions) | Numbers and their status |
| [`POST /sessions`](#post-sessions) | Add a number |
| [`PATCH /sessions/{id}`](#patch-sessionsid) · [`DELETE /sessions/{id}`](#delete-sessionsid) | Rename · delete a number |
| [`GET /sessions/{id}/qr`](#get-sessionsidqr) · [`POST /sessions/{id}/pair-code`](#post-sessionsidpair-code) | Link a number |
| [`POST /sessions/{id}/logout`](#post-sessionsidlogout) | Unlink a number, keep it in the list |
| [`PUT /sessions/{id}/webhook`](#put-sessionsidwebhook) | A webhook URL for this number |
| [`GET /sessions/{id}/numbers/{phone}`](#get-sessionsidnumbersphone) | Does a number use WhatsApp |
| [`POST /sessions/{id}/watch`](#post-sessionsidwatch) | Watch a private chat for a while: online, and the contact's typing as `chat.typing` |
| [`GET /sessions/{id}/chats`](#get-sessionsidchats) | Chats |
| [`POST /sessions/{id}/chats/{jid}/read`](#post-sessionsidchatsjidread) · [`…/archive`](#post-sessionsidchatsjidarchive) | Mark read or unread · archive |
| [`GET /sessions/{id}/statuses`](#get-sessionsidstatuses) | Status updates of the last 24 hours |
| [`POST /sessions/{id}/messages/text`](#post-sessionsidmessagestext) | Send a text, or a reply |
| [`POST /sessions/{id}/messages/media`](#post-sessionsidmessagesmedia) | Send a photo, video, document or sticker |
| [`GET /sessions/{id}/messages/{msg_id}`](#get-sessionsidmessagesmsg_id) | One message and its delivery status |
| [`GET /sessions/{id}/messages/{msg_id}/media`](#get-sessionsidmessagesmsg_idmedia) | The file of a message: photo, video, voice note, document, sticker |
| [`POST /sessions/{id}/messages/{msg_id}/forward`](#post-sessionsidmessagesmsg_idforward) | Forward a message to 1-5 chats |
| [`POST /sessions/{id}/messages/{msg_id}/pin`](#post-sessionsidmessagesmsg_idpin) | Pin or unpin a message |
| [`POST /sessions/{id}/messages/{msg_id}/react`](#post-sessionsidmessagesmsg_idreact) | React to a message, or take the reaction back |

#### `GET /healthz`

No API key. `200 {"ok": true, "version": "0.1.11"}`.

#### `GET /sessions`

`200 {"sessions": [ … ]}`, each number like this (`GET /sessions/{id}` answers one of them):

```json
{
  "id": "s1762591234",
  "name": "Sales",
  "device_name": "Warust",
  "device_type": "desktop",
  "phone": "+62 812-****-4410",
  "phone_full": "6281212344410",
  "status": "connected",
  "detail": null,
  "has_qr": false,
  "pair_code": null,
  "queue": 0,
  "incoming_today": 12,
  "sent_today": 30,
  "webhook_url": "https://example.com/hook"
}
```

- `phone` is masked, the way the app shows it; `phone_full` is the whole number, digits only, for
  an integration that has to check which number was linked. Both are `null` until the number is
  linked.
- `status`: `starting`, `pairing` (waiting for the QR or the code), `connected`, `reconnecting`,
  `logged_out` (unlinked from the phone: pair again), `banned`, `replaced` (opened elsewhere),
  `locked` (another warust uses the same data), `failed`. `detail` explains `banned` and `failed`.
- `queue`: messages waiting in the send queue; `incoming_today` and `sent_today` count the last 24
  hours. `webhook_url` is the URL its events go to (its own, else the global one).

#### `POST /sessions`

Adds a number and starts pairing. All fields are optional:

| Field | Default | |
|---|---|---|
| `name` | `Number <n>` | The name in warust |
| `device_name` | `Warust` | How it shows in the phone's **Linked devices** |
| `device_type` | `desktop` | `desktop`, `chrome`, `firefox`, `safari` or `edge` |

`201 {"id", "name", "device_name", "device_type", "status": "starting", "next"}`. The `id` works
with every other endpoint as soon as this answers. Errors: `invalid_device_name`,
`invalid_device_type`.

#### `PATCH /sessions/{id}`

Body `{"name": "New name"}`. `200 {"id", "name"}`; `invalid_name` when it is empty or too long.

#### `DELETE /sessions/{id}`

Unlinks the number (when linked) and deletes it with its chats. `202 {"status": "removing"}`.

#### `GET /sessions/{id}/qr`

`200 {"status", "qr", "qr_expires_in", "pair_code"}`. While `status` is `pairing`, `qr` holds the QR
text: draw it as a QR code and scan it on the phone (**Linked devices → Link a device**).
`qr_expires_in` is the whole seconds until that code is replaced, so read again when it runs out.
Both are `null` when there is nothing to scan: before the first code, once its time is over, and as
soon as the phone has scanned it (`status` stays `pairing` for the few seconds until `connected`).
`pair_code` is set after `POST …/pair-code`.

#### `POST /sessions/{id}/pair-code`

Body `{"phone": "628123456789"}`: the number being linked, with country code. `202 {"status":
"requested", "next"}`; the 8-character code then shows as `pair_code` in `GET …/qr`. On the phone:
**Linked devices → Link a device → Link with phone number instead**. Errors: `already_linked`
(409), `invalid_phone`.

#### `POST /sessions/{id}/logout`

Unlinks the number from the phone and keeps it in the list (to pair again later). `202 {"status":
"logging_out"}`.

#### `PUT /sessions/{id}/webhook`

Body `{"url": "https://example.com/hook-sales"}` sends this number's events there instead of the
global URL; `{"url": null}` (or `""`) goes back to the global one. `200 {"session", "override",
"webhook_url"}`; `invalid_url` unless it is `http://` or `https://`.

#### `GET /sessions/{id}/numbers/{phone}`

Asks WhatsApp whether `{phone}` (with country code) uses WhatsApp, through this number. Waits up to 15
seconds.

```json
{"number": "628987654321", "on_whatsapp": true, "jid": "628987654321@s.whatsapp.net"}
```

`on_whatsapp: false` with `jid: null` when it does not. Errors: `not_connected`, `invalid_phone`,
`check_failed` (502), `check_timeout` (504). Check numbers before writing to them: sending to numbers
that are not on WhatsApp is a common reason numbers get banned.

#### `POST /sessions/{id}/watch`

For an inbox that has a chat open and wants to show "typing…". Body:

```json
{"to": "628987654321", "seconds": 60}
```

`to` is a number with country code or the JID of a private chat (`…@s.whatsapp.net` or `…@lid`, as a
webhook gave it); `seconds` defaults to 60 and is kept between 10 and 300. Answers
`200 {"status": "watching", "seconds": 60}`.

WhatsApp only says that a contact is typing to a number that is online and asked for that chat. So
for those seconds the number shows as **online** and the chat's presence is asked for; what the
contact does then arrives as the [`chat.typing`](#webhook) webhook. Nothing is sent to the contact,
so the chat need not have written to this number before.

A watch is a lease. Call again before it runs out (every 30-45 seconds while the chat is open) and it
runs longer; that sends nothing to WhatsApp. There is no call to stop: left alone the watch ends, and
once no chat of the number is watched any more the number goes **offline** again, unless a warust
window is in front or the online time after a human-like send is still running. This matters for
the phone: while a linked device is online, the phone may not notify of new messages. Each number
has its own watches; after a reconnect the chats still watched are asked for again.

When "show when I am online" is turned off in warust's settings, the number is not brought online
for a watch: the answer is `{"status": "off", "seconds": 60}` and no `chat.typing` follows.

Errors: `invalid_to` (400, also for a group, a channel or the status feed), `not_connected` (409).

#### `GET /sessions/{id}/chats`

Query `limit` (default 50, at most 500).

```json
{"chats": [{"jid": "628987654321@s.whatsapp.net", "name": "Budi", "is_group": false, "unread": 2,
            "archived": false, "last_timestamp": 1762591300, "last_text": "Siap, terima kasih"}]}
```

`name` is `null` when warust does not know one; `last_timestamp` is in Unix seconds.

#### `POST /sessions/{id}/chats/{jid}/read`

Marks the chat read: clears its unread count, syncs it to the phone and, when **Send read receipts**
is on in Settings (default off), sends blue ticks. Body `{"read": false}` marks it unread instead.
`202 {"session", "chat", "read"}`. Errors: `not_connected`, `chat_not_found`.

#### `POST /sessions/{id}/chats/{jid}/archive`

Body `{"archived": true}` or `{"archived": false}`; synced to the phone. `202 {"session", "chat",
"archived"}`. Errors: `not_connected`, `chat_not_found`.

#### `GET /sessions/{id}/statuses`

Status updates of the last 24 hours, by poster (`mine: true` for this number's own):

```json
{"statuses": [{"from": "628987654321@s.whatsapp.net", "mine": false, "name": "Budi",
               "updates": [{"id": "3EB0…", "text": "[Gambar] Promo hari ini", "timestamp": 1762591300, "seen": false,
                            "media": {"kind": "image", "name": null, "size": 81234}}]}]}
```

#### `POST /sessions/{id}/messages/text`

| Field | | |
|---|---|---|
| `to` | required | Phone number with country code, or a JID (a group: `…@g.us`) |
| `text` | required | Up to 64 KB |
| `reply_to` | optional | Id of a message in the same chat to quote |
| `allow_cold` | `false` | Allow a recipient who never wrote to this number ([cold contacts](#cold-contacts)) |
| `typing` | `true` | Send it the [human-like way](#human-like-sending); `false` sends it as soon as the queue allows |

`202 {"id": "api-…", "status": "queued", "next"}`: the message is in the [send
queue](#the-send-queue). Errors: `not_connected`, `cold_contact`, `invalid_to`, `invalid_text`,
`reply_not_found` (404: not in that chat), `reply_not_sent` (409: still queued).

#### `POST /sessions/{id}/messages/media`

| Field | | |
|---|---|---|
| `to` | required | As for text |
| `path` or `url` | one of them | A file on the machine warust runs on, or an `http(s)` URL that warust downloads first |
| `caption` | `""` | Text under a photo, video or document |
| `as_sticker` | `false` | Send a picture as a sticker (converted to 512×512 WebP) |
| `allow_cold`, `typing` | | As for text |

Photos, videos (MP4/MOV) and documents of any type, up to 64 MB. `202` like text.
Errors: `no_file`, `file_not_found`, `fetch_failed` (502), `too_large` (413), and those of text.

#### `GET /sessions/{id}/messages/{msg_id}`

`{msg_id}` is the `api-…` id a send returned, or a WhatsApp message id (from `message.received`).

```json
{"id": "3EB0C1D2E3F4", "local_id": "api-1762591300123456789", "chat": "628987654321@s.whatsapp.net",
 "from_me": true, "text": "Hello from warust", "deleted": false, "timestamp": 1762591300,
 "status": "delivered", "error": null}
```

Once sent, `id` is the WhatsApp id and `local_id` the `api-…` one; both keep working. `status`:
`queued` → `sent` → `delivered` → `read`, or `failed` with the reason in `error`; an incoming
message is `received`.

#### `GET /sessions/{id}/messages/{msg_id}/media`

The file of a message (photo, video, voice note, document or sticker), incoming or written on the
phone. `{msg_id}` is the id `message.received` and `message.sent` carry. Answers `200` with the
decrypted file as the body, `Content-Length`, and as `Content-Type` the type the message names
(`application/octet-stream` when it names none). That type is the sender's word and is not checked
against the content, so do not let a browser decide what to do with the file from it.

```bash
curl -s "${H[@]}" -o photo.jpg $API/sessions/s1762591234/messages/3EB0A1B2C3D4/media
```

A file that is already on disk (downloaded in the app, or fetched for an earlier request) is served
at once, also while the number is not connected. Otherwise warust downloads it from WhatsApp first:
that needs the number connected and can take a while for a large file. Requests for the same file
share one download, and at most two downloads run at a time. A file fetched this way is kept for
3 days in `fetched/` in the data folder and then removed; asking again downloads it again, for as
long as WhatsApp keeps it. Files downloaded in the app are never removed by this.

| Status | `code` | When |
|---|---|---|
| `404` | `message_not_found` | This number has no message with that id |
| `404` | `no_media` | Text, a location, a message deleted for everyone, or nothing to download the file with |
| `409` | `not_connected` | The file must be downloaded and the number is not connected |
| `410` | `media_gone` | WhatsApp no longer keeps the file |
| `413` | `too_large` | The file is over 100 MB |
| `502` | `download_failed` | The download failed for another reason; ask again later |

#### `POST /sessions/{id}/messages/{msg_id}/forward`

Body `{"to": ["628111…", "628222…"], "allow_cold": false, "typing": true}`, 1 to 5 recipients, each
checked like a send. A text forwards as text; a photo, video, document or sticker only once its file
is downloaded in warust (`409 not_downloaded` otherwise). `202 {"messages": [{"to", "id", "status":
"queued", "next"}, …]}`. Errors: `invalid_to`, `message_not_found`, `not_forwardable`, `cold_contact`.

#### `POST /sessions/{id}/messages/{msg_id}/pin`

Body `{"pinned": true, "duration": "24h" | "7d" | "30d"}` (`duration` defaults to `7d`, ignored when
unpinning). `202 {"status": "pinning" | "unpinning", "id", "chat", "duration"}`; the pin shows in the
chat once WhatsApp accepted it. Errors: `not_connected`, `invalid_duration`, `message_not_found`,
`not_sent_yet` (409: still queued).

#### `POST /sessions/{id}/messages/{msg_id}/react`

Body `{"emoji": "👍"}`; an empty or missing `emoji` takes this number's reaction back. Works on
incoming and own messages, in chats and groups, and goes through the send queue like a message.
`202 {"status": "reacting" | "unreacting", "id", "chat", "emoji"}`; the reaction shows in the chat,
and a `message.reaction` event goes out, once WhatsApp accepted it. Errors: `not_connected`,
`invalid_emoji`, `message_not_found`, `not_sent_yet` (409: still queued).

### Sending rules

#### The send queue

Every message (from the API, the app or a trigger) goes through one queue per number, one at a time,
with at least 4 seconds plus 0-2 random seconds between two messages (**Settings → Sending
(anti-ban)**; never under 3 seconds). A busy queue only makes messages wait; the API answers `202` right away and
`queue` in `GET /sessions/{id}` shows how many are waiting. Queued messages survive a restart.

#### Cold contacts

A message to a number that has never written to this number is refused (`403 cold_contact`) unless
the request says `"allow_cold": true`. Groups are not checked. This is deliberate: messaging people
who do not know the number is the most common reason numbers get banned.

#### Human-like sending

Messages from the API (`messages/text`, `messages/media`, `forward`) and automatic trigger replies go
out the way a person sends them, after the usual gap between messages:

1. The number comes online, if **Show when you are online** is on (**Settings → Privacy**), and goes
   offline again 30-90 seconds after the last such message.
2. When the chat has unread messages, they are marked as read first (blue ticks only when **Send read
   receipts** is on), with a short pause for reading.
3. "Typing…" shows for as long as the text takes to type at a random 3-6 characters per second (1.5 to
   25 seconds), with a short pause halfway through long texts. A file without a caption gets a short
   wait instead. Typing only shows when **Show "typing" to the other person while replying** is on.

The API still answers `202` right away; the `message.status` webhook says when it was sent. Add
`"typing": false` to a request to send it without these steps, or set `"human": false` under
`"sending"` in `settings.json` to turn them off for every message.

## Headless (server)

`warust --headless` runs the numbers, the REST API and the webhooks without a window, tray or desktop
notifications, for a server without a screen. Other apps use the REST API and webhooks as above.

```bash
warust --headless pair "Sales" --phone 628123456789   # prints a pairing code; without --phone, a QR code
warust --headless api enable --port 8787              # turns the REST API on and prints its key
warust --headless run                                 # keeps every number connected until SIGINT/SIGTERM
warust --headless sessions                            # lists the saved numbers
```

Data lives in `WARUST_DATA` when set (e.g. `WARUST_DATA=/var/lib/warust`), else in `./data` when it
holds warust data, else in the user's data folder. `api enable`/`disable` also turn the API on or off
in a `run` that is already going, within a second. In the desktop app the same switch is in
**Webhook & API → REST API**. The binary still needs the desktop libraries it was built with (on Linux at least
`libasound2`), but no display. The API listens on `127.0.0.1` only: put a reverse proxy with HTTPS in
front of it to reach it from another machine. warust does not update itself in headless mode.

## Webhook

warust POSTs what happens to your URL. Set it in **Webhook & API → Webhook**: one global URL, with the
events to send and the signing secret, and another URL per number if you need it (also with [`PUT
/sessions/{id}/webhook`](#put-sessionsidwebhook)).

Every request is JSON like this:

```json
{
  "event": "message.received",
  "session": "s1762591234",
  "delivery_id": "d1762591300-17",
  "timestamp": 1762591300,
  "data": { ... }
}
```

with the headers `X-Warust-Event`, `X-Warust-Delivery` and `X-Warust-Signature: sha256=<hex>`.
`timestamp` is in Unix seconds. Answer with any 2xx; other answers are retried after 5 seconds, 30
seconds, 2 minutes and 10 minutes. The signature is the HMAC-SHA256 of the raw body with your
webhook secret:

```python
import hashlib, hmac

def valid(secret: str, body: bytes, signature: str) -> bool:
    expected = "sha256=" + hmac.new(secret.encode(), body, hashlib.sha256).hexdigest()
    return hmac.compare_digest(expected, signature)
```

| Event | When | `data` |
|---|---|---|
| `message.received` | A message came in | `id`, `chat`, `from` (sender JID), `phone`, `push_name`, `is_group`, `text`, `timestamp`, `media` |
| `message.sent` | This number wrote a message on the phone or another linked device (not through warust: those have `message.status`) | as `message.received`: `from` is this number, `phone` the recipient, `push_name` is `null` |
| `message.status` | A message from this number was sent, delivered, read, or failed | `id`, `status`, `phone`; for sends from warust also `local_id`, `chat`, `error` |
| `message.edited` | A message was edited | `id`, `chat`, `text` (the new text) |
| `message.deleted` | A message was deleted for everyone | `id`, `chat` |
| `message.reaction` | Someone, or this number from the phone, reacted to a message or took a reaction back | `id` (the message reacted to), `chat`, `from`, `from_me`, `emoji` (empty when taken back) |
| `chat.typing` | The contact of a private chat watched with [`POST …/watch`](#post-sessionsidwatch) started or stopped typing or recording a voice note | `chat`, `phone`, `state` (`typing`, `recording`, `paused`) |
| `status.received` | A contact posted a status | `id`, `from`, `push_name`, `text`, `timestamp`, `media` |
| `session.status` | The number connected, disconnected, needs pairing, and so on | `status`, `detail` (as in [`GET /sessions`](#get-sessions)) |

`media` is `null` for text, else `{"kind", "name", "mime", "size", "width", "height"}` with `kind`
`image`, `video`, `audio` (also voice notes), `document`, `sticker` or `location`. `width` and `height`
are pixels, `null` when the sender gave none. `text` then starts with a label in
brackets, such as `[Gambar]`, followed by the caption. Example `data` of
`message.received`:

```json
{"id": "3EB0A1B2C3D4", "chat": "628987654321@s.whatsapp.net", "from": "628987654321@s.whatsapp.net",
 "phone": "628987654321", "push_name": "Budi", "is_group": false, "text": "Mau pesan 2",
 "timestamp": 1762591300, "media": null}
```

WhatsApp addresses many private chats by a `…@lid` id, which holds no phone number, so `chat` and
`from` may look like `111222333444555@lid`. `phone` is the number of the other side of a private
chat, as digits with the country code. It is `null` when warust does not know the number behind a
LID yet, and `null` for a group. `message.sent` and `message.status` carry it the same way, for the
chat the message is in.

When a send from the API goes out, `message.status` comes with both ids, so you can match it to the
`api-…` id the API returned:

```json
{"id": "3EB0C1D2E3F4", "local_id": "api-1762591300123456789", "chat": "628987654321@s.whatsapp.net",
 "phone": "628987654321", "status": "sent", "error": null}
```

Later receipts (`delivered`, `read`) carry only `id`, `status` and `phone`.

`chat.typing` comes only for a private chat that is being watched (see
[`POST …/watch`](#post-sessionsidwatch)):

```json
{"chat": "111222333444555@lid", "phone": "628987654321", "state": "typing"}
```

It is sent when the state changes, and `typing` or `recording` again at most every 10 seconds while
the contact goes on; take it as over when nothing came for 25 seconds. A message from the contact
ends it with `paused`. Unlike the other events it is tried once and not listed among the
deliveries: a typing notice that arrives minutes late is worth nothing.

### Triggers

In the **Triggers** tab, create rules such as *text starts with "REGISTER"* → `POST` to your API with a JSON body
built from a template (`{{teks}}`, `{{pengirim.nomor}}`, `{{pengirim.nama}}`, `{{perangkat.nomor}}`, …).
If the API answers 2xx, warust can reply to the sender, for example *"Thank you {{nama}}, we are
processing your message."*, from the number that received the message. The editor has a test run that shows the body and
reply without sending anything.

## Copy for LLM

To have an LLM (Claude, ChatGPT, …) write an integration with warust, paste the block below into the
chat with what you want to build. It is the whole REST API and webhook in one compact spec. The
**Copy for LLM** button in **Webhook & API → REST API** copies the same text with your real port;
put your API key in yourself, or keep it out of the chat.

```text
# warust REST API and webhook: spec for writing an integration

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
```

> [!WARNING]
> warust is an unofficial client and is not affiliated with WhatsApp or Meta. Unofficial clients
> can violate WhatsApp's terms of service, and numbers can be restricted or banned. Do not use it
> for spam or bulk messages to people who do not know you. Use at your own risk.

## Credits & license

warust is built on [whatsapp-rust](https://github.com/oxidezap/whatsapp-rust) (MIT) and
[egui](https://www.egui.rs) (MIT/Apache-2.0), and inspired by
[ZapFast](https://github.com/crmne/zapfast) (MIT). Inter, JetBrains Mono and Noto Color Emoji fonts
(OFL-1.1), [Lucide](https://lucide.dev) icons (ISC). Details are in
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

warust's code is licensed under [MIT](LICENSE). WhatsApp is a trademark of WhatsApp LLC.
