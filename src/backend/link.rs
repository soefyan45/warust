//! Link previews (#203): the title, description and picture of the first
//! http(s) link in a message, read from the page's Open Graph and meta tags.
//! The composer looks a link up while it is typed and shows the card; the
//! card that is shown (not dropped with ×) goes out with the message.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use whatsapp_rust::prelude::*;
use whatsapp_rust::serde_json::{Value, json};

use super::store::LinkPreview;

/// The page is read until its head ends, at most this much (YouTube puts
/// its meta tags some 850 KB into the page).
const PAGE_BYTES: u64 = 3 * 1024 * 1024;
const PICTURE_BYTES: u64 = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(8);
/// The inline thumbnail fits in this square (WhatsApp's small preview).
const THUMB_SIDE: u32 = 300;
const TITLE_CHARS: usize = 200;
const DESCRIPTION_CHARS: usize = 300;

/// What a lookup has found so far.
#[derive(Clone, Debug, PartialEq)]
pub enum Lookup {
    Loading,
    Ready(LinkPreview),
    /// Nothing to show: the page has no title, or could not be read.
    Nothing,
}

fn cache() -> &'static Mutex<HashMap<String, Lookup>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Lookup>>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

fn dropped() -> &'static Mutex<HashSet<String>> {
    static DROPPED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    DROPPED.get_or_init(Mutex::default)
}

