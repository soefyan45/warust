//! Inbox screen (Pego `v4/Inbox`) on a real session: its chats (history sync
//! plus live messages), the conversation, the composer (sends through the
//! paced queue) and the contact panel.

use egui::{
    Align, CentralPanel, Color32, CursorIcon, Frame, Key, KeyboardShortcut, Layout, Margin, Modifiers, Panel, Rect, ScrollArea,
    Sense, Stroke, StrokeKind, Ui, pos2, vec2,
};

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::backend::store::PinLength;
use crate::backend::store::LinkPreview;
use crate::backend::{Book, Chat, ChatMsg, Command, Delivery, MAX_FILE_BYTES, Media, SessionView, Status, link, movie};

/// Profile pictures by JID, as the backend shares them.
type Avatars = HashMap<String, Option<PathBuf>>;
/// Downloads by message id: `None` while running, else why it failed.
type Downloads = HashMap<String, Option<String>>;
use crate::i18n::tr;
use crate::ui::fonts::{self, Weight};
use crate::ui::theme::{self, Palette, R_LG, R_MD};
use crate::ui::widgets::{self, Kind, rich, rich_mono};
use crate::ui::{ReplyTarget, State, UnreadAnchor, VoiceNote, VoiceStep, emoji, forward, icons, lists, markup, mention, pdf, stickers, time};

/// A panel's id; a number's own window salts it with the number, so its
/// panel sizes and scroll positions are not the main window's.
fn panel_id(state: &State, name: &'static str) -> egui::Id {
    match &state.window {
        Some(id) => egui::Id::unique(name).with(id),
        None => egui::Id::unique(name),
    }
}

const ROW: f32 = 60.0;
/// Chat list tabs (Pego `v5/Inbox`): "Perlu balas", "Semua", "Selesai", "Diarsipkan".
pub const TAB_REPLY: usize = 0;
pub const TAB_ALL: usize = 1;
pub const TAB_DONE: usize = 2;
pub const TAB_ARCHIVED: usize = 3;
/// Older messages stay in the store; the view paints the latest ones.
const SHOWN: usize = 300;

pub fn show(
    ui: &mut Ui,
    state: &mut State,
    sessions: &[SessionView],
    avatars: &Avatars,
    downloads: &Downloads,
    auto_stickers: bool,
) -> Vec<Command> {
    let p = theme::palette(ui.ctx());
    let mut commands = Vec::new();
    open_photo(ui.ctx(), state, sessions, &mut commands);
    if state.inbox_scope.as_ref().is_some_and(|id| !sessions.iter().any(|s| &s.id == id)) {
        state.inbox_scope = None;
    }
    // The number of the open chat: replies always go out from it. Without an
    // open chat: the number in scope, else the first connected, else the first.
    let valid = state.inbox_session.as_ref().is_some_and(|id| sessions.iter().any(|s| &s.id == id));
    let outside_scope = state.inbox_scope.is_some() && state.inbox_scope != state.inbox_session;
    if !valid || outside_scope {
        state.inbox_session = state
            .inbox_scope
            .clone()
            .or_else(|| sessions.iter().find(|s| s.status == Status::Connected).map(|s| s.id.clone()))
            .or_else(|| sessions.first().map(|s| s.id.clone()));
        state.chat_selected = None;
    }
    let Some(session) = state.inbox_session.as_ref().and_then(|id| sessions.iter().find(|s| &s.id == id)) else {
        CentralPanel::default()
            .frame(Frame::NONE.fill(p.bg))
            .show(ui, |ui| super::empty_state(ui, &p, "inbox", tr("No numbers yet", "Belum ada nomor"), tr("Link a number in the Numbers menu to start receiving messages.", "Tautkan nomor di menu Nomor untuk mulai menerima pesan.")));
        return commands;
    };
    let book = session.book.clone();
    // Dev aid: WARUST_CHAT=first opens the newest chat (for screenshots).
    if state.chat_selected.is_none() && std::env::var("WARUST_CHAT").as_deref() == Ok("first") {
        state.chat_selected = book.chats.first().map(|c| c.jid.clone());
    }
    let blank = fresh_chat(state, &session.id, &book.chats);
    let selected = state
        .chat_selected
        .as_ref()
        .and_then(|jid| book.chats.iter().find(|c| &c.jid == jid))
        .or(blank.as_ref());

    let several = sessions.len() > 1;
    let forest = theme::template().top_nav();
    // Mint in a narrow window: the list, or the open chat with a way back.
    let single = theme::mint() && ui.ctx().content_rect().width() < crate::ui::compact::MINT_SINGLE;
    if single && selected.is_none() {
        CentralPanel::default().frame(theme::pane(ui.ctx(), p.bg, Margin { left: 8, right: 8, top: 0, bottom: 8 })).show(ui, |ui| {
            commands.extend(chat_list(ui, &p, state, sessions, avatars));
        });
        return commands;
    }
    // Mint has no Devices panel: its numbers are in the sidebar card.
    if state.devices_panel && !theme::mint() && state.settings.nav_icons_only {
        // Icons only (#142): the numbers as a column of their tiles.
        Panel::left(panel_id(state, "devices_rail"))
            .exact_size(72.0)
            .resizable(false)
            .show_separator_line(!forest)
            .frame(theme::pane(ui.ctx(), p.panel, Margin { left: 8, right: 8, top: 0, bottom: 10 }))
            .show(ui, |ui| super::devices::rail(ui, &p, state, sessions));
    } else if state.devices_panel && !theme::mint() {
        Panel::left(panel_id(state, "devices"))
            .default_size(if forest { 250.0 } else { 230.0 })
            .size_range(210.0..=320.0)
            .resizable(true)
            .show_separator_line(!forest)
            .frame(theme::pane(ui.ctx(), p.panel, Margin { left: 10, right: 10, top: 0, bottom: 10 }))
            .show(ui, |ui| super::devices::show(ui, &p, state, sessions));
    }
    if !single {
    Panel::left(panel_id(state, "chat_list"))
        .default_size(if forest { 360.0 } else { 300.0 })
        .size_range(if forest { 330.0..=460.0 } else { 260.0..=420.0 })
        .resizable(true)
        .show_separator_line(!theme::template().top_nav())
        .frame(theme::pane(ui.ctx(), p.bg, Margin { left: 8, right: 8, top: 0, bottom: 8 }))
        .show(ui, |ui| {
            commands.extend(chat_list(ui, &p, state, sessions, avatars));
        });
    }
    let Some(chat) = selected else {
        CentralPanel::default().frame(theme::pane(ui.ctx(), p.bg, Margin::ZERO)).show(ui, |ui| {
            let (title, desc) = if book.chats.is_empty() {
                (
                    tr("No chats yet", "Belum ada chat"),
                    tr(
                        "Incoming messages will show up here. WhatsApp only sends the old history during pairing.",
                        "Pesan masuk akan muncul di sini. Riwayat lama hanya dikirim WhatsApp saat pairing.",
                    ),
                )
            } else {
                (tr("Select a chat", "Pilih chat"), tr("Select a conversation on the left to read and reply.", "Pilih percakapan di sebelah kiri untuk membaca dan membalas."))
            };
            super::empty_state(ui, &p, "inbox", title, desc);
        });
        return commands;
    };

    // The contact panel beside the chat on the right, in a fixed share of the
    // column cut by hand (an egui side panel here re-sized itself every
    // frame and spilled past the window); a column too narrow for both shows
    // the details as a page of their own with a back button. Never a pop-up.
    let info = state.groups_now.get(&crate::backend::Typing::key(&session.id, &chat.jid)).cloned();
    let webhook = super::webhook_label(state, &session.id);
    let mut open_member = None;
    // A photo, video or file picked in the panel's gallery (#185).
    let mut picked = None;
    let mut chat_ui = None;
    let column = ui.available_rect_before_wrap();
    let mint = theme::mint();
    // Mint: a fixed 320, flush against the chat with a line between them.
    let beside = if mint { 320.0 } else { (column.width() * 0.34).clamp(240.0, 360.0) };
    let (gap, chat_min) = if mint { (0.0, 560.0) } else { (PANEL_GAP, CHAT_MIN) };
    // The chat's header and composer need their room; below it, a page, and
    // only when asked for.
    let page = column.width() - beside - gap < chat_min;
    if state.contact_panel && (!page || state.contact_page) {
        let width = if page { column.width() } else { beside };
        let panel_rect = Rect::from_min_max(pos2(column.right() - width, column.top()), column.max);
        let mut panel_ui = ui.new_child(egui::UiBuilder::new().max_rect(panel_rect).layout(Layout::top_down(Align::Min)));
        panel_ui.set_clip_rect(panel_rect.intersect(ui.clip_rect()));
        let mut close = false;
        if mint && !page {
            panel_ui.painter().vline(panel_rect.left(), panel_rect.y_range(), Stroke::new(1.0, p.border));
        }
        open_member = theme::pane(ui.ctx(), if mint { p.bg } else { p.panel }, Margin::same(18))
            .show(&mut panel_ui, |ui| {
                ui.set_min_size(ui.available_size());
                if mint && !page {
                    // Beside the chat: a title and a way to close it.
                    widgets::row(
                        ui,
                        24.0,
                        |ui| {
                            let label = if chat.is_group() { tr("Group info", "Info grup") } else { tr("Contact info", "Info kontak") };
                            ui.label(rich(label, 14.0, Weight::SemiBold, p.text));
                        },
                        |ui| {
                            close = widgets::icon_button(ui, "x", 28.0, false).on_hover_text(tr("Close", "Tutup")).clicked();
                        },
                    );
                    ui.add_space(10.0);
                }
                if page {
                    ui.horizontal(|ui| {
                        close = widgets::icon_button(ui, "chevron-left", 32.0, false).on_hover_text(tr("Back to the chat", "Kembali ke chat")).clicked();
                        let label = if chat.is_group() { tr("Group info", "Info grup") } else { tr("Contact info", "Info kontak") };
                        ui.label(rich(label, 14.0, Weight::SemiBold, p.text));
                    });
                    ui.add_space(8.0);
                }
                contact_panel(ui, &p, &book, chat, avatars, &webhook, info.as_ref(), &mut picked)
            })
            .inner;
        if let Some(click) = picked.take() {
            on_message_event(MsgEvent::Media(click), state, session, chat, &mut commands);
        }
        if close {
            state.contact_page = false;
            // Mint's panel has one switch: closed is closed, beside the chat too.
            if mint {
                state.contact_panel = false;
            }
        }
        if !page {
            let rest = Rect::from_min_max(column.min, pos2(panel_rect.left() - gap, column.bottom()));
            chat_ui = Some(ui.new_child(egui::UiBuilder::new().max_rect(rest).layout(*ui.layout())));
        }
        ui.allocate_rect(column, Sense::hover());
        if page {
            if let Some(jid) = open_member {
                let existing = book.chats.iter().find(|c| c.jid == jid);
                open_chat(state, &session.id, &jid, existing);
            }
            return commands;
        }
    }
    if let Some(jid) = open_member {
        let existing = book.chats.iter().find(|c| c.jid == jid);
        open_chat(state, &session.id, &jid, existing);
        state.contact_panel = false;
    }
    let ui: &mut Ui = match chat_ui.as_mut() {
        Some(chat_ui) => chat_ui,
        None => ui,
    };
    // Header, messages and composer: one card in Forest.
    theme::pane(ui.ctx(), p.bg, Margin::ZERO).show(ui, |ui| {
    ui.set_min_size(ui.available_size());
    let surface = theme::pane_bg(ui.ctx());
    let typing_now = typing_label(state, &session.id, &book, chat);
    let presence_now = presence_label(state, &session.id, chat);
    Panel::top(panel_id(state, "conversation_header"))
        .exact_size(52.0)
        .resizable(false)
        .frame(Frame::NONE.fill(surface).corner_radius(theme::top_corners()).inner_margin(Margin { left: 24, right: 16, top: 0, bottom: 0 }))
        .show(ui, |ui| {
            let call_on = state.call_now.is_some();
            let mut info_clicked = false;
            let mut back_clicked = false;
            let mut search_clicked = false;
            // Short of room, the right side gets smaller so the name stays readable.
            let narrow = ui.available_width() < 860.0;
            let group_text = chat.is_group().then(|| group_label(state, &session.id, chat));
            widgets::row(
                ui,
                52.0,
                |ui| {
                    let hint = if chat.is_group() { tr("Group info", "Info grup") } else { tr("Contact info", "Info kontak") };
                    if single && widgets::icon_button(ui, "chevron-left", 32.0, false).on_hover_text(tr("Back to the chat list", "Kembali ke daftar chat")).clicked() {
                        back_clicked = true;
                    }
                    if theme::mint() {
                        // Mint: the contact's picture, then two lines: the name, and under
                        // it the number the chat came in on and whether they are there.
                        // The picture and the name open and close the details.
                        let title = super::chat_title(&book, chat);
                        // Anti-peek's "hide names" hides the picture too, as in the list.
                        let picture = avatars.get(&chat.jid).and_then(|p| p.as_deref()).filter(|_| !crate::ui::privacy::hide_names());
                        let (face, face_response) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::click());
                        widgets::paint_avatar(ui, face, &super::initials(&title), picture, false);
                        if face_response.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(hint).clicked() {
                            info_clicked = true;
                        }
                        ui.add_space(4.0);
                        let room = ui.available_width().max(80.0);
                        ui.allocate_ui_with_layout(vec2(room, 42.0), Layout::top_down(Align::Min), |ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.horizontal(|ui| {
                                let name = ui.add(egui::Label::new(rich(&title, 14.0, Weight::SemiBold, p.text)).truncate().sense(Sense::click()));
                                if book.official(&chat.jid) {
                                    widgets::official_badge(ui, 15.0);
                                }
                                if name.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(hint).clicked() {
                                    info_clicked = true;
                                }
                                if chat.is_muted(time::now()) {
                                    icons::show(ui, "bell-off", 14.0, p.amber);
                                }
                                if let Some(group) = &group_text {
                                    icons::show(ui, "users", 13.0, p.muted);
                                    ui.label(rich(group, 12.0, Weight::Medium, p.muted));
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                if several {
                                    ui.label(rich(tr("to", "masuk ke"), 12.0, Weight::Regular, p.muted));
                                    let width = ui.painter().layout_no_wrap(super::devices::chip_label(session), fonts::ui(11.0, Weight::Medium), p.text_2).size().x + 38.0;
                                    let (rect, _) = ui.allocate_exact_size(vec2(width, 20.0), Sense::hover());
                                    number_chip(ui, &p, rect.min, session);
                                } else if group_text.is_none() {
                                    ui.label(rich_mono(&super::chat_subtitle(chat), 12.0, p.muted));
                                }
                                if let Some(typing) = &typing_now {
                                    ui.label(rich(typing, 12.0, Weight::Medium, typing_color(&p)));
                                } else if let Some((presence, online)) = &presence_now {
                                    ui.label(rich(presence, 12.0, Weight::Regular, if *online { typing_color(&p) } else { p.muted }));
                                }
                                let in_call = state.call_now.as_ref().filter(|c| c.session == session.id && c.peer == chat.jid);
                                if let Some(at) = in_call.and_then(|c| c.connected_at) {
                                    let secs = at.elapsed().as_secs();
                                    let label = crate::trf!("In call · {}:{:02}", "Dalam panggilan · {}:{:02}", secs / 60, secs % 60);
                                    ui.label(rich(&label, 11.5, Weight::SemiBold, p.accent_text));
                                }
                            });
                        });
                        return;
                    }
                    // The name gives way ("…") so the number chip after it still shows.
                    let room = (ui.available_width() - if several { 200.0 } else { 40.0 }).max(80.0);
                    let name = ui
                        .allocate_ui(vec2(room, 24.0), |ui| ui.add(egui::Label::new(rich(&super::chat_title(&book, chat), 14.0, Weight::SemiBold, p.text)).truncate().sense(Sense::click())))
                        .inner;
                    if book.official(&chat.jid) {
                        widgets::official_badge(ui, 15.0);
                    }
                    if name.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(hint).clicked() {
                        info_clicked = true;
                    }
                    if chat.is_muted(time::now()) {
                        icons::show(ui, "bell-off", 14.0, p.amber);
                    }
                    if let Some(group) = &group_text {
                        icons::show(ui, "users", 13.0, p.muted);
                        ui.label(rich(group, 12.0, Weight::Medium, p.muted));
                    }
                    if several {
                        // Which number the chat came in on, and so replies from.
                        ui.label(rich(tr("to", "masuk ke"), 12.0, Weight::Regular, p.muted));
                        let width = ui.painter().layout_no_wrap(super::devices::chip_label(session), fonts::ui(11.0, Weight::Medium), p.text_2).size().x + 38.0;
                        let (rect, _) = ui.allocate_exact_size(vec2(width, 20.0), Sense::hover());
                        number_chip(ui, &p, rect.min, session);
                    } else if group_text.is_none() {
                        ui.label(rich_mono(&super::chat_subtitle(chat), 12.0, p.muted));
                    }
                    if let Some(typing) = &typing_now {
                        ui.label(rich(typing, 12.0, Weight::Medium, typing_color(&p)));
                    } else if let Some((presence, online)) = &presence_now {
                        ui.label(rich(presence, 12.0, Weight::Regular, if *online { typing_color(&p) } else { p.muted }));
                    }
                    // "In call · 04:12" while a call with this contact runs (#39).
                    let in_call = state.call_now.as_ref().filter(|c| c.session == session.id && c.peer == chat.jid);
                    if let Some(at) = in_call.and_then(|c| c.connected_at) {
                        let secs = at.elapsed().as_secs();
                        let label = crate::trf!("In call · {}:{:02}", "Dalam panggilan · {}:{:02}", secs / 60, secs % 60);
                        Frame::NONE.fill(p.accent_soft).corner_radius(10).inner_margin(Margin::symmetric(8, 3)).show(ui, |ui| {
                            ui.label(rich(&label, 11.5, Weight::SemiBold, p.accent_text));
                        });
                    }
                },
                |ui| {
                    let searching = state.msg_search.is_some();
                    search_clicked = widgets::icon_button(ui, "search", 32.0, searching).on_hover_text(tr("Search in chat (Ctrl+F)", "Cari di chat (Ctrl+F)")).clicked();
                    ui.add_space(4.0);
                    // Mint opens the details from the picture and the name instead.
                    if !theme::mint() {
                        if widgets::icon_button(ui, "panel-right", 32.0, state.contact_panel).clicked() {
                            state.contact_panel = !state.contact_panel;
                            state.contact_page = state.contact_panel;
                        }
                        ui.add_space(4.0);
                    }
                    call_buttons(ui, &p, call_on, session, chat, 40.0, &mut commands);
                    // A group only while a mention waits: marking it done clears the `@`.
                    if !chat.is_group() || chat.mention_pending() || chat.is_done() {
                        ui.add_space(4.0);
                        if let Some(done) = done_button(ui, chat, narrow) {
                            commands.push(Command::MarkDone { id: session.id.clone(), chat: chat.jid.clone(), done });
                        }
                        if chat.needs_reply() && !narrow {
                            ui.add_space(4.0);
                            reply_badge(ui, &p);
                        }
                    }
                },
            );
            if back_clicked {
                state.chat_selected = None;
            }
            if info_clicked {
                let open = !(theme::mint() && state.contact_panel);
                state.contact_panel = open;
                state.contact_page = open;
            }
            if search_clicked {
                toggle_msg_search(state, &session.id, &chat.jid);
            }
        });
    // Mint's composer floats over the thread: the messages run to the bottom
    // of the column and pass behind it. Elsewhere it is a panel under them.
    let floating = theme::mint();
    if !floating {
    Panel::bottom(panel_id(state, "composer"))
        .resizable(false)
        .frame(Frame::NONE.fill(surface).corner_radius(theme::bottom_corners()).inner_margin(Margin { left: 32, right: 32, top: 8, bottom: 20 }))
        .show_separator_line(false)
        .show(ui, |ui| {
            let to = super::chat_title(&book, chat);
            let (id, jid) = (session.id.clone(), chat.jid.clone());
            peek_bar(ui, &p, state, &id, &jid, &mut commands);
            reply_bar(ui, &p, state, &id, &jid);
            match composer(ui, &p, state, &to, &jid, session, &book, several, false) {
                Some(Outgoing::Text(text, mentions)) => commands.push(text_command(state, id, jid, text, mentions)),
                Some(Outgoing::File(path, caption)) => commands.push(Command::SendFile { id, chat: jid, path, caption }),
                Some(Outgoing::Sticker(path)) => commands.push(Command::SendSticker { id, chat: jid, path }),
                Some(Outgoing::Voice { session, chat, path }) => commands.push(Command::SendVoice { id: session, chat, path }),
                None => {}
            }
        });
    }
    CentralPanel::default()
        .frame(Frame::NONE)
        .show(ui, |ui| {
            let thread = ui.max_rect();
            widgets::wallpaper(ui, thread, &session.id);
            // The floating composer's height is known from the frame before; the
            // thread leaves that much room under its last message.
            let composer_h: f32 = if floating { ui.data(|d| d.get_temp(floating_composer_id())).unwrap_or(124.0) } else { 0.0 };
            ui.data_mut(|d| d.insert_temp(thread_tail_id(), if floating { composer_h + FLOAT_BOTTOM + 12.0 } else { 0.0 }));
            Frame::NONE.inner_margin(Margin { left: 32, right: 24, top: 0, bottom: if floating { 0 } else { 8 } }).show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                if several && !theme::mint() {
                    bound_banner(ui, &p, session);
                }
                if crate::ui::privacy::blur_chat() {
                    privacy_banner(ui, &p);
                }
                let mut older = msg_search_bar(ui, &p, state, session, chat);
                pinned_bar(ui, &p, chat);
                let mut want = Vec::new();
                let own = (session.own_number.as_deref(), session.own_lid.as_deref());
                let query = search_query(state, &session.id, &chat.jid);
                let top = older_state(state, session, chat);
                let event = messages(ui, &p, &book, chat, downloads, avatars, &mut want, auto_stickers, typing_label(state, &session.id, &book, chat).as_deref(), own, &mut state.unread_anchor, query.as_deref(), &mut |ui| older |= older_bar(ui, &p, top));
                if older {
                    state.older_asked = Some((chat.jid.clone(), std::time::Instant::now()));
                    commands.push(Command::LoadOlder { id: session.id.clone(), chat: chat.jid.clone() });
                }
                ask_avatars(state, &mut commands, &session.id, want);
                if let Some(event) = event {
                    on_message_event(event, state, session, chat, &mut commands);
                }
                delete_dialog(ui.ctx(), state, &mut commands);
                number_dialog(ui.ctx(), state, session);
                contact_dialog(ui.ctx(), state, session, &mut commands);
            });
            if floating {
                // Drawn after the thread, so on top of it; only the box itself takes clicks.
                let rect = Rect::from_min_max(pos2(thread.left() + 32.0, thread.bottom() - FLOAT_BOTTOM - composer_h), pos2(thread.right() - 32.0, thread.bottom() - FLOAT_BOTTOM));
                let mut over = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::Min)));
                let to = super::chat_title(&book, chat);
                let (id, jid) = (session.id.clone(), chat.jid.clone());
                peek_bar(&mut over, &p, state, &id, &jid, &mut commands);
                reply_bar(&mut over, &p, state, &id, &jid);
                match composer(&mut over, &p, state, &to, &jid, session, &book, several, false) {
                    Some(Outgoing::Text(text, mentions)) => commands.push(text_command(state, id, jid, text, mentions)),
                    Some(Outgoing::File(path, caption)) => commands.push(Command::SendFile { id, chat: jid, path, caption }),
                    Some(Outgoing::Sticker(path)) => commands.push(Command::SendSticker { id, chat: jid, path }),
                    Some(Outgoing::Voice { session, chat, path }) => commands.push(Command::SendVoice { id: session, chat, path }),
                    None => {}
                }
                let used = over.min_rect().height();
                if (used - composer_h).abs() > 0.5 {
                    ui.data_mut(|d| d.insert_temp(floating_composer_id(), used));
                    ui.ctx().request_repaint();
                }
            }
        });
    });
    commands
}

/// Space under Mint's floating composer.
const FLOAT_BOTTOM: f32 = 20.0;

/// Where the height of Mint's floating composer is kept from one frame to the next.
fn floating_composer_id() -> egui::Id {
    egui::Id::unique("mint_composer_height")
}

/// Where the room the thread leaves under its last message is kept: the
/// floating composer and the space around it, or nothing.
fn thread_tail_id() -> egui::Id {
    egui::Id::unique("mint_thread_tail")
}

/// While typing, "sedang mengetik" is said again this often (the contact's
/// app hides it after a while).
const TYPING_RESEND: std::time::Duration = std::time::Duration::from_secs(8);
/// No key for this long counts as stopped.
const TYPING_IDLE: std::time::Duration = std::time::Duration::from_secs(5);

/// A group's members are asked again after this long without an answer.
const MEMBERS_RETRY: std::time::Duration = std::time::Duration::from_secs(30);

/// Whether to ask for a group's members now: none are known yet, and it was
/// never asked or the last ask is `MEMBERS_RETRY` old (the backend may have
/// dropped it).
fn members_due(state: &State, session: &str, chat: &str, now: std::time::Instant) -> bool {
    if state.members_now.contains_key(&crate::backend::Typing::key(session, chat)) {
        return false;
    }
    state
        .members_asked
        .get(&(session.to_owned(), chat.to_owned()))
        .is_none_or(|at| now.saturating_duration_since(*at) >= MEMBERS_RETRY)
}

/// The composer moved to another chat (#176): its text stays with the chat
/// it was typed in, and the new chat's own draft comes back. Not a change of
/// text for the typing indicator.
fn swap_draft(state: &mut State, session: &str, chat: &str) {
    let here = (session.to_owned(), chat.to_owned());
    if state.composer_for.as_ref() == Some(&here) {
        return;
    }
    let text = std::mem::take(&mut state.composer);
    if let Some(left) = state.composer_for.take()
        && !text.trim().is_empty()
    {
        state.drafts.insert(left, text);
    }
    state.composer = state.drafts.remove(&here).unwrap_or_default();
    state.typing_seen_text = state.composer.clone();
    state.composer_for = Some(here);
}

/// The unsent text of a chat that is not open (#176).
fn draft_of<'a>(state: &'a State, session: &str, chat: &str) -> Option<&'a str> {
    let open = state.inbox_session.as_deref() == Some(session) && state.chat_selected.as_deref() == Some(chat);
    if open {
        return None;
    }
    let key = (session.to_owned(), chat.to_owned());
    let text = if state.composer_for.as_ref() == Some(&key) { Some(state.composer.as_str()) } else { state.drafts.get(&key).map(String::as_str) };
    text.filter(|t| !t.trim().is_empty())
}

/// What a chat row says in place of its last message: the contact typing,
/// else our draft (#176).
enum Aside {
    Typing(String),
    Draft(String),
}

fn aside(state: &State, session: &str, book: &Book, chat: &Chat) -> Option<Aside> {
    typing_label(state, session, book, chat).map(Aside::Typing).or_else(|| draft_of(state, session, &chat.jid).map(|t| Aside::Draft(t.replace('\n', " "))))
}

/// Typing indicators for the chat on screen (`open`: session id, JID): starts
/// when the composer text changes, repeats while typing goes on, and stops
/// after a pause, when the text is cleared or sent, or when the chat is left.
pub fn typing_signal(ctx: &egui::Context, state: &mut State, open: Option<(String, String)>) -> Vec<Command> {
    let now = std::time::Instant::now();
    let mut commands = Vec::new();
    let changed = state.composer != state.typing_seen_text;
    if changed {
        state.typing_seen_text = state.composer.clone();
        state.typing_changed = Some(now);
    }
    // Opening a private chat asks to hear its typing, once per run; opening a
    // group asks for its members (the `@` picker), also once per run.
    if let Some((session, chat)) = &open {
        if chat.ends_with("@g.us") {
            if members_due(state, session, chat, now) {
                state.members_asked.insert((session.clone(), chat.clone()), now);
                commands.push(Command::GroupMembers { id: session.clone(), chat: chat.clone() });
            }
        } else if state.presence_watched.insert((session.clone(), chat.clone())) {
            commands.push(Command::WatchPresence { id: session.clone(), chat: chat.clone() });
        }
    }
    let empty = state.composer.trim().is_empty();
    if let Some((session, chat, _)) = state.typing.clone() {
        let here = open.as_ref().is_some_and(|(s, c)| *s == session && *c == chat);
        let idle = state.typing_changed.is_none_or(|t| now - t >= TYPING_IDLE);
        if !here || empty || idle {
            commands.push(Command::Typing { id: session, chat, typing: false });
            state.typing = None;
        }
    }
    if let Some((session, chat)) = open {
        if changed && !empty {
            let due = state.typing.as_ref().is_none_or(|(_, _, at)| now - *at >= TYPING_RESEND);
            if due {
                commands.push(Command::Typing { id: session.clone(), chat: chat.clone(), typing: true });
                state.typing = Some((session, chat, now));
            }
        }
    }
    // "Recording audio" for the chat a voice note is being recorded in, sent
    // again while it goes on, and stopped on pause, send or cancel.
    let recording = state.voice.as_ref().and_then(|v| match &v.step {
        VoiceStep::Recording(r) if !r.is_paused() && r.elapsed() > std::time::Duration::ZERO => Some((v.session.clone(), v.chat.clone())),
        _ => None,
    });
    match (&recording, state.recording_told.clone()) {
        (Some((session, chat)), told) => {
            let same = told.as_ref().is_some_and(|(s, c, _)| s == session && c == chat);
            if let Some((s, c, _)) = told.as_ref().filter(|_| !same) {
                commands.push(Command::RecordingAudio { id: s.clone(), chat: c.clone(), on: false });
            }
            if !same || told.is_some_and(|(_, _, at)| now - at >= TYPING_RESEND) {
                commands.push(Command::RecordingAudio { id: session.clone(), chat: chat.clone(), on: true });
                state.recording_told = Some((session.clone(), chat.clone(), now));
            }
        }
        (None, Some((session, chat, _))) => {
            commands.push(Command::RecordingAudio { id: session, chat, on: false });
            state.recording_told = None;
        }
        (None, None) => {}
    }
    if state.typing.is_some() {
        // Wakes up to notice the pause even when nothing else repaints.
        ctx.request_repaint_after(std::time::Duration::from_secs(1));
    }
    commands
}

/// "mengetik…", "merekam suara…", or in a group "Andi mengetik…", while
/// the contact is at it.
fn typing_label(state: &State, session: &str, book: &Book, chat: &Chat) -> Option<String> {
    let typing = state.typing_now.get(&crate::backend::Typing::key(session, &chat.jid)).filter(|t| t.fresh())?;
    let what = if typing.recording { tr("recording voice…", "merekam suara…") } else { tr("typing…", "mengetik…") };
    Some(match &typing.who {
        Some(who) => format!("{} {what}", super::sender_label(book, who)),
        None => what.to_owned(),
    })
}

/// "online" or "last seen …" for a private chat's header; nothing for a
/// group, or when WhatsApp has told us nothing (not asked yet, or the contact
/// hides it). The flag says whether it is "online", for the colour.
fn presence_label(state: &State, session: &str, chat: &Chat) -> Option<(String, bool)> {
    if chat.is_group() {
        return None;
    }
    let presence = state.presence_now.get(&crate::backend::Typing::key(session, &chat.jid))?;
    if presence.online {
        return Some(("online".to_owned(), true));
    }
    presence.last_seen.map(|at| (time::last_seen(at), false))
}

/// Green, like WhatsApp's "mengetik…".
fn typing_color(p: &Palette) -> Color32 {
    if theme::template().top_nav() { p.accent_text } else { p.green }
}

/// "Tandai selesai", or "Selesai" on a done chat (a click opens it again).
/// Returns the new state when clicked.
/// The round video and voice call buttons of a 1:1 chat's header (Pego
/// `Ref · Chat lengkap`), laid out right to left. Off while the number is not
/// connected or another call is on; video also without ffmpeg.
fn call_buttons(ui: &mut Ui, p: &Palette, call_on: bool, session: &SessionView, chat: &Chat, size: f32, commands: &mut Vec<Command>) {
    call_buttons_as(ui, p, call_on, session, chat, size, commands, false);
}

/// The call buttons; `merged` folds voice and video into one button with a menu.
#[allow(clippy::too_many_arguments)]
fn call_buttons_as(ui: &mut Ui, p: &Palette, call_on: bool, session: &SessionView, chat: &Chat, size: f32, commands: &mut Vec<Command>, merged: bool) {
    if chat.is_group() {
        return;
    }
    let free = !call_on && session.status == Status::Connected;
    let ffmpeg = crate::backend::video::ffmpeg().is_some();
    let busy = if call_on {
        tr("A call is already on", "Sedang ada panggilan")
    } else {
        tr("This number is not connected", "Nomor ini tidak terhubung")
    };
    let buttons = [
        (true, "video", free && ffmpeg, if !free { busy } else if !ffmpeg { tr("Video calls need ffmpeg installed", "Video call butuh ffmpeg terpasang") } else { tr("Video call", "Video call") }),
        (false, "phone", free, if free { tr("Voice call", "Panggilan suara") } else { busy }),
    ];
    // Mint: the buttons take the control colour, thinned, not the green of its markers.
    let soft = if theme::mint() { p.primary.gamma_multiply(0.12) } else { p.accent_soft };
    if merged {
        // Mint's phone header: voice and video behind one button.
        ui.add_space(4.0);
        let any = buttons.iter().any(|b| b.2);
        let (rect, response) = ui.allocate_exact_size(vec2(size + 16.0, size), Sense::click());
        ui.painter().rect_filled(rect, size / 2.0, if any { soft } else { p.raised });
        let color = if any { p.primary } else { p.muted };
        icons::paint(ui, Rect::from_center_size(pos2(rect.left() + size * 0.5, rect.center().y), vec2(size * 0.45, size * 0.45)), "phone", size * 0.45, color);
        icons::paint(ui, Rect::from_center_size(pos2(rect.right() - 12.0, rect.center().y), vec2(12.0, 12.0)), "chevron-down", 12.0, color);
        let response = response.on_hover_text(tr("Call", "Panggilan")).on_hover_cursor(CursorIcon::PointingHand);
        egui::Popup::menu(&response).show(|ui| {
            ui.set_min_width(190.0);
            for (video, _, enabled, hint) in buttons.into_iter().rev() {
                let label = if video { tr("Video call", "Video call") } else { tr("Voice call", "Panggilan suara") };
                if ui.add_enabled(enabled, egui::Button::new(label)).on_disabled_hover_text(hint).clicked() {
                    commands.push(Command::PlaceCall { id: session.id.clone(), chat: chat.jid.clone(), video });
                }
            }
        });
        return;
    }
    for (video, icon, enabled, hint) in buttons {
        ui.add_space(4.0);
        let (rect, response) = ui.allocate_exact_size(vec2(size, size), if enabled { Sense::click() } else { Sense::hover() });
        let lift = ui.ctx().animate_bool_with_time(response.id, enabled && response.hovered(), 0.12);
        let fill = if enabled { soft } else { p.raised };
        ui.painter().circle_filled(rect.center(), size / 2.0 + lift, fill);
        icons::paint(ui, rect, icon, size * 0.45, if enabled { p.primary } else { p.muted });
        let response = response.on_hover_text(hint);
        if enabled && response.on_hover_cursor(CursorIcon::PointingHand).clicked() {
            commands.push(Command::PlaceCall { id: session.id.clone(), chat: chat.jid.clone(), video });
        }
    }
}

fn done_button(ui: &mut Ui, chat: &Chat, narrow: bool) -> Option<bool> {
    let done = chat.is_done();
    let (icon, label, hint) = if done {
        ("check", tr("Done", "Selesai"), tr("Mark as needing a reply again", "Tandai perlu balas lagi"))
    } else {
        (
            "check",
            tr("Mark done", "Tandai selesai"),
            tr("Move to the Done tab until a new message arrives", "Pindahkan ke tab Selesai sampai ada pesan baru"),
        )
    };
    // A narrow header keeps only the check, the label moves to the hint.
    if narrow {
        return widgets::icon_button(ui, icon, 32.0, done).on_hover_text(format!("{label}: {hint}")).clicked().then_some(!done);
    }
    let kind = if done { Kind::Primary } else { Kind::Secondary };
    widgets::button(ui, Some(icon), label, kind).on_hover_text(hint).clicked().then_some(!done)
}

/// The soft orange "Belum dibalas" tag (Pego `v5/Inbox · Chat`).
fn reply_badge(ui: &mut Ui, p: &Palette) {
    let text = tr("Not replied", "Belum dibalas");
    let galley = ui.painter().layout_no_wrap(text.to_owned(), fonts::ui(12.0, Weight::SemiBold), theme::FOREST_ORANGE);
    let (rect, _) = ui.allocate_exact_size(vec2(galley.size().x + 20.0, 24.0), Sense::hover());
    let (fill, color) = if theme::template().top_nav() {
        (p.orange_soft, theme::FOREST_ORANGE)
    } else if theme::mint() {
        (p.amber.gamma_multiply(0.14), p.amber)
    } else {
        (p.raised, p.amber)
    };
    ui.painter().rect_filled(rect, 12.0, fill);
    widgets::paint_text(ui, rect, text, fonts::ui(12.0, Weight::SemiBold), color, Align::Center);
}

/// What stands above a chat's first message.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Older {
    /// The phone was asked for history a moment ago: say so.
    Asked,
    /// "Load older messages from the phone".
    Offer,
    /// The number is not connected: nothing to ask.
    Nothing,
}

/// What `older_bar` shows for this chat now.
fn older_state(state: &State, session: &SessionView, chat: &Chat) -> Older {
    older_for(state.older_asked.as_ref(), &chat.jid, session.status == Status::Connected, std::time::Instant::now())
}

/// `asked` is the chat last asked for and when; the answer is awaited for
/// half a minute, in that chat only.
fn older_for(asked: Option<&(String, std::time::Instant)>, chat: &str, connected: bool, now: std::time::Instant) -> Older {
    let waiting = asked.is_some_and(|(jid, at)| jid == chat && now.saturating_duration_since(*at).as_secs() < 30);
    match () {
        () if waiting => Older::Asked,
        () if connected => Older::Offer,
        () => Older::Nothing,
    }
}

/// "Load older messages from the phone", at the top of the thread: it scrolls
/// with the messages and is met on reaching the first one. Returns true when
/// clicked.
fn older_bar(ui: &mut Ui, p: &Palette, older: Older) -> bool {
    let mut clicked = false;
    if older == Older::Nothing {
        return clicked;
    }
    ui.add_space(8.0);
    ui.vertical_centered(|ui| {
        if older == Older::Asked {
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
            ui.label(rich(
                tr(
                    "Asking the phone for history. The phone must be online; older messages show up as soon as they are sent.",
                    "Meminta riwayat ke HP. HP harus online; pesan lama muncul begitu dikirim.",
                ),
                12.0,
                Weight::Regular,
                p.muted,
            ));
        } else if theme::mint() {
            // Rarely used, so it reads as a quiet link that turns into a pill under the pointer.
            let text = tr("Load older messages from phone", "Muat pesan lama dari HP");
            // Laid out without a colour of its own, so it takes the hover colour.
            let galley = ui.painter().layout_no_wrap(text.to_owned(), fonts::ui(12.0, Weight::Medium), Color32::PLACEHOLDER);
            let (rect, response) = ui.allocate_exact_size(vec2(galley.size().x + 44.0, 28.0), Sense::click());
            let color = if response.hovered() { p.text } else { p.muted };
            if response.hovered() {
                ui.painter().rect_filled(rect, 14.0, p.raised);
            }
            icons::paint(ui, Rect::from_center_size(pos2(rect.left() + 19.0, rect.center().y), vec2(14.0, 14.0)), "download", 14.0, color);
            ui.painter().galley(pos2(rect.left() + 32.0, rect.center().y - galley.size().y / 2.0), galley, color);
            clicked = response.on_hover_cursor(CursorIcon::PointingHand).clicked();
        } else {
            clicked = widgets::button(ui, Some("download"), tr("Load older messages from phone", "Muat pesan lama dari HP"), Kind::Secondary).clicked();
        }
    });
    clicked
}

/// An empty chat list: with a search, what was searched and a way to clear it
/// (#141); without one, `empty`.
fn no_match_or(ui: &mut Ui, p: &Palette, state: &mut State, empty: &str, size: f32) {
    let query = state.chat_search.trim().to_owned();
    ui.vertical_centered(|ui| {
        if query.is_empty() {
            ui.label(rich(empty, size, Weight::Regular, p.muted));
            return;
        }
        ui.add(egui::Label::new(rich(&crate::trf!("No chats match \"{query}\"", "Tidak ada chat yang cocok dengan \"{query}\""), size, Weight::Regular, p.muted)).wrap());
        ui.add_space(8.0);
        if widgets::button(ui, Some("x"), tr("Clear search", "Hapus pencarian"), Kind::Secondary).clicked() {
            state.chat_search.clear();
        }
    });
}

/// A line of the chat list: a number's section header, or one chat.
enum Line<'a> {
    Header(&'a SessionView, usize),
    Chat(&'a SessionView, &'a Chat),
}

const HEADER: f32 = 42.0;
/// A chat row that also names the number it came in on.
const ROW_VIA: f32 = 82.0;

fn chat_list(
    ui: &mut Ui,
    p: &Palette,
    state: &mut State,
    sessions: &[SessionView],
    avatars: &Avatars,
) -> Vec<Command> {
    let mut commands = Vec::new();
    ui.spacing_mut().item_spacing.y = 2.0;
    let scoped: Vec<&SessionView> = match &state.inbox_scope {
        Some(id) => sessions.iter().filter(|s| &s.id == id).collect(),
        None => sessions.iter().collect(),
    };
    let several = sessions.len() > 1;
    let combined = state.inbox_scope.is_none() && several;
    let all_chats: Vec<(&SessionView, &Chat)> = scoped.iter().flat_map(|s| s.book.chats.iter().map(move |c| (*s, c))).collect();
    let archived = all_chats.iter().filter(|(_, c)| c.archived).count();
    // Archived chats stay out of the counts of the main tabs.
    let chats: Vec<(&SessionView, &Chat)> = all_chats.into_iter().filter(|(_, c)| !c.archived).collect();
    let unread = chats.iter().filter(|(_, c)| c.unread > 0).count();
    let title = match &state.inbox_scope {
        Some(_) => scoped.first().map(|s| s.name.clone()).unwrap_or_default(),
        None if state.inbox_grouped && several => tr("By number", "Per nomor").to_owned(),
        None => tr("All numbers", "Semua nomor").to_owned(),
    };
    // Mint's head is three rows: the number chips, the tabs, and the search
    // with "split by number" as an icon beside it. The scope reads off the
    // chips and the counts off the tabs, so the title and its line are gone.
    let mint = theme::mint();
    ui.add_space(12.0);
    if !mint {
    ui.horizontal(|ui| {
        ui.add_space(8.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(rich(&title, 17.0, Weight::SemiBold, p.text));
            let numbers = if combined { crate::trf!("{} numbers · ", "{} nomor · ", scoped.len()) } else { String::new() };
            ui.label(rich(
                &crate::trf!("{numbers}{} conversations · {unread} unread", "{numbers}{} percakapan · {unread} belum dibaca", chats.len()),
                12.0,
                Weight::Regular,
                p.muted,
            ));
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            ui.add_space(4.0);
            let hint = if state.devices_panel {
                tr("Hide the Devices panel", "Sembunyikan panel Perangkat")
            } else {
                tr("Show the Devices panel", "Tampilkan panel Perangkat")
            };
            if widgets::icon_button(ui, "panel-left", 32.0, state.devices_panel).on_hover_text(hint).clicked() {
                state.devices_panel = !state.devices_panel;
            }
        });
    });
    ui.add_space(6.0);
    }
    if several {
        number_chips(ui, p, state, sessions);
        ui.add_space(6.0);
    }
    if combined && !mint {
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            let mut mode = usize::from(state.inbox_grouped);
            widgets::tabs(ui, &[tr("All numbers together", "Gabung semua nomor"), tr("Split by number", "Pisah per nomor")], &mut mode);
            state.inbox_grouped = mode == 1;
        });
        ui.add_space(4.0);
    }
    if state.chat_tab > TAB_ARCHIVED {
        state.chat_tab = TAB_REPLY;
    }
    ui.horizontal(|ui| {
        ui.add_space(6.0);
        let waiting = chats.iter().filter(|(_, c)| c.needs_reply()).count();
        let all = chats.len();
        let labels = [
            crate::trf!("Needs reply · {waiting}", "Perlu balas · {waiting}"),
            crate::trf!("All · {all}", "Semua · {all}"),
            tr("Done", "Selesai").to_owned(),
            crate::trf!("Archived · {archived}", "Diarsipkan · {archived}"),
        ];
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        widgets::tabs(ui, &labels, &mut state.chat_tab);
    });
    // Classic tabs sit on a rule; Forest's pills need none.
    if !theme::template().top_nav() {
        widgets::hline(ui, ui.max_rect(), ui.cursor().top() - 2.0, p.border);
    }
    ui.add_space(6.0);
    if mint && combined {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            widgets::search(ui, &mut state.chat_search, tr("Search name or number", "Cari nama atau nomor"), ui.available_width() - 38.0, false);
            let hint = if state.inbox_grouped { tr("All numbers together", "Gabung semua nomor") } else { tr("Split by number", "Pisah per nomor") };
            if widgets::icon_button(ui, "columns-2", 34.0, state.inbox_grouped).on_hover_text(hint).clicked() {
                state.inbox_grouped = !state.inbox_grouped;
            }
        });
    } else {
        widgets::search(ui, &mut state.chat_search, tr("Search name or number", "Cari nama atau nomor"), ui.available_width(), false);
    }
    ui.add_space(4.0);

    let lines = lines_for(state, &scoped, state.chat_tab, combined && state.inbox_grouped);
    // Rows name their number when every number is mixed, and in "Pisah per
    // nomor" when the same contact also chats with another number.
    let mixed = combined && !state.inbox_grouped;
    let shared = if combined { shared_jids(&scoped) } else { std::collections::HashSet::new() };
    let via = |chat: &Chat| mixed || shared.contains(chat.jid.as_str());
    let height = |line: &Line| match line {
        Line::Header(..) => HEADER,
        Line::Chat(_, chat) if via(chat) => ROW_VIA,
        Line::Chat(..) => ROW,
    };
    let total: f32 = lines.iter().map(|l| height(l) + 2.0).sum();
    if lines.is_empty() {
        ui.add_space(20.0);
        let empty = match state.chat_tab {
            TAB_REPLY => tr("All chats have been replied to.", "Semua chat sudah dibalas."),
            TAB_DONE => tr("No chats marked done yet.", "Belum ada chat yang ditandai selesai."),
            TAB_ARCHIVED => tr("No archived chats yet.", "Belum ada chat yang diarsipkan."),
            _ => tr("No chats here.", "Tidak ada chat di sini."),
        };
        no_match_or(ui, p, state, empty, 13.0);
        return commands;
    }
    // Only the lines on screen are drawn, so hundreds of chats stay cheap.
    ScrollArea::vertical().auto_shrink(false).show_viewport(ui, |ui, viewport| {
        ui.set_height(total);
        let origin = ui.max_rect().min;
        let width = ui.available_width();
        let mut y = 0.0;
        let reveal = std::mem::take(&mut state.reveal_chat);
        // The section the top of the view is in, and where its next one starts.
        let mut current: Option<(&SessionView, usize)> = None;
        let mut next_header = f32::INFINITY;
        for line in &lines {
            let h = height(line);
            let visible = y + h >= viewport.min.y && y <= viewport.max.y;
            let rect = Rect::from_min_size(pos2(origin.x, origin.y + y), vec2(width, h));
            if let Line::Header(s, count) = line {
                if y <= viewport.min.y {
                    current = Some((s, *count));
                } else if next_header.is_infinite() {
                    next_header = y;
                }
            }
            if reveal
                && let Line::Chat(s, chat) = line
                && state.inbox_session.as_deref() == Some(s.id.as_str())
                && state.chat_selected.as_deref() == Some(chat.jid.as_str())
            {
                ui.scroll_to_rect(rect, Some(Align::Center));
            }
            y += h + 2.0;
            if !visible {
                continue;
            }
            match line {
                Line::Header(s, count) => {
                    let folded = state.folded.contains(&s.id);
                    header_action(state, s, section_header(ui, p, rect, s, *count, folded, ""));
                }
                Line::Chat(s, chat) => {
                    // Pictures are asked only for rows on screen; the backend paces them.
                    if !avatars.contains_key(&chat.jid) && state.avatar_asked.insert(chat.jid.clone()) {
                        commands.push(Command::Avatar { id: s.id.clone(), jid: chat.jid.clone() });
                    }
                    let picture = avatars.get(&chat.jid).and_then(|p| p.as_deref());
                    let selected = state.inbox_session.as_deref() == Some(s.id.as_str())
                        && state.chat_selected.as_deref() == Some(chat.jid.as_str());
                    let title = super::chat_title(&s.book, chat);
                    let via_number = via(chat).then_some(*s);
                    let row = chat_row(ui, p, &s.book, rect, &title, chat, picture, selected, &s.id, via_number, aside(state, &s.id, &s.book, chat).as_ref());
                    chat_menu(&row, state, s, chat, &mut commands);
                    if row.clicked() {
                        open_chat(state, &s.id, &chat.jid, Some(chat));
                        if chat.unread > 0 {
                            commands.push(Command::Seen { id: s.id.clone(), chat: chat.jid.clone() });
                        }
                    }
                }
            }
        }
        // "Pisah per nomor": the band of the section on screen stays at the top,
        // pushed up by the next one, so it is always clear whose chats these are.
        if let Some((s, count)) = current {
            let top = (origin.y + viewport.min.y).min(origin.y + next_header - HEADER - 2.0);
            let rect = Rect::from_min_size(pos2(origin.x, top), vec2(width, HEADER));
            ui.painter().rect_filled(rect, 0.0, p.bg);
            let folded = state.folded.contains(&s.id);
            header_action(state, s, section_header(ui, p, rect, s, count, folded, "sticky"));
        }
    });
    commands
}

/// The rows of the chat list: filtered by the search and `tab` (`TAB_*`),
/// newest first, or one section per number when `grouped`.
fn lines_for<'a>(state: &State, scoped: &[&'a SessionView], tab: usize, grouped: bool) -> Vec<Line<'a>> {
    let query = state.chat_search.trim().to_lowercase();
    let keep = |s: &SessionView, c: &Chat| {
        let tab = match tab {
            TAB_ARCHIVED => c.archived,
            _ if c.archived => false,
            TAB_REPLY => c.needs_reply(),
            TAB_DONE => c.is_done(),
            _ => true,
        };
        tab && (query.is_empty() || super::chat_title(&s.book, c).to_lowercase().contains(&query) || c.jid.contains(&query))
    };
    let mut lines: Vec<Line> = Vec::new();
    if grouped {
        // Connected numbers first, the ones that cannot reply last.
        let mut order: Vec<&SessionView> = scoped.to_vec();
        order.sort_by_key(|s| s.status != Status::Connected);
        for s in order {
            let mut mine: Vec<&Chat> = s.book.chats.iter().filter(|c| keep(s, c)).collect();
            if tab == TAB_ALL {
                mine.sort_by_key(|c| std::cmp::Reverse(c.pinned_at));
            }
            lines.push(Line::Header(s, mine.len()));
            if !state.folded.contains(&s.id) {
                lines.extend(mine.into_iter().map(|c| Line::Chat(s, c)));
            }
        }
    } else {
        let mut mine: Vec<(&SessionView, &Chat)> =
            scoped.iter().flat_map(|s| s.book.chats.iter().map(move |c| (*s, c))).filter(|(s, c)| keep(s, c)).collect();
        mine.sort_by_key(|(_, c)| std::cmp::Reverse(c.last_ts()));
        // All: chats pinned on the phone first, the latest pin on top; the
        // sort is stable, so the rest stay newest first.
        if tab == TAB_ALL {
            mine.sort_by_key(|(_, c)| std::cmp::Reverse(c.pinned_at));
        }
        lines.extend(mine.into_iter().map(|(s, c)| Line::Chat(s, c)));
    }
    lines
}

/// Opens a chat and remembers where its unread messages start; call before
/// `Seen` clears the count. Re-opening the chat already open keeps the anchor.
/// Either way the text box takes the keyboard.
pub fn open_chat(state: &mut State, session: &str, jid: &str, chat: Option<&Chat>) {
    // Opening a chat the usual way ends a peek (#205).
    state.peek = None;
    let already = state.inbox_session.as_deref() == Some(session) && state.chat_selected.as_deref() == Some(jid);
    state.inbox_session = Some(session.to_owned());
    state.chat_selected = Some(jid.to_owned());
    state.focus_composer = true;
    if already {
        return;
    }
    // Another chat opens on its conversation, not on details asked for before.
    state.contact_page = false;
    // A chat of another number than the filter: the filter follows it, so the
    // chat is not dropped, and its section opens so the row can be seen.
    if state.inbox_scope.as_deref().is_some_and(|scope| scope != session) {
        state.inbox_scope = Some(session.to_owned());
    }
    state.folded.remove(session);
    state.reveal_chat = true;
    state.unread_anchor = chat.and_then(|chat| {
        let incoming: Vec<&ChatMsg> = chat.messages.iter().filter(|m| !m.from_me).collect();
        let count = (chat.unread as usize).min(incoming.len());
        let first = incoming.get(incoming.len().checked_sub(count)?)?;
        (count > 0).then(|| UnreadAnchor { jid: jid.to_owned(), count, first_id: first.id.clone(), pending: true })
    });
}

/// Right-click menu of a chat row (wide and phone lists): peek, read state
/// and archive.
fn chat_menu(row: &egui::Response, state: &mut State, session: &SessionView, chat: &Chat, commands: &mut Vec<Command>) {
    row.context_menu(|ui| {
        ui.set_min_width(180.0);
        let (id, jid) = (session.id.clone(), chat.jid.clone());
        if ui.button(tr("See without marking as read", "Lihat tanpa tandai dibaca")).clicked() {
            peek_chat(state, &id, &jid, Some(chat));
        }
        if chat.unread > 0 {
            if ui.button(tr("Mark as read", "Tandai sudah dibaca")).clicked() {
                commands.push(Command::Seen { id: id.clone(), chat: jid.clone() });
            }
        } else if ui.button(tr("Mark as unread", "Tandai belum dibaca")).clicked() {
            commands.push(Command::MarkUnread { id: id.clone(), chat: jid.clone() });
        }
        mute_menu(ui, &id, &jid, chat, commands);
        if ui.button(if chat.archived { tr("Unarchive", "Keluarkan dari arsip") } else { tr("Archive", "Arsipkan") }).clicked() {
            commands.push(Command::Archive { id, chat: jid, archived: !chat.archived });
        }
    });
}

/// Opens a chat without marking it read: its unread count and the sender's
/// ticks stay as they are until the chat is opened normally (#205).
fn peek_chat(state: &mut State, session: &str, jid: &str, chat: Option<&Chat>) {
    open_chat(state, session, jid, chat);
    state.peek = Some((session.to_owned(), jid.to_owned()));
}

/// Over the composer of a peeked chat: it is not marked as read, with a
/// button that does (#205).
fn peek_bar(ui: &mut Ui, p: &Palette, state: &mut State, session: &str, chat: &str, commands: &mut Vec<Command>) {
    if state.peek.as_ref().is_none_or(|(s, c)| s != session || c != chat) {
        return;
    }
    let mut read = false;
    Frame::NONE
        .fill(p.raised)
        .corner_radius(R_MD)
        .inner_margin(Margin { left: 10, right: 4, top: 4, bottom: 4 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                icons::show(ui, "eye-off", 16.0, p.text_2);
                ui.add(egui::Label::new(rich(tr("Not marked as read", "Belum ditandai dibaca"), 13.0, Weight::Regular, p.text_2)).truncate());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    read = ui.button(tr("Mark as read", "Tandai sudah dibaca")).clicked();
                });
            });
        });
    ui.add_space(6.0);
    if read {
        state.peek = None;
        commands.push(Command::Seen { id: session.to_owned(), chat: chat.to_owned() });
    }
}

/// "Unmute", or "Mute notifications" for 8 hours, a week or always, as on
/// the phone; synced with it (#87).
fn mute_menu(ui: &mut Ui, id: &str, jid: &str, chat: &Chat, commands: &mut Vec<Command>) {
    let now = time::now();
    if chat.is_muted(now) {
        if ui.button(tr("Unmute", "Bunyikan lagi")).clicked() {
            commands.push(Command::MuteChat { id: id.to_owned(), chat: jid.to_owned(), until: None });
        }
        return;
    }
    ui.menu_button(tr("Mute notifications", "Bisukan notifikasi"), |ui| {
        for (label, until) in [(tr("8 hours", "8 jam"), now + 8 * 3600), (tr("1 week", "1 minggu"), now + 7 * 24 * 3600), (tr("Always", "Selalu"), i64::MAX)] {
            if ui.button(label).clicked() {
                commands.push(Command::MuteChat { id: id.to_owned(), chat: jid.to_owned(), until: Some(until) });
            }
        }
    });
}

fn header_action(state: &mut State, session: &SessionView, click: HeaderClick) {
    match click {
        HeaderClick::Fold => {
            if !state.folded.remove(&session.id) {
                state.folded.insert(session.id.clone());
            }
        }
        HeaderClick::Window => state.open_window_requested = Some(session.id.clone()),
        HeaderClick::None => {}
    }
}

/// JIDs that chat with more than one of these numbers.
fn shared_jids<'a>(sessions: &[&'a SessionView]) -> std::collections::HashSet<&'a str> {
    let mut seen = std::collections::HashSet::new();
    let mut shared = std::collections::HashSet::new();
    for s in sessions {
        for c in &s.book.chats {
            if !seen.insert(c.jid.as_str()) {
                shared.insert(c.jid.as_str());
            }
        }
    }
    shared
}

/// The number filter above the chat list: "Semua · 144", "● Nomor 1 · 8222 ·
/// 135", ... always on screen, with or without the device panel. Right-click a
/// number for its own window.
fn number_chips(ui: &mut Ui, p: &Palette, state: &mut State, sessions: &[SessionView]) {
    ScrollArea::horizontal()
        .id_salt("number_chips")
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add_space(6.0);
                ui.spacing_mut().item_spacing.x = 6.0;
                let total: usize = sessions.iter().map(|s| s.book.chats.iter().filter(|c| !c.archived).count()).sum();
                if number_chip_button(ui, p, &crate::trf!("All · {total}", "Semua · {total}"), None, None, state.inbox_scope.is_none()).clicked() {
                    state.inbox_scope = None;
                }
                for s in sessions {
                    let count = s.book.chats.iter().filter(|c| !c.archived).count();
                    let active = state.inbox_scope.as_deref() == Some(s.id.as_str());
                    let chip = number_icon_chip(ui, p, s, count, active, super::devices::is_main(state, s), 28.0);
                    if chip.clicked() {
                        state.inbox_scope = Some(s.id.clone());
                    }
                    chip.context_menu(|ui| {
                        if ui.button(tr("Open in new window", "Buka di jendela baru")).clicked() {
                            state.open_window_requested = Some(s.id.clone());
                        }
                    });
                }
                ui.add_space(6.0);
            });
        });
}

/// One chip of `number_chips`: a pill, filled when active, with the
/// number's status dot.
fn number_chip_button(ui: &mut Ui, p: &Palette, label: &str, dot: Option<Color32>, number: Option<&str>, active: bool) -> egui::Response {
    let forest = theme::template().top_nav();
    let (fill, color) = match (active, forest) {
        (true, true) => (p.accent, p.primary),
        (true, false) => (p.primary, p.on_primary),
        (false, _) => (p.panel, p.text_2),
    };
    let galley = ui.painter().layout_no_wrap(label.to_owned(), fonts::ui(12.5, if active { Weight::SemiBold } else { Weight::Medium }), color);
    let lead = if dot.is_some() { 22.0 } else { 12.0 } + if number.is_some() { 17.0 } else { 0.0 };
    let (rect, response) = ui.allocate_exact_size(vec2(galley.size().x + lead + 12.0, 28.0), Sense::click());
    ui.painter().rect_filled(rect, 14.0, if response.hovered() && !active { p.raised } else { fill });
    if !active {
        ui.painter().rect_stroke(rect, 14.0, Stroke::new(1.0, p.border), StrokeKind::Inside);
    }
    if let Some(dot) = dot {
        ui.painter().circle_filled(pos2(rect.left() + 13.0, rect.center().y), 3.5, dot);
    }
    // The number's own icon in its colour (#142).
    if let Some(id) = number {
        let (tint, icon) = widgets::number_look(id);
        let tint = if active && !forest { p.on_primary } else { tint };
        icons::paint(ui, Rect::from_center_size(pos2(rect.left() + lead - 10.0, rect.center().y), vec2(13.0, 13.0)), icon, 13.0, tint);
    }
    ui.painter().galley(pos2(rect.left() + lead, rect.center().y - galley.size().y / 2.0), galley, color);
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// What a click on a section band asks for.
enum HeaderClick {
    None,
    Fold,
    Window,
}

/// "▾ ● CS Utama · 4410 ........ 3 chat ↗" in "Pisah per nomor", red when the
/// number cannot reply. A click folds or opens the section; ↗ opens the number
/// in a window of its own. `salt` tells the sticky copy apart from the band.
fn section_header(ui: &Ui, p: &Palette, rect: Rect, session: &SessionView, count: usize, folded: bool, salt: &str) -> HeaderClick {
    let band = rect.shrink2(vec2(0.0, 4.0));
    let down = session.status != Status::Connected;
    let fold = ui.interact(band, ui.scope_id().with(("fold_section", &session.id, salt)), Sense::click());
    let fill = match (down, fold.hovered()) {
        (true, _) => p.red_soft,
        (false, true) => p.selected,
        (false, false) => p.raised,
    };
    ui.painter().rect_filled(band, theme::r_inner(), fill);
    let chevron = Rect::from_center_size(pos2(band.left() + 14.0, band.center().y), vec2(14.0, 14.0));
    icons::paint(ui, chevron, if folded { "chevron-right" } else { "chevron-down" }, 14.0, p.muted);
    let dot = super::devices::status_dot(p, &session.status);
    ui.painter().circle_filled(pos2(band.left() + 30.0, band.center().y), 3.5, dot);
    let name = Rect::from_min_max(pos2(band.left() + 42.0, band.top()), pos2(band.right() - 120.0, band.bottom()));
    widgets::paint_text(ui, name, &super::devices::chip_label(session), fonts::ui(13.0, Weight::SemiBold), p.text, Align::Min);
    let right = Rect::from_min_max(pos2(band.right() - 120.0, band.top()), pos2(band.right() - 38.0, band.bottom()));
    let (label, color) = if down {
        let (_, _, label, _) = super::nomor::describe(p, &session.status);
        (label, p.red)
    } else {
        let label = if count == 1 { tr("1 chat", "1 chat").to_owned() } else { crate::trf!("{count} chats", "{count} chat") };
        (label, p.muted)
    };
    widgets::paint_text(ui, right, &label, fonts::ui(12.0, Weight::Medium), color, Align::Max);
    let button = Rect::from_center_size(pos2(band.right() - 20.0, band.center().y), vec2(24.0, 24.0));
    let window = ui.interact(button, ui.scope_id().with(("open_window", &session.id, salt)), Sense::click());
    if window.hovered() {
        ui.painter().rect_filled(button, theme::R_SM, p.panel);
    }
    icons::paint(ui, button, "arrow-up-right", 14.0, if window.hovered() { p.text } else { p.muted });
    if window.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(tr("Open in new window", "Buka di jendela baru")).clicked() {
        HeaderClick::Window
    } else if fold.on_hover_cursor(CursorIcon::PointingHand).clicked() {
        HeaderClick::Fold
    } else {
        HeaderClick::None
    }
}

/// Anti-peek's strip over the thread (Pego `v5/Privasi`): what is going on,
/// and the shortcut that turns it off.
fn privacy_banner(ui: &mut Ui, p: &Palette) {
    ui.add_space(8.0);
    Frame::NONE.fill(p.accent_soft).corner_radius(R_MD).inner_margin(Margin::symmetric(12, 7)).show(ui, |ui| {
        widgets::row(
            ui,
            18.0,
            |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                icons::show(ui, "shield", 14.0, p.accent_text);
                let text = tr("Messages are blurred. Move the cursor over a message to read it.", "Isi pesan diburamkan. Arahkan kursor ke pesan untuk membacanya.");
                ui.add(egui::Label::new(rich(text, 12.5, Weight::Medium, p.accent_text)).truncate());
            },
            |ui| {
                ui.label(rich_mono("Ctrl+Shift+P", 11.0, p.text_2));
            },
        );
    });
}

/// "Percakapan ini terikat ke CS Utama…" above the messages, with several numbers.
fn bound_banner(ui: &mut Ui, p: &Palette, session: &SessionView) {
    let phone = session.phone.clone().unwrap_or_else(|| tr("this number", "nomor ini").to_owned());
    let text = crate::trf!(
        "This conversation is bound to {}. All replies are sent from {phone}.",
        "Percakapan ini terikat ke {}. Semua balasan dikirim dari {phone}.",
        session.name
    );
    ui.add_space(8.0);
    ui.vertical_centered(|ui| {
        Frame::NONE
            .fill(p.accent_soft)
            .corner_radius(12)
            .inner_margin(Margin::symmetric(12, 4))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    icons::show(ui, "lock", 12.0, p.accent_text);
                    // One line that ends in "…" when short of room: a wider
                    // banner pushes the whole conversation past the column (#105).
                    ui.add(egui::Label::new(rich(&text, 12.0, Weight::Regular, p.accent_text)).truncate());
                });
            });
    });
}

/// A small "● CS Utama · 4410" chip; returns its width.
pub fn number_chip(ui: &Ui, p: &Palette, at: egui::Pos2, session: &SessionView) -> f32 {
    let label = super::devices::chip_label(session);
    let galley = ui.painter().layout_no_wrap(label, fonts::ui(11.0, Weight::Medium), p.text_2);
    // Tinted with the number's own colour, its icon before the name (#142).
    let (tint, icon) = widgets::number_look(&session.id);
    let rect = Rect::from_min_size(at, vec2(galley.size().x + 38.0, 20.0));
    ui.painter().rect_filled(rect, 10.0, tint.gamma_multiply(0.16));
    ui.painter().circle_filled(pos2(rect.left() + 9.0, rect.center().y), 3.0, super::devices::status_dot(p, &session.status));
    icons::paint(ui, Rect::from_center_size(pos2(rect.left() + 22.0, rect.center().y), vec2(11.0, 11.0)), icon, 11.0, tint);
    ui.painter().galley(pos2(rect.left() + 30.0, rect.center().y - galley.size().y / 2.0), galley, p.text_2);
    rect.width()
}

#[allow(clippy::too_many_arguments)]
fn chat_row(
    ui: &Ui,
    p: &Palette,
    book: &Book,
    row: Rect,
    title: &str,
    chat: &Chat,
    picture: Option<&Path>,
    selected: bool,
    session: &str,
    via: Option<&SessionView>,
    aside: Option<&Aside>,
) -> egui::Response {
    // The same contact can chat with several numbers, so the id holds both.
    let resp = ui.interact(row, ui.scope_id().with(("chat_row", session, &chat.jid)), Sense::click());
    let picture = picture.filter(|_| !crate::ui::privacy::hide_names());
    if selected {
        ui.painter().rect_filled(row, theme::r_inner(), p.selected);
    } else if resp.hovered() {
        ui.painter().rect_filled(row, theme::r_inner(), p.raised);
    }
    let tile = Rect::from_min_size(pos2(row.left() + 12.0, row.top() + 12.0), vec2(32.0, 32.0));
    let initials = if chat.is_group() { "GR".to_owned() } else { super::initials(title) };
    widgets::paint_avatar(ui, tile, &initials, picture, selected);
    if chat.is_group() {
        group_badge(ui, p, tile);
    }
    photo_target(ui, tile, Some(session), &chat.jid, title, picture);

    let left = tile.right() + 12.0;
    let right = row.right() - 12.0;
    let top = Rect::from_min_max(pos2(left, row.top() + 10.0), pos2(right, row.top() + 30.0));
    let bottom = Rect::from_min_max(pos2(left, row.top() + 30.0), pos2(right, row.top() + 48.0));
    let when = time::short(chat.last_ts());
    let time_galley = ui
        .painter()
        .layout_no_wrap(when, fonts::ui(12.0, Weight::Regular), p.muted);
    let time_w = time_galley.size().x;
    ui.painter()
        .galley(pos2(right - time_w, top.center().y - time_galley.size().y / 2.0), time_galley, p.muted);
    let name = Rect::from_min_max(top.min, pos2(right - time_w - 8.0, top.bottom()));
    widgets::paint_title(ui, name, title, fonts::ui(14.0, Weight::SemiBold), p.text, book.official(&chat.jid));
    let at = chat.mention_pending();
    let badges = if chat.unread > 0 { 30.0 } else { 0.0 } + if at { 26.0 } else { 0.0 };
    // Muted here or on the phone: a struck bell before the badges (#87), in
    // amber; a pinned chat a pin in blue, so the two tell apart at a glance.
    let muted = chat.is_muted(time::now());
    let pinned = chat.pinned_at.is_some();
    let bell_w = if muted { 22.0 } else { 0.0 };
    let reserve = badges + bell_w + if pinned { 22.0 } else { 0.0 };
    let preview_rect = Rect::from_min_max(bottom.min, pos2(right - reserve, bottom.bottom()));
    paint_preview(ui, p, book, preview_rect, chat, 13.0, p.muted, aside, resp.hovered());
    if muted {
        let bell = Rect::from_min_size(pos2(right - badges - 18.0, bottom.center().y - 8.0), vec2(16.0, 16.0));
        icons::paint(ui, bell, "bell-off", 15.0, p.amber);
    }
    if pinned {
        let pin = Rect::from_min_size(pos2(right - badges - bell_w - 18.0, bottom.center().y - 8.0), vec2(16.0, 16.0));
        icons::paint(ui, pin, "pin", 15.0, p.pin);
    }
    if at {
        // "@": a mention is waiting; sits before the unread count.
        let x = right - if chat.unread > 0 { 26.0 + 18.0 } else { 18.0 };
        let badge = Rect::from_min_size(pos2(x, bottom.center().y - 9.0), vec2(18.0, 18.0));
        ui.painter().rect_filled(badge, 9.0, p.hl);
        widgets::paint_text(ui, badge, "@", fonts::ui(11.0, Weight::SemiBold), p.on_hl, Align::Center);
    }
    if chat.unread > 0 {
        let badge = Rect::from_min_size(pos2(right - 22.0, bottom.center().y - 9.0), vec2(22.0, 18.0));
        ui.painter().rect_filled(badge, 9.0, p.hl);
        let count = if chat.unread > 99 { "99+".to_owned() } else { chat.unread.to_string() };
        widgets::paint_text(ui, badge, &count, fonts::ui(11.0, Weight::SemiBold), p.on_hl, Align::Center);
    }
    if let Some(session) = via {
        let label = ui.painter().layout_no_wrap(tr("to", "masuk ke").to_owned(), fonts::ui(11.0, Weight::Regular), p.muted);
        let label_w = label.size().x;
        let y = row.top() + 54.0;
        ui.painter().galley(pos2(left, y + 10.0 - label.size().y / 2.0), label, p.muted);
        number_chip(ui, p, pos2(left + label_w + 6.0, y), session);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// WhatsApp's blue "read" ticks.
const READ_BLUE: Color32 = Color32::from_rgb(0x53, 0xBD, 0xEB);

/// Asks for member pictures not asked yet this run (the backend paces them).
fn ask_avatars(state: &mut State, commands: &mut Vec<Command>, session: &str, jids: Vec<String>) {
    for jid in jids {
        if state.avatar_asked.insert(jid.clone()) {
            commands.push(Command::Avatar { id: session.to_owned(), jid });
        }
    }
}

/// Name colours for group members, readable on dark and on light bubbles.
const MEMBER_COLORS: [(u32, u32); 12] = [
    (0xFF8A80, 0xC62828),
    (0xFFB74D, 0xB35C00),
    (0xE6C84F, 0x8A6D00),
    (0x81C784, 0x2E7D32),
    (0x4DD0C4, 0x00796B),
    (0x64B5F6, 0x1565C0),
    (0x9FA8FF, 0x3F51B5),
    (0xCE93D8, 0x8E24AA),
    (0xF48FB1, 0xC2185B),
    (0xAED581, 0x558B2F),
    (0x4FC3F7, 0x0277BD),
    (0xFF9E80, 0xD84315),
];

/// A member's colour: the same for the same JID, every run and every start.
fn member_color(jid: &str, dark: bool) -> Color32 {
    // FNV-1a: stable across runs, unlike `DefaultHasher`.
    let hash = jid.bytes().fold(0x811c9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x01000193));
    let (on_dark, on_light) = MEMBER_COLORS[hash as usize % MEMBER_COLORS.len()];
    let rgb = if dark { on_dark } else { on_light };
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// A member's picture beside their bubbles, else their initials in their colour.
fn paint_member_face(ui: &Ui, rect: Rect, initials: &str, picture: Option<&std::path::Path>, color: Color32) {
    let picture = picture.filter(|_| !crate::ui::privacy::hide_names());
    if picture.is_some() {
        widgets::paint_avatar(ui, rect, initials, picture, false);
        return;
    }
    // A rounded square, or a circle in Mint (like every other picture there).
    let radius = if theme::mint() { (rect.height() / 2.0).min(127.0) as u8 } else { R_MD };
    ui.painter().rect_filled(rect, radius, color.gamma_multiply(0.18));
    widgets::paint_text(ui, rect, initials, fonts::ui(rect.height() * 0.38, Weight::SemiBold), color, Align::Center);
}

fn is_dark(c: Color32) -> bool {
    (c.r() as u32 * 299 + c.g() as u32 * 587 + c.b() as u32 * 114) / 1000 < 128
}

/// WhatsApp's delivery mark: a clock while queued or sending, ! when it
/// failed, one tick sent, two delivered, two blue read. `grey` is the colour
/// of the plain marks on whatever they sit on (`dark` = a dark bubble).
fn tick(p: &Palette, status: &Delivery, grey: Color32, dark: bool) -> Option<(&'static str, Color32)> {
    let failed = if dark { Color32::from_rgb(0xFF, 0x9B, 0x8F) } else { p.red_text };
    let blue = if dark && theme::template() == theme::Template::Forest {
        // Pego `Status pesan keluar`: read is two lime ticks on the forest bubble.
        p.accent
    } else if dark || (!is_dark(p.bg) && !theme::mint()) {
        READ_BLUE
    } else {
        Color32::from_rgb(0x1E, 0x88, 0xE5)
    };
    match status {
        Delivery::Received => None,
        Delivery::Queued => Some(("clock", grey)),
        Delivery::Failed(_) => Some(("circle-alert", failed)),
        Delivery::Sent => Some(("check", grey)),
        Delivery::Delivered => Some(("check-check", grey)),
        Delivery::Read => Some(("check-check", blue)),
    }
}

/// Anti-peek frosts a row's preview unless the cursor is on that row.
fn preview_veiled(blur: bool, hovered: bool) -> bool {
    blur && !hovered
}

/// The last message in a chat row; ours start with their tick, like WhatsApp.
#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_arguments)]
fn paint_preview(ui: &Ui, p: &Palette, book: &Book, rect: Rect, chat: &Chat, size: f32, color: Color32, aside: Option<&Aside>, hovered: bool) {
    // Anti-peek: a bar of the same width for every chat, so nothing is read
    // off it. Like a bubble, it reads while the cursor is on its row.
    if preview_veiled(crate::ui::privacy::blur_previews(), hovered) {
        crate::ui::privacy::frost_line(&ui.painter().with_clip_rect(rect), rect, 0.72, color.gamma_multiply(0.35));
        return;
    }
    match aside {
        Some(Aside::Typing(typing)) => {
            widgets::paint_text(ui, rect, typing, fonts::ui(size, Weight::Medium), typing_color(p), Align::Min);
            return;
        }
        // "Draft:" in the typing colour, then the unsent text (#176).
        Some(Aside::Draft(text)) => {
            let label = ui.painter().layout_no_wrap(tr("Draft:", "Draf:").to_owned(), fonts::ui(size, Weight::SemiBold), typing_color(p));
            let width = label.size().x;
            ui.painter().galley(pos2(rect.left(), rect.center().y - label.size().y / 2.0), label, typing_color(p));
            let rest = Rect::from_min_max(pos2(rect.left() + width + 4.0, rect.top()), rect.max);
            widgets::paint_text(ui, rest, text, fonts::ui(size, Weight::Regular), color, Align::Min);
            return;
        }
        None => {}
    }
    let Some(m) = chat.messages.last() else {
        return;
    };
    let mut rect = rect;
    if m.from_me {
        if let Some((icon, tint)) = tick(p, &m.status, p.muted, false) {
            let side = size + 1.0;
            icons::paint(ui, Rect::from_min_size(pos2(rect.left(), rect.center().y - side / 2.0), vec2(side, side)), icon, side, tint);
            rect.min.x += side + 4.0;
        }
    }
    if m.deleted {
        widgets::paint_text(ui, rect, deleted_line(m), fonts::ui(size, Weight::Regular), p.muted, Align::Min);
        return;
    }
    let text = book.with_mention_names(&m.text, &m.mentions);
    widgets::paint_text(ui, rect, &text.replace('\n', " "), fonts::ui(size, Weight::Regular), color, Align::Min);
}

/// Whether `m` is drawn as our own bubble: inverted, on the primary colour.
/// Mint draws every bubble alike and tells ours by its side alone.
fn own_look(m: &ChatMsg) -> bool {
    m.from_me && !theme::mint()
}

/// The emoji under a bubble (#212): the three most chosen, then how many
/// reacted when more than one did; and who reacted with what, one per line.
fn reactions_pill(ui: &Ui, p: &Palette, book: &Book, m: &ChatMsg) -> Option<(std::sync::Arc<egui::Galley>, String)> {
    let counts = m.reaction_counts();
    if counts.is_empty() || m.deleted {
        return None;
    }
    let total: usize = counts.iter().map(|(_, n)| n).sum();
    let mut job = egui::text::LayoutJob::default();
    let picked: String = counts.iter().take(3).map(|(e, _)| *e).collect();
    emoji::append(&mut job, &picked, egui::TextFormat::simple(fonts::ui(13.0, Weight::Regular), p.text));
    if total > 1 {
        job.append(&format!(" {total}"), 0.0, egui::TextFormat::simple(fonts::ui(12.0, Weight::Medium), p.text_2));
    }
    let who = m
        .shown_reactions()
        .map(|r| {
            let name = if r.from_me { tr("You", "Anda").to_owned() } else { super::sender_label(book, &r.sender) };
            format!("{name}  {}", r.emoji)
        })
        .collect::<Vec<_>>()
        .join("\n");
    Some((ui.painter().layout_job(job), who))
}

/// What a message deleted for everyone shows instead of its text (#72).
fn deleted_line(m: &ChatMsg) -> &'static str {
    if m.from_me {
        tr("You deleted this message", "Anda menghapus pesan ini")
    } else {
        tr("This message was deleted", "Pesan ini telah dihapus")
    }
}

/// The deleted line as a muted italic galley for the bubble.
fn deleted_galley(ui: &Ui, m: &ChatMsg, color: Color32) -> std::sync::Arc<egui::Galley> {
    let format = egui::TextFormat { font_id: fonts::ui(14.0, Weight::Regular), color, italics: true, ..Default::default() };
    ui.painter().layout_job(egui::text::LayoutJob::single_section(deleted_line(m).to_owned(), format))
}

pub fn delivery_label(status: &Delivery) -> &'static str {
    match status {
        Delivery::Received => "",
        Delivery::Queued => tr("Queued", "Antre"),
        Delivery::Sent => tr("Sent", "Terkirim"),
        Delivery::Delivered => tr("Delivered", "Diterima"),
        Delivery::Read => tr("Read", "Dibaca"),
        Delivery::Failed(_) => tr("Failed", "Gagal"),
    }
}

/// The conversation with day dividers, sitting at the bottom and scrolling up.
/// How a message's media shows in its bubble.
enum MediaBox {
    /// A picture (the downloaded photo, else the inline thumbnail) of this size.
    Picture(PathBuf, egui::Vec2),
    /// A row with icon, name, size and the download state.
    Card,
    /// A sticker, drawn without a bubble; `None` until downloaded.
    Sticker(Option<PathBuf>),
    /// A document with a first-page preview above its card: the rendered PDF
    /// once downloaded, else the thumbnail that came with the message.
    Document { pdf: Option<PathBuf>, thumb: Option<PathBuf> },
    /// A voice note: play button, waveform and length (Pego `FM/VN/Bubble`).
    Voice(f32),
    /// A call's line (Pego `FM/Call/LogBubble`): missed, declined, or how long.
    Call,
    /// A shared place (#191): the map picture that came with it, if any.
    Location(Option<PathBuf>),
}

/// What a click on media asks for.
enum MediaClick {
    Download(String),
    /// Fetch a video without keeping it, to play it in its bubble (#167).
    Stream(String),
    /// A downloaded PDF and its title, for the in-app viewer.
    OpenPdf(PathBuf, String),
    /// "Call back" on a call's line: a video call (true) or a voice call.
    Call(bool),
    /// A downloaded file and its title, for the in-app preview (#84, #86).
    Preview(PathBuf, String),
}

const PREVIEW_HEIGHT: f32 = 140.0;

const CARD: egui::Vec2 = egui::Vec2::new(260.0, 52.0);
const STICKER: egui::Vec2 = egui::Vec2::new(150.0, 150.0);

impl MediaBox {
    fn size(&self) -> egui::Vec2 {
        match self {
            MediaBox::Picture(_, size) => *size,
            MediaBox::Card => CARD,
            MediaBox::Sticker(_) => STICKER,
            MediaBox::Document { .. } => vec2(CARD.x, PREVIEW_HEIGHT + CARD.y),
            MediaBox::Voice(width) => vec2(*width, VOICE_HEIGHT),
            MediaBox::Call => vec2(250.0, 84.0),
            MediaBox::Location(_) => vec2(CARD.x, MAP_HEIGHT + CARD.y),
        }
    }
}

fn media_box(media: &Media, wrap: f32) -> MediaBox {
    if media.kind == "sticker" {
        return MediaBox::Sticker(media.file.clone());
    }
    if media.place().is_some() {
        return MediaBox::Location(media.thumb.clone());
    }
    if media.kind == "call" {
        return MediaBox::Call;
    }
    if media.kind == "audio" && media.voice {
        return MediaBox::Voice(wrap.clamp(200.0, 280.0));
    }
    if media.kind == "document" {
        let pdf = media.file.clone().filter(|f| pdf::is_pdf(f));
        return if pdf.is_some() || media.thumb.is_some() {
            MediaBox::Document { pdf, thumb: media.thumb.clone() }
        } else {
            MediaBox::Card
        };
    }
    let picture_file = media
        .file
        .clone()
        .filter(|f| media.kind == "image" && matches!(
            f.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(),
            Some("jpg" | "jpeg" | "png")
        ));
    let source = match media.kind.as_str() {
        "image" => picture_file.or_else(|| media.thumb.clone()),
        "video" => media.thumb.clone(),
        _ => None,
    };
    let Some(source) = source else {
        return MediaBox::Card;
    };
    // The size the message states, else the one in the file's own header.
    let pixels = match (media.width, media.height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some((w, h)),
        _ => widgets::picture_size(&source),
    };
    let size = picture_box(wrap.min(260.0), pixels);
    MediaBox::Picture(source, size)
}

/// The tallest and shortest a picture's box gets in a bubble, and how narrow
/// a tall picture may make it before it is cropped instead.
const PICTURE_MAX_H: f32 = 320.0;
const PICTURE_MIN_H: f32 = 80.0;
const PICTURE_MIN_W: f32 = 180.0;

/// A picture's box in a bubble (#126): the picture's own shape where it fits
/// between 80 and 320 px tall. A taller one first gets narrower (down to
/// 180 px), then is cropped to the box; a very wide one is cropped at 80 px
/// tall. Never stretched: see `cover_uv`. 4:3 while its size is unknown.
fn picture_box(width: f32, pixels: Option<(u32, u32)>) -> egui::Vec2 {
    let Some((w, h)) = pixels.filter(|(w, h)| *w > 0 && *h > 0) else {
        return vec2(width, width * 0.75);
    };
    let shape = h as f32 / w as f32;
    let width = if width * shape > PICTURE_MAX_H { (PICTURE_MAX_H / shape).clamp(PICTURE_MIN_W.min(width), width) } else { width };
    vec2(width, (width * shape).clamp(PICTURE_MIN_H, PICTURE_MAX_H))
}

/// The part of a `pixels`-sized picture that fills `size` without stretching:
/// the middle of it, cut on the sides that do not fit (#126).
fn cover_uv(pixels: (u32, u32), size: egui::Vec2) -> Rect {
    let picture = pixels.0 as f32 / pixels.1.max(1) as f32;
    let room = size.x / size.y.max(1.0);
    if picture > room {
        let keep = room / picture;
        Rect::from_min_max(pos2((1.0 - keep) / 2.0, 0.0), pos2((1.0 + keep) / 2.0, 1.0))
    } else {
        let keep = picture / room;
        Rect::from_min_max(pos2(0.0, (1.0 - keep) / 2.0), pos2(1.0, (1.0 + keep) / 2.0))
    }
}

/// The bubble text without the `[Gambar]`-style label the media already shows.
fn caption(m: &ChatMsg) -> String {
    match m.media.as_ref().map(|media| media.kind.as_str()) {
        None => m.text.clone(),
        Some("image" | "video") if m.text.starts_with('[') => {
            m.text.split_once(']').map(|(_, rest)| rest.trim().to_owned()).unwrap_or_default()
        }
        Some("image" | "video") => m.text.clone(),
        Some(_) => String::new(),
    }
}

/// The mentions of a message as `@<number>` tokens with the name to show;
/// `own_number` and `own_lid` mark a mention of this account.
fn mention_refs(book: &Book, m: &ChatMsg, own_number: Option<&str>, own_lid: Option<&str>) -> Vec<markup::MentionRef> {
    m.mentions
        .iter()
        .map(|jid| {
            let token = mention::user_part(jid).to_owned();
            let me = m.mentions_me && (own_number == Some(token.as_str()) || own_lid == Some(token.as_str()));
            markup::MentionRef { name: super::sender_label(book, jid), token, me }
        })
        .collect()
}

fn media_title(media: &Media) -> String {
    if let Some(name) = media.name.as_ref().filter(|n| !n.is_empty()) {
        return name.clone();
    }
    match media.kind.as_str() {
        "image" => tr("Photo", "Foto"),
        "video" => "Video",
        "sticker" => tr("Sticker", "Stiker"),
        "audio" => tr("Voice message", "Pesan suara"),
        _ => tr("Document", "Dokumen"),
    }
    .to_owned()
}

fn human_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / 1024.0 / 1024.0)
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

/// What clicking the media does next.
#[derive(Clone, Copy, PartialEq)]
enum MediaState {
    Open,
    Downloading,
    Retry,
    Download,
    Unavailable,
}

impl MediaState {
    /// The short label shown on the media.
    fn label(self) -> &'static str {
        match self {
            MediaState::Open => tr("Open", "Buka"),
            MediaState::Downloading => tr("Downloading…", "Mengunduh…"),
            MediaState::Retry => tr("Failed, retry", "Gagal, ulangi"),
            MediaState::Download => tr("Download", "Unduh"),
            MediaState::Unavailable => tr("Unavailable", "Tidak tersedia"),
        }
    }
}

fn media_action(m: &ChatMsg, media: &Media, downloads: &Downloads) -> MediaState {
    if media.file.is_some() {
        return MediaState::Open;
    }
    match downloads.get(&m.id) {
        Some(None) => MediaState::Downloading,
        Some(Some(_)) => MediaState::Retry,
        None if media.downloadable() => MediaState::Download,
        None => MediaState::Unavailable,
    }
}

/// A call's line in the chat (Pego `FM/Call/LogBubble`): a red icon for a
/// missed or declined call, else a soft one; what happened and when.
fn paint_call_log(ui: &Ui, p: &Palette, rect: Rect, m: &ChatMsg, media: &Media) -> Option<MediaClick> {
    let out = media.raw.get("out").and_then(|v| v.as_str()).unwrap_or("missed");
    let video = media.raw.get("video").and_then(|v| v.as_bool()).unwrap_or(false);
    let seconds = media.raw.get("secs").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    // Ours went out; a call to us that we did not take is the red kind.
    let mine = m.from_me;
    let bad = out == "failed" || (!mine && matches!(out, "missed" | "declined"));
    let (fill, glyph) = match (bad, mine && out != "outgoing") {
        (true, _) => (p.red_soft, p.red),
        (false, true) => (p.raised, p.muted),
        (false, false) => (p.accent_soft, p.accent_text),
    };
    let icon = match (bad, mine, video) {
        (true, _, _) => "phone-missed",
        (false, _, true) => "video",
        (false, true, false) => "phone-outgoing",
        (false, false, false) => "phone",
    };
    let (line, button) = (Rect::from_min_size(rect.min, vec2(rect.width(), 44.0)), Rect::from_min_max(pos2(rect.left(), rect.bottom() - 34.0), rect.max));
    let rect = line;
    let center = pos2(rect.left() + 18.0, rect.center().y);
    ui.painter().circle_filled(center, 18.0, fill);
    icons::paint(ui, Rect::from_center_size(center, vec2(16.0, 16.0)), icon, 16.0, glyph);
    let label = crate::backend::call::call_label(out, video, seconds);
    let title = label.trim_start_matches('[').trim_end_matches(']');
    let fg = if own_look(m) { p.on_primary } else { p.text };
    let text = Rect::from_min_max(pos2(rect.left() + 46.0, rect.top() + 2.0), pos2(rect.right(), rect.top() + 22.0));
    widgets::paint_text(ui, text, title, fonts::ui(13.5, Weight::SemiBold), fg, Align::Min);
    let when = Rect::from_min_max(pos2(rect.left() + 46.0, rect.top() + 22.0), pos2(rect.right(), rect.bottom()));
    let sub = if own_look(m) { p.on_primary_muted } else { p.muted };
    widgets::paint_text(ui, when, &time::clock(m.ts), fonts::ui(12.0, Weight::Regular), sub, Align::Min);
    // "Call back" after one we missed, "Call again" otherwise (Pego `FM/Call/LogBubble`).
    let label = match (!mine && matches!(out, "missed" | "declined"), video) {
        (true, false) => tr("Call back", "Telepon balik"),
        (true, true) => tr("Video call back", "Video call balik"),
        (false, false) => tr("Call again", "Telepon lagi"),
        (false, true) => tr("Video call again", "Video call lagi"),
    };
    let response = ui.interact(button, ui.scope_id().with(("call_back", &m.id)), Sense::click());
    // Coloured for the bubble it sits on: Mint draws our bubbles like theirs.
    let (back, fg) = if own_look(m) { (p.on_primary.gamma_multiply(if response.hovered() { 0.2 } else { 0.12 }), p.on_primary) } else { (if response.hovered() { p.border } else { p.raised }, p.primary) };
    ui.painter().rect_filled(button, R_MD, back);
    let text = ui.painter().layout_no_wrap(label.to_owned(), fonts::ui(12.5, Weight::SemiBold), fg);
    let width = text.size().x + 22.0;
    let start = pos2(button.center().x - width / 2.0, button.center().y);
    icons::paint(ui, Rect::from_center_size(start + vec2(7.0, 0.0), vec2(14.0, 14.0)), if video { "video" } else { "phone" }, 14.0, fg);
    ui.painter().galley(pos2(start.x + 22.0, start.y - text.size().y / 2.0), text, fg);
    response.on_hover_cursor(CursorIcon::PointingHand).clicked().then_some(MediaClick::Call(video))
}

/// The map picture's height on a location card (#191).
const MAP_HEIGHT: f32 = 130.0;

/// Where a place opens: Google Maps in the browser (#191).
fn maps_url(lat: f64, lng: f64) -> String {
    format!("https://www.google.com/maps?q={lat},{lng}")
}

/// A shared place (#191): the map picture with a pin, then its name and
/// address (or the coordinates); a click opens it in Google Maps.
fn paint_location(ui: &Ui, p: &Palette, rect: Rect, m: &ChatMsg, media: &Media, thumb: Option<&Path>) {
    let Some((lat, lng)) = media.place() else { return };
    let map = Rect::from_min_size(rect.min, vec2(rect.width(), MAP_HEIGHT));
    let card = Rect::from_min_max(pos2(rect.left(), map.bottom()), rect.max);
    let response = ui.interact(rect, ui.scope_id().with(("location", &m.id)), Sense::click());
    let top = egui::CornerRadius { nw: R_MD, ne: R_MD, sw: 0, se: 0 };
    match thumb.and_then(|t| widgets::picture_uri(ui.ctx(), t).map(|uri| (t, uri))) {
        Some((thumb, uri)) => {
            let uv = widgets::picture_size(thumb).map_or(Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), |px| cover_uv(px, map.size()));
            egui::Image::from_uri(uri).texture_options(widgets::SHRUNK).uv(uv).corner_radius(top).fit_to_exact_size(map.size()).paint_at(ui, map);
        }
        None => {
            ui.painter().rect_filled(map, top, p.raised);
        }
    }
    // The pin's tip sits on the middle of the map.
    let tip = map.center() + vec2(0.0, 12.0);
    let head = tip - vec2(0.0, 20.0);
    ui.painter().add(egui::Shape::convex_polygon(vec![head + vec2(-8.0, 3.5), head + vec2(8.0, 3.5), tip], p.red, Stroke::NONE));
    ui.painter().circle_filled(head, 9.0, p.red);
    ui.painter().circle_filled(head, 3.5, Color32::WHITE);
    let (fg, sub) = if own_look(m) { (p.on_primary, p.on_primary_muted) } else { (p.text, p.muted) };
    let back = if own_look(m) { p.on_primary_muted.gamma_multiply(0.25) } else { p.panel };
    ui.painter().rect_filled(card, egui::CornerRadius { nw: 0, ne: 0, sw: R_MD, se: R_MD }, back);
    let text = |key: &str| media.raw.get(key).and_then(|v| v.as_str()).map(str::trim).filter(|t| !t.is_empty());
    let coordinates = format!("{lat:.5}, {lng:.5}");
    let (title, detail) = match (text("name"), text("addr")) {
        (Some(name), address) => (name, address.unwrap_or(&coordinates)),
        (None, Some(address)) => (address, coordinates.as_str()),
        (None, None) => (tr("Location", "Lokasi"), coordinates.as_str()),
    };
    let inner = card.shrink2(vec2(12.0, 8.0));
    let line = |top: f32, bottom: f32| Rect::from_min_max(pos2(inner.left(), top), pos2(inner.right(), bottom));
    widgets::paint_text(ui, line(inner.top(), inner.top() + 19.0), title, fonts::ui(13.5, Weight::SemiBold), fg, Align::Min);
    widgets::paint_text(ui, line(inner.top() + 19.0, inner.bottom()), detail, fonts::ui(12.0, Weight::Regular), sub, Align::Min);
    let response = response.on_hover_text(tr("Open in Google Maps", "Buka di Google Maps")).on_hover_cursor(CursorIcon::PointingHand);
    if response.clicked() {
        crate::platform::open_url(&maps_url(lat, lng));
    }
}

/// Height of a link preview card in a bubble (#203); its picture is square.
const LINK_CARD_H: f32 = 72.0;
const LINK_CARD_W: f32 = 320.0;

/// Where a link (from a bubble or its preview card) goes: a WhatsApp chat
/// link asks about its number here (#193), anything else opens in the browser.
fn open_link(url: &str) -> Option<MsgEvent> {
    match crate::walink::parse(url) {
        Some(chat_link) => Some(MsgEvent::Phone(chat_link.number)),
        None => {
            crate::platform::open_url(url);
            None
        }
    }
}

/// A link's preview in its bubble (#203): the picture on the left, then the
/// title, description and domain; a click opens the link.
fn paint_link_card(ui: &Ui, p: &Palette, rect: Rect, m: &ChatMsg, link: &LinkPreview) -> Option<MsgEvent> {
    let back = if own_look(m) { p.on_primary_muted.gamma_multiply(0.25) } else { p.panel };
    let (fg, sub) = if own_look(m) { (p.on_primary, p.on_primary_muted) } else { (p.text, p.muted) };
    ui.painter().rect_filled(rect, R_MD, back);
    let mut left = rect.left() + 10.0;
    if let Some((thumb, uri)) = link.thumb.as_deref().and_then(|t| widgets::picture_uri(ui.ctx(), t).map(|uri| (t, uri))) {
        let square = Rect::from_min_size(rect.min, vec2(LINK_CARD_H, LINK_CARD_H));
        let uv = widgets::picture_size(thumb).map_or(Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), |px| cover_uv(px, square.size()));
        let corners = egui::CornerRadius { nw: R_MD, sw: R_MD, ne: 0, se: 0 };
        egui::Image::from_uri(uri).texture_options(widgets::SHRUNK).uv(uv).corner_radius(corners).fit_to_exact_size(square.size()).paint_at(ui, square);
        left = square.right() + 10.0;
    }
    let line = |top: f32, height: f32| Rect::from_min_size(pos2(left, rect.top() + top), vec2(rect.right() - 10.0 - left, height));
    let title = if link.title.is_empty() { link::domain(&link.url) } else { link.title.clone() };
    widgets::paint_text(ui, line(8.0, 19.0), &title, fonts::ui(13.5, Weight::SemiBold), fg, Align::Min);
    if let Some(description) = &link.description {
        widgets::paint_text(ui, line(28.0, 17.0), description, fonts::ui(12.0, Weight::Regular), sub, Align::Min);
    }
    widgets::paint_text(ui, line(48.0, 16.0), &link::domain(&link.url), fonts::ui(11.5, Weight::Regular), sub, Align::Min);
    let response = ui.interact(rect, ui.scope_id().with(("link_card", &m.id)), Sense::click());
    let response = response.on_hover_text(&link.url).on_hover_cursor(CursorIcon::PointingHand);
    if response.clicked() { open_link(&link.url) } else { None }
}

const VOICE_HEIGHT: f32 = 46.0;
/// Bars in a voice bubble: the waveform's peaks in this many equal slices,
/// so every bubble is as wide whatever its length.
const VOICE_BARS: usize = 34;

/// Length and waveform of voice notes read from their files, for notes
/// whose record does not carry them (sent before they were stored).
fn voice_file_info(ctx: &egui::Context, path: &Path) -> Option<(u32, Vec<u8>)> {
    use std::sync::{Mutex, OnceLock};
    static INFO: OnceLock<Mutex<HashMap<PathBuf, Option<(u32, Vec<u8>)>>>> = OnceLock::new();
    let info = INFO.get_or_init(Mutex::default);
    let mut map = info.lock().ok()?;
    if let Some(found) = map.get(path) {
        return found.clone();
    }
    map.insert(path.to_owned(), None);
    let (path, ctx) = (path.to_owned(), ctx.clone());
    // Decoding takes a moment for long notes: off the UI thread.
    std::thread::spawn(move || {
        let found = std::fs::read(&path).ok().and_then(|bytes| crate::backend::voice::inspect(&bytes).ok());
        if let Some(info) = INFO.get().and_then(|i| i.lock().ok()).as_mut() {
            info.insert(path, found);
        }
        ctx.request_repaint();
    });
    None
}

/// `VOICE_BARS` heights from 0 to 1: the peak of each slice of `wave`.
fn voice_bars(wave: &[u8]) -> Vec<f32> {
    if wave.is_empty() {
        return vec![0.15; VOICE_BARS];
    }
    (0..VOICE_BARS)
        .map(|bar| {
            let from = bar * wave.len() / VOICE_BARS;
            let to = ((bar + 1) * wave.len() / VOICE_BARS).max(from + 1).min(wave.len());
            f32::from(wave[from..to].iter().copied().max().unwrap_or(0)) / 100.0
        })
        .collect()
}

/// `m:ss`.
fn clock_of(seconds: f32) -> String {
    let s = seconds.max(0.0).round() as u32;
    format!("{}:{:02}", s / 60, s % 60)
}

/// A voice note's bubble (Pego `FM/VN/Bubble/Out` and `/In`): ▶/⏸, the
/// waveform filling as it plays with a knob to seek, the length (or the time
/// played), and the speed chip while it is loaded. A note not downloaded yet
/// downloads on ▶.
fn paint_voice(ui: &Ui, p: &Palette, rect: Rect, m: &ChatMsg, media: &Media, downloads: &Downloads) -> Option<MediaClick> {
    use crate::backend::player;
    let forest = theme::template().top_nav();
    let (button, glyph, played, rest, sub) = if own_look(m) {
        let button = if forest { p.accent } else { p.on_primary };
        (button, p.primary, button, p.on_primary_muted, p.on_primary_muted)
    } else {
        (p.primary, p.on_primary, p.primary, p.border_strong, p.muted)
    };
    let file = media.file.as_deref();
    let status = player::status(&m.id);
    let loading = player::is_loading(&m.id) || matches!(downloads.get(&m.id), Some(None));
    let from_file = if media.waveform.is_empty() || media.seconds.is_none() { file.and_then(|f| voice_file_info(ui.ctx(), f)) } else { None };
    let wave = if media.waveform.is_empty() { from_file.as_ref().map(|(_, w)| w.as_slice()).unwrap_or_default() } else { &media.waveform };
    let duration = status.map(|s| s.duration).or(media.seconds.map(|s| s as f32)).or(from_file.as_ref().map(|(s, _)| *s as f32));
    let fraction = status.map(|s| (s.position / s.duration.max(0.01)).clamp(0.0, 1.0)).unwrap_or(0.0);
    if status.is_some_and(|s| s.playing) || loading {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
    }

    // ▶ / ⏸
    let center = pos2(rect.left() + 20.0, rect.top() + 20.0);
    let play = Rect::from_center_size(center, vec2(38.0, 38.0));
    let play_response = ui.interact(play, ui.scope_id().with(("voice_play", &m.id)), Sense::click());
    let radius = if play_response.hovered() { 19.0 } else { 18.0 };
    ui.painter().circle_filled(center, radius, button);
    let icon = if loading {
        "loader-circle"
    } else if status.is_some_and(|s| s.playing) {
        "pause"
    } else if file.is_none() {
        "download"
    } else {
        "play"
    };
    icons::paint(ui, Rect::from_center_size(center, vec2(18.0, 18.0)), icon, 18.0, glyph);

    // Waveform; played bars full, the rest muted, the knob where it is.
    let bars_rect = Rect::from_min_max(pos2(rect.left() + 48.0, rect.top() + 6.0), pos2(rect.right() - 4.0, rect.top() + 30.0));
    let bars = voice_bars(wave);
    let step = bars_rect.width() / VOICE_BARS as f32;
    let width = (step * 0.55).clamp(2.0, 3.0);
    for (i, value) in bars.iter().enumerate() {
        let x = bars_rect.left() + step * (i as f32 + 0.5);
        let height = 3.0 + value.powf(0.7) * (bars_rect.height() - 3.0);
        let done = status.is_some() && (i as f32 + 0.5) / VOICE_BARS as f32 <= fraction;
        let bar = Rect::from_center_size(pos2(x, bars_rect.center().y), vec2(width, height));
        ui.painter().rect_filled(bar, width / 2.0, if done { played } else { rest });
    }
    let seek = ui.interact(bars_rect.expand2(vec2(0.0, 4.0)), ui.scope_id().with(("voice_seek", &m.id)), Sense::click_and_drag());
    if status.is_some() {
        let knob = pos2(bars_rect.left() + bars_rect.width() * fraction, bars_rect.center().y);
        ui.painter().circle_filled(knob, if seek.hovered() || seek.dragged() { 7.0 } else { 6.0 }, played);
    }

    // Length (or the time played), the mic on received notes, the speed chip.
    let row_y = rect.top() + 38.0;
    let mut x = bars_rect.left();
    if !m.from_me {
        icons::paint(ui, Rect::from_center_size(pos2(x + 6.0, row_y), vec2(12.0, 12.0)), "mic", 12.0, played);
        x += 16.0;
    }
    let shown = match (status, duration) {
        (Some(s), _) if s.playing || s.position > 0.0 => clock_of(s.position),
        (_, Some(d)) => clock_of(d),
        _ => match media.size {
            Some(size) => human_size(size),
            None => String::new(),
        },
    };
    let time = ui.painter().layout_no_wrap(shown, fonts::mono(11.0), sub);
    ui.painter().galley(pos2(x, row_y - time.size().y / 2.0), time, sub);
    let mut speed_clicked = false;
    if let Some(s) = status {
        let label = if s.speed == 1.0 { "1×".to_owned() } else { format!("{}×", s.speed).replace('.', if crate::i18n::indonesian() { "," } else { "." }) };
        let galley = ui.painter().layout_no_wrap(label, fonts::ui(11.0, Weight::SemiBold), if own_look(m) { p.on_primary } else { p.text });
        let chip = Rect::from_center_size(pos2(bars_rect.center().x, row_y), vec2(galley.size().x + 14.0, 16.0));
        let chip_response = ui.interact(chip, ui.scope_id().with(("voice_speed", &m.id)), Sense::click());
        let fill = if own_look(m) { p.on_primary_muted.gamma_multiply(0.35) } else { p.raised };
        ui.painter().rect_filled(chip, 8.0, fill);
        ui.painter().galley(chip.center() - galley.size() / 2.0, galley, if own_look(m) { p.on_primary } else { p.text });
        speed_clicked = chip_response
            .on_hover_text(tr("Playback speed", "Kecepatan putar"))
            .on_hover_cursor(CursorIcon::PointingHand)
            .clicked();
        if speed_clicked {
            player::set_speed(player::next_speed(s.speed));
        }
    }

    let play_hint = match (file.is_some(), status.is_some_and(|s| s.playing)) {
        (false, _) => match downloads.get(&m.id) {
            Some(Some(reason)) => crate::trf!("Download failed: {reason}", "Gagal mengunduh: {reason}"),
            _ => tr("Download and play", "Unduh dan putar").to_owned(),
        },
        (true, true) => tr("Pause", "Jeda").to_owned(),
        (true, false) => tr("Play", "Putar").to_owned(),
    };
    let play_clicked = play_response.on_hover_text(play_hint).on_hover_cursor(CursorIcon::PointingHand).clicked();
    let Some(file) = file else {
        let wants = play_clicked && media.downloadable() && !loading;
        return wants.then(|| MediaClick::Download(m.id.clone()));
    };
    if play_clicked {
        player::toggle(&m.id, file);
    } else if !speed_clicked && (seek.clicked() || seek.dragged()) {
        if let Some(at) = seek.interact_pointer_pos() {
            player::seek(&m.id, file, (at.x - bars_rect.left()) / bars_rect.width());
        }
    }
    let _ = seek.on_hover_cursor(CursorIcon::PointingHand);
    None
}

/// Opens a downloaded file in the desktop's default app.
fn open_file(path: &Path) {
    crate::platform::open(path);
}

/// What sort of file a message carries, for its tile (Pego: the icon's color
/// follows the file type).
#[derive(Clone, Copy, PartialEq, Debug)]
enum FileType {
    Pdf,
    Sheet,
    Picture,
    Video,
    Archive,
    Other,
}

/// The file's extension in lower case, from its name or its saved file.
fn file_extension(media: &Media) -> Option<String> {
    let from = |path: &Path| path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    media.name.as_deref().map(Path::new).and_then(from).or_else(|| media.file.as_deref().and_then(from))
}

fn file_type(media: &Media) -> FileType {
    match media.kind.as_str() {
        "image" | "sticker" => return FileType::Picture,
        "video" => return FileType::Video,
        _ => {}
    }
    match file_extension(media).as_deref() {
        Some("pdf") => FileType::Pdf,
        Some("xls" | "xlsx" | "xlsm" | "csv" | "ods" | "numbers") => FileType::Sheet,
        Some("jpg" | "jpeg" | "png" | "gif" | "webp" | "heic" | "bmp" | "svg") => FileType::Picture,
        Some("mp4" | "mov" | "mkv" | "webm" | "avi" | "3gp") => FileType::Video,
        Some("zip" | "rar" | "7z" | "tar" | "gz" | "tgz" | "bz2" | "xz") => FileType::Archive,
        _ => FileType::Other,
    }
}

/// The tile behind a file's icon: the icon and its fill and glyph colors.
/// An outgoing file sits on the dark bubble, so its tile is the accent.
fn file_tile(p: &Palette, kind: FileType, from_me: bool) -> (&'static str, Color32, Color32) {
    let icon = match kind {
        FileType::Sheet => "file-spreadsheet",
        FileType::Picture => "image",
        FileType::Video => "video",
        FileType::Archive => "file-archive",
        FileType::Pdf | FileType::Other => "file-text",
    };
    if from_me {
        return (icon, p.accent, p.primary);
    }
    let (fill, glyph) = match kind {
        FileType::Pdf => (p.red_soft, p.red),
        FileType::Sheet => (p.accent_soft, p.accent_text),
        FileType::Picture | FileType::Video => (p.blue_soft, p.blue),
        FileType::Archive => (p.orange_soft, p.amber),
        FileType::Other => (p.raised, p.text_2),
    };
    (icon, fill, glyph)
}

/// The start of a file's detail line: its extension in capitals.
fn file_label(media: &Media) -> Option<String> {
    file_extension(media).filter(|e| e.len() <= 5).map(|e| e.to_ascii_uppercase())
}

/// A file in a bubble (Pego `FM/File/Bubble`): a tile colored by file type,
/// the name and the detail line, and a round download button while the file
/// isn't saved yet.
fn paint_card(ui: &Ui, p: &Palette, rect: Rect, m: &ChatMsg, media: &Media, detail: &str, state: MediaState) {
    let (fg, sub) = if own_look(m) { (p.on_primary, p.on_primary_muted) } else { (p.text, p.muted) };
    let back = if own_look(m) { p.on_primary_muted.gamma_multiply(0.25) } else { p.panel };
    ui.painter().rect_filled(rect, 10.0, back);
    let (icon, fill, glyph) = file_tile(p, file_type(media), own_look(m));
    let tile = Rect::from_min_size(pos2(rect.left() + 6.0, rect.center().y - 20.0), vec2(40.0, 40.0));
    ui.painter().rect_filled(tile, 4.0, fill);
    icons::paint(ui, tile, icon, 20.0, glyph);
    let button = matches!(state, MediaState::Download | MediaState::Downloading | MediaState::Retry);
    let text_left = tile.right() + 10.0;
    let text_right = rect.right() - if button { 48.0 } else { 10.0 };
    let name = Rect::from_min_max(pos2(text_left, rect.center().y - 18.0), pos2(text_right, rect.center().y));
    widgets::paint_text(ui, name, &media_title(media), fonts::ui(13.0, Weight::SemiBold), fg, Align::Min);
    let line = Rect::from_min_max(pos2(text_left, rect.center().y + 1.0), pos2(text_right, rect.center().y + 18.0));
    widgets::paint_text(ui, line, detail, fonts::ui(12.0, Weight::Regular), sub, Align::Min);
    if button {
        let center = pos2(rect.right() - 22.0, rect.center().y);
        let hovered = ui.rect_contains_pointer(rect);
        let radius = if hovered { 16.8 } else { 16.0 };
        let (disc, mark) = if own_look(m) { (p.primary, p.on_primary) } else { (p.bubble_in, p.primary) };
        ui.painter().circle_filled(center, radius, disc);
        let at = Rect::from_center_size(center, vec2(16.0, 16.0));
        match state {
            MediaState::Downloading => icons::paint(ui, at, "loader-circle", 16.0, mark),
            MediaState::Retry => icons::paint(ui, at, "rotate-cw", 16.0, p.red),
            _ => icons::paint(ui, at, "download", 16.0, mark),
        }
    }
}

/// The top of a document's first page, filling `rect` edge to edge.
fn paint_page_top(ui: &Ui, rect: Rect, picture: &Path, aspect: f32) {
    let Some(uri) = widgets::picture_uri(ui.ctx(), picture) else { return };
    let shown = (rect.height() / (rect.width() * aspect)).min(1.0);
    egui::Image::from_uri(uri)
        .texture_options(widgets::SHRUNK)
        .uv(Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, shown)))
        .corner_radius(egui::CornerRadius { nw: R_MD, ne: R_MD, sw: 0, se: 0 })
        .fit_to_exact_size(rect.size())
        .paint_at(ui, rect);
}

fn paint_media(
    ui: &Ui,
    p: &Palette,
    rect: Rect,
    m: &ChatMsg,
    media: &Media,
    shown: &MediaBox,
    downloads: &Downloads,
    auto_stickers: bool,
) -> Option<MediaClick> {
    if matches!(shown, MediaBox::Voice(_)) {
        return paint_voice(ui, p, rect, m, media, downloads);
    }
    if matches!(shown, MediaBox::Call) {
        return paint_call_log(ui, p, rect, m, media);
    }
    if let MediaBox::Location(thumb) = shown {
        paint_location(ui, p, rect, m, media, thumb.as_deref());
        return None;
    }
    let state = media_action(m, media, downloads);
    // A video plays in its bubble (#167), from its file or the stream cache;
    // one too long for that, or without ffmpeg, opens as before.
    let inline = media.kind == "video" && matches!(shown, MediaBox::Picture(..)) && movie::available() && !media.seconds.is_some_and(|s| s as f32 > movie::MAX_SECONDS);
    // Not downloaded, it plays on a click without being kept.
    let direct = inline && media.file.is_none() && VIDEOS_DIRECT.load(std::sync::atomic::Ordering::Relaxed);
    let playable = inline.then(|| media.file.clone().or_else(|| streamed(&m.id))).flatten();
    // Asked to play while still being fetched: starts once it is here.
    if let Some(file) = &playable
        && take_pending(&m.id)
    {
        movie::play(&m.id, file, movie::repaint_for(ui.ctx()));
    }
    // Asked about only while on screen: a video scrolled away stops.
    let playing = (inline && ui.is_rect_visible(rect)).then(|| movie::status(&m.id)).flatten();
    let action = match state {
        MediaState::Download if direct => tr("Play", "Putar"),
        MediaState::Downloading if direct => tr("Loading…", "Memuat…"),
        _ => state.label(),
    };
    let response = ui.interact(rect, ui.scope_id().with(("media", &m.id)), Sense::click());
    match shown {
        MediaBox::Picture(..) if playing.is_some() => paint_playing(ui, rect, playing.as_ref().expect("checked")),
        MediaBox::Picture(source, _) => {
            if let Some(uri) = widgets::picture_uri(ui.ctx(), source) {
                // Cropped to the box, never stretched (#126).
                let uv = widgets::picture_size(source).map_or(Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), |px| cover_uv(px, rect.size()));
                egui::Image::from_uri(uri).texture_options(widgets::SHRUNK).uv(uv).corner_radius(R_MD).fit_to_exact_size(rect.size()).paint_at(ui, rect);
            } else {
                ui.painter().rect_filled(rect, R_MD, p.border);
            }
            if playable.is_some() || (direct && state == MediaState::Download) {
                ui.painter().circle_filled(rect.center(), 24.0, Color32::from_black_alpha(150));
                icons::paint(ui, Rect::from_center_size(rect.center() + vec2(2.0, 0.0), vec2(22.0, 22.0)), "play", 22.0, Color32::WHITE);
            }
            if state != MediaState::Open && playable.is_none() {
                let label = if media.kind == "video" { format!("Video · {action}") } else { action.to_owned() };
                let galley = ui.painter().layout_no_wrap(label, fonts::ui(12.0, Weight::Medium), Color32::WHITE);
                let pill = Rect::from_min_size(
                    pos2(rect.left() + 8.0, rect.bottom() - 30.0),
                    vec2(galley.size().x + 34.0, 22.0),
                );
                ui.painter().rect_filled(pill, 11.0, Color32::from_black_alpha(160));
                let icon = match state {
                    MediaState::Download if direct => "play",
                    MediaState::Downloading if direct => "loader-circle",
                    _ => "download",
                };
                icons::paint(ui, Rect::from_min_size(pill.min + vec2(8.0, 3.0), vec2(16.0, 16.0)), icon, 14.0, Color32::WHITE);
                ui.painter().galley(pos2(pill.left() + 26.0, pill.center().y - galley.size().y / 2.0), galley, Color32::WHITE);
            }
        }
        MediaBox::Sticker(file) => {
            let uri = file.as_ref().and_then(|f| widgets::picture_uri(ui.ctx(), f));
            if let Some(uri) = uri {
                egui::Image::from_uri(uri).texture_options(widgets::SHRUNK).fit_to_exact_size(rect.size()).paint_at(ui, rect);
            } else {
                ui.painter().rect(rect, R_LG, p.raised, Stroke::new(1.0, p.border), StrokeKind::Inside);
                let icon = Rect::from_center_size(rect.center() - vec2(0.0, 12.0), vec2(28.0, 28.0));
                icons::paint(ui, icon, "sticker", 28.0, p.muted);
                let label = Rect::from_min_max(pos2(rect.left(), rect.center().y + 10.0), pos2(rect.right(), rect.center().y + 28.0));
                let text = if state == MediaState::Download { tr("Loading…", "Memuat…") } else { action };
                widgets::paint_text(ui, label, text, fonts::ui(12.0, Weight::Regular), p.muted, Align::Center);
            }
        }
        MediaBox::Card => {
            let mut parts: Vec<String> = file_label(media).into_iter().collect();
            if let Some(size) = media.size {
                parts.push(human_size(size));
            }
            if state == MediaState::Unavailable || parts.is_empty() {
                parts.push(action.to_owned());
            }
            paint_card(ui, p, rect, m, media, &parts.join(" · "), state);
        }
        MediaBox::Voice(_) => unreachable!("drawn by paint_voice above"),
        MediaBox::Call => unreachable!("drawn by paint_call_log above"),
        MediaBox::Location(_) => unreachable!("drawn by paint_location above"),
        MediaBox::Document { pdf: file, thumb } => {
            let preview = Rect::from_min_size(rect.min, vec2(rect.width(), PREVIEW_HEIGHT));
            let card = Rect::from_min_max(pos2(rect.left(), preview.bottom()), rect.max);
            let info = file.as_ref().and_then(|f| pdf::info(ui.ctx(), f));
            if ui.is_rect_visible(preview) {
                ui.painter().rect_filled(preview, egui::CornerRadius { nw: R_MD, ne: R_MD, sw: 0, se: 0 }, Color32::WHITE);
                let ppp = ui.ctx().pixels_per_point();
                let page = file.as_ref().zip(info).and_then(|(f, i)| Some((pdf::page(ui.ctx(), f, 1, rect.width() * ppp)?, i.aspect)));
                let thumb = || {
                    let thumb = thumb.as_ref()?;
                    let (w, h) = image::image_dimensions(thumb).ok()?;
                    Some((thumb.clone(), h as f32 / w.max(1) as f32))
                };
                if let Some((picture, aspect)) = page.or_else(thumb) {
                    paint_page_top(ui, preview, &picture, aspect);
                }
            }
            let mut parts = Vec::new();
            if pdf::is_pdf(Path::new(media.name.as_deref().unwrap_or_default())) || file.is_some() {
                parts.push("PDF".to_owned());
            }
            if let Some(info) = info {
                parts.push(if info.pages == 1 { tr("1 page", "1 halaman").to_owned() } else { crate::trf!("{} pages", "{} halaman", info.pages) });
            }
            if let Some(size) = media.size {
                parts.push(human_size(size));
            }
            if state == MediaState::Unavailable {
                parts.push(action.to_owned());
            }
            paint_card(ui, p, card, m, media, &parts.join(" · "), state);
        }
    }
    let hint = match downloads.get(&m.id) {
        Some(Some(reason)) => crate::trf!("Download failed: {reason}", "Gagal mengunduh: {reason}"),
        _ => match state {
            MediaState::Open if matches!(shown, MediaBox::Document { pdf: Some(_), .. }) => tr("View PDF", "Lihat PDF").to_owned(),
            MediaState::Open => tr("Open with the default app", "Buka dengan aplikasi bawaan").to_owned(),
            MediaState::Download if direct => tr("Play without downloading", "Putar tanpa download").to_owned(),
            MediaState::Download | MediaState::Retry => tr("Download this file", "Unduh file ini").to_owned(),
            _ => action.to_owned(),
        },
    };
    // Stickers download by themselves once on screen, like in WhatsApp, and
    // photos too unless turned off (#167); videos and documents on a click.
    let photo = media.kind == "image" && matches!(shown, MediaBox::Picture(..)) && AUTO_PHOTOS.load(std::sync::atomic::Ordering::Relaxed);
    let auto = ((auto_stickers && matches!(shown, MediaBox::Sticker(None))) || photo) && state == MediaState::Download && ui.is_rect_visible(rect);
    if auto {
        return Some(MediaClick::Download(m.id.clone()));
    }
    let clickable = playing.is_some() || playable.is_some() || matches!(state, MediaState::Open | MediaState::Download | MediaState::Retry);
    let hint = match &playing {
        Some(s) if s.playing => tr("Pause", "Jeda").to_owned(),
        Some(_) => tr("Play", "Putar").to_owned(),
        None if playable.is_some() => tr("Play", "Putar").to_owned(),
        None => hint,
    };
    let response = response.on_hover_text(hint);
    let response = if clickable { response.on_hover_cursor(CursorIcon::PointingHand) } else { response };
    if !response.clicked() || !clickable {
        return None;
    }
    if playing.is_some() {
        movie::toggle(&m.id);
        return None;
    }
    if let Some(file) = &playable {
        movie::play(&m.id, file, movie::repaint_for(ui.ctx()));
        return None;
    }
    match (&media.file, shown) {
        (Some(_), MediaBox::Document { pdf: Some(file), .. }) => Some(MediaClick::OpenPdf(file.clone(), media_title(media))),
        // Every other file opens in the preview; a long video goes to the
        // system player, as its sound would not fit in memory.
        (Some(file), _) if media.kind == "video" && media.seconds.is_some_and(|s| s as f32 > movie::MAX_SECONDS) => {
            open_file(file);
            None
        }
        (Some(file), _) => Some(MediaClick::Preview(file.clone(), media_title(media))),
        (None, _) if direct => {
            set_pending(&m.id);
            Some(MediaClick::Stream(m.id.clone()))
        }
        (None, _) => Some(MediaClick::Download(m.id.clone())),
    }
}

/// An entry of the message context menu. To extend the menu add a variant,
/// a button in `message_menu` and a branch in `on_message_event` (or handle
/// it inline in `messages` when it needs no backend, like `Copy`).
enum MsgAction {
    Copy,
    Reply,
    Forward,
    Pin(PinLength),
    Unpin,
    /// Ask how to delete the message.
    Delete,
    /// Put the message's text in the composer to change it.
    Edit,
    /// Send a failed message again.
    Retry,
    /// Answer a group message in a private chat with its sender (#136).
    ReplyPrivately,
    /// Keep a copy of the downloaded photo, video or file (#167).
    Save,
    /// Show the downloaded file in its folder, without opening it (#220).
    ShowInFolder,
    /// React with this emoji, or (empty) take our reaction back (#212).
    React(String),
    /// Copy the part of the text that was selected when the menu opened (#11).
    CopySelection(String),
}

/// Keeps a text selection in a bubble through a right-click (#11). egui takes
/// a press of any mouse button on a selectable label as the start of a new
/// selection, so the selection as it was before the right button went down is
/// put back; and the selected text is kept for "Copy selection".
#[derive(Default)]
struct KeepSelection {
    /// egui's label selections at the end of the last pass without the right button.
    before: Option<egui::text_selection::LabelSelectionState>,
    /// The text selected last; empty once a left press or Escape may have changed it.
    selected: String,
}

impl egui::plugin::Plugin for KeepSelection {
    fn debug_name(&self) -> &'static str {
        "KeepSelection"
    }

    fn on_begin_pass(&mut self, ui: &mut Ui) {
        if ui.input(|i| i.pointer.primary_pressed() || i.key_pressed(egui::Key::Escape)) {
            self.selected.clear();
        }
    }

    fn on_end_pass(&mut self, ui: &mut Ui) {
        let right = ui.input(|i| {
            let b = egui::PointerButton::Secondary;
            i.pointer.button_pressed(b) || i.pointer.button_down(b) || i.pointer.button_released(b)
        });
        let labels = ui.ctx().plugin::<egui::text_selection::LabelSelectionState>();
        let mut labels = labels.lock();
        if !right {
            self.before = labels.has_selection().then(|| labels.clone());
        } else if let Some(before) = self.before.as_ref().filter(|_| !self.selected.is_empty()) {
            *labels = before.clone();
        }
    }

    fn output_hook(&mut self, _ctx: &egui::Context, output: &mut egui::FullOutput) {
        for command in &output.platform_output.commands {
            if let egui::OutputCommand::TextSelectionSettled(text) = command {
                self.selected = text.clone();
            }
        }
    }
}

/// The text selected in the bubbles, if any is (#11).
fn kept_selection(ctx: &egui::Context) -> Option<String> {
    let keep = ctx.plugin_opt::<KeepSelection>()?;
    let text = keep.lock().selected.clone();
    (!text.is_empty()).then_some(text)
}

/// Where the selection in a bubble waits for its menu (#11).
fn menu_selection_id(msg_id: &str) -> egui::Id {
    egui::Id::unique("menu_selection").with(msg_id)
}

/// What can be done with a group member from their message (#136).
enum MemberAction {
    Message,
    Call { video: bool },
    Info,
}

/// What the user did on a message in the open chat.
enum MsgEvent {
    Media(MediaClick),
    /// A context menu action on the message with this id.
    Menu(MsgAction, String),
    /// A group member's face or name was used (#136): their JID.
    Member(MemberAction, String),
    /// A phone number in a message was clicked (#162): digits with the
    /// country code.
    Phone(String),
}

/// How long WhatsApp lets a sender edit a message.
const EDIT_SECS: i64 = 15 * 60;

/// Our own sent text message, recent enough for WhatsApp to take an edit.
fn editable(m: &ChatMsg) -> bool {
    m.from_me
        && !m.deleted
        && m.media.is_none()
        && !m.id.starts_with("local-")
        && !matches!(m.status, Delivery::Queued | Delivery::Failed(_))
        && !m.text.trim().is_empty()
        && time::now() - m.ts < EDIT_SECS
}

/// How long WhatsApp lets a sender delete a message for everyone (about two
/// and a half days).
const DELETE_FOR_EVERYONE_SECS: i64 = 60 * 3600;

/// A message the user asked to delete; `everyone` when that is still allowed.
pub struct DeleteAsk {
    session: String,
    chat: String,
    msg_id: String,
    everyone: bool,
}

/// `628527…` as "+62 852-7199-5583" (Indonesia) or "+<digits>" (#162);
/// masked like any number while anti-peek hides numbers.
fn phone_display(number: &str) -> String {
    if crate::ui::privacy::hide_names() {
        return super::short_jid(&format!("{number}@s.whatsapp.net"));
    }
    match number.strip_prefix("62") {
        Some(rest) if rest.len() >= 9 => format!("+62 {}-{}-{}", &rest[..3], &rest[3..7], &rest[7..]),
        _ => format!("+{number}"),
    }
}

/// The empty chat of a number opened from the number dialog that has no chat
/// yet (#162), while it is the open chat and until a message records it.
fn fresh_chat(state: &State, session: &str, chats: &[Chat]) -> Option<Chat> {
    let (id, jid) = state.fresh_chat.as_ref()?;
    let open = id == session && state.inbox_session.as_deref() == Some(session) && state.chat_selected.as_ref() == Some(jid);
    (open && !chats.iter().any(|c| &c.jid == jid)).then(|| Chat {
        jid: jid.clone(),
        unread: 0,
        messages: Vec::new(),
        done_at: None,
        archived: false,
        pins: Vec::new(),
        muted_until: None,
        pinned_at: None,
    })
}

/// A phone number clicked in a message (#162): whether it uses WhatsApp,
/// then "Chat on WhatsApp" (on the same linked number) or "Copy number".
fn number_dialog(ctx: &egui::Context, state: &mut State, session: &SessionView) {
    let Some((id, number)) = state.number_ask.clone().filter(|(id, _)| *id == session.id) else { return };
    let p = theme::palette(ctx);
    let check = state.number_checks.get(&crate::backend::Typing::key(&id, &number)).cloned();
    let (mut close, mut open) = (false, None);
    let modal = egui::Modal::new(egui::Id::unique("phone_number"))
        .frame(egui::Frame::NONE.fill(p.panel).stroke(Stroke::new(1.0, p.border_strong)).corner_radius(R_LG).inner_margin(egui::Margin::same(24)))
        .show(ctx, |ui| {
            ui.set_width(360.0);
            ui.spacing_mut().item_spacing.y = 12.0;
            ui.label(rich(&phone_display(&number), 18.0, Weight::SemiBold, p.text));
            let (text, color) = match &check {
                None | Some(crate::backend::NumberCheck::Checking) => (tr("Checking WhatsApp…", "Memeriksa WhatsApp…").to_owned(), p.muted),
                Some(crate::backend::NumberCheck::OnWhatsApp(_)) => (crate::trf!("On WhatsApp · chat from {}", "Ada di WhatsApp · chat dari {}", super::devices::chip_label(session)), p.accent_text),
                Some(crate::backend::NumberCheck::Not) => (tr("This number is not on WhatsApp.", "Nomor ini tidak memakai WhatsApp.").to_owned(), p.muted),
                Some(crate::backend::NumberCheck::Failed(why)) => (crate::trf!("Could not check: {why}", "Tidak bisa diperiksa: {why}"), p.red_text),
            };
            ui.add(egui::Label::new(rich(&text, 13.0, Weight::Regular, color)).wrap());
            if matches!(check, None | Some(crate::backend::NumberCheck::Checking)) {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let jid = match &check {
                    Some(crate::backend::NumberCheck::OnWhatsApp(jid)) => Some(jid.clone()),
                    _ => None,
                };
                let chat = ui.add_enabled_ui(jid.is_some(), |ui| widgets::button(ui, Some("message-circle"), tr("Chat on WhatsApp", "Chat di WhatsApp"), Kind::Primary)).inner;
                if chat.clicked() {
                    open = jid;
                }
                if widgets::button(ui, Some("copy"), tr("Copy number", "Salin nomor"), Kind::Secondary).clicked() {
                    ui.ctx().copy_text(format!("+{number}"));
                    close = true;
                }
                if widgets::button(ui, None, tr("Close", "Tutup"), Kind::Secondary).clicked() {
                    close = true;
                }
            });
        });
    if let Some(jid) = open {
        let existing = session.book.chats.iter().find(|c| c.jid == jid);
        if existing.is_none() {
            state.fresh_chat = Some((session.id.clone(), jid.clone()));
        }
        // The text a "Chat on WhatsApp" link suggests waits in the box (#193).
        if let Some(text) = state.number_text.take() {
            let key = (session.id.clone(), jid.clone());
            if state.composer_for.as_ref() == Some(&key) {
                state.composer = text;
            } else {
                state.drafts.insert(key, text);
            }
        }
        open_chat(state, &session.id, &jid, existing);
        close = true;
    }
    if close || modal.should_close() {
        state.number_ask = None;
        state.number_text = None;
    }
}

/// "Delete message?": for everyone (our own recent messages), for me, or not.
fn delete_dialog(ctx: &egui::Context, state: &mut State, commands: &mut Vec<Command>) {
    let Some(ask) = state.delete_ask.as_ref() else { return };
    let p = theme::palette(ctx);
    let mut answer: Option<Option<bool>> = None;
    let modal = egui::Modal::new(egui::Id::unique("delete_message"))
        .frame(
            egui::Frame::NONE
                .fill(p.panel)
                .stroke(Stroke::new(1.0, p.border_strong))
                .corner_radius(R_LG)
                .inner_margin(egui::Margin::same(24)),
        )
        .show(ctx, |ui| {
            ui.set_width(380.0);
            ui.spacing_mut().item_spacing.y = 12.0;
            ui.label(rich(tr("Delete message?", "Hapus pesan?"), 16.0, Weight::SemiBold, p.text));
            let text = if ask.everyone {
                tr(
                    "Delete for everyone removes it on both sides and leaves \"You deleted this message\". Delete for me removes it only from your devices.",
                    "Hapus untuk semua orang menghapusnya di kedua sisi dan menyisakan \"Anda menghapus pesan ini\". Hapus untuk saya hanya menghapusnya dari perangkat Anda.",
                )
            } else {
                tr("It is removed only from your devices. The other person still sees it.", "Pesan hanya dihapus dari perangkat Anda. Lawan bicara tetap melihatnya.")
            };
            ui.add(egui::Label::new(rich(text, 13.0, Weight::Regular, p.text_2)).wrap());
            ui.add_space(4.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::button(ui, None, tr("Cancel", "Batal"), Kind::Secondary).clicked() {
                    answer = Some(None);
                }
                let (me_kind, me_icon) = if ask.everyone { (Kind::Secondary, None) } else { (Kind::Primary, Some("trash")) };
                if widgets::button(ui, me_icon, tr("Delete for me", "Hapus untuk saya"), me_kind).clicked() {
                    answer = Some(Some(false));
                }
                if ask.everyone && widgets::button(ui, Some("trash"), tr("Delete for everyone", "Hapus untuk semua"), Kind::Primary).clicked() {
                    answer = Some(Some(true));
                }
            });
        });
    if answer.is_none() && modal.should_close() {
        answer = Some(None);
    }
    let Some(answer) = answer else { return };
    let ask = state.delete_ask.take().expect("checked above");
    if let Some(everyone) = answer {
        commands.push(Command::DeleteMessage { id: ask.session, chat: ask.chat, msg_id: ask.msg_id, everyone });
    }
}

/// A round ⋯ just outside a bubble (left of ours, right of theirs), shown
/// while the pointer is on the bubble or its menu is open; its response
/// anchors the message menu (#3).
fn more_button(ui: &Ui, p: &Palette, bubble: Rect, m: &ChatMsg) -> Option<egui::Response> {
    let id = ui.scope_id().with(("msg_more", &m.id));
    let open = egui::Popup::is_id_open(ui.ctx(), id.with("popup"));
    let side = if m.from_me { -1.0 } else { 1.0 };
    let center = pos2(if m.from_me { bubble.left() - 18.0 } else { bubble.right() + 18.0 }, bubble.top() + 16.0);
    let button = Rect::from_center_size(center, vec2(28.0, 28.0));
    // The hover zone reaches the button, so moving onto it keeps it there.
    let zone = Rect::from_min_max(
        pos2(bubble.left().min(bubble.left() + side * 36.0), bubble.top()),
        pos2(bubble.right().max(bubble.right() + side * 36.0), bubble.bottom()),
    );
    if !open && !ui.rect_contains_pointer(zone) {
        return None;
    }
    let response = ui.interact(button, id, Sense::click());
    let fill = if response.hovered() || open { p.raised } else { p.panel };
    ui.painter().circle(center, 14.0, fill, Stroke::new(1.0, p.border));
    icons::paint(ui, button, "ellipsis", 15.0, p.text_2);
    Some(response.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(tr("Message actions", "Aksi pesan")))
}

/// A group member's face and name in their bubble open what can be done with
/// them (#136): message them, call them, or see their details.
fn member_menu(ui: &Ui, face: Rect, name: Rect, msg_id: &str, label: &str) -> Option<MemberAction> {
    let face = ui.interact(face, ui.scope_id().with(("member_face", msg_id)), Sense::click());
    let name = ui.interact(name, ui.scope_id().with(("member_name", msg_id)), Sense::click());
    let hint = crate::trf!("Message or call {label}", "Kirim pesan atau telepon {label}");
    let who = face.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(&hint) | name.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(&hint);
    let mut picked = None;
    egui::Popup::menu(&who).show(|ui| {
        ui.set_min_width(200.0);
        if ui.button(crate::trf!("Message {label}", "Kirim pesan ke {label}")).clicked() {
            picked = Some(MemberAction::Message);
        }
        if ui.button(tr("Voice call", "Panggilan suara")).clicked() {
            picked = Some(MemberAction::Call { video: false });
        }
        if ui.button(tr("Video call", "Panggilan video")).clicked() {
            picked = Some(MemberAction::Call { video: true });
        }
        if ui.button(tr("Contact info", "Info kontak")).clicked() {
            picked = Some(MemberAction::Info);
        }
    });
    picked
}

/// A group's mark on its avatar (#136): a small round badge with the `users`
/// icon at the bottom right, so a group with a logo does not pass for a contact.
fn group_badge(ui: &Ui, p: &Palette, avatar: Rect) {
    let r = (avatar.width() * 0.22).clamp(7.0, 10.0);
    let center = avatar.right_bottom() - vec2(r * 0.6, r * 0.6);
    ui.painter().circle(center, r, p.panel, Stroke::new(1.0, p.border));
    icons::paint(ui, Rect::from_center_size(center, vec2(r * 1.25, r * 1.25)), "users", r * 1.25, p.text_2);
}

/// "Group · 12 members" once the group's members are known, else "Group" (#136).
fn group_label(state: &State, session: &str, chat: &Chat) -> String {
    let key = crate::backend::Typing::key(session, &chat.jid);
    let count = state
        .groups_now
        .get(&key)
        .map(|g| g.members.len())
        .filter(|n| *n > 0)
        .or_else(|| state.members_now.get(&key).map(Vec::len).filter(|n| *n > 0));
    match count {
        Some(n) => crate::trf!("Group · {n} members", "Grup · {n} anggota"),
        None => tr("Group", "Grup").to_owned(),
    }
}

/// Searching the open chat's messages (#143): what is searched and which
/// match is shown (0 = the newest).
pub struct MsgSearch {
    session: String,
    chat: String,
    query: String,
    at: usize,
    /// The match last scrolled to, so each one is jumped to once.
    shown: Option<String>,
    focus: bool,
}

/// The marker behind matching words while a search is open.
const SEARCH_HIT: Color32 = Color32::from_rgba_premultiplied(110, 92, 0, 110);

/// Opens the search for this chat, or closes it when it is open (#143).
fn toggle_msg_search(state: &mut State, session: &str, chat: &str) {
    let open_here = state.msg_search.as_ref().is_some_and(|s| s.session == session && s.chat == chat);
    state.msg_search = (!open_here).then(|| MsgSearch { session: session.to_owned(), chat: chat.to_owned(), query: String::new(), at: 0, shown: None, focus: true });
}

/// The search of this chat, trimmed, while it has text.
fn search_query(state: &State, session: &str, chat: &str) -> Option<String> {
    state
        .msg_search
        .as_ref()
        .filter(|s| s.session == session && s.chat == chat)
        .map(|s| s.query.trim().to_owned())
        .filter(|q| !q.is_empty())
}

/// Where a click on a quote box asked the drawn thread to start, so the
/// quoted message is drawn even when it is older than the usual window.
fn quote_window_id(chat: &str) -> egui::Id {
    egui::Id::unique("quote_jump_window").with(chat)
}

/// Where in `chat` the message `quote` points at is, for a click on the quote
/// box. `None` for a status, and for a message that is not in this chat (gone
/// from the history, not loaded yet, or a private reply to a group message).
fn quoted_index(book: &Book, chat: &Chat, quote: &crate::backend::store::Quote) -> Option<usize> {
    if quote.status {
        return None;
    }
    // A reply queued before its target was sent still names the local id.
    let real = book.aliases.get(&quote.id).unwrap_or(&quote.id);
    chat.messages.iter().position(|m| m.id == *real || m.id == quote.id)
}

fn search_window_id(chat: &str) -> egui::Id {
    egui::Id::unique("msg_search_window").with(chat)
}

/// Byte ranges of `text` that match `query`, ignoring case, not overlapping.
fn match_ranges(text: &str, query: &str) -> Vec<std::ops::Range<usize>> {
    let lower = |c: char| c.to_lowercase().next().unwrap_or(c);
    let wanted: Vec<char> = query.trim().chars().map(lower).collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut found = Vec::new();
    let mut i = 0;
    while i + wanted.len() <= chars.len() {
        if chars[i..i + wanted.len()].iter().zip(&wanted).all(|((_, c), w)| lower(*c) == *w) {
            let end = chars.get(i + wanted.len()).map_or(text.len(), |(at, _)| *at);
            found.push(chars[i].0..end);
            i += wanted.len();
        } else {
            i += 1;
        }
    }
    found
}

/// Messages of `chat` whose text matches `query`, newest first: their index
/// in the chat and id.
fn search_hits(chat: &Chat, query: &str) -> Vec<(usize, String)> {
    if query.trim().is_empty() {
        return Vec::new();
    }
    chat.messages
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, m)| !m.deleted && !match_ranges(&caption(m), query).is_empty())
        .map(|(i, m)| (i, m.id.clone()))
        .collect()
}

/// Marks the parts of `job` that match `query` with `color` behind them.
fn highlight(job: &mut egui::text::LayoutJob, query: &str, color: Color32) {
    let hits = match_ranges(&job.text, query);
    if hits.is_empty() {
        return;
    }
    let mut sections = Vec::with_capacity(job.sections.len() + hits.len() * 2);
    for section in job.sections.drain(..) {
        let range = section.byte_range.start.0..section.byte_range.end.0;
        let mut cuts: Vec<usize> = hits.iter().flat_map(|h| [h.start, h.end]).filter(|b| *b > range.start && *b < range.end).collect();
        cuts.sort_unstable();
        cuts.dedup();
        cuts.push(range.end);
        let mut from = range.start;
        for to in cuts {
            let mut format = section.format.clone();
            if hits.iter().any(|h| h.start <= from && to <= h.end) {
                format.background = color;
            }
            let leading_space = if from == range.start { section.leading_space } else { 0.0 };
            sections.push(egui::text::LayoutSection { leading_space, byte_range: egui::text::ByteIndex(from)..egui::text::ByteIndex(to), format });
            from = to;
        }
    }
    job.sections = sections;
}

/// The search bar over the thread (#143): the query, "3 of 12", older and
/// newer match, and close. Each match is scrolled to and flashed. True when
/// "Load older messages" was asked for.
fn msg_search_bar(ui: &mut Ui, p: &Palette, state: &mut State, session: &SessionView, chat: &Chat) -> bool {
    // Ctrl+F searches the open chat.
    if ui.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::F))) && state.msg_search.as_ref().is_none_or(|s| s.chat != chat.jid || s.session != session.id) {
        toggle_msg_search(state, &session.id, &chat.jid);
    }
    // A search of another chat ends when this one is shown.
    if state.msg_search.as_ref().is_some_and(|s| s.session != session.id || s.chat != chat.jid) {
        state.msg_search = None;
    }
    let Some(search) = state.msg_search.as_mut() else {
        return false;
    };
    let hits = search_hits(chat, &search.query);
    search.at = search.at.min(hits.len().saturating_sub(1));
    let (mut older, mut step_key, mut step_button) = (false, 0i32, 0i32);
    let (mut close_key, mut close_button) = (false, false);
    let at = search.at;
    let count = match (search.query.trim().is_empty(), hits.len()) {
        (true, _) => String::new(),
        (false, 0) => tr("No matches", "Tidak ditemukan").to_owned(),
        (false, n) => crate::trf!("{} of {n}", "{} dari {n}", at + 1),
    };
    ui.add_space(8.0);
    Frame::NONE
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.border_strong))
        .corner_radius(R_MD)
        .inner_margin(Margin::symmetric(10, 4))
        .show(ui, |ui| {
            widgets::row(
                ui,
                30.0,
                |ui| {
                    icons::show(ui, "search", 15.0, p.muted);
                    let field = ui.add(
                        egui::TextEdit::singleline(&mut search.query)
                            .frame(Frame::NONE)
                            .hint_text(rich(tr("Search in this chat", "Cari di chat ini"), 13.0, Weight::Regular, p.muted))
                            .font(fonts::ui(13.0, Weight::Regular))
                            .desired_width(ui.available_width()),
                    );
                    if std::mem::take(&mut search.focus) {
                        field.request_focus();
                    }
                    if field.changed() {
                        search.at = 0;
                        search.shown = None;
                    }
                    // Enter: the next older match; Shift+Enter: the newer one; Esc: close.
                    if field.lost_focus() {
                        if ui.input(|i| i.key_pressed(Key::Enter)) {
                            step_key = if ui.input(|i| i.modifiers.shift) { -1 } else { 1 };
                            field.request_focus();
                        } else if ui.input(|i| i.key_pressed(Key::Escape)) {
                            close_key = true;
                        }
                    }
                },
                |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    close_button = widgets::icon_button(ui, "x", 26.0, false).on_hover_text(tr("Close search (Esc)", "Tutup pencarian (Esc)")).clicked();
                    let newer = ui.add_enabled_ui(at > 0, |ui| widgets::icon_button(ui, "chevron-down", 26.0, false)).inner;
                    if newer.on_hover_text(tr("Newer match (Shift+Enter)", "Hasil lebih baru (Shift+Enter)")).clicked() {
                        step_button = -1;
                    }
                    let older_hit = ui.add_enabled_ui(at + 1 < hits.len(), |ui| widgets::icon_button(ui, "chevron-up", 26.0, false)).inner;
                    if older_hit.on_hover_text(tr("Older match (Enter)", "Hasil lebih lama (Enter)")).clicked() {
                        step_button = 1;
                    }
                    ui.label(rich(&count, 12.0, Weight::Medium, p.muted));
                },
            );
        });
    let (close, step) = (close_key || close_button, step_key + step_button);
    if step > 0 && search.at + 1 < hits.len() {
        search.at += 1;
    } else if step < 0 && search.at > 0 {
        search.at -= 1;
    }
    // Scrolls to the match shown, once; an old one widens the drawn thread.
    if let Some((index, id)) = hits.get(search.at) {
        if search.shown.as_deref() != Some(id.as_str()) {
            ui.data_mut(|d| {
                d.insert_temp(search_window_id(&chat.jid), *index);
                d.insert_temp(jump_id(), id.clone());
            });
            search.shown = Some(id.clone());
        }
    }
    // Past the oldest match, the phone may still have older messages.
    let at_end = !search.query.trim().is_empty() && (hits.is_empty() || search.at + 1 == hits.len());
    if at_end && session.status == Status::Connected {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(rich(tr("Older messages may still be on the phone.", "Pesan yang lebih lama mungkin masih ada di HP."), 12.0, Weight::Regular, p.muted));
            older = ui.link(rich(tr("Load older messages", "Muat pesan lama"), 12.0, Weight::Medium, p.accent_text)).clicked();
        });
    }
    if close {
        state.msg_search = None;
        ui.data_mut(|d| d.remove_temp::<usize>(search_window_id(&chat.jid)));
    }
    older
}

/// Room under a failed bubble for its "Not sent · Retry" line.
const FAILED_FOOT: f32 = 22.0;
/// Room under a bubble for its reactions pill, which also overlaps its
/// bottom edge (#212).
const REACTION_FOOT: f32 = 20.0;
const REACTION_OVERLAP: f32 = 6.0;

/// "Not sent · Retry" under a failed bubble, its right edge at `right_top`
/// (Pego `Status pesan keluar` · Gagal). True when it was clicked.
fn retry_link(ui: &Ui, p: &Palette, right_top: egui::Pos2, msg_id: &str, why: &str) -> bool {
    let color = p.red_text;
    let label = ui.painter().layout_no_wrap(format!("{} · {}", tr("Not sent", "Gagal terkirim"), tr("Retry", "Coba lagi")), fonts::ui(12.0, Weight::Medium), color);
    let width = label.size().x + 20.0;
    let rect = Rect::from_min_size(pos2(right_top.x - width, right_top.y), vec2(width, 18.0));
    let response = ui.interact(rect, ui.scope_id().with(("retry", msg_id)), Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(why);
    icons::paint(ui, Rect::from_min_size(rect.min + vec2(0.0, 2.0), vec2(14.0, 14.0)), "circle-alert", 14.0, color);
    let at = pos2(rect.left() + 20.0, rect.center().y - label.size().y / 2.0);
    if response.hovered() {
        let underline = at.y + label.size().y;
        ui.painter().hline(at.x..=at.x + label.size().x, underline, Stroke::new(1.0, color));
    }
    ui.painter().galley(at, label, color);
    response.clicked()
}

/// The chat's photos that are here to show, oldest first, each with its
/// title: what the preview's arrow keys go through (#184).
fn photo_album(chat: &Chat) -> Vec<(PathBuf, String)> {
    chat.messages
        .iter()
        .filter(|m| !m.deleted)
        .filter_map(|m| m.media.as_ref())
        .filter(|media| media.kind == "image")
        .filter_map(|media| Some((media.file.clone()?, media_title(media))))
        .filter(|(file, _)| crate::ui::movie_view::look_of(file) == crate::ui::movie_view::Look::Photo)
        .collect()
}

/// Turns a message event into commands or UI state; shared by the wide and
/// compact layouts.
fn on_message_event(event: MsgEvent, state: &mut State, session: &SessionView, chat: &Chat, commands: &mut Vec<Command>) {
    match event {
        MsgEvent::Media(MediaClick::Download(msg_id)) => commands.push(Command::Download { id: session.id.clone(), msg_id }),
        MsgEvent::Media(MediaClick::Stream(msg_id)) => commands.push(Command::Stream { id: session.id.clone(), msg_id }),
        MsgEvent::Media(MediaClick::OpenPdf(file, title)) => state.pdf_view = Some(pdf::Viewer::new(file, title)),
        MsgEvent::Media(MediaClick::Preview(file, title)) => {
            // A photo opens with the chat's other photos an arrow key away (#184).
            let album = photo_album(chat);
            let at = album.iter().position(|(f, _)| *f == file);
            state.video_view = Some(match at.and_then(|at| crate::ui::movie_view::Viewer::in_album(album, at)) {
                Some(viewer) => viewer,
                None => crate::ui::movie_view::Viewer::new(file, title),
            });
        }
        MsgEvent::Phone(number) => {
            commands.push(Command::CheckNumber { id: session.id.clone(), number: number.clone() });
            state.number_ask = Some((session.id.clone(), number));
        }
        MsgEvent::Media(MediaClick::Call(video)) => {
            if state.call_now.is_none() && !chat.is_group() {
                commands.push(Command::PlaceCall { id: session.id.clone(), chat: chat.jid.clone(), video });
            }
        }
        // Handled inline where the menu is shown.
        MsgEvent::Menu(MsgAction::Copy | MsgAction::CopySelection(_), _) => {}
        MsgEvent::Menu(MsgAction::Forward, msg_id) => {
            let ready = |m: &&ChatMsg| m.forwardable() || m.forwardable_media() == Some(true);
            if let Some(m) = chat.messages.iter().find(|m| m.id == msg_id).filter(ready) {
                // The dialog previews the caption, else the file's name.
                let preview = Some(caption(m)).filter(|c| !c.is_empty()).or_else(|| m.media.as_ref().map(media_title)).unwrap_or_default();
                state.forward = Some(forward::Dialog::new(session.id.clone(), preview, m.id.clone()));
            }
        }
        MsgEvent::Menu(MsgAction::Reply, msg_id) => {
            let Some(m) = chat.messages.iter().find(|m| m.id == msg_id) else { return };
            let author = if m.from_me { tr("You", "Anda").to_owned() } else { super::sender_label(&session.book, &m.sender) };
            let snippet = m.text.split_whitespace().collect::<Vec<_>>().join(" ");
            state.reply = Some(ReplyTarget { session: session.id.clone(), chat: chat.jid.clone(), id: m.id.clone(), author, snippet });
            // Straight to typing the reply (#59).
            state.focus_composer = true;
        }
        MsgEvent::Menu(MsgAction::Pin(length), msg_id) => {
            commands.push(Command::Pin { id: session.id.clone(), chat: chat.jid.clone(), msg_id, pinned: true, length });
        }
        MsgEvent::Menu(MsgAction::React(emoji), msg_id) => {
            commands.push(Command::React { id: session.id.clone(), chat: chat.jid.clone(), msg_id, emoji });
        }
        MsgEvent::Menu(MsgAction::Unpin, msg_id) => {
            commands.push(Command::Pin { id: session.id.clone(), chat: chat.jid.clone(), msg_id, pinned: false, length: PinLength::Days7 });
        }
        MsgEvent::Menu(MsgAction::Edit, msg_id) => {
            let Some(m) = chat.messages.iter().find(|m| m.id == msg_id).filter(|m| editable(m)) else { return };
            state.reply = None;
            state.composer = m.text.clone();
            let snippet = m.text.split_whitespace().collect::<Vec<_>>().join(" ");
            state.editing = Some(ReplyTarget { session: session.id.clone(), chat: chat.jid.clone(), id: m.id.clone(), author: String::new(), snippet });
            state.focus_composer = true;
        }
        MsgEvent::Menu(MsgAction::Delete, msg_id) => {
            let Some(m) = chat.messages.iter().find(|m| m.id == msg_id) else { return };
            // WhatsApp takes back only our own sent messages, and only for a while.
            let age = time::now() - m.ts;
            let everyone = m.from_me && !m.id.starts_with("local-") && age < DELETE_FOR_EVERYONE_SECS;
            state.delete_ask = Some(DeleteAsk { session: session.id.clone(), chat: chat.jid.clone(), msg_id, everyone });
        }
        MsgEvent::Menu(MsgAction::Retry, msg_id) => commands.push(Command::Retry { id: session.id.clone(), msg_id }),
        MsgEvent::Menu(MsgAction::ShowInFolder, msg_id) => {
            if let Some(file) = chat.messages.iter().find(|m| m.id == msg_id).and_then(|m| m.media.as_ref()?.file.clone()) {
                crate::platform::show_in_folder(file);
            }
        }
        MsgEvent::Menu(MsgAction::Save, msg_id) => {
            let Some(media) = chat.messages.iter().find(|m| m.id == msg_id).and_then(|m| m.media.as_ref()) else { return };
            if let Some(file) = media.file.clone().or_else(|| streamed(&msg_id)) {
                let name = media.name.clone().or_else(|| file.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_else(|| "warust".to_owned());
                crate::platform::save_copy(file, name);
            }
        }
        // The sender's own chat on the same number, with the group message in
        // the reply bar; the quote keeps pointing at the group (#136).
        MsgEvent::Menu(MsgAction::ReplyPrivately, msg_id) => {
            let Some(m) = chat.messages.iter().find(|m| m.id == msg_id && !m.from_me) else { return };
            let private = session.book.normalize(&m.sender);
            let author = super::sender_label(&session.book, &m.sender);
            let snippet = m.text.split_whitespace().collect::<Vec<_>>().join(" ");
            let existing = session.book.chats.iter().find(|c| c.jid == private);
            open_chat(state, &session.id, &private, existing);
            state.reply = Some(ReplyTarget { session: session.id.clone(), chat: private, id: m.id.clone(), author, snippet });
        }
        MsgEvent::Member(action, jid) => {
            let jid = session.book.normalize(&jid);
            match action {
                MemberAction::Message => {
                    let existing = session.book.chats.iter().find(|c| c.jid == jid);
                    open_chat(state, &session.id, &jid, existing);
                }
                MemberAction::Call { video } => {
                    if state.call_now.is_none() {
                        commands.push(Command::PlaceCall { id: session.id.clone(), chat: jid, video });
                    }
                }
                MemberAction::Info => {
                    let existing = session.book.chats.iter().find(|c| c.jid == jid);
                    open_chat(state, &session.id, &jid, existing);
                    state.contact_panel = true;
                    state.contact_page = true;
                }
            }
        }
    }
}

/// The text to send: the new text of the message being edited, a quoted reply
/// when "Balas" is active in this chat, or a plain message.
fn text_command(state: &mut State, id: String, chat: String, text: String, mentions: Vec<String>) -> Command {
    if let Some(editing) = state.editing.take_if(|e| e.chat == chat && e.session == id) {
        return Command::EditMessage { id, chat, msg_id: editing.id, text };
    }
    match state.reply.take_if(|r| r.chat == chat && r.session == id) {
        Some(reply) => Command::Reply { id, chat, text, reply_to: reply.id, mentions },
        None => Command::Send { id, chat, text, mentions },
    }
}

/// "Membalas <nama>: <cuplikan>" above the composer; x or Esc cancels. A reply
/// started in another chat is dropped.
fn reply_bar(ui: &mut Ui, p: &Palette, state: &mut State, session: &str, chat: &str) {
    if state.reply.as_ref().is_some_and(|r| r.chat != chat || r.session != session) {
        state.reply = None;
    }
    if state.editing.as_ref().is_some_and(|e| e.chat != chat || e.session != session) {
        state.editing = None;
    }
    if edit_bar(ui, p, state) {
        return;
    }
    let Some(reply) = &state.reply else { return };
    let mut cancel = ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
    let snippet: String = reply.snippet.chars().take(120).collect();
    Frame::NONE
        .fill(p.raised)
        .corner_radius(R_MD)
        .inner_margin(Margin { left: 10, right: 4, top: 4, bottom: 4 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                icons::show(ui, "message-circle", 16.0, p.text_2);
                let label = crate::trf!("Replying to {}: {snippet}", "Membalas {}: {snippet}", reply.author);
                ui.add(egui::Label::new(rich(&label, 13.0, Weight::Regular, p.text_2)).truncate());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    cancel |= widgets::icon_button(ui, "x", 24.0, false).on_hover_text(tr("Cancel reply (Esc)", "Batalkan balasan (Esc)")).clicked();
                });
            });
        });
    ui.add_space(6.0);
    if cancel {
        state.reply = None;
    }
}

/// "Editing message: <old text>" above the composer; x or Esc cancels and
/// empties the composer. True when the bar is shown.
fn edit_bar(ui: &mut Ui, p: &Palette, state: &mut State) -> bool {
    let Some(editing) = &state.editing else { return false };
    let mut cancel = ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
    let snippet: String = editing.snippet.chars().take(120).collect();
    Frame::NONE
        .fill(p.raised)
        .corner_radius(R_MD)
        .inner_margin(Margin { left: 10, right: 4, top: 4, bottom: 4 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                icons::show(ui, "pencil", 16.0, p.accent_text);
                let label = crate::trf!("Editing message: {snippet}", "Mengedit pesan: {snippet}");
                ui.add(egui::Label::new(rich(&label, 13.0, Weight::Regular, p.text_2)).truncate());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    cancel |= widgets::icon_button(ui, "x", 24.0, false).on_hover_text(tr("Cancel editing (Esc)", "Batalkan edit (Esc)")).clicked();
                });
            });
        });
    ui.add_space(6.0);
    if cancel {
        state.editing = None;
        state.composer.clear();
    }
    true
}

/// Where a click on the pinned bar asks `messages` to scroll to (temp memory,
/// so the bar and the list need no shared state).
fn jump_id() -> egui::Id {
    egui::Id::unique("pin_jump")
}

/// The bar above the messages: the latest pin that has not lapsed, with the
/// number of pins. A click scrolls to the message and flashes it.
fn pinned_bar(ui: &mut Ui, p: &Palette, chat: &Chat) {
    let pins = chat.active_pins(time::now());
    let Some((latest, m)) = pins.iter().rev().find_map(|pin| chat.messages.iter().find(|m| m.id == pin.id).map(|m| (*pin, m))) else {
        return;
    };
    let mut label = caption(m);
    if label.is_empty() {
        label = m.media.as_ref().map(media_title).unwrap_or_default();
    }
    let label = label.replace('\n', " ");
    ui.add_space(8.0);
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(tr("Open the pinned message", "Buka pesan yang disematkan"));
    ui.painter().rect(rect, R_MD, p.raised, Stroke::new(1.0, p.border), StrokeKind::Inside);
    icons::paint(ui, Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), vec2(14.0, 14.0)), "pin", 14.0, p.primary);
    let count = if pins.len() > 1 { crate::trf!("{} pins", "{} sematan", pins.len()) } else { String::new() };
    let right = if count.is_empty() { 0.0 } else { ui.painter().layout_no_wrap(count.clone(), fonts::ui(11.0, Weight::Medium), p.muted).size().x + 12.0 };
    let text = Rect::from_min_max(pos2(rect.left() + 34.0, rect.top()), pos2(rect.right() - 12.0 - right, rect.bottom()));
    widgets::paint_text(ui, text, &label, fonts::ui(13.0, Weight::Regular), p.text, Align::Min);
    if !count.is_empty() {
        let tag = Rect::from_min_max(pos2(rect.right() - right, rect.top()), pos2(rect.right() - 12.0, rect.bottom()));
        widgets::paint_text(ui, tag, &count, fonts::ui(11.0, Weight::Medium), p.muted, Align::Max);
    }
    if response.clicked() {
        ui.data_mut(|d| d.insert_temp(jump_id(), latest.id.clone()));
        ui.ctx().request_repaint();
    }
    ui.add_space(4.0);
}

/// The emoji offered first for a reaction, as on WhatsApp.
const QUICK_REACTIONS: [&str; 6] = ["👍", "❤️", "😂", "😮", "😢", "🙏"];
/// More emoji behind "+" in the reactions row.
const MORE_REACTIONS: &str = "😀 😁 🤣 😊 😍 🥰 😘 😎 🤩 🥳 🤔 🤗 🤭 😅 😬 🙄 😴 🥺 😭 😡 🤯 😱 🤝 👏 🙌 👌 ✌️ 🤞 💪 👀 🔥 ✨ 🎉 💯 ✅ ❌ 💔 💙 💚 🌹";

/// The reactions row at the top of the message menu (#212): the quick emoji
/// and "+" for more; picking the emoji we reacted with takes it back.
fn reaction_row(ui: &mut Ui, m: &ChatMsg) -> Option<MsgAction> {
    let p = theme::palette(ui.ctx());
    let ours = m.shown_reactions().find(|r| r.from_me).map(|r| r.emoji.clone());
    let mut picked: Option<String> = None;
    let mut cell = |ui: &mut Ui, e: &str, size: f32| {
        let (rect, response) = ui.allocate_exact_size(vec2(size, size), Sense::click());
        let chosen = ours.as_deref() == Some(e);
        if chosen || response.hovered() {
            ui.painter().rect_filled(rect, size / 2.0, if chosen { p.selected } else { p.raised });
        }
        widgets::paint_text(ui, rect, e, fonts::ui(size * 0.62, Weight::Regular), p.text, Align::Center);
        if response.on_hover_cursor(CursorIcon::PointingHand).clicked() {
            picked = Some(if chosen { String::new() } else { e.to_owned() });
        }
    };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        for e in QUICK_REACTIONS {
            cell(ui, e, 32.0);
        }
        ui.menu_button("+", |ui| {
            let list: Vec<&str> = MORE_REACTIONS.split(' ').collect();
            for row in list.chunks(8) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    for e in row {
                        cell(ui, e, 32.0);
                    }
                });
            }
        })
        .response
        .on_hover_text(tr("More reactions", "Reaksi lain"));
    });
    picked.map(MsgAction::React)
}

/// Right-click / long-press menu of a message bubble; returns the chosen action.
fn message_menu(ui: &mut Ui, m: &ChatMsg, pinned: bool, group: bool) -> Option<MsgAction> {
    let mut action = None;
    // A message that went out or came in can take a reaction (#212).
    if !m.id.starts_with("local-") && !matches!(m.status, Delivery::Queued | Delivery::Failed(_)) {
        action = reaction_row(ui, m);
        ui.separator();
    }
    if matches!(m.status, Delivery::Failed(_)) && ui.button(tr("Retry", "Kirim ulang")).clicked() {
        action = Some(MsgAction::Retry);
    }
    // A message still in the send queue has no WhatsApp id to quote yet.
    if !m.id.starts_with("local-") && ui.button(tr("Reply", "Balas")).clicked() {
        action = Some(MsgAction::Reply);
    }
    if group && !m.from_me && ui.button(tr("Reply privately", "Balas secara pribadi")).clicked() {
        action = Some(MsgAction::ReplyPrivately);
    }
    if m.media.as_ref().is_some_and(|media| media.file.is_some() || streamed(&m.id).is_some()) && ui.button(tr("Save…", "Simpan…")).clicked() {
        action = Some(MsgAction::Save);
    }
    if m.media.as_ref().is_some_and(|media| media.file.is_some()) && ui.button(tr("Show in folder", "Tampilkan di folder")).clicked() {
        action = Some(MsgAction::ShowInFolder);
    }
    // Text only for now; media forwarding is stage 2.
    // Text, or a file once it is downloaded (#6 stage 2).
    match m.forwardable_media() {
        Some(ready) => {
            let item = ui.add_enabled(ready, egui::Button::new(tr("Forward", "Teruskan")));
            if item.on_disabled_hover_text(tr("Download the file first", "Unduh file-nya dulu")).clicked() {
                action = Some(MsgAction::Forward);
            }
        }
        None if m.forwardable() && ui.button(tr("Forward", "Teruskan")).clicked() => action = Some(MsgAction::Forward),
        None => {}
    }
    // What was selected when the menu opened, else the whole text (#11).
    if let Some(selected) = ui.data(|d| d.get_temp::<String>(menu_selection_id(&m.id)))
        && ui.button(tr("Copy selection", "Salin pilihan")).clicked()
    {
        action = Some(MsgAction::CopySelection(selected));
    }
    // Media without a caption has nothing to copy.
    if !caption(m).is_empty() && ui.button(tr("Copy", "Salin")).clicked() {
        action = Some(MsgAction::Copy);
    }
    // A message still in the send queue has no WhatsApp id to pin yet.
    if !m.id.starts_with("local-") {
        if pinned {
            if ui.button(tr("Unpin", "Lepas sematan")).clicked() {
                action = Some(MsgAction::Unpin);
            }
        } else {
            ui.menu_button(tr("Pin", "Sematkan"), |ui| {
                for (label, length) in [(tr("24 hours", "24 jam"), PinLength::Hours24), (tr("7 days", "7 hari"), PinLength::Days7), (tr("30 days", "30 hari"), PinLength::Days30)] {
                    if ui.button(label).clicked() {
                        action = Some(MsgAction::Pin(length));
                    }
                }
            });
        }
    }
    if editable(m) && ui.button(tr("Edit", "Edit")).clicked() {
        action = Some(MsgAction::Edit);
    }
    // A queued message is still on its way; one that failed or went out can go.
    if !matches!(m.status, Delivery::Queued) && ui.button(tr("Delete…", "Hapus…")).clicked() {
        action = Some(MsgAction::Delete);
    }
    if action.is_some() {
        ui.close();
    }
    action
}

/// Paints the open chat; returns a message whose media the user wants downloaded.
/// Draws the conversation. In a group, incoming runs from one member get the
/// member's picture beside the first bubble and their name, in their colour,
/// on top of it; `want_avatars` collects pictures to ask the backend for.
/// `own` is our number and LID, so mentions of us are highlighted.
#[allow(clippy::too_many_arguments)]
fn messages(
    ui: &mut Ui,
    p: &Palette,
    book: &Book,
    chat: &Chat,
    downloads: &Downloads,
    avatars: &Avatars,
    want_avatars: &mut Vec<String>,
    auto_stickers: bool,
    typing: Option<&str>,
    own: (Option<&str>, Option<&str>),
    anchor: &mut Option<UnreadAnchor>,
    search: Option<&str>,
    // Drawn above the first message, inside the scroll area.
    top: &mut dyn FnMut(&mut Ui),
) -> Option<MsgEvent> {
    const GAP: f32 = 6.0;
    /// Extra space before a group run from another member.
    const RUN_GAP: f32 = 6.0;
    const DIVIDER: f32 = 36.0;
    /// Member picture beside incoming group bubbles, and the column it takes.
    const FACE: f32 = 28.0;
    const GUTTER: f32 = FACE + 8.0;
    let group = chat.is_group();
    let wrap = (ui.available_width() * 0.7).min(420.0);
    let dark = is_dark(p.bubble_in);
    // Mint's bubbles are rounder (16) than Classic's and Forest's (12).
    let bubble_r = if theme::mint() { 16 } else { R_LG };
    let mut start = chat.messages.len().saturating_sub(SHOWN);
    // A search match older than that is drawn too, with a little before it (#143).
    if search.is_some() {
        if let Some(index) = ui.data(|d| d.get_temp::<usize>(search_window_id(&chat.jid))) {
            start = start.min(index.saturating_sub(10));
        }
    }
    // So is a quoted message that a click on its quote box jumped to.
    if let Some(index) = ui.data(|d| d.get_temp::<usize>(quote_window_id(&chat.jid))) {
        start = start.min(index.saturating_sub(10));
    }
    let shown: &[ChatMsg] = &chat.messages[start..];
    if ui.ctx().plugin_opt::<KeepSelection>().is_none() {
        ui.ctx().add_plugin(KeepSelection::default());
    }
    let mut clicked = None;
    let now = time::now();
    // Set by the pinned bar: scroll to this message, then flash it for a moment.
    let jump: Option<String> = ui.data_mut(|d| d.remove_temp(jump_id()));
    let flash_id = egui::Id::unique("pin_flash");
    let flash: Option<(String, f64)> = ui.data(|d| d.get_temp(flash_id));
    let clock = ui.input(|i| i.time);
    let flash = flash.filter(|(_, until)| *until > clock).map(|(id, _)| id);
    if flash.is_some() {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
    }

    // The unread divider goes before this message; the first frame scrolls to it once.
    let unread = anchor.as_ref().filter(|a| a.jid == chat.jid && shown.iter().any(|m| m.id == a.first_id)).map(|a| (a.first_id.clone(), a.count));
    let mut scroll_unread = unread.is_some() && anchor.as_mut().is_some_and(|a| std::mem::take(&mut a.pending));
    let memo_id = ui.scope_id().with(("chat_scroll_memo", &chat.jid));
    let bottom_id = ui.scope_id().with(("chat_scroll_bottom", &chat.jid));
    let to_bottom: bool = ui.data_mut(|d| d.remove_temp::<bool>(bottom_id)).unwrap_or(false);

    struct Bubble<'a> {
        m: &'a ChatMsg,
        media: Option<(&'a Media, MediaBox)>,
        /// The link preview card (#203) and its size.
        link: Option<(&'a LinkPreview, egui::Vec2)>,
        text: Option<std::sync::Arc<egui::Galley>>,
        /// Delivery mark after the time on our messages.
        tick: Option<(&'static str, Color32)>,
        /// "Status · …": what the message replies to.
        quote: Option<std::sync::Arc<egui::Galley>>,
        meta: std::sync::Arc<egui::Galley>,
        /// First bubble of a group member's run: their name (in their colour),
        /// normalized JID and colour, for the name line and the picture.
        head: Option<(std::sync::Arc<egui::Galley>, String, Color32)>,
        /// Space above the bubble that starts a new run.
        lead: f32,
        size: egui::Vec2,
        /// Room under the bubble for "Not sent · Retry" (Pego: failed) and the reactions.
        foot: f32,
        /// The reactions pill (#212) and who reacted with what, for its tooltip.
        reactions: Option<(std::sync::Arc<egui::Galley>, String)>,
    }
    enum Item<'a> {
        Day(String),
        /// "N pesan belum dibaca" before the first unread message.
        Unread(usize),
        Bubble(Bubble<'a>),
        /// "••• sedang mengetik" after the last message (Pego `v5/Inbox · Chat`).
        Typing(String),
    }
    const TYPING_ROW: f32 = 36.0;
    let mut items = Vec::new();
    let mut last_day = None;
    // Who sent the bubble above: `None` for us, a day pill or the top.
    let mut prev: Option<Option<String>> = None;
    for m in shown {
        let day = time::day(m.ts);
        if last_day != Some(day) {
            items.push(Item::Day(time::day_label(m.ts)));
            last_day = Some(day);
            prev = None;
        }
        let who = (!m.from_me).then(|| book.normalize(&m.sender));
        let new_run = prev.as_ref() != Some(&who);
        let lead = if new_run && prev.is_some() && group { RUN_GAP } else { 0.0 };
        prev = Some(who.clone());
        // A failed message shows it with the red mark; the time keeps its colour.
        let (fg, meta_color, code_bg) = if own_look(m) {
            (p.on_primary, p.on_primary_muted, p.on_primary_muted.gamma_multiply(0.35))
        } else {
            (p.text, p.muted, p.border)
        };
        if let Some((_, count)) = unread.as_ref().filter(|(first, _)| *first == m.id) {
            items.push(Item::Unread(*count));
        }
        let media = m.media.as_ref().map(|media| (media, media_box(media, wrap)));
        let media_size = media.as_ref().map(|(_, b)| b.size());
        let sticker = matches!(media, Some((_, MediaBox::Sticker(_))));
        let meta_color = if sticker { p.muted } else { meta_color };
        let caption = caption(m);
        let mentions = mention_refs(book, m, own.0, own.1);
        let accent = if own_look(m) { fg } else { p.accent_text };
        let text = if m.deleted {
            Some(deleted_galley(ui, m, meta_color))
        } else {
            (!caption.is_empty()).then(|| {
                let mut job = markup::job_with_mentions(&caption, 14.0, fg, code_bg, wrap, &mentions, accent);
                if let Some(query) = search {
                    highlight(&mut job, query, SEARCH_HIT);
                }
                ui.painter().layout_job(job)
            })
        };
        let meta = time::clock(m.ts);
        let tick = if m.from_me { tick(p, &m.status, meta_color, !sticker && is_dark(if theme::mint() { p.bubble_in } else { p.primary })) } else { None };
        let meta = if m.edited { crate::trf!("Edited · {meta}", "Diedit · {meta}") } else { meta };
        let meta = if m.forwarded { crate::trf!("Forwarded · {meta}", "Diteruskan · {meta}") } else { meta };
        let head = who.filter(|_| group && new_run).map(|jid| {
            let color = member_color(&jid, dark);
            let mut job = egui::text::LayoutJob::simple_singleline(super::sender_label(book, &m.sender), fonts::ui(12.5, Weight::SemiBold), color);
            job.wrap.max_width = wrap;
            job.wrap.max_rows = 1;
            job.wrap.break_anywhere = true;
            (ui.painter().layout_job(job), jid, color)
        });
        let meta = ui.painter().layout_no_wrap(meta, fonts::ui(11.0, Weight::Regular), meta_color);
        let quote = m.quote.as_ref().map(|q| {
            let label = if q.status { format!("Status · {}", q.text) } else { q.text.clone() };
            let mut job = egui::text::LayoutJob::simple(label.replace('\n', " "), fonts::ui(12.0, Weight::Regular), meta_color, wrap - 20.0);
            job.wrap.max_rows = 2;
            ui.painter().layout_job(job)
        });
        let text_size = text.as_ref().map(|t| t.size() + vec2(0.0, 4.0)).unwrap_or_default();
        let media_space = media_size.map(|s| s + vec2(0.0, 8.0)).unwrap_or_default();
        let link = m.link.as_ref().filter(|_| !m.deleted && m.media.is_none()).map(|l| (l, vec2(wrap.min(LINK_CARD_W), LINK_CARD_H)));
        let link_space = link.map(|(_, s)| s + vec2(0.0, 8.0)).unwrap_or_default();
        let quote_space = quote.as_ref().map(|g| g.size() + vec2(20.0, 18.0)).unwrap_or_default();
        let head_space = head.as_ref().map(|(g, ..)| g.size() + vec2(0.0, 4.0)).unwrap_or_default();
        let size = vec2(
            text_size.x.max(meta.size().x + if tick.is_some() { 20.0 } else { 0.0 }).max(media_space.x).max(link_space.x).max(quote_space.x).max(head_space.x) + 28.0,
            head_space.y + quote_space.y + link_space.y + media_space.y + text_size.y + meta.size().y + 20.0,
        );
        let reactions = reactions_pill(ui, p, book, m);
        let foot = if matches!(m.status, Delivery::Failed(_)) { FAILED_FOOT } else { 0.0 } + if reactions.is_some() { REACTION_FOOT } else { 0.0 };
        items.push(Item::Bubble(Bubble { m, media, link, text, tick, quote, meta, head, lead, size, foot, reactions }));
    }
    if let Some(label) = typing {
        let typing_word = tr("typing…", "mengetik…");
        items.push(Item::Typing(if label.ends_with(typing_word) {
            label.replace(typing_word, tr("typing", "sedang mengetik"))
        } else {
            label.to_owned()
        }));
    }
    let content: f32 = items
        .iter()
        .map(|i| match i {
            Item::Day(_) | Item::Unread(_) => DIVIDER,
            Item::Bubble(b) => b.lead + b.size.y + b.foot + GAP,
            Item::Typing(_) => TYPING_ROW + GAP,
        })
        .sum();
    // Mint's desktop composer floats over the thread: the last message stops above it.
    let tail: f32 = if theme::mint() && !crate::ui::compact::is_compact(ui.ctx()) { ui.data(|d| d.get_temp(thread_tail_id())).unwrap_or(0.0) } else { 0.0 };
    let content = content + tail;

    let output = ScrollArea::vertical()
        .stick_to_bottom(true)
        .auto_shrink(false)
        .show(ui, |ui| {
            top(ui);
            // Room for the "older messages not shown" note, which is painted
            // above the first message.
            ui.add_space(if start > 0 { 28.0 } else { 12.0 });
            let height = content.max(ui.available_height());
            let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
            let mut painter = ui.painter().clone();
            let mut y = area.bottom() - content;
            if start > 0 {
                let note = Rect::from_min_size(pos2(area.left(), y - 24.0), vec2(area.width(), 16.0));
                widgets::paint_text(ui, note, &crate::trf!("{start} older messages not shown", "{start} pesan lebih lama tidak ditampilkan"), fonts::ui(12.0, Weight::Regular), p.muted, Align::Center);
            }
            for item in items {
                match item {
                    Item::Typing(label) => {
                        // In a group the row lines up with the bubbles, past the picture column.
                        let left = area.left() + if group { GUTTER } else { 0.0 };
                        let dots = Rect::from_min_size(pos2(left, y), vec2(52.0, TYPING_ROW));
                        painter.rect(dots, 18.0, p.bubble_in, Stroke::new(1.0, p.border), StrokeKind::Inside);
                        // Three dots, the middle one lifted a little in turn.
                        let t = ui.input(|i| i.time);
                        for k in 0..3 {
                            let phase = ((t * 3.0 - k as f64 * 0.6).sin() * 0.5 + 0.5) as f32;
                            let at = pos2(dots.left() + 16.0 + k as f32 * 10.0, dots.center().y - phase * 2.5);
                            painter.circle_filled(at, 3.2, p.muted.gamma_multiply(0.6 + 0.4 * phase));
                        }
                        let text = Rect::from_min_max(pos2(dots.right() + 10.0, y), pos2(area.right(), y + TYPING_ROW));
                        widgets::paint_text(ui, text, &label, fonts::ui(12.0, Weight::Regular), p.muted, Align::Min);
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(60));
                        y += TYPING_ROW + GAP;
                    }
                    Item::Unread(count) => {
                        let label = if count == 1 { tr("1 unread message", "1 pesan belum dibaca").to_owned() } else { crate::trf!("{count} unread messages", "{count} pesan belum dibaca") };
                        if theme::mint() {
                            // Mint: a thin line across the thread with the label in its gap,
                            // so the place to read on from is found at a glance.
                            let galley = painter.layout_no_wrap(label, fonts::ui(11.5, Weight::SemiBold), p.accent_text);
                            let (w, cy, cx) = (galley.size().x, y + DIVIDER / 2.0, area.center().x);
                            let line = Stroke::new(1.0, p.hl.gamma_multiply(0.35));
                            painter.hline(area.left()..=cx - w / 2.0 - 12.0, cy, line);
                            painter.hline(cx + w / 2.0 + 12.0..=area.right(), cy, line);
                            painter.galley(pos2(cx - w / 2.0, cy - galley.size().y / 2.0), galley, p.accent_text);
                        } else {
                        let galley = painter.layout_no_wrap(label, fonts::ui(12.0, Weight::Medium), p.accent_text);
                        let (w, cy, cx) = (galley.size().x, y + DIVIDER / 2.0, area.center().x);
                        let pill = Rect::from_center_size(pos2(cx, cy), vec2(w + 24.0, 24.0));
                        painter.rect(pill, 12.0, p.accent_soft, Stroke::new(1.0, p.border), StrokeKind::Inside);
                        painter.galley(pos2(cx - w / 2.0, cy - galley.size().y / 2.0), galley, p.accent_text);
                        }
                        if std::mem::take(&mut scroll_unread) {
                            ui.scroll_to_rect(Rect::from_min_size(pos2(area.left(), y), vec2(area.width(), DIVIDER)), Some(Align::TOP));
                        }
                        y += DIVIDER;
                    }
                    Item::Day(label) => {
                        // A pill, so it reads on the wallpaper (Pego m5/Chat "Hari ini").
                        // Mint: a quiet label without an outline, so it is not taken for a bubble.
                        let mint = theme::mint();
                        let (font, color) = if mint { (fonts::ui(11.5, Weight::Medium), p.muted) } else { (fonts::ui(12.0, Weight::Medium), p.text_2) };
                        let galley = painter.layout_no_wrap(label, font, color);
                        let (w, cy, cx) = (galley.size().x, y + DIVIDER / 2.0, area.center().x);
                        if mint {
                            painter.rect_filled(Rect::from_center_size(pos2(cx, cy), vec2(w + 20.0, 22.0)), 11.0, p.raised);
                        } else {
                            let pill = Rect::from_center_size(pos2(cx, cy), vec2(w + 24.0, 24.0));
                            painter.rect(pill, 12.0, p.bubble_in, Stroke::new(1.0, p.border), StrokeKind::Inside);
                        }
                        painter.galley(pos2(cx - w / 2.0, cy - galley.size().y / 2.0), galley, color);
                        y += DIVIDER;
                    }
                    Item::Bubble(Bubble { m, media, link, text, tick, quote, meta, head, lead, size, foot, reactions }) => {
                        y += lead;
                        // A failed message is drawn faded (Pego: 70%).
                        let failed = matches!(m.status, Delivery::Failed(_));
                        let opacity = ui.opacity();
                        if failed {
                            ui.multiply_opacity(0.7);
                            painter.set_opacity(ui.opacity());
                        }
                        let (fill, stroke) = if own_look(m) {
                            (p.primary, Stroke::NONE)
                        } else {
                            (p.bubble_in, Stroke::new(1.0, p.border))
                        };
                        let left = match (m.from_me, group) {
                            (true, _) => area.right() - size.x,
                            (false, true) => area.left() + GUTTER,
                            (false, false) => area.left(),
                        };
                        let rect = Rect::from_min_size(pos2(left, y), size);
                        if !matches!(media, Some((_, MediaBox::Sticker(_)))) {
                            painter.rect(rect, bubble_r, fill, stroke, StrokeKind::Inside);
                        }
                        // Created before the media's own click area, so media keeps its primary click.
                        let bubble = ui.interact(rect, ui.scope_id().with(("bubble", &m.id)), Sense::click());
                        let mut action = None;
                        // A deleted message has nothing left to reply to, copy, forward or pin.
                        if !m.deleted {
                            // A right-click on text with a selection in it keeps that selection for the menu (#11).
                            if ui.input(|i| i.pointer.secondary_released()) && ui.rect_contains_pointer(rect) {
                                let selected = kept_selection(ui.ctx()).filter(|s| text.as_ref().is_some_and(|g| g.text().contains(s.as_str())));
                                ui.data_mut(|d| {
                                    if let Some(s) = selected {
                                        d.insert_temp(menu_selection_id(&m.id), s);
                                    } else {
                                        d.remove_temp::<String>(menu_selection_id(&m.id));
                                    }
                                });
                            }
                            // A right-click anywhere on the bubble, also on what takes clicks of its own
                            // above it (a photo, a voice note, the text), opens the menu (#182).
                            bubble.container_context_menu(|ui| action = message_menu(ui, m, chat.is_pinned(&m.id, now), group));
                            // The same menu from a ⋯ beside the bubble, for a plain click (#3).
                            if let Some(picked) = more_button(ui, &p, rect, m).and_then(|btn| {
                                // A left click on ⋯ ends any selection: the menu copies the whole text.
                                if btn.clicked() {
                                    ui.data_mut(|d| d.remove_temp::<String>(menu_selection_id(&m.id)));
                                }
                                let mut picked = None;
                                egui::Popup::menu(&btn).show(|ui| picked = message_menu(ui, m, chat.is_pinned(&m.id, now), group));
                                picked
                            }) {
                                action = Some(picked);
                            }
                        }
                        if jump.as_deref() == Some(m.id.as_str()) {
                            ui.scroll_to_rect(rect, Some(Align::Center));
                            ui.data_mut(|d| d.insert_temp(flash_id, (m.id.clone(), clock + 1.8)));
                            ui.ctx().request_repaint();
                        }
                        if flash.as_deref() == Some(m.id.as_str()) {
                            painter.rect_stroke(rect.expand(2.0), bubble_r, Stroke::new(2.0, p.primary), StrokeKind::Outside);
                        }
                        let mut at = rect.min + vec2(14.0, 10.0);
                        // Anti-peek: frosted until the cursor is on this bubble, then outlined.
                        let veiled = crate::ui::privacy::blur_chat() && !ui.rect_contains_pointer(rect);
                        if crate::ui::privacy::blur_chat() && !veiled {
                            painter.rect_stroke(rect.expand(1.0), bubble_r, Stroke::new(1.5, p.primary), StrokeKind::Outside);
                        }
                        let frost = if own_look(m) { p.on_primary_muted.gamma_multiply(0.55) } else { p.border_strong.gamma_multiply(0.45) };
                        if let Some((name, jid, color)) = head {
                            let face = Rect::from_min_size(pos2(area.left(), y), vec2(FACE, FACE));
                            match avatars.get(&jid) {
                                Some(picture) => paint_member_face(ui, face, &super::initials(&super::sender_label(book, &m.sender)), picture.as_deref(), color),
                                None => {
                                    want_avatars.push(jid.clone());
                                    paint_member_face(ui, face, &super::initials(&super::sender_label(book, &m.sender)), None, color);
                                }
                            }
                            let height = name.size().y;
                            let name_rect = Rect::from_min_size(at, name.size());
                            painter.galley(at, name, color);
                            at.y += height + 4.0;
                            if let Some(picked) = member_menu(ui, face, name_rect, &m.id, &super::sender_label(book, &m.sender)) {
                                clicked = Some(MsgEvent::Member(picked, jid));
                            }
                        }
                        if let Some(quote) = quote {
                            let boxed = Rect::from_min_size(at, vec2(size.x - 28.0, quote.size().y + 10.0));
                            let (fill, bar) = if own_look(m) { (Color32::from_white_alpha(28), p.on_primary_muted) } else { (p.raised, p.primary) };
                            painter.rect_filled(boxed, R_MD, fill);
                            painter.rect_filled(Rect::from_min_size(boxed.min, vec2(3.0, boxed.height())), egui::CornerRadius { nw: R_MD, sw: R_MD, ne: 0, se: 0 }, bar);
                            if veiled {
                                crate::ui::privacy::frost_galley(&painter, boxed.min + vec2(10.0, 5.0), &quote, frost);
                            } else {
                                painter.galley(boxed.min + vec2(10.0, 5.0), quote, p.muted);
                            }
                            // A click goes to the quoted message, which then flashes.
                            if let Some(index) = m.quote.as_ref().and_then(|q| quoted_index(book, chat, q)) {
                                let hit = ui.interact(boxed, ui.scope_id().with(("quote_jump", &m.id)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                                if hit.clicked() {
                                    ui.data_mut(|d| {
                                        d.insert_temp(quote_window_id(&chat.jid), index);
                                        d.insert_temp(jump_id(), chat.messages[index].id.clone());
                                    });
                                    ui.ctx().request_repaint();
                                }
                            }
                            at.y += boxed.height() + 8.0;
                        }
                        if let Some((link, card)) = link {
                            let card_rect = Rect::from_min_size(at, vec2(size.x - 28.0, card.y));
                            if veiled {
                                painter.rect_filled(card_rect, R_MD, if own_look(m) { p.primary } else { p.raised });
                                icons::paint(ui, Rect::from_center_size(card_rect.center(), vec2(22.0, 22.0)), "eye-off", 22.0, frost);
                            } else if let Some(event) = paint_link_card(ui, p, card_rect, m, link) {
                                clicked = Some(event);
                            }
                            at.y += card.y + 8.0;
                        }
                        if let Some((media, shown)) = &media {
                            let media_size = shown.size();
                            let media_rect = Rect::from_min_size(at, media_size);
                            if let Some(click) = paint_media(ui, p, media_rect, m, media, shown, downloads, auto_stickers) {
                                clicked = Some(MsgEvent::Media(click));
                            }
                            // Pictures, stickers and document pages go under a cover (voice notes show nothing).
                            if veiled && !matches!(shown, MediaBox::Voice(_)) {
                                painter.rect_filled(media_rect, R_MD, if own_look(m) { p.primary } else { p.raised });
                                icons::paint(ui, Rect::from_center_size(media_rect.center(), vec2(22.0, 22.0)), "eye-off", 22.0, frost);
                            }
                            at.y += media_size.y + 8.0;
                        }
                        if let Some(text) = text.as_ref().filter(|_| m.deleted) {
                            painter.galley(at, text.clone(), p.muted);
                            at.y += text.size().y + 4.0;
                        } else if let Some(text) = text.as_ref().filter(|_| veiled) {
                            crate::ui::privacy::frost_galley(&painter, at, text, frost);
                            at.y += text.size().y + 4.0;
                        } else if let Some(text) = text {
                            let height = text.size().y;
                            // Selectable label (drag to select, Cmd/Ctrl+C copies the selection). It sits above the
                            // bubble's click area, so it also needs its own context menu for right-click on text.
                            let link = link_at(ui, &text, at);
                            let label = ui.put(Rect::from_min_size(at, text.size()), egui::Label::new(text).selectable(true));
                            // A click (not a drag that selects text) on a link opens it.
                            if let Some(link) = link.filter(|_| label.hovered()) {
                                label.ctx.set_cursor_icon(CursorIcon::PointingHand);
                                if ui.input(|i| i.pointer.primary_clicked()) {
                                    match link {
                                        Link::Url(url) => {
                                            if let Some(event) = open_link(&url) {
                                                clicked = Some(event);
                                            }
                                        }
                                        Link::Phone(number) => clicked = Some(MsgEvent::Phone(number)),
                                    }
                                }
                            }
                            at.y += height + 4.0;
                        }
                        // "Salin" copies the whole caption; egui does not expose the label selection, Cmd/Ctrl+C copies a partial one.
                        match action {
                            Some(MsgAction::Copy) => ui.ctx().copy_text(caption(m)),
                            Some(MsgAction::CopySelection(selected)) => ui.ctx().copy_text(selected),
                            Some(action) => clicked = Some(MsgEvent::Menu(action, m.id.clone())),
                            None => {}
                        }
                        let (meta_w, meta_h) = (meta.size().x, meta.size().y);
                        painter.galley(at, meta, p.muted);
                        if let Some((icon, tint)) = tick {
                            let mark = Rect::from_min_size(pos2(at.x + meta_w + 4.0, at.y + meta_h / 2.0 - 7.5), vec2(15.0, 15.0));
                            icons::paint(ui, mark, icon, 15.0, tint);
                            ui.interact(mark, ui.scope_id().with(("tick", &m.id)), Sense::hover()).on_hover_text(delivery_label(&m.status));
                        }
                        // The reactions pill sits on the bubble's bottom edge, on the side
                        // the bubble starts from (#212).
                        let react_h = if let Some((galley, who)) = reactions {
                            let pill_size = vec2(galley.size().x + 16.0, REACTION_FOOT + REACTION_OVERLAP - 2.0);
                            let x = if m.from_me { rect.right() - 10.0 - pill_size.x } else { rect.left() + 10.0 };
                            let pill = Rect::from_min_size(pos2(x, rect.bottom() - REACTION_OVERLAP), pill_size);
                            painter.rect(pill, pill_size.y / 2.0, p.raised, Stroke::new(1.0, p.border), StrokeKind::Inside);
                            painter.galley(pill.center() - galley.size() / 2.0, galley, p.text);
                            ui.interact(pill, ui.scope_id().with(("reactions", &m.id)), Sense::hover()).on_hover_text(who);
                            REACTION_FOOT
                        } else {
                            0.0
                        };
                        if failed {
                            ui.set_opacity(opacity);
                            painter.set_opacity(opacity);
                        }
                        if let Delivery::Failed(reason) = &m.status {
                            let why = crate::trf!("Failed to send: {reason}", "Gagal terkirim: {reason}");
                            ui.interact(rect, ui.scope_id().with(("failed", &m.id)), Sense::hover()).on_hover_text(&why);
                            if retry_link(ui, p, pos2(rect.right(), rect.bottom() + 4.0 + react_h), &m.id, &why) {
                                clicked = Some(MsgEvent::Menu(MsgAction::Retry, m.id.clone()));
                            }
                        }
                        y += size.y + foot + GAP;
                    }
                }
            }
            if to_bottom {
                ui.scroll_to_rect(Rect::from_min_size(pos2(area.left(), area.bottom() - 1.0), vec2(area.width(), 1.0)), Some(Align::BOTTOM));
            }
        });
    // Floating "down" button while scrolled up, with the incoming messages since leaving the bottom.
    let at_bottom = output.state.unclamped_offset().y + output.inner_rect.height() >= output.content_size.y - 8.0;
    if at_bottom {
        ui.data_mut(|d| d.remove_temp::<usize>(memo_id));
    } else {
        let seen = ui.data_mut(|d| *d.get_temp_mut_or_insert_with(memo_id, || chat.messages.len()));
        let fresh = chat.messages.get(seen..).map_or(0, |new| new.iter().filter(|m| !m.from_me).count());
        let size = 40.0;
        let at = output.inner_rect.right_bottom() - vec2(size + 16.0, size + 16.0 + tail);
        egui::Area::new(ui.scope_id().with(("chat_to_bottom", &chat.jid)))
            .order(egui::Order::Foreground)
            .fixed_pos(at)
            .show(ui.ctx(), |ui| {
                let (rect, resp) = ui.allocate_exact_size(egui::Vec2::splat(size), Sense::click());
                let fill = if resp.hovered() { p.selected } else { p.raised };
                ui.painter().circle(rect.center(), size / 2.0, fill, Stroke::new(1.0, p.border_strong));
                icons::paint(ui, rect, "chevron-down", 20.0, p.text_2);
                if fresh > 0 {
                    let label = if fresh > 99 { "99+".to_owned() } else { fresh.to_string() };
                    let galley = ui.painter().layout_no_wrap(label, fonts::ui(11.0, Weight::Medium), p.on_hl);
                    let badge = Rect::from_center_size(rect.center_top() + vec2(0.0, 2.0), vec2((galley.size().x + 10.0).max(18.0), 18.0));
                    ui.painter().rect_filled(badge, 9.0, p.hl);
                    ui.painter().galley(badge.center() - galley.size() / 2.0, galley, p.on_hl);
                }
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    ui.data_mut(|d| d.insert_temp(bottom_id, true));
                    ui.ctx().request_repaint();
                }
            });
    }
    clicked
}

/// Returns the text to send when Enter (or Kirim) is pressed. Shift+Enter
/// adds a new line, like WhatsApp Web.
/// Runs the desktop's file dialog (zenity) off the UI thread.
fn pick_file(ctx: &egui::Context, media_only: bool) -> std::sync::mpsc::Receiver<Option<PathBuf>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let picked = if media_only {
            crate::platform::pick_media(tr("Choose a photo or video", "Pilih foto atau video"))
        } else {
            crate::platform::pick_file(tr("Choose a document", "Pilih dokumen"), false)
        };
        let _ = tx.send(picked);
        ctx.request_repaint();
    });
    rx
}

/// How long the composer shows why an attachment failed.
const ATTACH_NOTE_FOR: std::time::Duration = std::time::Duration::from_secs(6);

/// An entry of the attachment menu.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Attach {
    Document,
    Media,
    Camera,
    Contact,
}

/// The menu under the clip (Pego `Menu lampiran`): a colored tile, the
/// label and a hint per entry. Camera is off without ffmpeg.
fn attach_menu(ui: &Ui, clip: &egui::Response, busy: bool) -> Option<Attach> {
    let p = theme::palette(ui.ctx());
    let camera_ok = crate::backend::video::ffmpeg().is_some();
    let mut picked = None;
    if busy {
        return None;
    }
    egui::Popup::menu(clip).width(280.0).show(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        let rows = [
            (Attach::Document, "file-text", p.red_soft, p.red, tr("Document", "Dokumen"), tr("PDF, Excel, ZIP up to 100 MB", "PDF, Excel, ZIP hingga 100 MB"), true),
            (Attach::Media, "image", p.blue_soft, p.blue, tr("Photo & video", "Foto & video"), tr("Sent with a preview", "Dikirim dengan pratinjau"), true),
            (
                Attach::Camera,
                "camera",
                p.accent_soft,
                p.accent_text,
                tr("Camera", "Kamera"),
                if camera_ok { tr("Take a photo with the webcam", "Ambil foto dari webcam") } else { tr("Needs ffmpeg installed", "Butuh ffmpeg terpasang") },
                camera_ok,
            ),
            (Attach::Contact, "contact", p.orange_soft, p.amber, tr("Contact", "Kontak"), tr("Share a contact card", "Bagikan kartu kontak"), true),
        ];
        for (what, icon, fill, glyph, label, hint, enabled) in rows {
            let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), if enabled { Sense::click() } else { Sense::hover() });
            let painter = ui.painter();
            if enabled && response.hovered() {
                painter.rect_filled(rect, 10.0, p.panel);
            }
            let fade = if enabled { 1.0 } else { 0.45 };
            let tile = Rect::from_min_size(pos2(rect.left() + 6.0, rect.center().y - 18.0), vec2(36.0, 36.0));
            painter.rect_filled(tile, 4.0, fill.gamma_multiply(fade));
            icons::paint(ui, tile, icon, 18.0, glyph.gamma_multiply(fade));
            let text_left = tile.right() + 12.0;
            let title = Rect::from_min_max(pos2(text_left, rect.center().y - 18.0), pos2(rect.right() - 6.0, rect.center().y + 1.0));
            widgets::paint_text(ui, title, label, fonts::ui(14.0, Weight::SemiBold), p.text.gamma_multiply(fade), Align::Min);
            let sub = Rect::from_min_max(pos2(text_left, rect.center().y + 2.0), pos2(rect.right() - 6.0, rect.center().y + 18.0));
            widgets::paint_text(ui, sub, hint, fonts::ui(12.0, Weight::Regular), p.muted, Align::Min);
            if enabled && response.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                picked = Some(what);
                ui.close();
            }
        }
    });
    picked
}

/// The parts of `State` an attachment starts, borrowed apart from the
/// composer's text.
struct Attaching<'a> {
    picking: &'a mut Option<std::sync::mpsc::Receiver<Option<PathBuf>>>,
    camera: &'a mut Option<std::sync::mpsc::Receiver<Result<PathBuf, String>>>,
    contact: &'a mut Option<ContactPick>,
}

/// Does what the attachment menu asked for in this chat.
fn start_attach(ctx: &egui::Context, state: Attaching, pick: Attach, session: &str, chat: &str) {
    match pick {
        Attach::Document => *state.picking = Some(pick_file(ctx, false)),
        Attach::Media => *state.picking = Some(pick_file(ctx, true)),
        Attach::Camera => {
            let (tx, rx) = std::sync::mpsc::channel();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(crate::backend::video::snapshot(&crate::platform::data_dir().join("pasted")));
                ctx.request_repaint();
            });
            *state.camera = Some(rx);
        }
        Attach::Contact => *state.contact = Some(ContactPick { session: session.to_owned(), chat: chat.to_owned(), search: String::new(), picked: None }),
    }
}

/// "Share a contact": this number's phone contacts, searchable; one is sent
/// as a contact card to the open chat.
pub struct ContactPick {
    session: String,
    chat: String,
    search: String,
    /// JID of the chosen contact.
    picked: Option<String>,
}

fn contact_dialog(ctx: &egui::Context, state: &mut State, session: &SessionView, commands: &mut Vec<Command>) {
    let Some(pick) = state.contact_pick.as_mut() else { return };
    if pick.session != session.id {
        return;
    }
    let p = theme::palette(ctx);
    let width = 380.0_f32.min(ctx.content_rect().width() - 48.0).max(240.0);
    let contacts = session.book.contacts();
    let (mut close, mut send) = (false, false);
    let modal = egui::Modal::new(egui::Id::unique("contact_pick"))
        .frame(
            egui::Frame::NONE
                .fill(p.panel)
                .stroke(Stroke::new(1.0, p.border_strong))
                .corner_radius(R_LG)
                .inner_margin(egui::Margin::same(20)),
        )
        .show(ctx, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 10.0;
            ui.label(rich(tr("Share a contact", "Bagikan kontak"), 16.0, Weight::SemiBold, p.text));
            widgets::search(ui, &mut pick.search, tr("Search name or number", "Cari nama atau nomor"), width, false);
            let query = pick.search.trim().to_lowercase();
            let shown: Vec<&(String, String)> = contacts
                .iter()
                .filter(|(jid, name)| query.is_empty() || name.to_lowercase().contains(&query) || jid.contains(&query))
                .collect();
            egui::ScrollArea::vertical().max_height(320.0).auto_shrink([false, true]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                if shown.is_empty() {
                    let empty = if contacts.is_empty() {
                        tr("No phone contacts synced for this number yet.", "Belum ada kontak HP yang tersinkron untuk nomor ini.")
                    } else {
                        tr("No contact matches.", "Tidak ada kontak yang cocok.")
                    };
                    ui.label(rich(empty, 13.0, Weight::Regular, p.muted));
                }
                for (jid, name) in shown {
                    let chosen = pick.picked.as_deref() == Some(jid.as_str());
                    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::click());
                    if chosen {
                        ui.painter().rect_filled(rect, R_MD, p.accent_soft);
                    } else if response.hovered() {
                        ui.painter().rect_filled(rect, R_MD, p.raised);
                    }
                    let face = pos2(rect.left() + 22.0, rect.center().y);
                    ui.painter().circle_filled(face, 16.0, p.orange_soft);
                    widgets::paint_text(ui, Rect::from_center_size(face, vec2(32.0, 32.0)), &super::initials(name), fonts::ui(12.0, Weight::SemiBold), p.amber, Align::Center);
                    let text_left = rect.left() + 48.0;
                    let title = Rect::from_min_max(pos2(text_left, rect.center().y - 17.0), pos2(rect.right() - 8.0, rect.center().y + 1.0));
                    widgets::paint_text(ui, title, name, fonts::ui(13.5, Weight::SemiBold), p.text, Align::Min);
                    let sub = Rect::from_min_max(pos2(text_left, rect.center().y + 2.0), pos2(rect.right() - 8.0, rect.center().y + 18.0));
                    widgets::paint_text(ui, sub, &crate::backend::mask_phone(jid), fonts::ui(12.0, Weight::Regular), p.muted, Align::Min);
                    if response.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                        pick.picked = Some(jid.clone());
                    }
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let ready = pick.picked.is_some();
                if widgets::button(ui, Some("send"), tr("Send", "Kirim"), Kind::Primary).clicked() && ready {
                    send = true;
                }
                if widgets::button(ui, None, tr("Cancel", "Batal"), Kind::Secondary).clicked() {
                    close = true;
                }
            });
        });
    if modal.should_close() {
        close = true;
    }
    if send {
        let chosen = pick.picked.clone().and_then(|jid| contacts.iter().find(|(j, _)| *j == jid).cloned());
        if let Some((jid, name)) = chosen {
            let number = jid.split('@').next().unwrap_or_default().to_owned();
            commands.push(Command::SendContact { id: pick.session.clone(), chat: pick.chat.clone(), name, number });
        }
        close = true;
    }
    if close {
        state.contact_pick = None;
    }
}

/// The file a paste really is: Finder (and Linux file managers) put the
/// copied files' names (or paths) on the clipboard as text, one per line,
/// beside the files themselves. When every pasted line is one of `files`,
/// the paste is the first of them; any other text stays text.
fn copied_file(pasted: &str, files: &[PathBuf]) -> Option<PathBuf> {
    let lines: Vec<&str> = pasted.split(['\r', '\n']).map(str::trim).filter(|l| !l.is_empty()).collect();
    let named = |line: &str, file: &PathBuf| {
        file.as_os_str() == line || file.file_name().is_some_and(|name| name == line)
    };
    let all_files = !lines.is_empty() && lines.iter().all(|line| files.iter().any(|f| named(line, f)));
    all_files.then(|| files.first().cloned()).flatten()
}

/// The files on the system clipboard, if it holds any.
fn clipboard_files() -> Vec<PathBuf> {
    arboard::Clipboard::new().and_then(|mut c| c.get().file_list()).unwrap_or_default()
}

/// Saves a pasted picture as `tempel-<time>.png` in `dir`; the sent bubble
/// shows it from there, so it is kept.
fn save_pasted_image(image: &egui::ColorImage, dir: &Path) -> Result<PathBuf, String> {
    let [w, h] = image.size;
    let rgba: Vec<u8> = image.pixels.iter().flat_map(|c| c.to_srgba_unmultiplied()).collect();
    let picture = image::RgbaImage::from_raw(w as u32, h as u32, rgba).ok_or("ukuran gambar tidak cocok")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let stamp = time::stamp(time::now());
    let mut path = dir.join(format!("tempel-{stamp}.png"));
    let mut n = 1;
    while path.exists() {
        n += 1;
        path = dir.join(format!("tempel-{stamp}-{n}.png"));
    }
    picture.save(&path).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Chat photos load by themselves (#167); set from the settings every frame.
static AUTO_PHOTOS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_auto_photos(on: bool) {
    AUTO_PHOTOS.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Chat videos play without being downloaded first (#167); set from the
/// settings every frame.
static VIDEOS_DIRECT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_videos_direct(on: bool) {
    VIDEOS_DIRECT.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// The videos in the stream cache (#167); set from the backend every frame.
static STREAMED: std::sync::Mutex<Option<std::sync::Arc<std::collections::HashMap<String, PathBuf>>>> = std::sync::Mutex::new(None);

pub fn set_streamed(streamed: std::sync::Arc<std::collections::HashMap<String, PathBuf>>) {
    if let Ok(mut slot) = STREAMED.lock() {
        *slot = Some(streamed);
    }
}

fn streamed(msg_id: &str) -> Option<PathBuf> {
    STREAMED.lock().ok()?.as_ref()?.get(msg_id).cloned()
}

/// The video asked to play while it was still being fetched (#167).
static PENDING: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn set_pending(msg_id: &str) {
    if let Ok(mut pending) = PENDING.lock() {
        *pending = Some(msg_id.to_owned());
    }
}

/// Whether `msg_id` was waiting to play; it is not any more.
fn take_pending(msg_id: &str) -> bool {
    PENDING.lock().is_ok_and(|mut pending| pending.take_if(|id| id == msg_id).is_some())
}

/// A video playing in its bubble (#167): its frames over the poster, a play
/// mark while paused, the time, and how far it is.
fn paint_playing(ui: &Ui, rect: Rect, status: &movie::Status) {
    ui.painter().rect_filled(rect, R_MD, Color32::BLACK);
    if let Some(texture) = widgets::frame_texture(ui.ctx(), "chat_video", &status.picture) {
        let size = texture.size_vec2();
        let scale = (rect.width() / size.x).min(rect.height() / size.y);
        let shown = Rect::from_center_size(rect.center(), size * scale);
        egui::Image::from_texture(&texture).corner_radius(R_MD).fit_to_exact_size(shown.size()).paint_at(ui, shown);
    }
    if status.loading {
        let pill = Rect::from_center_size(rect.center(), vec2(96.0, 24.0));
        ui.painter().rect_filled(pill, 12.0, Color32::from_black_alpha(160));
        widgets::paint_text(ui, pill, tr("Loading…", "Memuat…"), fonts::ui(12.0, Weight::Medium), Color32::WHITE, Align::Center);
    } else if !status.playing {
        ui.painter().circle_filled(rect.center(), 24.0, Color32::from_black_alpha(150));
        icons::paint(ui, Rect::from_center_size(rect.center() + vec2(2.0, 0.0), vec2(22.0, 22.0)), "play", 22.0, Color32::WHITE);
    }
    let time = format!("{} / {}", clock_of(status.position), clock_of(status.duration));
    let galley = ui.painter().layout_no_wrap(time, fonts::ui(11.0, Weight::Medium), Color32::WHITE);
    let pill = Rect::from_min_size(pos2(rect.left() + 8.0, rect.bottom() - 30.0), vec2(galley.size().x + 16.0, 20.0));
    ui.painter().rect_filled(pill, 10.0, Color32::from_black_alpha(160));
    ui.painter().galley(pos2(pill.left() + 8.0, pill.center().y - galley.size().y / 2.0), galley, Color32::WHITE);
    let track = Rect::from_min_max(pos2(rect.left() + 8.0, rect.bottom() - 6.0), pos2(rect.right() - 8.0, rect.bottom() - 4.0));
    ui.painter().rect_filled(track, 1.0, Color32::from_white_alpha(70));
    let done = if status.duration > 0.0 { (status.position / status.duration).clamp(0.0, 1.0) } else { 0.0 };
    ui.painter().rect_filled(Rect::from_min_max(track.min, pos2(track.left() + track.width() * done, track.bottom())), 1.0, Color32::WHITE);
    if status.playing || status.loading {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
    }
}

/// What can be clicked in a bubble's text.
enum Link {
    Url(String),
    /// A phone number, as digits with the country code (#162).
    Phone(String),
}

/// The web link or phone number under the pointer in a bubble's text laid
/// out at `at`.
fn link_at(ui: &Ui, text: &std::sync::Arc<egui::Galley>, at: egui::Pos2) -> Option<Link> {
    let pointer = ui.input(|i| i.pointer.hover_pos())?;
    let rect = Rect::from_min_size(at, text.size());
    if !rect.contains(pointer) {
        return None;
    }
    let index: usize = text.cursor_from_pos(pointer - at).index.into();
    let hit = |range: &std::ops::Range<usize>| range.start <= index && index < range.end;
    markup::links(text.text())
        .into_iter()
        .find(|(range, _)| hit(range))
        .map(|(_, url)| Link::Url(url))
        .or_else(|| markup::phones(text.text()).into_iter().find(|(range, _)| hit(range)).map(|(_, number)| Link::Phone(number)))
}

/// The preview of the first link in the draft (#203), looked up while it is
/// typed: what goes out with the message. × sends the link without it.
fn link_draft_card(ui: &mut Ui, p: &Palette, text: &str) {
    let Some(url) = link::first_link(text) else { return };
    if link::is_dropped(url) {
        return;
    }
    let ctx = ui.ctx().clone();
    let found = link::lookup(url, &crate::platform::data_dir().join("links"), move || ctx.request_repaint());
    let preview = match found {
        link::Lookup::Nothing => return,
        link::Lookup::Loading => None,
        link::Lookup::Ready(preview) => Some(preview),
    };
    let mut remove = false;
    Frame::NONE
        .fill(p.raised)
        .corner_radius(R_MD)
        .inner_margin(Margin { left: 8, right: 4, top: 6, bottom: 6 })
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let Some(preview) = &preview else {
                    icons::show(ui, "loader-circle", 16.0, p.muted);
                    ui.label(rich(&crate::trf!("Loading the preview of {}…", "Memuat pratinjau {}…", link::domain(url)), 12.0, Weight::Regular, p.muted));
                    return;
                };
                if let Some(uri) = preview.thumb.as_deref().and_then(|t| widgets::picture_uri(ui.ctx(), t)) {
                    ui.add(egui::Image::from_uri(uri).texture_options(widgets::SHRUNK).fit_to_exact_size(vec2(56.0, 56.0)).maintain_aspect_ratio(false).corner_radius(R_MD));
                }
                let words_w = (ui.available_width() - 34.0).max(80.0);
                ui.vertical(|ui| {
                    ui.set_width(words_w);
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.add(egui::Label::new(rich(&preview.title, 13.0, Weight::SemiBold, p.text)).truncate());
                    if let Some(description) = &preview.description {
                        ui.add(egui::Label::new(rich(description, 12.0, Weight::Regular, p.text_2)).truncate());
                    }
                    ui.add(egui::Label::new(rich(&link::domain(url), 11.5, Weight::Regular, p.muted)).truncate());
                });
            });
            let x = Rect::from_min_size(pos2(ui.min_rect().right() - 24.0, ui.min_rect().top()), vec2(24.0, 24.0));
            remove = ui.put(x, |ui: &mut Ui| widgets::icon_button(ui, "x", 24.0, false)).on_hover_text(tr("Send without the preview", "Kirim tanpa pratinjau")).clicked();
        });
    if remove {
        link::drop_preview(url);
    }
    ui.add_space(8.0);
}

/// The file waiting to be sent: icon, name, size and a remove button.
/// Returns false when the file cannot be sent (missing or too large).
fn attachment_chip(ui: &mut Ui, p: &Palette, attachment: &mut Option<PathBuf>) -> bool {
    let Some(path) = attachment.as_ref() else {
        return true;
    };
    let size = std::fs::metadata(path).map(|m| m.len()).ok();
    let (sendable, note) = match size {
        None => (false, tr("file not found", "file tidak ditemukan").to_owned()),
        Some(n) if n > MAX_FILE_BYTES => (false, crate::trf!("over {} MB", "lebih dari {} MB", MAX_FILE_BYTES / 1024 / 1024)),
        Some(n) if n >= 1024 * 1024 => (true, format!("{:.1} MB", n as f64 / 1024.0 / 1024.0)),
        Some(n) => (true, format!("{} KB", n.div_ceil(1024))),
    };
    let picture = matches!(
        path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(),
        Some("jpg" | "jpeg" | "png")
    );
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut remove = false;
    Frame::NONE
        .fill(p.raised)
        .corner_radius(R_MD)
        .inner_margin(Margin { left: 10, right: 4, top: 4, bottom: 4 })
        .show(ui, |ui| {
            // A picture (a pasted screenshot, say) shows what will be sent.
            if picture && size.is_some() && let Some(uri) = widgets::picture_uri(ui.ctx(), path) {
                ui.add_space(4.0);
                ui.add(egui::Image::from_uri(uri).texture_options(widgets::SHRUNK).max_size(vec2(260.0, 160.0)).corner_radius(R_MD));
                ui.add_space(2.0);
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                icons::show(ui, if picture { "image" } else { "file-text" }, 16.0, p.text_2);
                ui.label(rich(&name, 13.0, Weight::Medium, p.text));
                let color = if sendable { p.muted } else { p.red_text };
                ui.label(rich(&note, 12.0, Weight::Regular, color));
                remove = widgets::icon_button(ui, "x", 24.0, false).on_hover_text(tr("Remove attachment", "Batalkan lampiran")).clicked();
            });
        });
    if remove {
        *attachment = None;
        return true;
    }
    ui.add_space(8.0);
    sendable
}

/// What the composer asks to send.
enum Outgoing {
    /// Text on the wire (`@<number>` for mentions) and the JIDs it mentions.
    Text(String, Vec<String>),
    /// A file with its caption (may be empty).
    File(PathBuf, String),
    Sticker(PathBuf),
    /// A recorded voice note (Ogg Opus), for the chat it was recorded in.
    Voice { session: String, chat: String, path: PathBuf },
}

/// Enter alone sends. `consume_key` ignores extra Shift and Alt, so without
/// this check Shift+Enter would send too instead of reaching the text box as a
/// new line.
fn enter_sends(input: &mut egui::InputState) -> bool {
    !input.modifiers.shift && !input.modifiers.alt && input.consume_key(Modifiers::NONE, Key::Enter)
}

/// What the recording bar asks for.
enum Recording {
    Keep,
    Cancel,
    Send,
    Pause,
    Resume,
    /// Play or pause the paused note.
    Listen,
    /// The held mic slid up: keep recording without holding.
    Lock,
}

/// How long an error about a voice note stays under the composer.
const VOICE_ERROR_FOR: std::time::Duration = std::time::Duration::from_secs(8);

/// The player id of the note being recorded, heard back while paused.
const PREVIEW: &str = "voice-preview";
/// A new bar of the live wave every 60 ms (Pego "Perilaku wave").
const WAVE_EVERY: std::time::Duration = std::time::Duration::from_millis(60);
/// About the last second of bars is drawn full, older ones faded.
const WAVE_FRESH: usize = 16;

/// Height of a wave bar for a microphone level (0 to 1): log scale from 3 to
/// `max` px, so quiet speech still moves; under -50 dB it is a 3 px dot.
fn wave_height(level: f32, max: f32) -> f32 {
    let db = 20.0 * level.max(1e-5).log10();
    let v = ((db + 50.0) / 50.0).clamp(0.0, 1.0);
    3.0 + v * (max - 3.0)
}

/// The live wave: the newest bar enters at the right and the others slide
/// left, smoothly between samples; the last second is full colour.
fn paint_live_wave(ui: &Ui, rect: Rect, wave: &[f32], sampled: Option<std::time::Instant>, color: Color32) {
    const STEP: f32 = 5.0;
    let painter = ui.painter().with_clip_rect(rect);
    let slide = sampled.map(|t| (t.elapsed().as_secs_f32() / WAVE_EVERY.as_secs_f32()).min(1.0)).unwrap_or(0.0) * STEP;
    let fits = (rect.width() / STEP) as usize + 2;
    // A thin baseline, as the bars fill it from the right.
    painter.line_segment([pos2(rect.left(), rect.center().y), pos2(rect.right(), rect.center().y)], Stroke::new(1.0, color.gamma_multiply(0.2)));
    for (age, level) in wave.iter().rev().take(fits).enumerate() {
        let x = rect.right() - 2.0 - age as f32 * STEP - slide + STEP;
        let height = wave_height(*level, rect.height());
        let fill = if age < WAVE_FRESH { color } else { color.gamma_multiply(0.4) };
        painter.rect_filled(Rect::from_center_size(pos2(x, rect.center().y), vec2(3.0, height)), 1.5, fill);
    }
}

/// The whole note's wave while paused, 0..1 of it played.
fn paint_note_wave(ui: &Ui, rect: Rect, wave: &[f32], played: f32, color: Color32, rest: Color32) {
    let bars = ((rect.width() / 5.0) as usize).max(1);
    let step = rect.width() / bars as f32;
    for bar in 0..bars {
        let from = bar * wave.len() / bars;
        let to = ((bar + 1) * wave.len() / bars).max(from + 1).min(wave.len());
        let level = wave.get(from..to).and_then(|w| w.iter().copied().reduce(f32::max)).unwrap_or(0.0);
        let x = rect.left() + step * (bar as f32 + 0.5);
        let done = (bar as f32 + 0.5) / bars as f32 <= played;
        let height = wave_height(level, rect.height());
        ui.painter().rect_filled(Rect::from_center_size(pos2(x, rect.center().y), vec2(3.0, height)), 1.5, if done { color } else { rest });
    }
    if played > 0.0 {
        ui.painter().circle_filled(pos2(rect.left() + rect.width() * played, rect.center().y), 6.0, color);
    }
}

/// A round icon button for the recorder.
fn round_button(ui: &mut Ui, icon: &str, size: f32, fill: Color32, glyph: Color32, outline: Option<Color32>, hint: &str) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    let grow = if response.hovered() { 1.0 } else { 0.0 };
    ui.painter().circle_filled(rect.center(), size / 2.0 + grow, fill);
    if let Some(outline) = outline {
        ui.painter().circle_stroke(rect.center(), size / 2.0 - 0.5, Stroke::new(1.0, outline));
    }
    icons::paint(ui, Rect::from_center_size(rect.center(), vec2(18.0, 18.0)), icon, 18.0, glyph);
    response.on_hover_text(hint).on_hover_cursor(CursorIcon::PointingHand).clicked()
}

/// A key hint chip: "Esc" beside "cancel".
fn key_hint(ui: &mut Ui, p: &Palette, key: &str, what: &str) {
    let galley = ui.painter().layout_no_wrap(key.to_owned(), fonts::mono(11.0), p.text_2);
    let (rect, _) = ui.allocate_exact_size(galley.size() + vec2(10.0, 6.0), Sense::hover());
    ui.painter().rect(rect, 4.0, p.raised, Stroke::new(1.0, p.border), StrokeKind::Inside);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, p.text_2);
    ui.label(rich(what, 12.0, Weight::Regular, p.muted));
}

/// The composer while a voice note records (Pego `v5/VN · Rekam & putar`,
/// `m5/VN 2` and `m5/VN 3`):
/// - recording: 🗑, a red dot and the time, the live wave, ⏸ and send;
/// - paused: 🗑, ▶ to listen, the whole wave as it plays, the time, "Resume"
///   and send.
/// A strip above names the number it goes out from, with Esc and Enter hints.
/// While the microphone opens, or the note is saved, it says so instead.
fn recording_bar(ui: &mut Ui, p: &Palette, note: Option<&mut VoiceNote>, from: &str, compact: bool) -> Recording {
    let saving = note.as_ref().is_none_or(|n| !matches!(n.step, VoiceStep::Recording(_)));
    let (recorder, mut wave, mut sampled) = match note {
        Some(VoiceNote { step: VoiceStep::Recording(recorder), wave, sampled, .. }) => (Some(recorder), Some(wave), Some(sampled)),
        _ => (None, None, None),
    };
    let paused = recorder.as_ref().is_some_and(|r| r.is_paused());
    let recording = recorder.as_ref().is_some_and(|r| r.elapsed() > std::time::Duration::ZERO || r.is_paused());
    let elapsed = recorder.as_ref().map(|r| r.elapsed().as_secs_f32()).unwrap_or(0.0);
    if elapsed >= crate::backend::voice::MAX_SECONDS as f32 {
        return Recording::Send;
    }
    // A new bar every 60 ms while recording; the wave keeps sliding between.
    if let (Some(recorder), Some(wave), Some(sampled)) = (&recorder, wave.as_deref_mut(), sampled.as_deref_mut()) {
        if recording && !paused && sampled.is_none_or(|t| t.elapsed() >= WAVE_EVERY) {
            wave.push(recorder.level());
            *sampled = Some(std::time::Instant::now());
        }
    }
    let listen = player_status_preview();
    if (recording && !paused) || listen.is_some_and(|s| s.playing) || recorder.is_none() {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(16));
    } else {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }
    let mut action = ui.input_mut(|i| {
        if recorder.is_some() && i.consume_key(Modifiers::NONE, Key::Escape) {
            Recording::Cancel
        } else if recording && enter_sends(i) {
            Recording::Send
        } else if recording && i.consume_key(Modifiers::NONE, Key::Space) {
            if paused { Recording::Listen } else { Recording::Pause }
        } else {
            Recording::Keep
        }
    });

    // The strip: what is happening, from which number, and the keys.
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let (icon, label) = if saving {
            ("loader-circle", tr("Saving voice message…", "Menyimpan pesan suara…").to_owned())
        } else if paused {
            ("pause", tr("Paused · listen before sending", "Dijeda · dengarkan dulu sebelum kirim").to_owned())
        } else {
            ("lock", crate::trf!("Recording voice message · sent from {from}", "Merekam voice note · dikirim dari {from}"))
        };
        icons::show(ui, icon, 13.0, p.text_2);
        ui.label(rich(&label, 12.0, Weight::Medium, p.text_2));
        if !saving && !compact {
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                key_hint(ui, p, "Enter", tr("send", "kirim"));
                key_hint(ui, p, "Esc", tr("cancel", "batal"));
            });
        }
    });
    ui.add_space(6.0);

    Frame::NONE
        .fill(p.raised)
        .corner_radius(if compact { 24 } else { R_LG })
        .inner_margin(Margin { left: 6, right: 6, top: 6, bottom: 6 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                ui.set_min_height(40.0);
                if saving {
                    ui.add_space(8.0);
                    ui.label(rich(tr("Saving voice message…", "Menyimpan pesan suara…"), 14.0, Weight::Regular, p.muted));
                    return;
                }
                if round_button(ui, "trash", 36.0, p.red_soft, p.red, None, tr("Delete recording (Esc)", "Hapus rekaman (Esc)")) {
                    action = Recording::Cancel;
                }
                if !recording {
                    ui.label(rich(tr("Getting the microphone ready…", "Menyiapkan mikrofon…"), 14.0, Weight::Regular, p.muted));
                    return;
                }
                let clock = format!("{}:{:02}", elapsed as u32 / 60, elapsed as u32 % 60);
                let right = if paused { 36.0 + 40.0 + 130.0 + 30.0 } else { 36.0 + 40.0 + 20.0 };
                if paused {
                    let listening = listen.is_some_and(|s| s.playing);
                    if round_button(ui, if listening { "pause" } else { "play" }, 36.0, p.primary, p.on_primary, None, tr("Listen (Space)", "Dengarkan (Spasi)")) {
                        action = Recording::Listen;
                    }
                    let played = listen.map(|s| s.position / s.duration.max(0.01)).unwrap_or(0.0);
                    let width = (ui.available_width() - right - 70.0).max(40.0);
                    let (rect, _) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
                    paint_note_wave(ui, rect, wave.as_deref().map(Vec::as_slice).unwrap_or(&[]), played, p.primary, p.border_strong);
                    let heard = listen.map(|s| format!("{}:{:02} / ", s.position as u32 / 60, s.position as u32 % 60)).unwrap_or_default();
                    ui.label(rich_mono(&format!("{heard}{clock}"), 13.0, p.text_2));
                } else {
                    // Blinks once a second while recording.
                    let (dot, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                    let on = (elapsed * 1000.0) as u64 % 1000 < 600;
                    ui.painter().circle_filled(dot.center(), 5.0, if on { p.red } else { p.red.gamma_multiply(0.35) });
                    ui.label(rich_mono(&clock, 14.0, p.text));
                    let width = (ui.available_width() - right).max(40.0);
                    let (rect, _) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
                    paint_live_wave(ui, rect, wave.as_deref().map(Vec::as_slice).unwrap_or(&[]), sampled.as_deref().copied().flatten(), p.primary);
                }
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if round_button(ui, "send", 40.0, p.primary, p.on_primary, None, tr("Send voice message (Enter)", "Kirim pesan suara (Enter)")) {
                        action = Recording::Send;
                    }
                    if paused {
                        let resume = widgets::button(ui, Some("mic"), tr("Resume", "Lanjut rekam"), Kind::Secondary);
                        if resume.clicked() {
                            action = Recording::Resume;
                        }
                    } else if round_button(ui, "pause", 36.0, p.panel, p.text, Some(p.border_strong), tr("Pause (Space)", "Jeda (Spasi)")) {
                        action = Recording::Pause;
                    }
                });
            });
        });
    action
}

/// Playback of the paused note, when it is the one in the player.
fn player_status_preview() -> Option<crate::backend::player::Playback> {
    crate::backend::player::status(PREVIEW)
}


/// Starts recording a voice note for this chat; `held` for the phone
/// layout's hold-to-record.
fn start_voice(voice: &mut Option<VoiceNote>, session: &str, chat: &str, held: bool) {
    let recorder = crate::backend::voice::Recorder::start();
    let mut note = VoiceNote::new(session, chat, VoiceStep::Recording(recorder));
    note.held = held;
    *voice = Some(note);
}

/// The round button at the end of the phone composer (Pego `m5/VN 4`): send
/// when there is something to send, else the mic, which can also be held to
/// record. Returns true when Send was clicked.
#[allow(clippy::too_many_arguments)]
fn send_or_mic(ui: &mut Ui, p: &Palette, voice: &mut Option<VoiceNote>, session: &str, chat: &str, connected: bool, empty: bool, size: f32) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(size, size), if connected { Sense::click_and_drag() } else { Sense::hover() });
    // The icon turns between send and mic with a short crossfade.
    let mic = ui.ctx().animate_bool_with_time(response.id.with("mic"), empty, 0.12);
    let fill = if connected { p.primary } else { p.border_strong };
    let grow = if response.hovered() && connected { 1.0 } else { 0.0 };
    ui.painter().circle_filled(rect.center(), size / 2.0 + grow, fill);
    if mic < 1.0 {
        let icon_rect = Rect::from_center_size(rect.center() + vec2(-1.0, 1.0), vec2(20.0, 20.0));
        icons::paint(ui, icon_rect, "send", 20.0, p.on_primary.gamma_multiply(1.0 - mic));
    }
    if mic > 0.0 {
        icons::paint(ui, Rect::from_center_size(rect.center(), vec2(20.0, 20.0)), "mic", 20.0, p.on_primary.gamma_multiply(mic));
    }
    if !connected {
        return false;
    }
    if !empty {
        return response.on_hover_text(tr("Send", "Kirim")).on_hover_cursor(CursorIcon::PointingHand).clicked();
    }
    // Held a moment: hold-to-record; a short click records hands-free.
    let held_long = response.is_pointer_button_down_on() && ui.input(|i| i.pointer.press_start_time().is_some_and(|t| i.time - t > 0.25));
    if response.is_pointer_button_down_on() {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(30));
    }
    if held_long {
        start_voice(voice, session, chat, true);
    } else {
        let hint = tr("Record a voice message (hold to talk)", "Rekam pesan suara (tahan untuk bicara)");
        if response.on_hover_text(hint).on_hover_cursor(CursorIcon::PointingHand).clicked() {
            start_voice(voice, session, chat, false);
        }
    }
    false
}

/// The phone layout's hold-to-record (Pego `m5/VN 1`): a pill with the red
/// dot, the time and the live wave, the mic with a lime ring that grows with
/// the voice, a lock to slide up to, and "slide left to cancel".
fn held_bar(ui: &mut Ui, p: &Palette, note: &mut VoiceNote) -> Recording {
    let VoiceStep::Recording(recorder) = &note.step else { return Recording::Keep };
    let elapsed = recorder.elapsed().as_secs_f32();
    let level = recorder.level();
    if elapsed > 0.0 && note.sampled.is_none_or(|t| t.elapsed() >= WAVE_EVERY) {
        note.wave.push(level);
        note.sampled = Some(std::time::Instant::now());
    }
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(16));
    // Where the pointer went since the press: left cancels, up locks.
    let (down, moved) = ui.input(|i| {
        let moved = i.pointer.press_origin().zip(i.pointer.latest_pos()).map(|(from, to)| to - from).unwrap_or_default();
        (i.pointer.primary_down(), moved)
    });
    let mut action = if !down {
        // Let go: a real note goes out, a slip of the finger does not.
        if elapsed >= 0.5 { Recording::Send } else { Recording::Cancel }
    } else if moved.x < -90.0 {
        Recording::Cancel
    } else if moved.y < -70.0 {
        Recording::Lock
    } else {
        Recording::Keep
    };
    if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
        action = Recording::Cancel;
    }
    // The lock above the mic rises as the finger does.
    let rise = (-moved.y).clamp(0.0, 70.0) / 70.0;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let pill_w = ui.available_width() - 66.0;
        Frame::NONE.fill(p.raised).corner_radius(24).inner_margin(Margin { left: 14, right: 12, top: 8, bottom: 8 }).show(ui, |ui| {
            ui.set_width(pill_w - 26.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let (dot, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                let on = (elapsed * 1000.0) as u64 % 1000 < 600;
                ui.painter().circle_filled(dot.center(), 5.0, if on { p.red } else { p.red.gamma_multiply(0.35) });
                ui.label(rich_mono(&format!("{}:{:02}", elapsed as u32 / 60, elapsed as u32 % 60), 14.0, p.text));
                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
                paint_live_wave(ui, rect, &note.wave, note.sampled, p.primary);
            });
        });
        let (rect, _) = ui.allocate_exact_size(vec2(52.0, 52.0), Sense::hover());
        // The ring grows 1.0 to 1.35 times with the voice, smoothed over 120 ms.
        let loud = ((wave_height(level, 32.0) - 3.0) / 29.0).clamp(0.0, 1.0);
        let smooth = ui.ctx().animate_value_with_time(egui::Id::unique("voice_ring"), loud, 0.12);
        ui.painter().circle_filled(rect.center(), 26.0 * (1.0 + 0.35 * smooth), p.accent.gamma_multiply(0.85));
        ui.painter().circle_filled(rect.center(), 24.0, p.primary);
        icons::paint(ui, Rect::from_center_size(rect.center(), vec2(20.0, 20.0)), "mic", 20.0, p.on_primary);
        let lock = Rect::from_center_size(rect.center() - vec2(0.0, 64.0 + 20.0 * rise), vec2(34.0, 54.0));
        ui.painter().rect(lock, 17.0, p.panel, Stroke::new(1.0, p.border), StrokeKind::Inside);
        let lock_color = if rise > 0.9 { p.primary } else { p.text_2 };
        icons::paint(ui, Rect::from_center_size(lock.center() - vec2(0.0, 10.0), vec2(16.0, 16.0)), "lock", 16.0, lock_color);
        icons::paint(ui, Rect::from_center_size(lock.center() + vec2(0.0, 12.0), vec2(14.0, 14.0)), "chevron-up", 14.0, p.muted);
    });
    ui.vertical_centered(|ui| {
        let slide = (-moved.x).clamp(0.0, 90.0) / 90.0;
        let color = if slide > 0.6 { p.red_text } else { p.muted };
        ui.label(rich(tr("« Slide left to cancel", "« Geser ke kiri untuk batal"), 12.0, Weight::Regular, color));
    });
    action
}

/// Each frame, outside the composer: a voice note whose chat is no longer on
/// screen (back to the chat list, another page, its window closed) stops
/// recording, so the mic is released. One still saving is sent to its chat
/// once saved, or its file deleted when that number is offline.
pub fn voice_off_screen(ctx: &egui::Context, state: &mut State, sessions: &[SessionView], open: Option<(&str, &str)>) -> Vec<Command> {
    let Some(note) = state.voice.as_mut() else { return Vec::new() };
    if open == Some((note.session.as_str(), note.chat.as_str())) {
        return Vec::new();
    }
    let VoiceStep::Saving(saved) = &note.step else {
        state.voice = None;
        return Vec::new();
    };
    match saved.try_recv() {
        Err(std::sync::mpsc::TryRecvError::Empty) => {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
            Vec::new()
        }
        Ok(Ok(path)) => {
            let connected = sessions.iter().any(|s| s.id == note.session && s.status == Status::Connected);
            let VoiceNote { session, chat, .. } = state.voice.take().expect("checked above");
            if connected {
                vec![Command::SendVoice { id: session, chat, path }]
            } else {
                let _ = std::fs::remove_file(&path);
                Vec::new()
            }
        }
        _ => {
            state.voice = None;
            Vec::new()
        }
    }
}

/// Moves the composer's voice note along. `Some` holds what to send (to the
/// chat the note belongs to); `Err` hides the rest of the composer while the
/// note records or saves here.
fn voice_note(ui: &mut Ui, p: &Palette, state: &mut State, session: &SessionView, chat: &str, compact: bool) -> Result<Option<Outgoing>, ()> {
    let Some(note) = state.voice.as_mut() else { return Ok(None) };
    let here = note.session == session.id && note.chat == chat;
    let failed = |e: String| VoiceStep::Failed(e, std::time::Instant::now());
    match &mut note.step {
        // Saving goes on whichever chat is open, and is sent to its own.
        VoiceStep::Saving(saved) => match saved.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
                if here {
                    recording_bar(ui, p, None, &session.name, compact);
                    return Err(());
                }
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => note.step = failed(tr("The voice message could not be processed", "Pesan suara gagal diproses").to_owned()),
            Ok(Err(e)) => note.step = failed(e),
            Ok(Ok(path)) if here && session.status != Status::Connected => {
                // Not sent, so not kept.
                let _ = std::fs::remove_file(&path);
                note.step = failed(crate::trf!("{} is not connected, the voice message cannot be sent yet", "{} tidak terhubung, pesan suara belum bisa dikirim", session.name));
            }
            Ok(Ok(path)) => {
                let VoiceNote { session, chat, .. } = state.voice.take().expect("checked above");
                return Ok(Some(Outgoing::Voice { session, chat, path }));
            }
        },
        // Another chat opened: the recording (or its error) is left behind.
        _ if !here => state.voice = None,
        VoiceStep::Recording(recorder) => {
            if let crate::backend::voice::Mic::Failed(e) = recorder.poll() {
                note.step = failed(e);
                return Ok(None);
            }
            // The paused note arrived from the recording thread: play it.
            if let Some(pcm) = note.preview.as_ref().and_then(|r| r.try_recv().ok()) {
                note.preview = None;
                crate::backend::player::play_buffer(PREVIEW, pcm);
            }
            let asked = if note.held { held_bar(ui, p, note) } else { recording_bar(ui, p, Some(note), &session.name, compact) };
            match asked {
                Recording::Keep => {}
                Recording::Lock => {
                    if let Some(note) = state.voice.as_mut() {
                        note.held = false;
                    }
                }
                Recording::Cancel => {
                    crate::backend::player::forget(PREVIEW);
                    state.voice = None;
                }
                Recording::Pause => {
                    if let Some(VoiceNote { step: VoiceStep::Recording(recorder), .. }) = state.voice.as_mut() {
                        recorder.pause();
                    }
                }
                Recording::Resume => {
                    crate::backend::player::forget(PREVIEW);
                    if let Some(VoiceNote { step: VoiceStep::Recording(recorder), sampled, .. }) = state.voice.as_mut() {
                        recorder.resume();
                        *sampled = None;
                    }
                }
                Recording::Listen => {
                    if crate::backend::player::status(PREVIEW).is_some() {
                        crate::backend::player::toggle(PREVIEW, Path::new(""));
                    } else if let Some(note) = state.voice.as_mut() {
                        if let VoiceStep::Recording(recorder) = &note.step {
                            note.preview = Some(recorder.preview());
                        }
                    }
                }
                Recording::Send => {
                    crate::backend::player::forget(PREVIEW);
                    if let Some(note) = state.voice.as_mut() {
                        let VoiceStep::Recording(recorder) = std::mem::replace(&mut note.step, VoiceStep::Failed(String::new(), std::time::Instant::now())) else {
                            unreachable!("matched above")
                        };
                        note.step = VoiceStep::Saving(recorder.finish(crate::platform::data_dir().join("voice")));
                    }
                }
            }
            return Err(());
        }
        VoiceStep::Failed(_, since) => {
            let left = VOICE_ERROR_FOR.saturating_sub(since.elapsed());
            if left.is_zero() {
                state.voice = None;
            } else {
                ui.ctx().request_repaint_after(left);
            }
        }
    }
    Ok(None)
}

fn composer(
    ui: &mut Ui,
    p: &Palette,
    state: &mut State,
    to: &str,
    chat: &str,
    session: &SessionView,
    book: &Book,
    several: bool,
    compact: bool,
) -> Option<Outgoing> {
    swap_draft(state, &session.id, chat);
    let connected = session.status == Status::Connected;
    let id = ui.make_persistent_id("composer_text");
    let opened = take_open_focus(ui, state);
    match voice_note(ui, p, state, session, chat, compact) {
        Err(()) => {
            // A voice note hides the text box: drop the request, so the focus
            // does not jump there later.
            state.focus_composer = false;
            return None;
        }
        Ok(Some(voice)) => return Some(voice),
        Ok(None) => {}
    }
    if opened {
        ui.memory_mut(|m| m.request_focus(id));
    }
    let mut mention = mention_input(ui, state, book, session, chat, id);
    if let Some(rx) = &state.picking {
        match rx.try_recv() {
            Ok(picked) => {
                if picked.is_some() {
                    state.attachment = picked;
                }
                state.picking = None;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => state.picking = None,
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }
    if let Some(rx) = &state.camera {
        match rx.try_recv() {
            Ok(Ok(photo)) => {
                state.attachment = Some(photo);
                state.camera = None;
            }
            Ok(Err(why)) => {
                state.attach_note = Some((why, std::time::Instant::now()));
                state.camera = None;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => state.camera = None,
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }
    if let Some((note, at)) = &state.attach_note {
        if at.elapsed() < ATTACH_NOTE_FOR {
            ui.label(rich(note, 12.0, Weight::Regular, p.red_text));
            ui.ctx().request_repaint_after(ATTACH_NOTE_FOR.saturating_sub(at.elapsed()));
        } else {
            state.attach_note = None;
        }
    }
    let (dropped, hovering) = ui.input(|i| {
        (i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).find(|p| p.is_file()), !i.raw.hovered_files.is_empty())
    });
    if dropped.is_some() {
        state.attachment = dropped;
    }
    // Ctrl+V with a picture on the clipboard (a screenshot, a copied image)
    // attaches it like the paperclip does; text still pastes into the box.
    let pasted = ui.input(|i| {
        i.events.iter().find_map(|e| match e {
            egui::Event::PasteImage(image) => Some(image.clone()),
            _ => None,
        })
    });
    let focus = ui.memory(|m| m.focused());
    // Cmd+V on a file copied in Finder arrives as its name; attach the file
    // instead, as dropping it would, and keep the name out of the text box.
    let pasted_text = ui.input(|i| {
        i.events.iter().find_map(|e| match e {
            egui::Event::Paste(text) => Some(text.clone()),
            _ => None,
        })
    });
    if let Some(text) = pasted_text.filter(|_| focus.is_none() || focus == Some(id)) {
        if let Some(file) = copied_file(&text, &clipboard_files()).filter(|f| f.is_file()) {
            state.attachment = Some(file);
            ui.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Paste(t) if *t == text)));
            ui.memory_mut(|m| m.request_focus(id));
        }
    }
    if let Some(image) = pasted.filter(|_| focus.is_none() || focus == Some(id)) {
        match save_pasted_image(&image, &crate::platform::data_dir().join("pasted")) {
            Ok(path) => {
                state.attachment = Some(path);
                ui.memory_mut(|m| m.request_focus(id));
            }
            Err(e) => log::warn!("cannot keep a pasted image: {e}"),
        }
    }
    // Enter belongs to the `@` picker while it is open; Shift+Enter is a new line.
    let mut send = connected && !mention.picked && ui.memory(|m| m.has_focus(id)) && ui.input_mut(enter_sends);
    if !mention.picked && ui.memory(|m| m.has_focus(id)) {
        continue_list(ui, &mut state.composer, id);
    }
    let mut sendable = true;
    let mut sticker_sent = None;
    let mut edit_rect = None;
    let text = &mut state.composer;
    let border = if hovering { p.primary } else { p.border_strong };
    // Lays the typed text out like bubbles do, so emoji show in colour while typing.
    let text_color = p.text;
    let mut layouter = |ui: &Ui, buffer: &dyn egui::TextBuffer, wrap_width: f32| {
        let mut job = egui::text::LayoutJob::default();
        let format = egui::text::TextFormat::simple(fonts::ui(14.0, Weight::Regular), text_color);
        emoji::append(&mut job, buffer.as_str(), format.clone());
        if job.sections.is_empty() {
            // Keeps the line height (and caret) of an empty box.
            job.append("", 0.0, format);
        }
        job.wrap.max_width = wrap_width;
        ui.painter().fonts_mut(|f| f.layout_job(job))
    };
    if compact {
        // Phone (Pego m5/Chat): emoji, text and attachments in one pill, a round send button.
        sendable = attachment_chip(ui, p, &mut state.attachment);
        if state.attachment.is_none() {
            link_draft_card(ui, p, text);
        }
        let hint = if state.attachment.is_some() { tr("Add a caption", "Tambahkan keterangan") } else { tr("Type a reply", "Ketik balasan") };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let pill_w = ui.available_width() - 56.0;
            let forest = theme::template().top_nav();
            let pill = Frame::NONE
                .fill(if forest { p.raised } else { p.panel })
                .stroke(if forest { Stroke::NONE } else { Stroke::new(1.0, border) })
                .corner_radius(24)
                .inner_margin(Margin { left: 8, right: 8, top: 6, bottom: 6 });
            pill.show(ui, |ui| {
                ui.set_width(pill_w - 16.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    let smile = widgets::icon_button(ui, "smile", 32.0, false).on_hover_text("Emoji");
                    emoji::picker(ui, &smile, id, text);
                    let edit_w = (ui.available_width() - 104.0).max(60.0);
                    let edit = ui.add(
                        egui::TextEdit::multiline(text)
                            .id(id)
                            .layouter(&mut layouter)
                            .frame(Frame::NONE)
                            .hint_text(rich(hint, 15.0, Weight::Regular, p.muted))
                            .font(fonts::ui(14.0, Weight::Regular))
                            .return_key(KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter))
                            .event_filter(composer_filter(mention.picked))
                            .desired_rows(1)
                            .desired_width(edit_w),
                    );
                    edit_rect = Some(edit.rect);
                    let sticker = widgets::icon_button(ui, "sticker", 32.0, false).on_hover_text(tr("Sticker", "Stiker"));
                    sticker_sent = stickers::picker(ui, &sticker, book, connected);
                    let busy = state.picking.is_some() || state.camera.is_some();
                    let clip = widgets::icon_button(ui, "paperclip", 32.0, busy).on_hover_text(tr("Attach", "Lampirkan"));
                    if let Some(pick) = attach_menu(ui, &clip, busy) {
                        start_attach(ui.ctx(), Attaching { picking: &mut state.picking, camera: &mut state.camera, contact: &mut state.contact_pick }, pick, &session.id, chat);
                    }
                });
            });
            let empty = text.trim().is_empty() && state.attachment.is_none();
            send |= send_or_mic(ui, p, &mut state.voice, &session.id, chat, connected, empty, 48.0);
        });
        if !connected {
            ui.add_space(4.0);
            ui.label(rich(&crate::trf!("{} is not connected, messages cannot be sent yet", "{} tidak terhubung, pesan belum bisa dikirim", session.name), 12.0, Weight::Regular, p.red_text));
        }
    } else {
    // Mint: the box floats over the thread, a little see-through. egui cannot
    // blur what is behind it, so it stays opaque enough to read on.
    let (fill, shadow) = if theme::mint() {
        (p.panel.gamma_multiply(0.92), egui::Shadow { offset: [0, 6], blur: 20, spread: 0, color: Color32::from_black_alpha(22) })
    } else {
        (p.panel, egui::Shadow::NONE)
    };
    Frame::NONE
        .fill(fill)
        .shadow(shadow)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(if theme::mint() { 18 } else { R_LG })
        .inner_margin(Margin { left: 14, right: 12, top: 12, bottom: 10 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            sendable = attachment_chip(ui, p, &mut state.attachment);
            if state.attachment.is_none() {
                link_draft_card(ui, p, text);
            }
            let hint = if hovering {
                tr("Drop the file here to attach it", "Lepas file di sini untuk melampirkan").to_owned()
            } else if state.attachment.is_some() {
                tr("Add a caption (optional)", "Tambahkan keterangan (opsional)").to_owned()
            } else {
                crate::trf!("Reply to {to}", "Balas ke {to}")
            };
            let edit = ui.add(
                egui::TextEdit::multiline(text)
                    .id(id)
                    .layouter(&mut layouter)
                    .frame(Frame::NONE)
                    .hint_text(rich(&hint, 14.0, Weight::Regular, p.muted))
                    .font(fonts::ui(14.0, Weight::Regular))
                    .return_key(KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter))
                    .event_filter(composer_filter(mention.picked))
                    .desired_rows(1)
                    .desired_width(f32::INFINITY),
            );
            edit_rect = Some(edit.rect);
            ui.add_space(6.0);
            let empty = text.trim().is_empty() && state.attachment.is_none();
            widgets::row(
                ui,
                32.0,
                |ui| {
                    let busy = state.picking.is_some() || state.camera.is_some();
                    let clip = widgets::icon_button(ui, "paperclip", 28.0, busy)
                        .on_hover_text(tr("Attach (or drag a file here)", "Lampirkan (atau seret file ke sini)"));
                    if let Some(pick) = attach_menu(ui, &clip, busy) {
                        start_attach(ui.ctx(), Attaching { picking: &mut state.picking, camera: &mut state.camera, contact: &mut state.contact_pick }, pick, &session.id, chat);
                    }
                    let smile = widgets::icon_button(ui, "smile", 28.0, false).on_hover_text("Emoji");
                    emoji::picker(ui, &smile, id, text);
                    let sticker = widgets::icon_button(ui, "sticker", 28.0, false).on_hover_text(tr("Sticker", "Stiker"));
                    sticker_sent = stickers::picker(ui, &sticker, book, connected);
                    ui.add_space(8.0);
                    // Mint names the number in a chip beside the send button instead.
                    let note = if connected && several && theme::mint() {
                        String::new()
                    } else if connected && several {
                        crate::trf!(
                            "Replying from {} · locked to the recipient's number",
                            "Membalas dari {} · dikunci ke nomor penerima",
                            super::devices::chip_label(session)
                        )
                    } else if connected {
                        tr("Enter to send, Shift+Enter for a new line", "Enter kirim, Shift+Enter baris baru").to_owned()
                    } else {
                        crate::trf!("{} is not connected, messages cannot be sent yet", "{} tidak terhubung, pesan belum bisa dikirim", session.name)
                    };
                    let color = if connected { p.muted } else { p.red_text };
                    ui.add(egui::Label::new(rich(&note, 12.0, Weight::Regular, color)).truncate());
                },
                |ui| {
                    // Send turns into the mic while there is nothing to send.
                    if empty {
                        let button = ui.add_enabled_ui(connected, |ui| widgets::button(ui, Some("mic"), tr("Record", "Rekam"), Kind::Primary));
                        if connected && button.inner.on_hover_text(tr("Record a voice message", "Rekam pesan suara")).clicked() {
                            start_voice(&mut state.voice, &session.id, chat, false);
                        }
                    } else {
                        let button = ui.add_enabled_ui(connected, |ui| {
                            widgets::button(ui, Some("arrow-up"), tr("Send", "Kirim"), Kind::Primary)
                        });
                        send |= connected && button.inner.clicked();
                    }
                    ui.add_space(8.0);
                    if theme::mint() {
                        // The number the reply goes out from, as a chip; the queue only while it holds something.
                        if several {
                            let width = ui.painter().layout_no_wrap(super::devices::chip_label(session), fonts::ui(11.0, Weight::Medium), p.text_2).size().x + 38.0;
                            let (rect, chip) = ui.allocate_exact_size(vec2(width, 20.0), Sense::hover());
                            number_chip(ui, p, rect.min, session);
                            chip.on_hover_text(crate::trf!(
                                "Replying from {} · locked to the recipient's number",
                                "Membalas dari {} · dikunci ke nomor penerima",
                                super::devices::chip_label(session)
                            ));
                        }
                        if session.queue > 0 {
                            ui.label(rich(&crate::trf!("Queued {}", "Antre {}", session.queue), 12.0, Weight::Regular, p.muted))
                                .on_hover_text(tr("Messages waiting to go out, about 4 s apart", "Pesan yang menunggu dikirim, berjarak ± 4 dtk"));
                        }
                        return;
                    }
                    let queue = if session.queue == 0 {
                        tr("Queued 0", "Antre 0").to_owned()
                    } else {
                        crate::trf!("Queued {} · ~4 s pause per message", "Antre {} · jeda ± 4 dtk per pesan", session.queue)
                    };
                    ui.label(rich(&queue, 12.0, Weight::Regular, p.muted));
                },
            );
        });
    }
    if let Some(rect) = edit_rect {
        mention_popup(ui, p, state, &mut mention, rect, id);
    }
    if let Some(VoiceNote { step: VoiceStep::Failed(error, _), .. }) = &state.voice {
        ui.add_space(4.0);
        ui.label(rich(error, 12.0, Weight::Regular, p.red_text));
    }
    if let Some(path) = sticker_sent {
        return Some(Outgoing::Sticker(path));
    }
    let message = state.composer.trim();
    if !send || !sendable || (message.is_empty() && state.attachment.is_none()) {
        return None;
    }
    let message = message.to_owned();
    state.composer.clear();
    let picks = std::mem::take(&mut state.mention_picks);
    ui.memory_mut(|m| m.request_focus(id));
    Some(match state.attachment.take() {
        Some(path) => Outgoing::File(path, message),
        None => {
            let members = state.members_now.get(&crate::backend::Typing::key(&session.id, chat)).map(Vec::as_slice).unwrap_or_default();
            let (text, mentions) = wire_text(chat.ends_with("@g.us"), &message, &picks, members);
            Outgoing::Text(text, mentions)
        }
    })
}

/// The text to send and its mentioned JIDs. Only a group has mentions; a
/// private chat sends the text as typed, whatever picks are left over.
/// `@all` mentions every member (#194).
fn wire_text(group: bool, message: &str, picks: &[(String, String)], members: &[crate::backend::Member]) -> (String, Vec<String>) {
    if group {
        let (text, jids) = mention::to_wire(message, picks);
        let jids = mention::with_everyone(&text, jids, members);
        (text, jids)
    } else {
        (message.to_owned(), Vec::new())
    }
}

/// Whether the text box takes the keyboard this frame because its chat was
/// just opened. egui drops the focus of a box when a click lands elsewhere,
/// and the click on the chat's row is such a click when the list and the text
/// box share a frame: the request then waits for the frame after it.
fn take_open_focus(ui: &Ui, state: &mut State) -> bool {
    if !state.focus_composer {
        return false;
    }
    if ui.input(|i| i.pointer.any_down() || i.pointer.any_click()) {
        ui.ctx().request_repaint();
        return false;
    }
    state.focus_composer = false;
    true
}

/// Shift+Enter (or Alt+Enter) inside a list: starts the next item, or ends the
/// list on an empty one, in place of the text box's plain new line. With a
/// selection the text box handles the key itself.
fn continue_list(ui: &Ui, text: &mut String, id: egui::Id) {
    let pressed = ui.input(|i| (i.modifiers.shift || i.modifiers.alt) && i.key_pressed(Key::Enter));
    if !pressed {
        return;
    }
    let mut edit = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
    let cursor = match edit.cursor.char_range() {
        Some(range) if range.is_empty() => range.primary.index.0,
        Some(_) => return,
        None => text.chars().count(),
    };
    let Some((changed, cursor)) = lists::new_line(text, cursor) else { return };
    ui.input_mut(|i| {
        let modifiers = i.modifiers;
        i.consume_key(modifiers, Key::Enter);
    });
    *text = changed;
    edit.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(cursor))));
    edit.store(ui.ctx(), id);
}

/// Keys the composer keeps for itself. egui moves focus on Tab and drops it on
/// Esc before our code runs, so while the picker is open it must hold both:
/// they are the picker's pick and close keys. Closed: TextEdit's own default.
fn composer_filter(picker_open: bool) -> egui::EventFilter {
    egui::EventFilter { tab: picker_open, horizontal_arrows: true, vertical_arrows: true, escape: picker_open }
}

/// The `@` picker for this frame: what it lists, and where the `@` sits.
#[derive(Default)]
struct MentionInput {
    /// Rows to show (empty while loading or closed).
    list: Vec<mention::Candidate>,
    /// Members not loaded yet: a "Memuat anggota…" row.
    loading: bool,
    /// The picker owns Enter (and Tab) this frame.
    picked: bool,
    /// Byte offset of the `@` and the cursor in characters.
    at: usize,
    cursor: usize,
}

/// Reads the cursor, decides whether the picker is open and handles its keys
/// (Up/Down, Enter/Tab, Esc) before the text box sees them.
fn mention_input(ui: &mut Ui, state: &mut State, book: &Book, session: &SessionView, chat_jid: &str, id: egui::Id) -> MentionInput {
    let mut out = MentionInput::default();
    let key = crate::backend::Typing::key(&session.id, chat_jid);
    if state.mention_chat != key {
        // Another chat (group or not): its picks do not apply.
        state.mention_picks.clear();
        state.mention_sel = 0;
        state.mention_dismissed = None;
        state.mention_query.clear();
        state.mention_chat = key.clone();
    }
    if !chat_jid.ends_with("@g.us") {
        return out;
    }
    if !ui.memory(|m| m.has_focus(id)) {
        return out;
    }
    let cursor = composer_cursor(ui, id, &state.composer);
    let Some((at, query)) = mention::active_query(&state.composer, cursor) else {
        state.mention_dismissed = None;
        return out;
    };
    if state.mention_dismissed == Some(at) {
        return out;
    }
    if query != state.mention_query {
        state.mention_sel = 0;
        state.mention_query = query.clone();
    }
    (out.at, out.cursor) = (at, cursor);
    match state.members_now.get(&key) {
        None => out.loading = true,
        Some(members) => out.list = mention::candidates(book, members, &query),
    }
    if out.list.is_empty() {
        return out;
    }
    out.picked = true;
    let len = out.list.len();
    state.mention_sel = state.mention_sel.min(len - 1);
    let (down, up, enter, tab, esc) = ui.input_mut(|i| {
        (
            i.consume_key(Modifiers::NONE, Key::ArrowDown),
            i.consume_key(Modifiers::NONE, Key::ArrowUp),
            i.consume_key(Modifiers::NONE, Key::Enter),
            i.consume_key(Modifiers::NONE, Key::Tab),
            i.consume_key(Modifiers::NONE, Key::Escape),
        )
    });
    if down {
        state.mention_sel = (state.mention_sel + 1) % len;
    }
    if up {
        state.mention_sel = (state.mention_sel + len - 1) % len;
    }
    if esc {
        state.mention_dismissed = Some(at);
        out.list.clear();
        out.picked = false;
    } else if enter || tab {
        let chosen = state.mention_sel;
        apply_mention(ui, state, &out, chosen, id);
        out.list.clear();
    }
    out
}

/// The caret in characters, the end of the text when there is no caret yet.
fn composer_cursor(ui: &Ui, id: egui::Id, text: &str) -> usize {
    egui::TextEdit::load_state(ui.ctx(), id)
        .and_then(|st| st.cursor.char_range())
        .map_or(text.chars().count(), |r| r.primary.index.0)
}

/// Puts `@Name ` in place of the `@query`, remembers it, and moves the cursor
/// to just after it.
fn apply_mention(ui: &Ui, state: &mut State, input: &MentionInput, row: usize, id: egui::Id) {
    let Some(c) = input.list.get(row) else { return };
    // The text may have changed since the picker was computed: look again.
    let now = composer_cursor(ui, id, &state.composer);
    let Some((at, _)) = mention::active_query(&state.composer, now) else { return };
    let Some((text, cursor)) = mention::insert_pick(&state.composer, at, now, &c.name) else { return };
    state.composer = text;
    let pick = (format!("@{}", c.name), c.jid.clone());
    if !state.mention_picks.contains(&pick) {
        state.mention_picks.push(pick);
    }
    state.mention_dismissed = None;
    state.mention_query.clear();
    let mut edit = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
    edit.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(cursor))));
    edit.store(ui.ctx(), id);
    ui.memory_mut(|m| m.request_focus(id));
    ui.ctx().request_repaint();
}

/// Draws the picker above the text box; a click on a row picks it.
fn mention_popup(ui: &mut Ui, p: &Palette, state: &mut State, input: &mut MentionInput, edit: Rect, id: egui::Id) {
    let rows = if !input.list.is_empty() {
        mention::Rows::List(&input.list)
    } else if input.loading {
        mention::Rows::Loading
    } else {
        return;
    };
    if let Some(row) = mention::popup(ui, p, edit.left_top(), edit.width(), rows, state.mention_sel) {
        apply_mention(ui, state, input, row, id);
    }
}

/// The narrowest the chat may get with the panel beside it: its header
/// (name, number chip, call buttons, Done) and composer need this much.
const CHAT_MIN: f32 = 640.0;
/// Space between the chat and the panel beside it.
const PANEL_GAP: f32 = 12.0;

/// Makes a profile picture at `rect` open the photo viewer (#92) when
/// clicked; one without a picture stays as it is. `session` is the number
/// to ask WhatsApp through, else any connected one.
fn photo_target(ui: &Ui, rect: Rect, session: Option<&str>, jid: &str, title: &str, picture: Option<&Path>) {
    let Some(picture) = picture.filter(|_| !crate::ui::privacy::hide_names()) else { return };
    let response = ui.interact(rect, ui.scope_id().with(("photo", jid, rect.min.x as i32, rect.min.y as i32)), Sense::click());
    if response.on_hover_cursor(CursorIcon::ZoomIn).on_hover_text(tr("View photo", "Lihat foto")).clicked() {
        let ask = (session.map(str::to_owned), jid.to_owned(), title.to_owned(), picture.to_path_buf());
        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("photo_ask"), ask));
    }
}

/// Opens the photo a picture asked for, and asks WhatsApp for its full size.
fn open_photo(ctx: &egui::Context, state: &mut State, sessions: &[SessionView], commands: &mut Vec<Command>) {
    let ask: Option<(Option<String>, String, String, PathBuf)> = ctx.data_mut(|d| d.remove_temp(egui::Id::unique("photo_ask")));
    let Some((session, jid, title, preview)) = ask else { return };
    let session = session.or_else(|| sessions.iter().find(|s| s.status == Status::Connected).map(|s| s.id.clone()));
    if let Some(id) = session.filter(|_| !state.full_avatars.contains_key(&jid)) {
        commands.push(Command::AvatarFull { id, jid: jid.clone() });
    }
    state.photo_view = Some(crate::ui::photo_view::Viewer { jid, title, preview: Some(preview) });
}

/// The contact panel's content, scrolling: the contact, or a group with its
/// members (#91). Returns the member whose chat was asked for.
#[allow(clippy::too_many_arguments)]
fn contact_panel(ui: &mut Ui, p: &Palette, book: &Book, chat: &Chat, avatars: &Avatars, webhook: &str, info: Option<&crate::backend::GroupInfo>, picked: &mut Option<MediaClick>) -> Option<String> {
    let mut open = None;
    ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        contact(ui, p, book, chat, avatars, webhook);
        ui.add_space(20.0);
        *picked = gallery_section(ui, p, chat);
        if chat.is_group() {
            ui.add_space(20.0);
            open = group_details(ui, p, book, chat, avatars, info);
        }
    });
    open
}

/// What a chat's gallery lists (#185), newest first: photos and videos,
/// web links in the text, and documents.
struct Gallery<'a> {
    media: Vec<&'a ChatMsg>,
    links: Vec<(&'a ChatMsg, String)>,
    docs: Vec<&'a ChatMsg>,
}

fn gallery(chat: &Chat) -> Gallery<'_> {
    let mut found = Gallery { media: Vec::new(), links: Vec::new(), docs: Vec::new() };
    for m in chat.messages.iter().rev().filter(|m| !m.deleted) {
        match m.media.as_ref().map(|media| media.kind.as_str()) {
            Some("image" | "video") => found.media.push(m),
            Some("document") => found.docs.push(m),
            _ => {}
        }
        for (_, url) in markup::links(&m.text) {
            found.links.push((m, url));
        }
    }
    found
}

/// How many of each the gallery shows before "Show all".
const GALLERY_MEDIA: usize = 12;
const GALLERY_LIST: usize = 8;

/// "Media, links and docs" (#185): three tabs over what the chat carries. A
/// photo, video or document is opened (or downloaded) like from its bubble;
/// a link opens in the browser.
fn gallery_section(ui: &mut Ui, p: &Palette, chat: &Chat) -> Option<MediaClick> {
    let found = gallery(chat);
    let mut picked = None;
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 10.0;
        widgets::section_label(ui, tr("Media, links and docs", "Media, tautan, dan dokumen"));
        let tab_id = ui.make_persistent_id(("gallery_tab", &chat.jid));
        let mut tab: usize = ui.data(|d| d.get_temp(tab_id)).unwrap_or(0);
        let labels = [
            format!("{} {}", tr("Media", "Media"), found.media.len()),
            format!("{} {}", tr("Links", "Tautan"), found.links.len()),
            format!("{} {}", tr("Docs", "Dokumen"), found.docs.len()),
        ];
        widgets::tabs(ui, &labels.iter().map(String::as_str).collect::<Vec<_>>(), &mut tab);
        ui.data_mut(|d| d.insert_temp(tab_id, tab));
        let all_id = ui.make_persistent_id(("gallery_all", &chat.jid, tab));
        let all: bool = ui.data(|d| d.get_temp(all_id)).unwrap_or(false);
        let (count, limit, empty) = match tab {
            0 => (found.media.len(), GALLERY_MEDIA, tr("No photos or videos yet", "Belum ada foto atau video")),
            1 => (found.links.len(), GALLERY_LIST, tr("No links yet", "Belum ada tautan")),
            _ => (found.docs.len(), GALLERY_LIST, tr("No documents yet", "Belum ada dokumen")),
        };
        if count == 0 {
            ui.label(rich(empty, 12.0, Weight::Regular, p.muted));
            return;
        }
        let shown = if all { count } else { count.min(limit) };
        match tab {
            0 => picked = gallery_grid(ui, p, &found.media[..shown]),
            1 => gallery_links(ui, p, &found.links[..shown]),
            _ => picked = gallery_docs(ui, p, &found.docs[..shown]),
        }
        if count > limit {
            let label = if all { tr("Show less", "Tampilkan lebih sedikit").to_owned() } else { crate::trf!("Show all ({count})", "Tampilkan semua ({count})") };
            if ui.add(egui::Button::new(rich(&label, 12.5, Weight::Medium, p.primary)).frame(false)).clicked() {
                ui.data_mut(|d| d.insert_temp(all_id, !all));
            }
        }
    });
    picked
}

/// What a click on a photo, video or document in the gallery does: the same
/// as on its bubble, without playing in place.
fn gallery_click(m: &ChatMsg, media: &Media) -> Option<MediaClick> {
    let Some(file) = &media.file else { return Some(MediaClick::Download(m.id.clone())) };
    let pdf = file.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
    if pdf {
        return Some(MediaClick::OpenPdf(file.clone(), media_title(media)));
    }
    // A long video goes to the system player, as from the bubble.
    if media.kind == "video" && media.seconds.is_some_and(|s| s as f32 > movie::MAX_SECONDS) {
        open_file(file);
        return None;
    }
    Some(MediaClick::Preview(file.clone(), media_title(media)))
}

/// Photos and videos as square tiles, three to a row.
fn gallery_grid(ui: &mut Ui, p: &Palette, items: &[&ChatMsg]) -> Option<MediaClick> {
    const GAP: f32 = 6.0;
    let mut picked = None;
    let width = ui.available_width();
    let side = ((width - GAP * 2.0) / 3.0).floor();
    let rows = items.len().div_ceil(3);
    let (area, _) = ui.allocate_exact_size(vec2(width, rows as f32 * (side + GAP) - GAP), Sense::hover());
    for (i, m) in items.iter().enumerate() {
        let Some(media) = m.media.as_ref() else { continue };
        let tile = Rect::from_min_size(area.min + vec2((i % 3) as f32 * (side + GAP), (i / 3) as f32 * (side + GAP)), vec2(side, side));
        let response = ui.interact(tile, ui.scope_id().with(("gallery_tile", &m.id)), Sense::click());
        ui.painter().rect_filled(tile, R_MD, p.raised);
        let video = media.kind == "video";
        // A video shows its still; a photo its own file once it is here.
        let picture = if video { media.thumb.clone() } else { media.file.clone().or_else(|| media.thumb.clone()) };
        let veiled = crate::ui::privacy::blur_chat() && !response.hovered();
        match picture.and_then(|path| widgets::picture_uri(ui.ctx(), &path)).filter(|_| !veiled) {
            Some(uri) => {
                let image = egui::Image::from_uri(uri);
                // Cover the square: the middle of the picture, its short side across.
                let size = image.load_and_calc_size(ui, vec2(f32::INFINITY, f32::INFINITY)).unwrap_or(vec2(side, side));
                let shown = if size.x > size.y { vec2(size.y / size.x.max(1.0), 1.0) } else { vec2(1.0, size.x / size.y.max(1.0)) };
                image.uv(Rect::from_center_size(pos2(0.5, 0.5), shown)).corner_radius(R_MD).paint_at(ui, tile);
            }
            None => icons::paint(ui, Rect::from_center_size(tile.center(), vec2(22.0, 22.0)), if veiled { "eye-off" } else if video { "video" } else { "image" }, 22.0, p.muted),
        }
        if video {
            ui.painter().circle_filled(tile.center(), 16.0, Color32::from_black_alpha(150));
            icons::paint(ui, Rect::from_center_size(tile.center(), vec2(16.0, 16.0)), "play", 16.0, Color32::WHITE);
        }
        if media.file.is_none() {
            let corner = Rect::from_min_size(tile.right_bottom() - vec2(24.0, 24.0), vec2(20.0, 20.0));
            ui.painter().circle_filled(corner.center(), 10.0, Color32::from_black_alpha(150));
            icons::paint(ui, corner.shrink(4.0), "download", 12.0, Color32::WHITE);
        }
        if response.hovered() {
            ui.painter().rect_stroke(tile, R_MD, Stroke::new(2.0, p.primary), StrokeKind::Inside);
        }
        let hint = format!("{} · {}", media_title(media), time::day_label(m.ts));
        if response.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(hint).clicked() {
            picked = gallery_click(m, media);
        }
    }
    picked
}

/// One gallery row: an icon tile, a line of text and a muted line under it.
fn gallery_row(ui: &mut Ui, p: &Palette, id: (&str, &str), icon: &str, title: &str, under: &str) -> egui::Response {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
    let response = ui.interact(row, ui.scope_id().with(id), Sense::click());
    if response.hovered() {
        ui.painter().rect_filled(row, R_MD, p.raised);
    }
    let tile = Rect::from_min_size(pos2(row.left() + 4.0, row.center().y - 16.0), vec2(32.0, 32.0));
    ui.painter().rect_filled(tile, R_MD, p.accent_soft);
    icons::paint(ui, tile.shrink(8.0), icon, 16.0, p.accent_text);
    let left = tile.right() + 10.0;
    widgets::paint_text(ui, Rect::from_min_max(pos2(left, row.top() + 4.0), pos2(row.right() - 6.0, row.center().y)), title, fonts::ui(13.0, Weight::Medium), p.text, Align::Min);
    widgets::paint_text(ui, Rect::from_min_max(pos2(left, row.center().y + 1.0), pos2(row.right() - 6.0, row.bottom() - 4.0)), under, fonts::ui(11.5, Weight::Regular), p.muted, Align::Min);
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// Links, each opened in the browser on a click.
fn gallery_links(ui: &mut Ui, p: &Palette, items: &[(&ChatMsg, String)]) {
    ui.spacing_mut().item_spacing.y = 2.0;
    for (i, (m, url)) in items.iter().enumerate() {
        let shown = url.trim_start_matches("https://").trim_start_matches("http://");
        let key = format!("{}#{i}", m.id);
        if gallery_row(ui, p, ("gallery_link", &key), "link", shown, &time::day_label(m.ts)).on_hover_text(url).clicked() {
            crate::platform::open_url(url);
        }
    }
}

/// Documents with their size and day.
fn gallery_docs(ui: &mut Ui, p: &Palette, items: &[&ChatMsg]) -> Option<MediaClick> {
    ui.spacing_mut().item_spacing.y = 2.0;
    let mut picked = None;
    for m in items {
        let Some(media) = m.media.as_ref() else { continue };
        let size = media.size.map(|b| if b >= 1024 * 1024 { format!("{:.1} MB", b as f64 / 1024.0 / 1024.0) } else { format!("{} KB", b.div_ceil(1024)) });
        let day = time::day_label(m.ts);
        let under = match (size, media.file.is_some()) {
            (Some(size), true) => format!("{size} · {day}"),
            (Some(size), false) => crate::trf!("{size} · {day} · not downloaded", "{size} · {day} · belum diunduh"),
            (None, _) => day,
        };
        if gallery_row(ui, p, ("gallery_doc", &m.id), "file-text", &media_title(media), &under).clicked() {
            picked = gallery_click(m, media);
        }
    }
    picked
}

/// A group's description, who made it and when, and its members with owners
/// and admins marked; a member's row opens their chat.
fn group_details(ui: &mut Ui, p: &Palette, book: &Book, chat: &Chat, avatars: &Avatars, info: Option<&crate::backend::GroupInfo>) -> Option<String> {
    let mut open = None;
    let Some(info) = info else {
        ui.label(rich(tr("Loading members…", "Memuat anggota…"), 12.0, Weight::Regular, p.muted));
        return None;
    };
    ui.spacing_mut().item_spacing.y = 10.0;
    if let Some(description) = &info.description {
        widgets::section_label(ui, tr("Description", "Deskripsi"));
        ui.add(egui::Label::new(rich(description, 13.0, Weight::Regular, p.text_2)).wrap());
    }
    let creator = info.creator.as_deref().map(|jid| book.name_of(jid).map(str::to_owned).unwrap_or_else(|| super::mask_phone(jid)));
    let made = match (creator, info.created) {
        (Some(who), Some(at)) => Some(crate::trf!("Created by {who}, {}", "Dibuat oleh {who}, {}", time::day_label(at))),
        (None, Some(at)) => Some(crate::trf!("Created {}", "Dibuat {}", time::day_label(at))),
        (Some(who), None) => Some(crate::trf!("Created by {who}", "Dibuat oleh {who}")),
        (None, None) => None,
    };
    if let Some(made) = made {
        ui.label(rich(&made, 12.0, Weight::Regular, p.muted));
    }
    let count = info.members.len();
    widgets::section_label(ui, &if count == 1 { tr("1 member", "1 anggota").to_owned() } else { crate::trf!("{count} members", "{count} anggota") });
    let search_id = ui.make_persistent_id(("group_member_search", &chat.jid));
    let mut search: String = ui.data(|d| d.get_temp(search_id)).unwrap_or_default();
    if count > 8 {
        widgets::search(ui, &mut search, tr("Search members", "Cari anggota"), ui.available_width(), false);
        ui.data_mut(|d| d.insert_temp(search_id, search.clone()));
    }
    let query = search.trim().to_lowercase();
    ui.spacing_mut().item_spacing.y = 2.0;
    for member in &info.members {
        let name = if member.me { tr("You", "Anda").to_owned() } else { book.name_of(&member.jid).map(str::to_owned).unwrap_or_else(|| super::mask_phone(&member.jid)) };
        let number = super::mask_phone(&member.jid);
        if !query.is_empty() && !name.to_lowercase().contains(&query) && !member.jid.contains(&query) {
            continue;
        }
        let (row, response) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), if member.me { Sense::hover() } else { Sense::click() });
        if response.hovered() && !member.me {
            ui.painter().rect_filled(row, R_MD, p.raised);
        }
        let face = Rect::from_min_size(pos2(row.left() + 4.0, row.center().y - 16.0), vec2(32.0, 32.0));
        let picture = avatars.get(&member.jid).and_then(|p| p.as_deref());
        paint_member_face(ui, face, &super::initials(&name), picture, member_color(&member.jid, is_dark(p.bg)));
        photo_target(ui, face, None, &member.jid, &name, picture);
        let badge = match member.role {
            crate::backend::MemberRole::Owner => Some(tr("Owner", "Pemilik")),
            crate::backend::MemberRole::Admin => Some(tr("Admin", "Admin")),
            crate::backend::MemberRole::Member => None,
        };
        let badge_w = badge.map(|b| ui.painter().layout_no_wrap(b.to_owned(), fonts::ui(11.0, Weight::SemiBold), p.accent_text).size().x + 16.0).unwrap_or(0.0);
        let text_left = face.right() + 10.0;
        let text_right = row.right() - badge_w - 8.0;
        widgets::paint_text(ui, Rect::from_min_max(pos2(text_left, row.top() + 6.0), pos2(text_right, row.center().y)), &name, fonts::ui(13.5, Weight::SemiBold), p.text, Align::Min);
        if !member.me && name != number {
            widgets::paint_text(ui, Rect::from_min_max(pos2(text_left, row.center().y + 1.0), pos2(text_right, row.bottom() - 4.0)), &number, fonts::mono(11.5), p.muted, Align::Min);
        }
        if let Some(badge) = badge {
            let pill = Rect::from_min_size(pos2(row.right() - badge_w - 4.0, row.center().y - 10.0), vec2(badge_w, 20.0));
            ui.painter().rect_filled(pill, 10.0, p.accent_soft);
            widgets::paint_text(ui, pill, badge, fonts::ui(11.0, Weight::SemiBold), p.accent_text, Align::Center);
        }
        if !member.me && response.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(tr("Open chat", "Buka chat")).clicked() {
            open = Some(member.jid.clone());
        }
    }
    open
}

fn contact(ui: &mut Ui, p: &Palette, book: &Book, chat: &Chat, avatars: &Avatars, webhook: &str) {
    ui.spacing_mut().item_spacing.y = 20.0;
    let title = super::chat_title(book, chat);
    let mint = theme::mint();
    if mint {
        // Mint: the picture large and centred, the name and number under it.
        ui.vertical_centered(|ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            let initials = if chat.is_group() { "GR".to_owned() } else { super::initials(&title) };
            let picture = avatars.get(&chat.jid).and_then(|p| p.as_deref()).filter(|_| !crate::ui::privacy::hide_names());
            let (face, _) = ui.allocate_exact_size(vec2(72.0, 72.0), Sense::hover());
            widgets::paint_avatar(ui, face, &initials, picture, false);
            photo_target(ui, face, None, &chat.jid, &title, picture);
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add(egui::Label::new(rich(&title, 17.0, Weight::SemiBold, p.text)).truncate());
                if book.official(&chat.jid) {
                    widgets::official_badge(ui, 16.0);
                }
            });
            ui.label(rich_mono(&super::chat_subtitle(chat), 12.0, p.muted));
        });
    } else {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 10.0;
        let initials = if chat.is_group() { "GR".to_owned() } else { super::initials(&title) };
        let picture = avatars.get(&chat.jid).and_then(|p| p.as_deref());
        let (face, _) = ui.allocate_exact_size(vec2(48.0, 48.0), Sense::hover());
        widgets::paint_avatar(ui, face, &initials, picture, false);
        photo_target(ui, face, None, &chat.jid, &title, picture);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.horizontal(|ui| {
                ui.label(rich(&title, 16.0, Weight::SemiBold, p.text));
                if book.official(&chat.jid) {
                    widgets::official_badge(ui, 15.0);
                }
            });
            ui.label(rich_mono(&super::chat_subtitle(chat), 12.0, p.muted));
        });
    });
    }

    let total = chat.messages.len();
    let mine = chat.messages.iter().filter(|m| m.from_me).count();
    let since = chat.messages.first().map(|m| time::day_label(m.ts)).unwrap_or_else(|| "-".to_owned());
    let (strip, _) = ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::hover());
    if mint {
        ui.painter().rect_filled(strip, 14.0, p.raised);
    } else {
        ui.painter().rect_stroke(strip, R_MD, Stroke::new(1.0, p.border), StrokeKind::Inside);
    }
    let cells = widgets::columns(strip, &[None; 3], 0.0);
    let values = [(total.to_string(), tr("messages", "pesan")), (mine.to_string(), tr("from you", "dari Anda")), (since, tr("since", "sejak"))];
    for (i, (cell, (value, key))) in cells.iter().zip(values).enumerate() {
        if i > 0 {
            ui.painter()
                .vline(cell.left(), strip.y_range().shrink(1.0), Stroke::new(1.0, p.border));
        }
        let inner = cell.shrink2(vec2(12.0, 8.0));
        let (top, bottom) = inner.split_top_bottom_at_fraction(0.55);
        let align = if mint { Align::Center } else { Align::Min };
        widgets::paint_text(ui, top, &value, fonts::ui(15.0, Weight::SemiBold), p.text, align);
        widgets::paint_text(ui, bottom, key, fonts::ui(12.0, Weight::Regular), p.muted, align);
    }

    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 8.0;
        widgets::section_label(ui, tr("Technical", "Teknis"));
        let kind = if chat.is_group() { tr("Group", "Grup") } else { tr("Private", "Pribadi") };
        let replied_first = chat.messages.iter().any(|m| !m.from_me);
        for (key, value) in [
            ("JID", super::short_jid(&chat.jid)),
            (tr("Type", "Tipe"), kind.to_owned()),
            (tr("Has messaged first", "Pernah chat duluan"), if replied_first { tr("Yes", "Ya").to_owned() } else { tr("Not yet", "Belum").to_owned() }),
            ("Webhook", webhook.to_owned()),
        ] {
            widgets::row(
                ui,
                18.0,
                |ui| {
                    ui.label(rich(key, 12.0, Weight::Regular, p.muted));
                },
                |ui| {
                    ui.label(rich_mono(&value, 12.0, p.text_2));
                },
            );
        }
    });
}

/// Inbox in the phone layout (Pego `m5/Inbox`, `m5/Chat`): the chat list, or
/// the open chat in its place with a back button.
pub fn compact(
    ui: &mut Ui,
    state: &mut State,
    sessions: &[SessionView],
    avatars: &Avatars,
    downloads: &Downloads,
    auto_stickers: bool,
) -> Vec<Command> {
    let mut photo_commands = Vec::new();
    open_photo(ui.ctx(), state, sessions, &mut photo_commands);
    if state.inbox_scope.as_ref().is_some_and(|id| !sessions.iter().any(|s| &s.id == id)) {
        state.inbox_scope = None;
    }
    // Dev aid: WARUST_CHAT=first opens the newest chat once (for screenshots).
    static FIRST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if std::env::var("WARUST_CHAT").as_deref() == Ok("first") && !FIRST.load(std::sync::atomic::Ordering::Relaxed) {
        if let Some((s, c)) = sessions.iter().find_map(|s| s.book.chats.first().map(|c| (s, c))) {
            state.inbox_session = Some(s.id.clone());
            state.chat_selected = Some(c.jid.clone());
            FIRST.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
    let session = state.inbox_session.as_ref().and_then(|id| sessions.iter().find(|s| &s.id == id));
    let blank = session.and_then(|s| fresh_chat(state, &s.id, &s.book.chats));
    let open = session.and_then(|s| {
        state
            .chat_selected
            .as_ref()
            .and_then(|jid| s.book.chats.iter().find(|c| &c.jid == jid))
            .or(blank.as_ref())
            .map(|c| (s, c))
    });
    let mut commands = match open {
        Some((session, chat)) => compact_chat(ui, state, session, chat, sessions.len() > 1, avatars, downloads, auto_stickers),
        None => {
            state.chat_selected = None;
            compact_list(ui, state, sessions, avatars)
        }
    };
    commands.extend(photo_commands);
    commands
}

const M_ROW: f32 = 72.0;
const M_ROW_VIA: f32 = 88.0;

fn compact_list(ui: &mut Ui, state: &mut State, sessions: &[SessionView], avatars: &Avatars) -> Vec<Command> {
    use crate::ui::compact::{self as phone, PAD};
    let p = theme::palette(ui.ctx());
    let forest = theme::template().top_nav();
    let mut commands = Vec::new();
    let several = sessions.len() > 1;
    let combined = state.inbox_scope.is_none() && several;
    Panel::top(panel_id(state, "m_inbox_head"))
        .resizable(false)
        .show_separator_line(false)
        .frame(Frame::NONE.fill(p.bg).inner_margin(Margin { left: PAD as i8, right: PAD as i8, top: 12, bottom: 14 }))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            phone::page_title(ui, "Inbox", |ui| {
                if phone::round_button(ui, if state.m_search { "x" } else { "search" }, false).clicked() {
                    state.m_search = !state.m_search;
                    if !state.m_search {
                        state.chat_search.clear();
                    }
                }
            });
            if state.m_search {
                ui.add_space(10.0);
                widgets::search(ui, &mut state.chat_search, tr("Search name or number", "Cari nama atau nomor"), ui.available_width(), false);
            }
            if several {
                ui.add_space(14.0);
                // "Gabung semua" / "Per nomor" as two halves of one track.
                let mint = theme::mint();
                let track_h = if mint { 38.0 } else { 44.0 };
                let (track, _) = ui.allocate_exact_size(vec2(ui.available_width(), track_h), Sense::hover());
                ui.painter().rect_filled(track, if mint { 12.0 } else { 22.0 }, if forest { p.panel } else { p.raised });
                for (i, (icon, label)) in [("layers", tr("All together", "Gabung semua")), ("columns-2", tr("By number", "Per nomor"))].into_iter().enumerate() {
                    let half = Rect::from_min_size(pos2(track.left() + i as f32 * track.width() / 2.0, track.top()), vec2(track.width() / 2.0, track_h));
                    let active = state.inbox_grouped == (i == 1);
                    let response = ui.interact(half, ui.scope_id().with(("m_mode", i)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                    // Mint: the half in use is a raised light tile, so it does not
                    // compete with the dark chip of the number filter under it.
                    if active && mint {
                        ui.painter().rect(half.shrink(3.0), 9.0, p.bg, Stroke::new(1.0, p.border), StrokeKind::Inside);
                    } else if active {
                        ui.painter().rect_filled(half.shrink(4.0), 18.0, p.primary);
                    }
                    let color = match (active, mint) {
                        (true, true) => p.text,
                        (true, false) => p.on_primary,
                        (false, true) => p.muted,
                        (false, false) => p.text_2,
                    };
                    let (size, weight) = if mint { (14.0, if active { Weight::SemiBold } else { Weight::Medium }) } else { (15.0, Weight::SemiBold) };
                    let galley = ui.painter().layout_no_wrap(label.to_owned(), fonts::ui(size, weight), color);
                    let total = galley.size().x + 24.0;
                    let left = half.center().x - total / 2.0;
                    icons::paint(ui, Rect::from_center_size(pos2(left + 8.0, half.center().y), vec2(16.0, 16.0)), icon, 16.0, color);
                    ui.painter().galley(pos2(left + 24.0, half.center().y - galley.size().y / 2.0), galley, color);
                    if response.clicked() {
                        state.inbox_grouped = i == 1;
                    }
                }
                ui.add_space(12.0);
                // Number filter: "Semua · 14", "CS Utama · 11", ...
                ScrollArea::horizontal().id_salt("m_scope").scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let total: usize = sessions.iter().map(|s| s.book.chats.len()).sum();
                        if scope_chip(ui, &p, &crate::trf!("All · {total}", "Semua · {total}"), state.inbox_scope.is_none()).clicked() {
                            state.inbox_scope = None;
                        }
                        for s in sessions {
                            let active = state.inbox_scope.as_deref() == Some(s.id.as_str());
                            if number_icon_chip(ui, &p, s, s.book.chats.len(), active, super::devices::is_main(state, s), 34.0).clicked() {
                                state.inbox_scope = Some(s.id.clone());
                            }
                        }
                    });
                });
            }
        });
    let scoped: Vec<&SessionView> = match &state.inbox_scope {
        Some(id) => sessions.iter().filter(|s| &s.id == id).collect(),
        None => sessions.iter().collect(),
    };
    // The phone list has no tabs: "Diarsipkan" is a switch above the list.
    let archived_view = state.chat_tab == TAB_ARCHIVED;
    let archived = scoped.iter().map(|s| s.book.chats.iter().filter(|c| c.archived).count()).sum::<usize>();
    let lines = lines_for(state, &scoped, if archived_view { TAB_ARCHIVED } else { TAB_ALL }, combined && state.inbox_grouped);
    let via = combined && !state.inbox_grouped;
    CentralPanel::default().frame(Frame::NONE.fill(if theme::mint() { p.bg } else { p.panel })).show(ui, |ui| {
        ui.painter().hline(ui.max_rect().x_range(), ui.max_rect().top(), Stroke::new(1.0, p.border));
        if archived_view || archived > 0 {
            let label = if archived_view {
                tr("← Back to all chats", "← Kembali ke semua chat").to_owned()
            } else {
                crate::trf!("Archived · {archived}", "Diarsipkan · {archived}")
            };
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add_space(PAD);
                let link = ui.add(egui::Button::new(rich(&label, 13.0, Weight::Medium, p.accent_text)).frame(false));
                if link.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                    state.chat_tab = if archived_view { TAB_ALL } else { TAB_ARCHIVED };
                }
            });
        }
        if lines.is_empty() {
            ui.add_space(32.0);
            let text = if sessions.is_empty() {
                tr("No numbers yet. Link a number in the Devices tab.", "Belum ada nomor. Tautkan nomor di tab Perangkat.")
            } else if archived_view {
                tr("No archived chats yet.", "Belum ada chat yang diarsipkan.")
            } else {
                tr("No chats here.", "Tidak ada chat di sini.")
            };
            no_match_or(ui, &p, state, text, 14.0);
            return;
        }
        let height = |line: &Line| match line {
            Line::Header(..) => HEADER,
            Line::Chat(..) if via => M_ROW_VIA,
            Line::Chat(..) => M_ROW,
        };
        // Mint's tab bar floats over the list: the last row stops above it.
        let tail = if theme::mint() { crate::ui::compact::TAB_BAR_ROOM } else { 0.0 };
        let total: f32 = lines.iter().map(height).sum::<f32>() + tail;
        ScrollArea::vertical().auto_shrink(false).show_viewport(ui, |ui, viewport| {
            ui.set_height(total);
            let origin = ui.max_rect().min;
            let width = ui.available_width();
            let mut y = 0.0;
            for line in &lines {
                let h = height(line);
                let visible = y + h >= viewport.min.y && y <= viewport.max.y;
                let rect = Rect::from_min_size(pos2(origin.x, origin.y + y), vec2(width, h));
                y += h;
                if !visible {
                    continue;
                }
                match line {
                    Line::Header(s, count) => {
                        let folded = state.folded.contains(&s.id);
                        let clicked = section_header(ui, &p, rect.shrink2(vec2(PAD - 8.0, 0.0)), s, *count, folded, "");
                        header_action(state, s, clicked);
                    }
                    Line::Chat(s, chat) => {
                        if !avatars.contains_key(&chat.jid) && state.avatar_asked.insert(chat.jid.clone()) {
                            commands.push(Command::Avatar { id: s.id.clone(), jid: chat.jid.clone() });
                        }
                        let picture = avatars.get(&chat.jid).and_then(|p| p.as_deref());
                        let title = super::chat_title(&s.book, chat);
                        let row = compact_row(ui, &p, &s.book, rect, &title, chat, picture, &s.id, via.then_some(*s), aside(state, &s.id, &s.book, chat).as_ref());
                        chat_menu(&row, state, s, chat, &mut commands);
                        if row.clicked() {
                            open_chat(state, &s.id, &chat.jid, Some(chat));
                            if chat.unread > 0 {
                                commands.push(Command::Seen { id: s.id.clone(), chat: chat.jid.clone() });
                            }
                        }
                    }
                }
            }
        });
    });
    commands
}

/// A number's filter chip as its own icon and its chat count (#142), so every
/// number fits on the row: the name, last digits and count are in the hint,
/// and the status dot and the main number's star are marks on the icon.
fn number_icon_chip(ui: &mut Ui, p: &Palette, session: &SessionView, count: usize, active: bool, main: bool, height: f32) -> egui::Response {
    let forest = theme::template().top_nav();
    let (fill, color) = match (active, forest) {
        (true, true) => (p.accent, p.primary),
        (true, false) => (p.primary, p.on_primary),
        (false, _) => (p.panel, p.text_2),
    };
    let (tint, icon) = widgets::number_look(&session.id);
    let tint = if active && !forest { p.on_primary } else { tint };
    let size = (height * 0.5).round();
    let galley = ui.painter().layout_no_wrap(count.to_string(), fonts::ui(height * 0.42, if active { Weight::SemiBold } else { Weight::Medium }), color);
    let (rect, response) = ui.allocate_exact_size(vec2(12.0 + size + 6.0 + galley.size().x + 12.0, height), Sense::click());
    let hover = response.hovered() && !active;
    ui.painter().rect_filled(rect, height / 2.0, if hover { p.raised } else { fill });
    if !active {
        ui.painter().rect_stroke(rect, height / 2.0, Stroke::new(1.0, p.border), StrokeKind::Inside);
    }
    let mark = Rect::from_center_size(pos2(rect.left() + 12.0 + size / 2.0, rect.center().y), vec2(size, size));
    icons::paint(ui, mark, icon, size, tint);
    // The number's state as a dot on the icon's corner, ringed by the chip.
    let dot = mark.right_bottom() + vec2(1.0, 0.0);
    ui.painter().circle_filled(dot, 4.0, if hover { p.raised } else { fill });
    ui.painter().circle_filled(dot, 2.6, super::devices::status_dot(p, &session.status));
    if main {
        icons::paint(ui, Rect::from_center_size(mark.right_top() + vec2(1.0, 0.0), vec2(9.0, 9.0)), "star", 9.0, MAIN_STAR);
    }
    ui.painter().galley(pos2(mark.right() + 6.0, rect.center().y - galley.size().y / 2.0), galley, color);
    let hint = crate::trf!("{} · {count} chats", "{} · {count} chat", super::devices::chip_label(session));
    let hint = if main { format!("{hint} · {}", tr("main number", "nomor utama")) } else { hint };
    response.on_hover_text(hint).on_hover_cursor(CursorIcon::PointingHand)
}

/// The main number's star on its icon (#138, #142).
const MAIN_STAR: Color32 = Color32::from_rgb(0xE0, 0xA8, 0x00);

fn scope_chip(ui: &mut Ui, p: &Palette, label: &str, active: bool) -> egui::Response {
    let forest = theme::template().top_nav();
    let (fill, color) = match (active, forest) {
        (true, true) => (p.accent, p.primary),
        (true, false) => (p.primary, p.on_primary),
        (false, _) => (p.panel, p.text),
    };
    // Laid out in the colour it is painted in: a galley keeps its own colour.
    let galley = ui.painter().layout_no_wrap(label.to_owned(), fonts::ui(14.0, if active { Weight::SemiBold } else { Weight::Medium }), color);
    let (rect, response) = ui.allocate_exact_size(vec2(galley.size().x + 28.0, 34.0), Sense::click());
    ui.painter().rect_filled(rect, 17.0, fill);
    if !active && !forest {
        ui.painter().rect_stroke(rect, 17.0, Stroke::new(1.0, p.border), StrokeKind::Inside);
    }
    ui.painter().galley(pos2(rect.left() + 14.0, rect.center().y - galley.size().y / 2.0), galley, color);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A chat row of the phone list: round avatar, name, time, preview, unread
/// badge, and "ke CS Utama · 4410" when every number is combined.
#[allow(clippy::too_many_arguments)]
fn compact_row(ui: &Ui, p: &Palette, book: &Book, row: Rect, title: &str, chat: &Chat, picture: Option<&Path>, session: &str, via: Option<&SessionView>, aside: Option<&Aside>) -> egui::Response {
    use crate::ui::compact::{self as phone, PAD};
    let resp = ui.interact(row, ui.scope_id().with(("m_chat_row", session, &chat.jid)), Sense::click());
    let picture = picture.filter(|_| !crate::ui::privacy::hide_names());
    if resp.hovered() {
        ui.painter().rect_filled(row, 0.0, p.raised);
    }
    let tile = Rect::from_min_size(pos2(row.left() + PAD, row.top() + 14.0), vec2(44.0, 44.0));
    let initials = if chat.is_group() { "GR".to_owned() } else { super::initials(title) };
    phone::avatar(ui, tile, &initials, picture, chat.unread > 0);
    if chat.is_group() {
        group_badge(ui, &p, tile);
    }
    photo_target(ui, tile, Some(session), &chat.jid, title, picture);
    let left = tile.right() + 16.0;
    let right = row.right() - PAD;
    let when = ui.painter().layout_no_wrap(time::short(chat.last_ts()), fonts::ui(12.0, Weight::Regular), p.muted);
    let when_w = when.size().x;
    ui.painter().galley(pos2(right - when_w, row.top() + 16.0), when, p.muted);
    let name = Rect::from_min_max(pos2(left, row.top() + 12.0), pos2(right - when_w - 8.0, row.top() + 34.0));
    widgets::paint_title(ui, name, title, fonts::ui(16.0, Weight::SemiBold), p.text, book.official(&chat.jid));
    let at = chat.mention_pending();
    let unread_w = if chat.unread > 9 { 28.0 } else { 20.0 };
    let badges = if chat.unread > 0 { unread_w + 12.0 } else { 0.0 } + if at { 28.0 } else { 0.0 };
    let muted = chat.is_muted(time::now());
    let pinned = chat.pinned_at.is_some();
    let bell_w = if muted { 24.0 } else { 0.0 };
    let reserve = badges + bell_w + if pinned { 24.0 } else { 0.0 };
    let line = Rect::from_min_max(pos2(left, row.top() + 35.0), pos2(right - reserve, row.top() + 56.0));
    paint_preview(ui, p, book, line, chat, 14.0, p.text_2, aside, resp.hovered());
    if muted {
        let bell = Rect::from_min_size(pos2(right - badges - 20.0, line.center().y - 9.0), vec2(18.0, 18.0));
        icons::paint(ui, bell, "bell-off", 17.0, p.amber);
    }
    if pinned {
        let pin = Rect::from_min_size(pos2(right - badges - bell_w - 20.0, line.center().y - 9.0), vec2(18.0, 18.0));
        icons::paint(ui, pin, "pin", 17.0, p.pin);
    }
    if at {
        let x = right - if chat.unread > 0 { unread_w + 6.0 + 20.0 } else { 20.0 };
        let badge = Rect::from_min_size(pos2(x, line.center().y - 10.0), vec2(20.0, 20.0));
        ui.painter().rect_filled(badge, 10.0, p.hl);
        widgets::paint_text(ui, badge, "@", fonts::ui(11.0, Weight::SemiBold), p.on_hl, Align::Center);
    }
    if chat.unread > 0 {
        let count = if chat.unread > 99 { "99+".to_owned() } else { chat.unread.to_string() };
        let w = if chat.unread > 9 { 28.0 } else { 20.0 };
        let badge = Rect::from_min_size(pos2(right - w, line.center().y - 10.0), vec2(w, 20.0));
        ui.painter().rect_filled(badge, 10.0, p.hl);
        widgets::paint_text(ui, badge, &count, fonts::ui(11.0, Weight::SemiBold), p.on_hl, Align::Center);
    }
    if let Some(session) = via {
        let y = row.top() + 58.0;
        let color = if theme::template().top_nav() { p.accent_text } else { p.text_2 };
        icons::paint(ui, Rect::from_min_size(pos2(left, y + 2.0), vec2(14.0, 14.0)), "smartphone", 13.0, color);
        let label = Rect::from_min_max(pos2(left + 18.0, y), pos2(right, y + 18.0));
        widgets::paint_text(ui, label, &crate::trf!("to {}", "ke {}", super::devices::chip_label(session)), fonts::ui(13.0, Weight::Medium), color, Align::Min);
    }
    ui.painter().hline((row.left() + PAD)..=(row.right() - PAD), row.bottom() - 0.5, Stroke::new(1.0, p.border));
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[allow(clippy::too_many_arguments)]
fn compact_chat(
    ui: &mut Ui,
    state: &mut State,
    session: &SessionView,
    chat: &Chat,
    several: bool,
    avatars: &Avatars,
    downloads: &Downloads,
    auto_stickers: bool,
) -> Vec<Command> {
    use crate::ui::compact as phone;
    let p = theme::palette(ui.ctx());
    let mut commands = Vec::new();
    let book = &session.book;
    let title = super::chat_title(book, chat);
    let typing_now = typing_label(state, &session.id, book, chat);
    let group_text = chat.is_group().then(|| group_label(state, &session.id, chat));
    let presence_now = presence_label(state, &session.id, chat);
    Panel::top(panel_id(state, "m_chat_header"))
        .exact_size(64.0)
        .resizable(false)
        .show_separator_line(false)
        .frame(Frame::NONE.fill(p.panel).inner_margin(Margin { left: 8, right: 8, top: 0, bottom: 0 }))
        .show(ui, |ui| {
            let bar = ui.max_rect().expand2(vec2(8.0, 0.0));
            ui.painter().hline(bar.x_range(), bar.bottom() - 0.5, Stroke::new(1.0, p.border));
            let call_on = state.call_now.is_some();
            let mut info_clicked = false;
            let mut search_clicked = false;
            widgets::row(
                ui,
                64.0,
                |ui| {
                    if widgets::icon_button(ui, "chevron-left", 36.0, false).on_hover_text(tr("Back", "Kembali")).clicked() {
                        // From the details page back to the chat, else to the list.
                        if state.contact_page {
                            state.contact_page = false;
                        } else {
                            state.chat_selected = None;
                        }
                    }
                    let (tile, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
                    let initials = if chat.is_group() { "GR".to_owned() } else { super::initials(&title) };
                    let picture = avatars.get(&chat.jid).and_then(|p| p.as_deref());
                    phone::avatar(ui, tile, &initials, picture, true);
                    if chat.is_group() {
                        group_badge(ui, &p, tile);
                    }
                    photo_target(ui, tile, Some(&session.id), &chat.jid, &title, picture);
                    ui.add_space(4.0);
                    let (text, title_click) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
                    if title_click.clicked() {
                        info_clicked = true;
                    }
                    let top = Rect::from_min_max(text.min, pos2(text.right(), text.top() + 22.0));
                    widgets::paint_title(ui, top, &title, fonts::ui(16.0, Weight::SemiBold), p.text, book.official(&chat.jid));
                    let bottom = Rect::from_min_max(pos2(text.left(), text.top() + 23.0), text.max);
                    if several {
                        let color = if theme::template().top_nav() { p.accent_text } else { p.text_2 };
                        icons::paint(ui, Rect::from_min_size(pos2(bottom.left(), bottom.center().y - 6.0), vec2(12.0, 12.0)), "arrow-down-left", 12.0, color);
                        let label = Rect::from_min_max(pos2(bottom.left() + 16.0, bottom.top()), bottom.max);
                        let to = crate::trf!("Chat to {}", "Chat masuk ke {}", super::devices::chip_label(session));
                        let text = match &group_text {
                            Some(group) => format!("{group} · {to}"),
                            None => to,
                        };
                        widgets::paint_text(ui, label, &text, fonts::ui(12.0, Weight::Medium), color, Align::Min);
                    } else if let Some(typing) = &typing_now {
                        widgets::paint_text(ui, bottom, typing, fonts::ui(12.0, Weight::Medium), typing_color(&p), Align::Min);
                    } else if let Some((presence, online)) = &presence_now {
                        widgets::paint_text(ui, bottom, presence, fonts::ui(12.0, Weight::Regular), if *online { typing_color(&p) } else { p.muted }, Align::Min);
                    } else if let Some(group) = &group_text {
                        widgets::paint_text(ui, bottom, group, fonts::ui(12.0, Weight::Medium), p.muted, Align::Min);
                    } else {
                        widgets::paint_text(ui, bottom, &super::chat_subtitle(chat), fonts::mono(12.0), p.muted, Align::Min);
                    }
                },
                |ui| {
                    let menu = widgets::icon_button(ui, "ellipsis-vertical", 36.0, false);
                    call_buttons_as(ui, &p, call_on, session, chat, 36.0, &mut commands, theme::mint());
                    egui::Popup::menu(&menu).show(|ui| {
                        ui.set_min_width(200.0);
                        if ui.button(tr("Load older messages from phone", "Muat pesan lama dari HP")).clicked() {
                            state.older_asked = Some((chat.jid.clone(), std::time::Instant::now()));
                            commands.push(Command::LoadOlder { id: session.id.clone(), chat: chat.jid.clone() });
                        }
                        if ui.button(tr("Search in chat", "Cari di chat")).clicked() {
                            search_clicked = true;
                        }
                        if ui.button(tr("Copy number", "Salin nomor")).clicked() {
                            ui.ctx().copy_text(chat.jid.split('@').next().unwrap_or_default().to_owned());
                        }
                        mute_menu(ui, &session.id, &chat.jid, chat, &mut commands);
                        if !chat.is_group() || chat.mention_pending() || chat.is_done() {
                            let done = chat.is_done();
                            if ui.button(if done { tr("Mark needs reply", "Tandai perlu balas") } else { tr("Mark done", "Tandai selesai") }).clicked() {
                                commands.push(Command::MarkDone { id: session.id.clone(), chat: chat.jid.clone(), done: !done });
                            }
                        }
                    });
                },
            );
            if info_clicked {
                state.contact_panel = true;
                state.contact_page = true;
            }
            if search_clicked {
                toggle_msg_search(state, &session.id, &chat.jid);
            }
        });
    // The contact or group details as a page of their own in place of the
    // chat, like the phone (#91); back returns to the chat.
    if state.contact_page {
        let info = state.groups_now.get(&crate::backend::Typing::key(&session.id, &chat.jid)).cloned();
        let webhook = super::webhook_label(state, &session.id);
        let back = ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        let mut picked = None;
        let open = CentralPanel::default()
            .frame(Frame::NONE.fill(p.panel).inner_margin(Margin::symmetric(16, 12)))
            .show(ui, |ui| contact_panel(ui, &p, book, chat, avatars, &webhook, info.as_ref(), &mut picked))
            .inner;
        if let Some(click) = picked {
            on_message_event(MsgEvent::Media(click), state, session, chat, &mut commands);
        }
        if back {
            state.contact_page = false;
        }
        if let Some(jid) = open {
            let existing = book.chats.iter().find(|c| c.jid == jid);
            open_chat(state, &session.id, &jid, existing);
        }
        return commands;
    }
    Panel::bottom(panel_id(state, "m_composer"))
        .resizable(false)
        .show_separator_line(false)
        .frame(Frame::NONE.fill(if theme::mint() { p.bg } else { p.panel }).inner_margin(Margin { left: 12, right: 12, top: 10, bottom: 10 }))
        .show(ui, |ui| {
            let bar = ui.max_rect().expand2(vec2(12.0, 10.0));
            ui.painter().hline(bar.x_range(), bar.top() + 0.5, Stroke::new(1.0, p.border));
            if several {
                // "Membalas dari CS Utama · 4410": replies are bound to this number.
                if theme::mint() {
                    // Mint: a small quiet line over the field, not a chip of its own.
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        ui.add_space(8.0);
                        icons::show(ui, "lock", 12.0, p.muted);
                        ui.label(rich(&crate::trf!("Replying from {}", "Membalas dari {}", super::devices::chip_label(session)), 11.5, Weight::Medium, p.muted));
                    });
                    ui.add_space(4.0);
                } else {
                ui.vertical_centered(|ui| {
                    let forest = theme::template().top_nav();
                    let (fill, color) = if forest { (p.accent_soft, p.accent_text) } else { (p.raised, p.text_2) };
                    Frame::NONE.fill(fill).corner_radius(16).inner_margin(Margin::symmetric(14, 6)).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            icons::show(ui, "lock", 14.0, color);
                            ui.label(rich(&crate::trf!("Replying from {}", "Membalas dari {}", super::devices::chip_label(session)), 13.0, Weight::SemiBold, color));
                        });
                    });
                });
                ui.add_space(8.0);
                }
            }
            let (id, jid) = (session.id.clone(), chat.jid.clone());
            peek_bar(ui, &p, state, &id, &jid, &mut commands);
            reply_bar(ui, &p, state, &id, &jid);
            match composer(ui, &p, state, &title, &jid, session, book, several, true) {
                Some(Outgoing::Text(text, mentions)) => commands.push(text_command(state, id, jid, text, mentions)),
                Some(Outgoing::File(path, caption)) => commands.push(Command::SendFile { id, chat: jid, path, caption }),
                Some(Outgoing::Sticker(path)) => commands.push(Command::SendSticker { id, chat: jid, path }),
                Some(Outgoing::Voice { session, chat, path }) => commands.push(Command::SendVoice { id: session, chat, path }),
                None => {}
            }
        });
    CentralPanel::default().frame(Frame::NONE).show(ui, |ui| {
        widgets::wallpaper(ui, ui.max_rect(), &session.id);
        Frame::NONE.inner_margin(Margin { left: 12, right: 12, top: 0, bottom: 6 }).show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            let mut older = msg_search_bar(ui, &p, state, session, chat);
            pinned_bar(ui, &p, chat);
            let mut want = Vec::new();
            let own = (session.own_number.as_deref(), session.own_lid.as_deref());
            let query = search_query(state, &session.id, &chat.jid);
            let top = older_state(state, session, chat);
            let event = messages(ui, &p, book, chat, downloads, avatars, &mut want, auto_stickers, typing_label(state, &session.id, book, chat).as_deref(), own, &mut state.unread_anchor, query.as_deref(), &mut |ui| older |= older_bar(ui, &p, top));
            if older {
                state.older_asked = Some((chat.jid.clone(), std::time::Instant::now()));
                commands.push(Command::LoadOlder { id: session.id.clone(), chat: chat.jid.clone() });
            }
            ask_avatars(state, &mut commands, &session.id, want);
            if let Some(event) = event {
                on_message_event(event, state, session, chat, &mut commands);
            }
            delete_dialog(ui.ctx(), state, &mut commands);
            number_dialog(ui.ctx(), state, session);
            contact_dialog(ui.ctx(), state, session, &mut commands);
        });
    });
    commands
}

#[cfg(test)]
mod wave_tests {
    use super::*;

    #[test]
    fn wave_heights_are_log_scaled() {
        assert_eq!(wave_height(0.0, 32.0), 3.0);
        assert_eq!(wave_height(1.0, 32.0), 32.0);
        // Quiet speech (about -30 dB) is already well above the dot.
        assert!(wave_height(0.03, 32.0) > 12.0);
        assert_eq!(voice_bars(&[]).len(), VOICE_BARS);
        let bars = voice_bars(&(0..64).map(|i| i as u8).collect::<Vec<_>>());
        assert_eq!(bars.len(), VOICE_BARS);
        assert!(bars.windows(2).all(|w| w[0] <= w[1]));
    }
}

#[cfg(test)]
mod finder_paste_tests {
    use super::*;

    fn document(name: &str) -> Media {
        Media {
            kind: "document".into(),
            name: Some(name.into()),
            size: None,
            width: None,
            height: None,
            thumb: None,
            file: None,
            seconds: None,
            waveform: Vec::new(),
            voice: false,
            raw: whatsapp_rust::serde_json::Value::Null,
        }
    }

    #[test]
    fn file_tiles_follow_the_file_type() {
        assert_eq!(file_type(&document("Daftar-pesanan.PDF")), FileType::Pdf);
        assert_eq!(file_type(&document("Katalog-produk-2026.xlsx")), FileType::Sheet);
        assert_eq!(file_type(&document("Bukti-transfer.jpg")), FileType::Picture);
        assert_eq!(file_type(&document("Foto-produk.zip")), FileType::Archive);
        assert_eq!(file_type(&document("notes")), FileType::Other);
        assert_eq!(file_label(&document("Katalog.xlsx")).as_deref(), Some("XLSX"));
        assert_eq!(file_label(&document("notes")), None);
    }

    #[test]
    fn finder_copy_is_a_file_not_its_name() {
        let photo = PathBuf::from("/Users/a/Desktop/foto liburan.png");
        let doc = PathBuf::from("/Users/a/nota.pdf");
        // Finder puts the names on the clipboard as text, one per file.
        assert_eq!(copied_file("foto liburan.png", std::slice::from_ref(&photo)), Some(photo.clone()));
        assert_eq!(copied_file("foto liburan.png\rnota.pdf", &[photo.clone(), doc.clone()]), Some(photo.clone()));
        // Linux file managers give the full path.
        assert_eq!(copied_file("/Users/a/nota.pdf\n", std::slice::from_ref(&doc)), Some(doc.clone()));
        // Text that is not those names stays text.
        assert_eq!(copied_file("lihat foto liburan.png ya", std::slice::from_ref(&photo)), None);
        assert_eq!(copied_file("foto liburan.png", &[]), None);
        assert_eq!(copied_file("", std::slice::from_ref(&photo)), None);
    }
}

#[cfg(test)]
mod paste_tests {
    use super::*;

    #[test]
    fn pasted_image_is_kept_as_png() {
        let dir = std::env::temp_dir().join(format!("warust-paste-{}", std::process::id()));
        let image = egui::ColorImage::new([3, 2], vec![egui::Color32::from_rgb(29, 90, 63); 6]);
        let first = save_pasted_image(&image, &dir).unwrap();
        let second = save_pasted_image(&image, &dir).unwrap();
        assert_ne!(first, second, "two pastes in the same second keep both");
        let back = image::open(&first).unwrap().to_rgba8();
        assert_eq!(back.dimensions(), (3, 2));
        assert_eq!(back.get_pixel(0, 0).0, [29, 90, 63, 255]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod typing_tests {
    use super::*;

    fn kinds(commands: &[Command]) -> Vec<(String, bool)> {
        commands
            .iter()
            .filter_map(|c| match c {
                Command::Typing { chat, typing, .. } => Some((chat.clone(), *typing)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn what_stands_above_the_first_message() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        assert_eq!(older_for(None, "a", true, now), Older::Offer);
        assert_eq!(older_for(None, "a", false, now), Older::Nothing, "not connected: nothing to ask");
        let asked = ("a".to_owned(), now);
        assert_eq!(older_for(Some(&asked), "a", true, now + Duration::from_secs(5)), Older::Asked);
        assert_eq!(older_for(Some(&asked), "a", false, now + Duration::from_secs(5)), Older::Asked, "still said after a disconnect");
        assert_eq!(older_for(Some(&asked), "b", true, now + Duration::from_secs(5)), Older::Offer, "another chat");
        assert_eq!(older_for(Some(&asked), "a", true, now + Duration::from_secs(31)), Older::Offer, "offered again after half a minute");
    }

    #[test]
    fn contact_presence_label() {
        use crate::backend::{Chat, Presence, Typing};
        let mut chat = Chat { jid: "62811@s.whatsapp.net".to_owned(), unread: 0, messages: Vec::new(), done_at: None, archived: false, pins: Vec::new(), muted_until: None, pinned_at: None };
        let mut state = State::default();
        assert_eq!(presence_label(&state, "s1", &chat), None, "nothing known");
        let key = Typing::key("s1", &chat.jid);
        let with = |presence| std::sync::Arc::new(std::collections::HashMap::from([(key.clone(), presence)]));
        state.presence_now = with(Presence { online: true, last_seen: None });
        assert_eq!(presence_label(&state, "s1", &chat), Some(("online".to_owned(), true)));
        assert_eq!(presence_label(&state, "s2", &chat), None, "another number's chat");
        state.presence_now = with(Presence { online: false, last_seen: None });
        assert_eq!(presence_label(&state, "s1", &chat), None, "offline and last seen hidden");
        let now = time::now();
        state.presence_now = with(Presence { online: false, last_seen: Some(now) });
        let (label, online) = presence_label(&state, "s1", &chat).unwrap();
        assert!(!online);
        assert_eq!(label, format!("last seen today at {}", time::clock(now)));
        chat.jid = "1203630@g.us".to_owned();
        state.presence_now = std::sync::Arc::new(std::collections::HashMap::from([(Typing::key("s1", &chat.jid), Presence { online: true, last_seen: None })]));
        assert_eq!(presence_label(&state, "s1", &chat), None, "a group");
    }

    #[test]
    fn contact_typing_label() {
        use crate::backend::{Book, Chat, Typing};
        use std::time::{Duration, Instant};
        let chat = Chat { jid: "62811@s.whatsapp.net".to_owned(), unread: 0, messages: Vec::new(), done_at: None, archived: false, pins: Vec::new(), muted_until: None, pinned_at: None };
        let book = Book::default();
        let mut state = State::default();
        assert_eq!(typing_label(&state, "s1", &book, &chat), None);
        let mut map = std::collections::HashMap::new();
        map.insert(Typing::key("s1", &chat.jid), Typing { who: None, recording: false, since: Instant::now() });
        state.typing_now = std::sync::Arc::new(map.clone());
        assert_eq!(typing_label(&state, "s1", &book, &chat).as_deref(), Some("typing…"));
        assert_eq!(typing_label(&state, "s2", &book, &chat), None, "another number's chat");
        map.insert(Typing::key("s1", &chat.jid), Typing { who: None, recording: true, since: Instant::now() - Typing::STALE - Duration::from_secs(1) });
        state.typing_now = std::sync::Arc::new(map);
        assert_eq!(typing_label(&state, "s1", &book, &chat), None, "stale");
    }

    #[test]
    fn leftover_picks_do_not_leak_into_a_private_chat() {
        let picks = vec![("@Budi".to_owned(), "6281@s.whatsapp.net".to_owned())];
        let (text, men) = wire_text(false, "halo @Budi", &picks, &[]);
        assert_eq!(text, "halo @Budi");
        assert!(men.is_empty());
        let (text, men) = wire_text(true, "halo @Budi", &picks, &[]);
        assert_eq!(text, "halo @6281");
        assert_eq!(men, ["6281@s.whatsapp.net"]);
    }

    #[test]
    fn at_all_mentions_every_member_and_stays_as_written() {
        let member = |jid: &str| crate::backend::Member { jid: jid.to_owned(), phone: None };
        let members = [member("6281@s.whatsapp.net"), member("77@lid")];
        let picks = vec![("@all".to_owned(), "@all".to_owned()), ("@Budi".to_owned(), "6281@s.whatsapp.net".to_owned())];
        let (text, men) = wire_text(true, "@all rapat jam 3 ya @Budi", &picks, &members);
        assert_eq!(text, "@all rapat jam 3 ya @6281");
        assert_eq!(men, ["6281@s.whatsapp.net", "77@lid"]);
        // Typed without the picker too; not in a private chat.
        assert_eq!(wire_text(true, "@All halo", &[], &members).1.len(), 2);
        assert!(wire_text(false, "@all halo", &[], &members).1.is_empty());
    }

    #[test]
    fn members_are_asked_again_after_a_pause_until_they_arrive() {
        use crate::backend::Typing;
        use std::time::{Duration, Instant};
        let mut state = State::default();
        let t0 = Instant::now();
        assert!(members_due(&state, "s1", "g@g.us", t0));
        state.members_asked.insert(("s1".to_owned(), "g@g.us".to_owned()), t0);
        assert!(!members_due(&state, "s1", "g@g.us", t0 + Duration::from_secs(5)));
        assert!(members_due(&state, "s1", "g@g.us", t0 + MEMBERS_RETRY));
        let mut map = std::collections::HashMap::new();
        map.insert(Typing::key("s1", "g@g.us"), Vec::new());
        state.members_now = std::sync::Arc::new(map);
        assert!(!members_due(&state, "s1", "g@g.us", t0 + MEMBERS_RETRY * 2));
    }

    #[test]
    fn typing_starts_repeats_and_stops() {
        let ctx = egui::Context::default();
        let mut state = State::default();
        let open = || Some(("s1".to_owned(), "a@s.whatsapp.net".to_owned()));
        state.composer = "hal".to_owned();
        assert_eq!(kinds(&typing_signal(&ctx, &mut state, open())), [("a@s.whatsapp.net".to_owned(), true)]);
        // More keys right away: no second "typing" yet.
        state.composer = "halo".to_owned();
        assert!(kinds(&typing_signal(&ctx, &mut state, open())).is_empty());
        // A pause stops it.
        state.typing_changed = Some(std::time::Instant::now() - TYPING_IDLE);
        assert_eq!(kinds(&typing_signal(&ctx, &mut state, open())), [("a@s.whatsapp.net".to_owned(), false)]);
        // Typing again, then the text is sent (cleared): stops at once.
        state.composer = "halo kak".to_owned();
        assert_eq!(kinds(&typing_signal(&ctx, &mut state, open())), [("a@s.whatsapp.net".to_owned(), true)]);
        state.composer.clear();
        assert_eq!(kinds(&typing_signal(&ctx, &mut state, open())), [("a@s.whatsapp.net".to_owned(), false)]);
        // Leaving the chat while typing stops it too.
        state.composer = "x".to_owned();
        typing_signal(&ctx, &mut state, open());
        assert_eq!(kinds(&typing_signal(&ctx, &mut state, None)), [("a@s.whatsapp.net".to_owned(), false)]);
    }
}

#[cfg(test)]
mod member_color_tests {
    use super::member_color;

    #[test]
    fn same_member_same_colour_and_members_differ() {
        let a = "628111@s.whatsapp.net";
        assert_eq!(member_color(a, true), member_color(a, true));
        assert_ne!(member_color(a, true), member_color(a, false), "dark and light variants");
        let distinct: std::collections::HashSet<_> =
            (0..40).map(|n| member_color(&format!("62812{n:04}@s.whatsapp.net"), true)).collect();
        assert!(distinct.len() >= 8, "members spread over the palette: {}", distinct.len());
    }
}

#[cfg(test)]
mod location_tests {
    use super::*;

    #[test]
    fn a_place_opens_at_its_spot_in_google_maps() {
        assert_eq!(maps_url(-0.5071, 101.4478), "https://www.google.com/maps?q=-0.5071,101.4478");
        let place = media("location");
        assert!(matches!(media_box(&place, 300.0), MediaBox::Location(None)));
    }

    fn media(kind: &str) -> Media {
        let raw = whatsapp_rust::serde_json::json!({ "k": kind, "lat": -0.5071, "lng": 101.4478 });
        Media { kind: kind.to_owned(), name: None, size: None, width: None, height: None, thumb: None, file: None, seconds: None, waveform: Vec::new(), voice: false, raw }
    }
}

#[cfg(test)]
mod open_chat_tests {
    use super::*;

    #[test]
    fn a_peek_lasts_until_the_chat_is_opened_normally() {
        let mut state = State::default();
        let jid = "628111@s.whatsapp.net";
        peek_chat(&mut state, "s1", jid, None);
        assert_eq!(state.peek, Some(("s1".to_owned(), jid.to_owned())));
        assert_eq!(state.chat_selected.as_deref(), Some(jid));
        // A row click on the same chat reads it.
        open_chat(&mut state, "s1", jid, None);
        assert_eq!(state.peek, None);
        // Opening another chat ends the peek too.
        peek_chat(&mut state, "s1", jid, None);
        open_chat(&mut state, "s1", "628222@s.whatsapp.net", None);
        assert_eq!(state.peek, None);
    }

    #[test]
    fn opening_a_chat_asks_for_the_text_box() {
        let mut state = State::default();
        open_chat(&mut state, "s1", "628111@s.whatsapp.net", None);
        assert!(state.focus_composer);
        // The composer takes the request; clicking the open chat again asks anew.
        state.focus_composer = false;
        open_chat(&mut state, "s1", "628111@s.whatsapp.net", None);
        assert!(state.focus_composer);
        assert_eq!(state.chat_selected.as_deref(), Some("628111@s.whatsapp.net"));
    }

    #[test]
    fn a_number_with_no_chat_opens_an_empty_one_until_it_is_recorded() {
        let mut state = State::default();
        let jid = "6281315790775@s.whatsapp.net";
        state.fresh_chat = Some(("s1".to_owned(), jid.to_owned()));
        open_chat(&mut state, "s1", jid, None);
        let blank = fresh_chat(&state, "s1", &[]).expect("an empty chat to show");
        assert_eq!(blank.jid, jid);
        assert!(blank.messages.is_empty());
        // Not on another number, and gone once the chat is recorded or left.
        assert!(fresh_chat(&state, "s2", &[]).is_none());
        assert!(fresh_chat(&state, "s1", std::slice::from_ref(&blank)).is_none());
        open_chat(&mut state, "s1", "628111@s.whatsapp.net", None);
        assert!(fresh_chat(&state, "s1", &[]).is_none());
    }

    #[test]
    fn a_chat_opens_on_the_conversation_not_the_details_page() {
        let mut state = State::default();
        // The panel beside the chat is on by default; its page is not.
        state.contact_panel = true;
        open_chat(&mut state, "s1", "628111@s.whatsapp.net", None);
        assert!(!state.contact_page);
        // Asked for on this chat, the page stays while the chat is clicked again…
        state.contact_page = true;
        open_chat(&mut state, "s1", "628111@s.whatsapp.net", None);
        assert!(state.contact_page);
        // …and another chat opens on its conversation.
        open_chat(&mut state, "s1", "628222@s.whatsapp.net", None);
        assert!(!state.contact_page && state.contact_panel);
    }
}

#[cfg(test)]
mod preview_tests {
    use super::*;

    #[test]
    fn a_frosted_preview_reads_under_the_cursor() {
        assert!(preview_veiled(true, false));
        assert!(!preview_veiled(true, true), "the cursor is on the row");
        assert!(!preview_veiled(false, false), "anti-peek is off");
    }
}

#[cfg(test)]
mod open_focus_tests {
    use super::*;

    /// One frame with a text box that takes the focus a just-opened chat asks
    /// for; whether the box has the keyboard after it.
    fn frame(ctx: &egui::Context, state: &mut State, events: Vec<egui::Event>) -> bool {
        let id = egui::Id::unique("box");
        let mut text = String::new();
        let input = egui::RawInput { events, ..Default::default() };
        ctx.run_ui(input, |ui| {
            if take_open_focus(ui, state) {
                ui.memory_mut(|m| m.request_focus(id));
            }
            ui.add(egui::TextEdit::singleline(&mut text).id(id));
        })
        .textures_delta
        .clear();
        ctx.memory(|m| m.has_focus(id))
    }

    /// A click far from the text box, as on a row of the chat list.
    fn click_elsewhere() -> Vec<egui::Event> {
        let pos = pos2(600.0, 400.0);
        let button = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        vec![egui::Event::PointerMoved(pos), button(true), button(false)]
    }

    #[test]
    fn the_click_that_opens_a_chat_does_not_cost_the_focus() {
        let ctx = egui::Context::default();
        let mut state = State::default();
        frame(&ctx, &mut state, Vec::new());
        // The wide layout: the row is clicked and the text box drawn in one
        // frame. egui drops the focus of a box clicked away from, so the
        // request waits for the next frame.
        state.focus_composer = true;
        frame(&ctx, &mut state, click_elsewhere());
        assert!(frame(&ctx, &mut state, Vec::new()), "the text box has the keyboard after the click");
        assert!(!state.focus_composer);
    }

    #[test]
    fn without_a_click_the_focus_comes_at_once() {
        // The phone layout and a clicked notification: no click this frame.
        let ctx = egui::Context::default();
        let mut state = State::default();
        state.focus_composer = true;
        assert!(frame(&ctx, &mut state, Vec::new()));
    }
}

#[cfg(test)]
mod enter_tests {
    use super::*;

    /// Whether one frame with Enter pressed under `modifiers` asks to send.
    fn sends(modifiers: Modifiers) -> bool {
        let ctx = egui::Context::default();
        let event = egui::Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers };
        let input = egui::RawInput { events: vec![egui::Event::ModifiersChanged(modifiers), event], ..Default::default() };
        let mut sent = false;
        ctx.run_ui(input, |ui| sent = ui.input_mut(enter_sends)).textures_delta.clear();
        sent
    }

    #[test]
    fn only_plain_enter_sends() {
        assert!(sends(Modifiers::NONE));
        assert!(!sends(Modifiers::SHIFT), "Shift+Enter is a new line");
        assert!(!sends(Modifiers::ALT));
    }
}

#[cfg(test)]
mod picture_box_tests {
    use super::*;

    #[test]
    fn a_tall_screenshot_gets_narrower_then_cropped() {
        // A 9:19 phone screenshot used to be squeezed into 260x320 (#126);
        // uncapped it would be about 550 px tall.
        let size = picture_box(260.0, Some((1080, 2280)));
        assert_eq!(size, vec2(PICTURE_MIN_W, PICTURE_MAX_H));
        // What shows is its middle, full width, with nothing stretched.
        let uv = cover_uv((1080, 2280), size);
        assert_eq!((uv.min.x, uv.max.x), (0.0, 1.0));
        assert!(uv.min.y > 0.0 && (uv.min.y + uv.max.y - 1.0).abs() < 0.001, "{uv:?}");
    }

    #[test]
    fn a_picture_that_fits_keeps_its_shape() {
        let size = picture_box(260.0, Some((1000, 1000)));
        assert_eq!(size, vec2(260.0, 260.0));
        assert_eq!(cover_uv((1000, 1000), size), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)));
    }

    #[test]
    fn a_long_screenshot_stays_one_screen_tall() {
        let size = picture_box(260.0, Some((1080, 5000)));
        assert_eq!(size, vec2(PICTURE_MIN_W, PICTURE_MAX_H));
    }

    #[test]
    fn a_wide_panorama_is_cropped_at_the_minimum_height() {
        let size = picture_box(260.0, Some((4000, 300)));
        assert_eq!(size, vec2(260.0, PICTURE_MIN_H));
        let uv = cover_uv((4000, 300), size);
        assert_eq!((uv.min.y, uv.max.y), (0.0, 1.0));
        assert!(uv.min.x > 0.0, "{uv:?}");
    }

    #[test]
    fn a_narrow_bubble_never_widens_the_picture() {
        let size = picture_box(150.0, Some((1080, 2280)));
        assert_eq!(size.x, 150.0);
        assert!(size.y <= PICTURE_MAX_H);
    }

    #[test]
    fn an_unknown_size_is_four_by_three() {
        assert_eq!(picture_box(260.0, None), vec2(260.0, 195.0));
        assert_eq!(picture_box(260.0, Some((0, 0))), vec2(260.0, 195.0));
    }

    #[test]
    fn a_message_without_a_size_uses_the_files_own() {
        let file = std::env::temp_dir().join(format!("warust-picture-box-{}.png", std::process::id()));
        image::RgbImage::new(90, 190).save(&file).expect("writes");
        let media = Media {
            kind: "image".into(),
            name: None,
            size: None,
            width: None,
            height: None,
            thumb: None,
            file: Some(file.clone()),
            seconds: None,
            waveform: Vec::new(),
            voice: false,
            raw: whatsapp_rust::serde_json::Value::Null,
        };
        let MediaBox::Picture(_, size) = media_box(&media, 400.0) else { panic!("a picture box") };
        let _ = std::fs::remove_file(&file);
        // 90x190 is tall: narrower, then capped like any tall picture.
        assert_eq!(size, vec2(PICTURE_MIN_W, PICTURE_MAX_H));
    }
}

#[cfg(test)]
mod gallery_tests {
    use super::*;

    fn msg(id: &str, text: &str, kind: Option<&str>, deleted: bool) -> ChatMsg {
        let media = kind.map(|kind| Media { kind: kind.to_owned(), name: None, size: None, width: None, height: None, thumb: None, file: None, seconds: None, waveform: Vec::new(), voice: false, raw: whatsapp_rust::serde_json::Value::Null });
        ChatMsg {
            id: id.to_owned(),
            from_me: false,
            sender: "628111@s.whatsapp.net".to_owned(),
            text: text.to_owned(),
            ts: 10,
            status: Delivery::Received,
            media,
            quote: None,
            mentions: Vec::new(),
            mentions_me: false,
            forwarded: false,
            deleted,
            edited: false,
        }
    }

    #[test]
    fn the_gallery_sorts_a_chat_into_media_links_and_docs_newest_first() {
        let messages = vec![
            msg("a", "[Gambar]", Some("image"), false),
            msg("b", "lihat https://warust.dev dan https://example.com/x", None, false),
            msg("c", "[Dokumen] nota.pdf", Some("document"), false),
            msg("d", "[Video] https://youtu.be/1", Some("video"), false),
            msg("e", "[Stiker]", Some("sticker"), false),
            msg("f", "[Pesan suara]", Some("audio"), false),
            msg("g", "https://gone.example", Some("image"), true),
        ];
        let chat = Chat { jid: "628111@s.whatsapp.net".to_owned(), unread: 0, messages, done_at: None, archived: false, pins: Vec::new(), muted_until: None, pinned_at: None };
        let found = gallery(&chat);
        let ids = |list: &[&ChatMsg]| list.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&found.media), ["d", "a"]);
        assert_eq!(ids(&found.docs), ["c"]);
        // A caption's link counts too; a deleted message's does not.
        let links: Vec<(String, String)> = found.links.iter().map(|(m, url)| (m.id.clone(), url.clone())).collect();
        assert_eq!(links.len(), 3);
        assert_eq!(links[0].0, "d");
        assert!(links[1..].iter().all(|(id, _)| id == "b"));
        assert!(links.iter().any(|(_, url)| url.contains("warust.dev")));
    }

    #[test]
    fn the_gallery_draws_only_icons_that_are_embedded() {
        // An unknown icon panics when drawn, which closed the app (#185).
        for name in ["link", "file-text", "download", "play", "video", "image", "eye-off"] {
            assert!(crate::ui::icons::known(name), "icon {name} is not embedded");
        }
    }

    #[test]
    fn a_gallery_item_not_here_yet_is_downloaded() {
        let m = msg("a", "[Gambar]", Some("image"), false);
        assert!(matches!(gallery_click(&m, m.media.as_ref().unwrap()), Some(MediaClick::Download(id)) if id == "a"));
        let mut doc = msg("c", "[Dokumen]", Some("document"), false);
        doc.media.as_mut().unwrap().file = Some(PathBuf::from("/m/Nota.PDF"));
        assert!(matches!(gallery_click(&doc, doc.media.as_ref().unwrap()), Some(MediaClick::OpenPdf(..))));
        let mut photo = msg("p", "[Gambar]", Some("image"), false);
        photo.media.as_mut().unwrap().file = Some(PathBuf::from("/m/p.jpg"));
        assert!(matches!(gallery_click(&photo, photo.media.as_ref().unwrap()), Some(MediaClick::Preview(..))));
    }
}

#[cfg(test)]
mod photo_album_tests {
    use super::*;

    fn media(kind: &str, file: Option<&str>) -> Media {
        Media { kind: kind.to_owned(), name: None, size: None, width: None, height: None, thumb: None, file: file.map(PathBuf::from), seconds: None, waveform: Vec::new(), voice: false, raw: whatsapp_rust::serde_json::Value::Null }
    }

    #[test]
    fn the_album_is_the_chats_photos_that_are_here() {
        let msg = |id: &str, media: Option<Media>, deleted: bool| ChatMsg {
            id: id.to_owned(),
            from_me: false,
            sender: "628111@s.whatsapp.net".to_owned(),
            text: "[Gambar]".to_owned(),
            ts: 10,
            status: Delivery::Received,
            media,
            quote: None,
            mentions: Vec::new(),
            mentions_me: false,
            forwarded: false,
            deleted,
            edited: false,
            reactions: Vec::new(),
            link: None,
        };
        let messages = vec![
            msg("a", Some(media("image", Some("/m/a.jpg"))), false),
            msg("b", None, false),
            msg("c", Some(media("image", None)), false),
            msg("d", Some(media("video", Some("/m/d.mp4"))), false),
            msg("e", Some(media("sticker", Some("/m/e.webp"))), false),
            msg("f", Some(media("image", Some("/m/f.jpg"))), true),
            msg("g", Some(media("image", Some("/m/g.png"))), false),
        ];
        let chat = Chat { jid: "628111@s.whatsapp.net".to_owned(), unread: 0, messages, done_at: None, archived: false, pins: Vec::new(), muted_until: None, pinned_at: None };
        let files: Vec<PathBuf> = photo_album(&chat).into_iter().map(|(f, _)| f).collect();
        // Not downloaded, a video, a sticker and a deleted one stay out.
        assert_eq!(files, vec![PathBuf::from("/m/a.jpg"), PathBuf::from("/m/g.png")]);
    }
}

#[cfg(test)]
mod quote_jump_tests {
    use super::*;
    use crate::backend::store::Quote;

    #[test]
    fn a_quote_box_leads_to_the_message_it_quotes() {
        let msg = |id: &str| ChatMsg {
            id: id.to_owned(),
            from_me: false,
            sender: "628111@s.whatsapp.net".to_owned(),
            text: "x".to_owned(),
            ts: 10,
            status: Delivery::Received,
            media: None,
            quote: None,
            mentions: Vec::new(),
            mentions_me: false,
            forwarded: false,
            deleted: false,
            edited: false,
            reactions: Vec::new(),
            link: None,
        };
        let chat = Chat { jid: "628111@s.whatsapp.net".to_owned(), unread: 0, messages: vec![msg("A1"), msg("A2"), msg("A3")], done_at: None, archived: false, pins: Vec::new(), muted_until: None, pinned_at: None };
        let mut book = Book::default();
        let quote = |id: &str, status: bool| Quote { id: id.to_owned(), text: "x".to_owned(), status };
        assert_eq!(quoted_index(&book, &chat, &quote("A2", false)), Some(1));
        assert_eq!(quoted_index(&book, &chat, &quote("A1", false)), Some(0));
        // Not in this chat: nothing to go to.
        assert_eq!(quoted_index(&book, &chat, &quote("GONE", false)), None);
        // A status has the id of a post, never of a message here.
        assert_eq!(quoted_index(&book, &chat, &quote("A2", true)), None);
        // A reply queued on a message that was itself still queued names its local id.
        book.aliases.insert("local-7".to_owned(), "A3".to_owned());
        assert_eq!(quoted_index(&book, &chat, &quote("local-7", false)), Some(2));
    }
}

#[cfg(test)]
mod msg_search_tests {
    use super::*;

    #[test]
    fn matches_ignore_case_and_do_not_overlap() {
        assert_eq!(match_ranges("Harga Rp500, harga naik", "HARGA"), vec![0..5, 13..18]);
        assert_eq!(match_ranges("aaaa", "aa"), vec![0..2, 2..4]);
        assert!(match_ranges("halo", "  ").is_empty());
        // Multi-byte text keeps byte ranges on character boundaries.
        assert_eq!(match_ranges("café Café", "CAFÉ"), vec![0..5, 6..11]);
    }

    #[test]
    fn a_highlight_splits_sections_around_the_match() {
        let mut job = egui::text::LayoutJob::simple("kirim ke alamat baru".to_owned(), egui::FontId::default(), Color32::WHITE, 300.0);
        highlight(&mut job, "alamat", SEARCH_HIT);
        let marked: Vec<&str> = job.sections.iter().filter(|s| s.format.background == SEARCH_HIT).map(|s| &job.text[s.byte_range.start.0..s.byte_range.end.0]).collect();
        assert_eq!(marked, vec!["alamat"]);
        let total: usize = job.sections.iter().map(|s| s.byte_range.end.0 - s.byte_range.start.0).sum();
        assert_eq!(total, job.text.len());
    }
}

#[cfg(test)]
mod draft_tests {
    use super::*;

    #[test]
    fn a_draft_stays_with_its_chat() {
        let mut state = State::default();
        swap_draft(&mut state, "s1", "a");
        state.composer = "hello a".to_owned();
        // Another chat opens empty; the text waits with the first.
        swap_draft(&mut state, "s1", "b");
        assert_eq!(state.composer, "");
        state.inbox_session = Some("s1".to_owned());
        state.chat_selected = Some("b".to_owned());
        assert_eq!(draft_of(&state, "s1", "a"), Some("hello a"));
        assert_eq!(draft_of(&state, "s1", "b"), None);
        // Back to the first: its text again, and not a change to type about.
        swap_draft(&mut state, "s1", "a");
        assert_eq!(state.composer, "hello a");
        assert_eq!(state.typing_seen_text, "hello a");
        // The same contact on another number has its own draft.
        swap_draft(&mut state, "s2", "a");
        assert_eq!(state.composer, "");
        // Blank text is no draft.
        state.composer = "  ".to_owned();
        swap_draft(&mut state, "s1", "b");
        assert!(!state.drafts.contains_key(&("s2".to_owned(), "a".to_owned())));
    }
}