/// The first http(s) link in `text`, without the punctuation around it.
pub fn first_link(text: &str) -> Option<&str> {
    text.split(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`'))
        .map(|word| word.trim_start_matches(['(', '[', '{', '\'', '*', '_', '~']))
        .filter(|word| {
            let lower = word.get(..8).unwrap_or(word).to_ascii_lowercase();
            lower.starts_with("https://") || lower.starts_with("http://")
        })
        .map(|word| word.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '}', '\'', '*', '_', '~']))
        .find(|url| host(url).is_some())
}

/// The preview of `url`, starting a lookup in the background the first time;
/// `wake` runs when it is done. Thumbnails are written to `dir`.
pub fn lookup(url: &str, dir: &Path, wake: impl FnOnce() + Send + 'static) -> Lookup {
    let Ok(mut known) = cache().lock() else { return Lookup::Nothing };
    if let Some(found) = known.get(url) {
        return found.clone();
    }
    known.insert(url.to_owned(), Lookup::Loading);
    drop(known);
    let (url, dir) = (url.to_owned(), dir.to_owned());
    std::thread::spawn(move || {
        let found = match fetch(&url, &dir) {
            Ok(preview) => Lookup::Ready(preview),
            Err(e) => {
                log::info!("no link preview for {url}: {e}");
                Lookup::Nothing
            }
        };
        if let Ok(mut cache) = cache().lock() {
            cache.insert(url, found);
        }
        wake();
    });
    Lookup::Loading
}

/// × on the composer's card: this link goes out without its preview.
pub fn drop_preview(url: &str) {
    if let Ok(mut dropped) = dropped().lock() {
        dropped.insert(url.to_owned());
    }
}

pub fn is_dropped(url: &str) -> bool {
    dropped().lock().is_ok_and(|d| d.contains(url))
}

/// The preview to send with `text`: the one its composer card shows. A
/// dropped card is forgotten, so the link previews again next time.
pub fn for_sending(text: &str) -> Option<LinkPreview> {
    let url = first_link(text)?;
    if dropped().lock().is_ok_and(|mut d| d.remove(url)) {
        return None;
    }
    match cache().lock().ok()?.get(url)? {
        Lookup::Ready(preview) => Some(preview.clone()),
        Lookup::Loading | Lookup::Nothing => None,
    }
}

/// The host of an http(s) URL, or `None` for other schemes and for local or
/// private addresses, which are never fetched.
fn host(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next()?,
        None => authority.split(':').next()?,
    }
    .to_ascii_lowercase();
    if host.is_empty() || host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local") || host.ends_with(".internal") {
        return None;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) if ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified() || ip.is_broadcast() => None,
        Ok(IpAddr::V6(ip)) if ip.is_loopback() || ip.is_unspecified() || (ip.segments()[0] & 0xfe00) == 0xfc00 || (ip.segments()[0] & 0xffc0) == 0xfe80 => None,
        Ok(_) => Some(host),
        // A name needs a dot: no bare intranet hosts.
        Err(_) => host.contains('.').then_some(host),
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .max_redirects(5)
        .user_agent("Mozilla/5.0 (compatible; warust link preview)")
        .build()
        .into()
}

fn fetch(url: &str, dir: &Path) -> Result<LinkPreview, String> {
    host(url).ok_or("not a public http(s) link")?;
    let agent = agent();
    let mut response = agent.get(url).header("Accept", "text/html,application/xhtml+xml").call().map_err(|e| e.to_string())?;
    let html_page = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_none_or(|t| t.contains("html"));
    if !html_page {
        return Err("not an HTML page".to_owned());
    }
    let bytes = read_head(response.body_mut().with_config().limit(PAGE_BYTES).reader());
    let page = String::from_utf8_lossy(&bytes);
    let meta = parse(&page);
    let title = meta.title.ok_or("the page has no title")?;
    let thumb = meta
        .image
        .map(|image| absolute(url, &image))
        .filter(|image| host(image).is_some())
        .and_then(|image| match thumbnail(&agent, &image, dir) {
            Ok(path) => Some(path),
            Err(e) => {
                log::info!("no picture for the preview of {url}: {e}");
                None
            }
        });
    Ok(LinkPreview { url: url.to_owned(), title, description: meta.description, thumb })
}

/// The start of a page, up to the end of its head: the rest is not needed.
/// A page that stops early (or is too long) keeps what was read.
fn read_head(mut reader: impl std::io::Read) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut chunk = vec![0; 64 * 1024];
    loop {
        let searched = bytes.len().saturating_sub(8);
        match reader.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
        }
        if bytes[searched..].windows(7).any(|w| w.eq_ignore_ascii_case(b"</head>")) {
            break;
        }
    }
    bytes
}

/// Downloads the page's picture and writes it to `dir` as a small JPEG.
fn thumbnail(agent: &ureq::Agent, url: &str, dir: &Path) -> Result<PathBuf, String> {
    let mut response = agent.get(url).call().map_err(|e| e.to_string())?;
    let bytes = response.body_mut().with_config().limit(PICTURE_BYTES).read_to_vec().map_err(|e| e.to_string())?;
    let picture = image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
    let small = picture.thumbnail(THUMB_SIDE, THUMB_SIDE).into_rgb8();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 75).encode_image(&small).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{:016x}.jpg", fnv(url)));
    std::fs::write(&path, jpeg).map_err(|e| e.to_string())?;
    Ok(path)
}

fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, b| (hash ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

/// What a page says about itself.
#[derive(Debug, Default, PartialEq)]
struct Meta {
    title: Option<String>,
    description: Option<String>,
    image: Option<String>,
}

/// Reads the Open Graph, Twitter and plain meta tags of a page, and its
/// `<title>` when it has no `og:title`.
fn parse(page: &str) -> Meta {
    let mut tags: HashMap<String, String> = HashMap::new();
    let lower = page.to_ascii_lowercase();
    let mut from = 0;
    while let Some(start) = lower[from..].find("<meta").map(|i| from + i) {
        let Some(end) = lower[start..].find('>').map(|i| start + i) else { break };
        let attributes = attributes(&page[start + 5..end]);
        let key = attributes.get("property").or_else(|| attributes.get("name")).or_else(|| attributes.get("itemprop"));
        if let (Some(key), Some(content)) = (key, attributes.get("content")) {
            let content = clean(content);
            if !content.is_empty() {
                tags.entry(key.to_ascii_lowercase()).or_insert(content);
            }
        }
        from = end;
    }
    let first = |keys: &[&str]| keys.iter().find_map(|k| tags.get(*k).cloned());
    let title_tag = lower.find("<title").and_then(|start| {
        let open = start + lower[start..].find('>')? + 1;
        let close = open + lower[open..].find("</title")?;
        Some(clean(&page[open..close])).filter(|t| !t.is_empty())
    });
    Meta {
        title: first(&["og:title", "twitter:title"]).or(title_tag).map(|t| shorten(&t, TITLE_CHARS)),
        description: first(&["og:description", "twitter:description", "description"]).map(|d| shorten(&d, DESCRIPTION_CHARS)),
        image: first(&["og:image:secure_url", "og:image", "og:image:url", "twitter:image", "twitter:image:src"]),
    }
}

/// The attributes of a tag (`name="v"`, `name='v'` or `name=v`), names in
/// lower case.
fn attributes(tag: &str) -> HashMap<String, String> {
    let mut found = HashMap::new();
    let mut rest = tag.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
    while !rest.is_empty() {
        let name_end = rest.find(|c: char| c == '=' || c.is_whitespace() || c == '/').unwrap_or(rest.len());
        let name = rest[..name_end].to_ascii_lowercase();
        rest = rest[name_end..].trim_start();
        let value = if let Some(after) = rest.strip_prefix('=') {
            let after = after.trim_start();
            let (value, tail) = match after.chars().next() {
                Some(quote @ ('"' | '\'')) => {
                    let inner = &after[1..];
                    let close = inner.find(quote).unwrap_or(inner.len());
                    (&inner[..close], inner.get(close + 1..).unwrap_or(""))
                }
                _ => {
                    let close = after.find(char::is_whitespace).unwrap_or(after.len());
                    (&after[..close], &after[close..])
                }
            };
            rest = tail;
            value.to_owned()
        } else {
            String::new()
        };
        if !name.is_empty() {
            found.entry(name).or_insert(value);
        }
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
    }
    found
}

/// Entities decoded and white space folded to single spaces.
fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let decoded = tail.find(';').filter(|&end| end <= 10).and_then(|end| entity(&tail[1..end]).map(|c| (c, end + 1)));
        match decoded {
            Some((c, used)) => {
                out.push(c);
                rest = &tail[used..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn entity(name: &str) -> Option<char> {
    if let Some(number) = name.strip_prefix('#') {
        let code = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => number.parse().ok()?,
        };
        return char::from_u32(code);
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "ndash" => '–',
        "mdash" => '—',
        "hellip" => '…',
        "laquo" => '«',
        "raquo" => '»',
        "copy" => '©',
        "reg" => '®',
        _ => return None,
    })
}

fn shorten(text: &str, chars: usize) -> String {
    match text.char_indices().nth(chars) {
        Some((at, _)) => format!("{}…", text[..at].trim_end()),
        None => text.to_owned(),
    }
}

/// `link` (from a page at `base`) as a full URL.
fn absolute(base: &str, link: &str) -> String {
    let link = link.trim();
    if link.contains("://") {
        return link.to_owned();
    }
    let (scheme, rest) = base.split_once("://").unwrap_or(("https", base));
    if let Some(path) = link.strip_prefix("//") {
        return format!("{scheme}://{path}");
    }
    let origin_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let origin = format!("{scheme}://{}", &rest[..origin_end]);
    if link.starts_with('/') {
        return format!("{origin}{link}");
    }
    let path = rest[origin_end..].split(['?', '#']).next().unwrap_or("");
    let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
    format!("{origin}{folder}/{link}")
}

/// The domain a card shows under its title.
pub fn domain(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    host.strip_prefix("www.").unwrap_or(host).to_ascii_lowercase()
}

/// The preview a received message carries, for its record (`lnk`). The
/// inline thumbnail is written next to the message's media.
pub fn describe(message: &wa::Message, dir: &Path, msg_id: &str) -> Option<Value> {
    let m = message.get_base_message().extended_text_message.as_option()?;
    let text = |t: &Option<String>| t.as_deref().map(clean).filter(|t| !t.is_empty());
    let url = text(&m.matched_text)?;
    let title = text(&m.title);
    let description = text(&m.description);
    let thumb = m.jpeg_thumbnail.as_deref().filter(|b| !b.is_empty()).and_then(|bytes| {
        let stem: String = msg_id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
        let path = dir.join(format!("{stem}.link.jpg"));
        if !path.exists() {
            std::fs::create_dir_all(dir).ok()?;
            std::fs::write(&path, bytes).ok()?;
        }
        Some(path.to_string_lossy().into_owned())
    });
    // A link with no title, description or picture is just a link.
    if title.is_none() && description.is_none() && thumb.is_none() {
        return None;
    }
    Some(record(&LinkPreview { url, title: title.unwrap_or_default(), description, thumb: thumb.map(PathBuf::from) }))
}

/// A preview as the `lnk` part of a msg record.
pub fn record(preview: &LinkPreview) -> Value {
    json!({
        "url": preview.url,
        "title": preview.title,
        "desc": preview.description,
        "thumb": preview.thumb.as_ref().map(|p| p.to_string_lossy().into_owned()),
    })
}

/// Puts the preview on a text message, as WhatsApp does: the text becomes an
/// extended text that carries the link, its title and description, and the
/// small picture. Messages without text are left alone.
pub fn apply(message: &mut wa::Message, preview: &LinkPreview) {
    if let Some(text) = message.conversation.take() {
        let mut extended = wa::message::ExtendedTextMessage::default();
        extended.text = Some(text);
        message.extended_text_message = MessageField::some(extended);
    }
    let Some(extended) = message.extended_text_message.as_option_mut() else { return };
    if extended.text.as_deref().is_none_or(|t| !t.contains(&preview.url)) {
        return;
    }
    extended.matched_text = Some(preview.url.clone());
    extended.title = Some(preview.title.clone());
    extended.description = preview.description.clone();
    extended.preview_type = Some(wa::message::extended_text_message::PreviewType::NONE);
    if let Some(path) = &preview.thumb
        && let Ok(bytes) = std::fs::read(path)
    {
        if let Ok((width, height)) = image::image_dimensions(path) {
            extended.thumbnail_width = Some(width);
            extended.thumbnail_height = Some(height);
        }
        extended.jpeg_thumbnail = Some(bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_first_public_link() {
        assert_eq!(first_link("lihat https://www.youtube.com/shorts/H3zuXXhmQTk ya"), Some("https://www.youtube.com/shorts/H3zuXXhmQTk"));
        assert_eq!(first_link("(baca https://example.com/a.)"), Some("https://example.com/a"));
        assert_eq!(first_link("HTTPS://Example.com/x, lalu"), Some("HTTPS://Example.com/x"));
        assert_eq!(first_link("http://localhost:3000 dan http://192.168.1.1/ lalu https://kompas.com"), Some("https://kompas.com"));
        assert_eq!(first_link("ftp://example.com www.example.com"), None);
        assert_eq!(first_link("http://intranet/page"), None);
    }

    #[test]
    fn reads_open_graph_tags_before_the_title() {
        let page = r#"<html><head><title>Fallback &amp; more</title>
            <meta property="og:title" content="Video &quot;lucu&quot; &#8211; YouTube">
            <meta content='Deskripsi   panjang' property='og:description' />
            <meta name=twitter:image content=https://i.ytimg.com/vi/x/hq.jpg>
            </head></html>"#;
        let meta = parse(page);
        assert_eq!(meta.title.as_deref(), Some("Video \"lucu\" – YouTube"));
        assert_eq!(meta.description.as_deref(), Some("Deskripsi panjang"));
        assert_eq!(meta.image.as_deref(), Some("https://i.ytimg.com/vi/x/hq.jpg"));
    }

    #[test]
    fn falls_back_to_the_title_and_meta_description() {
        let page = "<HEAD><TITLE>\n  Toko Buku\n</TITLE><META NAME=\"Description\" CONTENT=\"Buku murah\"></HEAD>";
        assert_eq!(parse(page), Meta { title: Some("Toko Buku".into()), description: Some("Buku murah".into()), image: None });
        assert_eq!(parse("<p>no head</p>"), Meta::default());
    }

    #[test]
    fn reads_a_page_only_up_to_the_end_of_its_head() {
        let mut page = "x".repeat(900 * 1024);
        page.push_str("<meta property=\"og:title\" content=\"Jauh\"></HEAD><body>");
        page.push_str(&"y".repeat(400 * 1024));
        let head = read_head(page.as_bytes());
        assert!(head.len() < page.len());
        assert_eq!(parse(&String::from_utf8_lossy(&head)).title.as_deref(), Some("Jauh"));
    }

    #[test]
    fn makes_picture_links_absolute() {
        assert_eq!(absolute("https://a.com/b/c?x=1", "/img.png"), "https://a.com/img.png");
        assert_eq!(absolute("https://a.com/b/c", "img.png"), "https://a.com/b/img.png");
        assert_eq!(absolute("http://a.com", "//cdn.a.com/i.jpg"), "http://cdn.a.com/i.jpg");
        assert_eq!(absolute("https://a.com/", "https://b.com/i.jpg"), "https://b.com/i.jpg");
    }

    #[test]
    fn never_fetches_local_addresses() {
        for url in ["http://127.0.0.1/", "http://10.0.0.5", "http://[::1]:80/", "http://user@localhost/", "http://printer.local", "file:///etc/passwd"] {
            assert_eq!(host(url), None, "{url}");
        }
        assert_eq!(host("https://user@Example.com:8443/x").as_deref(), Some("example.com"));
    }

    #[test]
    fn a_preview_goes_on_the_text_that_has_its_link() {
        let preview = LinkPreview { url: "https://kompas.com/a".into(), title: "Berita".into(), description: Some("Isi".into()), thumb: None };
        let mut message = wa::Message::text("baca https://kompas.com/a");
        apply(&mut message, &preview);
        let extended = message.extended_text_message.as_option().expect("extended text");
        assert_eq!(message.conversation, None);
        assert_eq!(extended.text.as_deref(), Some("baca https://kompas.com/a"));
        assert_eq!(extended.matched_text.as_deref(), Some("https://kompas.com/a"));
        assert_eq!(extended.title.as_deref(), Some("Berita"));
        let mut other = wa::Message::text("tanpa link");
        apply(&mut other, &preview);
        assert_eq!(other.extended_text_message.as_option().and_then(|e| e.title.clone()), None);
    }

    #[test]
    fn a_received_preview_becomes_a_record() {
        let mut extended = wa::message::ExtendedTextMessage::default();
        extended.text = Some("https://kompas.com/a".into());
        extended.matched_text = Some("https://kompas.com/a".into());
        extended.title = Some("Berita".into());
        let mut message = wa::Message::default();
        message.extended_text_message = MessageField::some(extended);
        let dir = std::env::temp_dir();
        let record = describe(&message, &dir, "X1").expect("a preview");
        assert_eq!(record["url"], "https://kompas.com/a");
        assert_eq!(record["title"], "Berita");
        assert!(describe(&wa::Message::text("https://kompas.com/a"), &dir, "X2").is_none());
        assert_eq!(domain("https://www.YouTube.com/shorts/x"), "youtube.com");
    }
}
