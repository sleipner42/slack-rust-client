use chrono::{DateTime, Local, TimeZone};
use eframe::egui::{self, RichText};

use super::outbox::{Delivery, Outbox};
use crate::application::chat_service::{DisplayCard, DisplayMessage, DisplayShare};
use crate::application::emoji_catalog::{EmojiCatalog, EmojiGlyph};
use crate::domain::message_text::Block;
use crate::domain::model::{Attachment, Extras, Reaction, ts_seconds};
use crate::ui::images::ImageCache;
use crate::ui::rich_text::render_blocks;
use crate::ui::theme;

pub enum MessageAction {
    RetrySend(String),
    OpenImage(Attachment),
    OpenThread(String),
    ToggleReaction {
        ts: String,
        name: String,
        add: bool,
    },
    PickReaction(String),
    Download(Attachment),
    CopyImage(Attachment),
    Edit(String),
    /// Ask to delete one of the user's messages.
    Delete(String),
    /// Make the conversation unread from this message on.
    MarkUnread(String),
    /// Save the message for later, with a reminder at this Unix time.
    Remind {
        ts: String,
        due: i64,
        label: &'static str,
    },
    /// Ask to delete a file the user shared.
    DeleteFile(Attachment),
    SaveEdit,
    CancelEdit,
    Share(String),
    /// Join the huddle in this conversation.
    JoinHuddle(String),
    /// Open a shared message where it was posted: the thread it starts or belongs to.
    OpenShare {
        conversation_id: String,
        ts: String,
    },
    /// Open a message in Slack itself, for content the app cannot show.
    OpenInSlack {
        /// `None` for the conversation being shown.
        conversation_id: Option<String>,
        ts: String,
    },
    /// Go to the channel a shared message was posted in, and its thread.
    OpenChannel {
        conversation_id: String,
        name: String,
        thread_ts: Option<String>,
    },
}

/// An own message being edited in place.
pub struct MessageEdit {
    pub ts: String,
    pub text: String,
    pub saving: bool,
    pub error: Option<String>,
    /// People picked from the `@` suggestions while editing.
    pub mentions: Vec<super::emoji_completion::Mention>,
    focus: bool,
    ime_active: bool,
}

impl MessageEdit {
    pub fn new(ts: String, text: String) -> Self {
        Self {
            ts,
            text,
            saving: false,
            error: None,
            mentions: Vec::new(),
            focus: true,
            ime_active: false,
        }
    }
}

pub struct MessageContext<'a> {
    pub emoji: &'a EmojiCatalog,
    pub images: &'a mut ImageCache,
    pub self_user_id: &'a str,
    pub allow_threads: bool,
    pub outbox: &'a Outbox,
    /// Read position when the conversation was opened; later messages are new.
    pub new_after: Option<&'a str>,
    pub edit: Option<&'a mut MessageEdit>,
    /// Live huddle state per conversation, fresher than a message's snapshot.
    pub huddles: &'a std::collections::HashMap<String, super::huddles::LiveHuddle>,
    /// The conversation whose huddle the user is in.
    pub huddle_call: Option<&'a str>,
    /// Who can be mentioned while editing, and who to suggest first.
    pub people: &'a [crate::domain::people::Person],
    pub preferred: &'a [String],
}

#[derive(Clone, Default)]
struct RowLayoutCache {
    width: f32,
    rows: std::collections::HashMap<String, (RowSignature, f32)>,
    toolbar: Option<HoveredToolbar>,
}

#[derive(Clone)]
struct HoveredToolbar {
    ts: String,
    rect: egui::Rect,
}

struct ToolbarHover {
    previous: Option<HoveredToolbar>,
    current: Option<HoveredToolbar>,
    /// Where this list's message menus keep their state.
    menus: egui::Id,
    /// Where this list's folded bodies keep their state.
    folds: egui::Id,
}

pub(super) const QUICK_REACTIONS: [(&str, &str); 3] = [
    ("+1", "Thumbs up"),
    ("white_check_mark", "Check mark"),
    ("question", "Question mark"),
];

type RowSignature = (u64, bool, bool, bool, bool, u8, bool);

pub struct MessageListOutput {
    pub action: Option<MessageAction>,
    /// A text selection is being dragged; the caller scrolls at the edges.
    pub selecting: bool,
}

pub fn message_list(
    ui: &mut egui::Ui,
    id_salt: &str,
    messages: &[DisplayMessage],
    context: &mut MessageContext<'_>,
) -> MessageListOutput {
    let mut action = None;
    let mut selecting = false;
    // A selection must survive its anchor scrolling out of view: keep every row
    // laid out while one exists, and route hidden text to an invisible layer.
    let keep_offscreen = ui
        .ctx()
        .with_plugin::<egui::text_selection::LabelSelectionState, _>(|state| state.has_selection())
        .unwrap_or(false);
    let mut offscreen = ui.new_child(
        egui::UiBuilder::new()
            .id_salt(("offscreen_selection", id_salt))
            .invisible(),
    );
    offscreen.set_clip_rect(egui::Rect::EVERYTHING);
    // The same message can show in several panes (a thread root also sits in
    // its channel), each with its own width: keep fold state per pane.
    let folds = fold_scope(ui, id_salt);
    let mut previous: Option<&DisplayMessage> = None;
    let cache_id = ui.id().with(("message_layout", id_salt));
    let mut cache = ui
        .ctx()
        .data_mut(|data| data.remove_temp::<RowLayoutCache>(cache_id))
        .unwrap_or_default();
    let width = ui.available_width();
    if (cache.width - width).abs() > 0.5 {
        cache.rows.clear();
        cache.toolbar = None;
        cache.width = width;
    }
    let mut toolbar_hover = ToolbarHover {
        previous: cache.toolbar.take(),
        current: None,
        menus: ui.id().with("message_menus"),
        folds,
    };
    let mut measured = false;
    for message in messages {
        let time = local_time(&message.ts);
        let day = previous
            .is_none_or(|previous| local_time(&previous.ts).date_naive() != time.date_naive());
        let new = context.new_after.is_some_and(|read| {
            let read = ts_seconds(read);
            ts_seconds(&message.ts) > read
                && previous.is_none_or(|previous| ts_seconds(&previous.ts) <= read)
        });
        let compact = !day && !new && previous.is_some_and(|previous| can_group(previous, message));
        let expanded = ui
            .data(|data| data.get_temp::<bool>(fold_id(folds, &message.ts)))
            .unwrap_or(false);
        let editing = context
            .edit
            .as_ref()
            .is_some_and(|edit| edit.ts == message.ts);
        let signature = (
            message.layout_key,
            compact,
            day,
            new,
            expanded,
            context
                .outbox
                .delivery(message)
                .map_or(0, Delivery::layout_key),
            editing,
        );
        if let Some((cached, height)) = cache.rows.get(&message.ts).copied()
            && cached == signature
        {
            let rect =
                egui::Rect::from_min_size(ui.next_widget_position(), egui::vec2(width, height));
            if !keep_offscreen && !ui.is_rect_visible(rect.expand2(egui::vec2(0.0, 160.0))) {
                ui.allocate_exact_size(rect.size(), egui::Sense::hover());
                previous = Some(message);
                continue;
            }
        }
        let response = ui.push_id((id_salt, &message.ts), |ui| {
            if day {
                day_separator(ui, &time);
            }
            if new {
                new_separator(ui);
            }
            let row = message_row(
                ui,
                message,
                compact,
                &time,
                context,
                &mut toolbar_hover,
                &offscreen,
            );
            selecting |= row.selecting;
            if let Some(row_action) = row.action {
                action = Some(row_action);
            }
        });
        let height = response.response.rect.height();
        measured |= cache
            .rows
            .get(&message.ts)
            .is_none_or(|(old, old_height)| *old != signature || (height - old_height).abs() > 0.5);
        cache.rows.insert(message.ts.clone(), (signature, height));
        previous = Some(message);
    }
    if cache.rows.len() > messages.len() + 32 {
        cache
            .rows
            .retain(|ts, _| messages.iter().any(|message| &message.ts == ts));
    }
    if let Some(hovered) = &mut toolbar_hover.current
        && let Some(message) = messages.iter().find(|message| message.ts == hovered.ts)
    {
        let (toolbar_action, rect, more) = message_toolbar(ui, message, hovered.rect, context);
        if toolbar_action.is_some() {
            action = toolbar_action;
        }
        if let Some(position) = more {
            open_menu(ui.ctx(), toolbar_hover.menus.with(&message.ts), position);
            ui.ctx().request_repaint();
        }
        hovered.rect = rect;
    }
    if toolbar_hover.previous.is_some() && toolbar_hover.current.is_none() {
        // A scroll can move the old toolbar away from the pointer. Let the row
        // now beneath it pick up hover on the next frame.
        ui.ctx().request_repaint();
    }
    cache.toolbar = toolbar_hover.current;
    ui.ctx().data_mut(|data| data.insert_temp(cache_id, cache));
    if measured {
        // Settle content size and the saved/bottom scroll position before presenting the frame.
        ui.ctx().request_discard("message layout changed");
    }
    MessageListOutput { action, selecting }
}

pub fn loading_messages(ui: &mut egui::Ui) {
    let width = ui.available_width();
    let rows = (ui.available_height() / 76.0).floor().clamp(1.0, 8.0) as usize;
    for index in 0..rows {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 68.0), egui::Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(
            egui::Rect::from_min_size(rect.min, egui::vec2(28.0, 28.0)),
            6.0,
            theme::SURFACE,
        );
        let left = rect.min + egui::vec2(40.0, 2.0);
        painter.rect_filled(
            egui::Rect::from_min_size(left, egui::vec2(92.0, 10.0)),
            3.0,
            theme::SURFACE,
        );
        for line in 0..2 {
            let fraction = if (index + line) % 2 == 0 { 0.68 } else { 0.45 };
            painter.rect_filled(
                egui::Rect::from_min_size(
                    left + egui::vec2(0.0, 22.0 + line as f32 * 16.0),
                    egui::vec2((width - 40.0).max(1.0) * fraction, 9.0),
                ),
                3.0,
                theme::SURFACE,
            );
        }
    }
}

fn can_group(previous: &DisplayMessage, message: &DisplayMessage) -> bool {
    let delta = ts_seconds(&message.ts) - ts_seconds(&previous.ts);
    previous.author_key == message.author_key
        && (0.0..GROUP_WINDOW_SECONDS).contains(&delta)
        && local_time(&previous.ts).date_naive() == local_time(&message.ts).date_naive()
}

fn message_row(
    ui: &mut egui::Ui,
    message: &DisplayMessage,
    compact: bool,
    time: &DateTime<Local>,
    context: &mut MessageContext<'_>,
    toolbar_hover: &mut ToolbarHover,
    offscreen: &egui::Ui,
) -> MessageListOutput {
    let menu = toolbar_hover.menus.with(&message.ts);
    let mut action = None;
    let mut selecting = false;
    let delivery = context.outbox.delivery(message);
    let confirmed = delivery.is_none_or(|state| matches!(state, Delivery::Confirmed));
    ui.add_space(if compact { 0.0 } else { 8.0 });
    let background = ui.painter().add(egui::Shape::Noop);
    let mut fades = Vec::new();
    let response = egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(0, if compact { 2 } else { 6 }))
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                if compact {
                    let stamp = ui.add_sized(
                        [AVATAR_SIZE, 18.0],
                        egui::Label::new(
                            RichText::new(time.format("%H:%M").to_string())
                                .size(9.0)
                                .color(theme::TEXT_MUTED),
                        ),
                    );
                    selecting |= stamp.dragged_by(egui::PointerButton::Primary);
                    stamp.on_hover_text(time.format("%A, %B %e, %Y at %H:%M:%S").to_string());
                } else {
                    avatar(ui, message, context.images);
                }
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(8.0, 4.0);
                    ui.set_width(ui.available_width().max(1.0));
                    if !compact {
                        ui.horizontal_wrapped(|ui| {
                            let author = header_label(
                                ui,
                                RichText::new(&message.author)
                                    .strong()
                                    .color(theme::TEXT_STRONG),
                                offscreen,
                            );
                            let stamp = header_label(
                                ui,
                                RichText::new(time.format("%H:%M").to_string())
                                    .small()
                                    .color(theme::TEXT_MUTED),
                                offscreen,
                            );
                            selecting |= author.dragged_by(egui::PointerButton::Primary)
                                || stamp.dragged_by(egui::PointerButton::Primary);
                            stamp.on_hover_text(
                                time.format("%A, %B %e, %Y at %H:%M:%S").to_string(),
                            );
                        });
                    }
                    match context
                        .edit
                        .as_deref_mut()
                        .filter(|edit| edit.ts == message.ts)
                    {
                        Some(edit) => {
                            let completion = super::emoji_completion::EmojiCompletion {
                                emoji: context.emoji,
                                people: context.people,
                                preferred: context.preferred,
                                images: context.images,
                            };
                            let (edit_action, edit_selecting) = edit_box(ui, edit, completion);
                            selecting |= edit_selecting;
                            if edit_action.is_some() {
                                action = edit_action;
                            }
                        }
                        None if message.huddle.is_some() => {
                            let huddle = message.huddle.as_ref().unwrap();
                            let live = context
                                .huddles
                                .get(&huddle.conversation_id)
                                .filter(|live| live.huddle.id == huddle.id);
                            let in_call =
                                context.huddle_call == Some(huddle.conversation_id.as_str());
                            if super::huddles::huddle_card(ui, huddle, live, in_call) {
                                action =
                                    Some(MessageAction::JoinHuddle(huddle.conversation_id.clone()));
                            }
                        }
                        None => {
                            let (fade, body_selecting) = folded_blocks(
                                ui,
                                &message.blocks,
                                fold_id(toolbar_hover.folds, &message.ts),
                                context,
                                offscreen,
                            );
                            fades.extend(fade);
                            selecting |= body_selecting;
                            if confirmed && extras_row(ui, &message.blocks, &message.extras) {
                                action = Some(MessageAction::OpenInSlack {
                                    conversation_id: None,
                                    ts: message.ts.clone(),
                                });
                            }
                        }
                    }
                    for (index, share) in message.shares.iter().enumerate() {
                        let fold = fold_id(toolbar_hover.folds, &message.ts).with(("share", index));
                        let (card_selecting, opened) =
                            shared_card(ui, share, fold, context, offscreen, &mut fades);
                        selecting |= card_selecting;
                        if opened.is_some() {
                            action = opened;
                        }
                    }
                    for (index, card) in message.cards.iter().enumerate() {
                        let fold = fold_id(toolbar_hover.folds, &message.ts).with(index);
                        let shown = message_card(ui, card, fold, context, offscreen);
                        fades.extend(shown.fade);
                        selecting |= shown.selecting;
                        match shown.click {
                            Some(CardClick::File(file_action)) => action = Some(file_action),
                            Some(CardClick::OpenInSlack) => {
                                action = Some(MessageAction::OpenInSlack {
                                    conversation_id: None,
                                    ts: message.ts.clone(),
                                });
                            }
                            None => {}
                        }
                    }
                    match delivery {
                        Some(Delivery::Sending) => {
                            let label = if message.attachments.is_empty() {
                                "Sending…"
                            } else {
                                "Uploading attachments…"
                            };
                            ui.label(RichText::new(label).small().weak());
                        }
                        Some(Delivery::Failed(error)) => {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Send not confirmed")
                                        .small()
                                        .color(theme::UNREAD_DOT),
                                )
                                .on_hover_text(format!(
                                    "{error}\nCheck the conversation before retrying."
                                ));
                                if ui.small_button("Retry").clicked() {
                                    action =
                                        message.client_msg_id.clone().map(MessageAction::RetrySend);
                                }
                            });
                        }
                        _ => {}
                    }
                    if message.edited {
                        ui.label(RichText::new("(edited)").small().color(theme::TEXT_MUTED));
                    }
                    for attachment in &message.attachments {
                        ui.add_space(4.0);
                        let deletable = can_delete(message, context);
                        if let Some(click) =
                            attachment_view(ui, attachment, context.images, deletable)
                        {
                            action = Some(attachment_action(click, attachment));
                        }
                    }
                    if !message.reactions.is_empty()
                        || (context.allow_threads && message.reply_count > 0)
                    {
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            for reaction in &message.reactions {
                                if reaction_button(ui, reaction, &message.reactors, context)
                                    .clicked()
                                {
                                    action = Some(MessageAction::ToggleReaction {
                                        ts: message.ts.clone(),
                                        name: reaction.name.clone(),
                                        add: !reaction
                                            .user_ids
                                            .iter()
                                            .any(|id| id == context.self_user_id),
                                    });
                                }
                            }
                            if context.allow_threads && message.reply_count > 0 {
                                let label = match message.reply_count {
                                    0 => "Reply".into(),
                                    1 => "1 reply".into(),
                                    n => format!("{n} replies"),
                                };
                                if ui.link(label).on_hover_text("Open thread").clicked() {
                                    action = Some(MessageAction::OpenThread(
                                        message.thread_ts.as_ref().unwrap_or(&message.ts).clone(),
                                    ));
                                }
                            }
                        });
                    }
                });
            })
        })
        .response;
    let toolbar_width = toolbar_width(message, context);
    let toolbar_rect = egui::Rect::from_min_size(
        egui::pos2(
            (response.rect.right() - toolbar_width).max(ui.clip_rect().left()),
            response.rect.top().max(ui.clip_rect().top()),
        ),
        egui::vec2(toolbar_width, 34.0),
    );
    // Retain hover while moving into the floating controls, including on short
    // grouped messages. Neighbouring rows must not take the toolbar away.
    let held_toolbar = toolbar_hover
        .previous
        .as_ref()
        .filter(|previous| ui.rect_contains_pointer(previous.rect));
    let hovered = match held_toolbar {
        Some(previous) => {
            previous.ts == message.ts
                && (ui.rect_contains_pointer(toolbar_rect)
                    || ui.rect_contains_pointer(response.rect))
        }
        None => ui.rect_contains_pointer(response.rect),
    };
    let highlighted = confirmed && ui.is_enabled() && hovered;
    for (shape, rect) in fades {
        let color = if highlighted {
            theme::HOVER
        } else {
            theme::BACKGROUND
        };
        ui.painter().set(shape, fade_out(rect, color));
    }
    if highlighted {
        ui.painter().set(
            background,
            egui::Shape::rect_filled(
                response.rect.expand2(egui::vec2(6.0, 0.0)),
                2.0,
                theme::HOVER,
            ),
        );
        toolbar_hover.current = Some(HoveredToolbar {
            ts: message.ts.clone(),
            rect: toolbar_rect,
        });
    }
    // Right-click anywhere on the message, as in Slack. The row only senses
    // hover, so the click is read here, unless an image took it for its menu.
    if hovered
        && !egui::Popup::is_any_open(ui.ctx())
        && ui.input(|input| input.pointer.secondary_clicked())
        && let Some(position) = ui.ctx().pointer_interact_pos()
    {
        open_menu(ui.ctx(), menu, position);
    }
    let position = ui
        .ctx()
        .data(|data| data.get_temp::<egui::Pos2>(menu))
        .unwrap_or_default();
    if let Some(chosen) = egui::Popup::new(menu, ui.ctx().clone(), position, ui.layer_id())
        .kind(egui::PopupKind::Menu)
        .layout(egui::Layout::top_down_justified(egui::Align::Min))
        .style(egui::containers::menu::menu_style)
        .open_memory(None)
        .show(|ui| message_menu(ui, message, confirmed, context))
        .and_then(|response| response.inner)
    {
        action = Some(chosen);
    }
    MessageListOutput { action, selecting }
}

fn open_menu(ctx: &egui::Context, menu: egui::Id, position: egui::Pos2) {
    ctx.data_mut(|data| data.insert_temp(menu, position));
    egui::Popup::open_id(ctx, menu);
}

/// More actions for a message: the right-click menu and the toolbar's ⋯.
fn message_menu(
    ui: &mut egui::Ui,
    message: &DisplayMessage,
    confirmed: bool,
    context: &MessageContext<'_>,
) -> Option<MessageAction> {
    let mut action = None;
    if can_edit(message, context) && ui.button("Edit message").clicked() {
        action = Some(MessageAction::Edit(message.ts.clone()));
        ui.close();
    }
    if confirmed && ui.button("Share message…").clicked() {
        action = Some(MessageAction::Share(message.ts.clone()));
        ui.close();
    }
    if ui.button("Copy message text").clicked() {
        ui.ctx().copy_text(crate::domain::message_text::plain_text(
            &message.readable_blocks(),
        ));
        ui.close();
    }
    if confirmed {
        // Threads keep their own read point; only conversations for now.
        if context.allow_threads && ui.button("Mark unread").clicked() {
            action = Some(MessageAction::MarkUnread(message.ts.clone()));
            ui.close();
        }
        ui.menu_button("Remind me about this", |ui| {
            for (label, due) in crate::domain::reminders::reminder_choices(&Local::now()) {
                if ui.button(label).clicked() {
                    action = Some(MessageAction::Remind {
                        ts: message.ts.clone(),
                        due,
                        label,
                    });
                    ui.close();
                }
            }
        });
    }
    if can_delete(message, context) {
        ui.separator();
        if ui
            .button(RichText::new("Delete message…").color(theme::DANGER))
            .clicked()
        {
            action = Some(MessageAction::Delete(message.ts.clone()));
            ui.close();
        }
    }
    action
}

// Draw after all message rows so short grouped rows cannot paint over the controls.
// A separate child UI keeps the toolbar entirely out of the message layout.
fn message_toolbar(
    ui: &mut egui::Ui,
    message: &DisplayMessage,
    toolbar_rect: egui::Rect,
    context: &mut MessageContext<'_>,
) -> (Option<MessageAction>, egui::Rect, Option<egui::Pos2>) {
    let mut action = None;
    let mut more = None;
    let mut toolbar = ui.new_child(
        egui::UiBuilder::new()
            .id_salt(("message_actions", &message.ts))
            .max_rect(toolbar_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    toolbar.spacing_mut().item_spacing.x = 4.0;
    toolbar.spacing_mut().button_padding = egui::vec2(4.0, 2.0);
    egui::Frame::new()
        .fill(theme::SURFACE)
        .stroke(egui::Stroke::new(1.0, theme::BORDER))
        .corner_radius(2)
        .inner_margin(2)
        .show(&mut toolbar, |ui| {
            for (name, label) in QUICK_REACTIONS {
                let mine = message.reactions.iter().any(|reaction| {
                    reaction.name == name
                        && reaction
                            .user_ids
                            .iter()
                            .any(|id| id == context.self_user_id)
                });
                if quick_reaction_button(ui, name, label, mine, context).clicked() {
                    action = Some(MessageAction::ToggleReaction {
                        ts: message.ts.clone(),
                        name: name.into(),
                        add: !mine,
                    });
                }
            }
            if ui
                .add_sized(
                    [48.0, 28.0],
                    egui::Button::new("React").frame_when_inactive(false),
                )
                .on_hover_text("Choose another reaction")
                .clicked()
            {
                action = Some(MessageAction::PickReaction(message.ts.clone()));
            }
            if context.allow_threads
                && ui
                    .add_sized(
                        [44.0, 28.0],
                        egui::Button::new("Reply").frame_when_inactive(false),
                    )
                    .clicked()
            {
                action = Some(MessageAction::OpenThread(
                    message.thread_ts.as_ref().unwrap_or(&message.ts).clone(),
                ));
            }
            if ui
                .add_sized(
                    [48.0, 28.0],
                    egui::Button::new("Share").frame_when_inactive(false),
                )
                .on_hover_text("Share message")
                .clicked()
            {
                action = Some(MessageAction::Share(message.ts.clone()));
            }
            if can_edit(message, context)
                && ui
                    .add_sized(
                        [40.0, 28.0],
                        egui::Button::new("Edit").frame_when_inactive(false),
                    )
                    .clicked()
            {
                action = Some(MessageAction::Edit(message.ts.clone()));
            }
            let button = ui
                .add_sized(
                    [28.0, 28.0],
                    egui::Button::new("⋯").frame_when_inactive(false),
                )
                .on_hover_text("More actions");
            if button.clicked() {
                more = Some(button.rect.left_bottom());
            }
        });
    (action, toolbar.min_rect(), more)
}

/// The user's own messages, once Slack has them.
fn can_delete(message: &DisplayMessage, context: &MessageContext<'_>) -> bool {
    message.author_key == context.self_user_id && context.outbox.delivery(message).is_none()
}

fn toolbar_width(message: &DisplayMessage, context: &MessageContext<'_>) -> f32 {
    let base = if context.allow_threads { 286.0 } else { 238.0 };
    if can_edit(message, context) {
        base + 44.0
    } else {
        base
    }
}

/// Only the author's own messages, once Slack has them, and not while editing.
fn can_edit(message: &DisplayMessage, context: &MessageContext<'_>) -> bool {
    can_delete(message, context)
        && message.is_plain()
        && context
            .edit
            .as_ref()
            .is_none_or(|edit| edit.ts != message.ts)
}

fn edit_box(
    ui: &mut egui::Ui,
    edit: &mut MessageEdit,
    mut completion: super::emoji_completion::EmojiCompletion<'_>,
) -> (Option<MessageAction>, bool) {
    let id = egui::Id::new(("message_edit", &edit.ts));
    super::markup_editor::restore_focus(ui, id);
    let mut action = None;
    if ui.memory(|memory| memory.has_focus(id)) && !edit.saving {
        if let Some(mention) = super::emoji_completion::keys(ui, id, &mut edit.text, &completion) {
            edit.mentions.push(mention);
        }
        super::markup_editor::shortcuts(ui, id, &mut edit.text);
        let (submit, cancel) = ui.input_mut(|input| {
            (
                super::composer::consume_submit(&mut input.events, &mut edit.ime_active),
                input.consume_key(egui::Modifiers::NONE, egui::Key::Escape),
            )
        });
        if cancel {
            action = Some(MessageAction::CancelEdit);
        } else if submit {
            action = Some(MessageAction::SaveEdit);
        }
    }
    if edit.focus {
        edit.focus = false;
        let mut state = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
        let end = egui::text::CCursor::new(edit.text.chars().count());
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::one(end)));
        state.store(ui.ctx(), id);
        ui.memory_mut(|memory| memory.request_focus(id));
    }
    let selecting = egui::Frame::new()
        .fill(theme::INPUT_BACKGROUND)
        .stroke(egui::Stroke::new(1.0, theme::BORDER))
        .corner_radius(2)
        .inner_margin(8)
        .show(ui, |ui| {
            ui.add_enabled_ui(!edit.saving, |ui| {
                super::markup_editor::toolbar(ui, id, &mut edit.text);
            });
            ui.add_space(4.0);
            let mut layouter = super::markup_editor::layouter();
            let output = egui::TextEdit::multiline(&mut edit.text)
                .id(id)
                .layouter(&mut layouter)
                .desired_width(ui.available_width())
                .desired_rows(1)
                .frame(egui::Frame::NONE)
                .margin(egui::Margin::ZERO)
                .return_key(egui::KeyboardShortcut::new(
                    egui::Modifiers::SHIFT,
                    egui::Key::Enter,
                ))
                .interactive(!edit.saving)
                .show(ui);
            super::markup_editor::spelling(ui, &output, id, &mut edit.text);
            super::markup_editor::reveal_cursor(ui, &output, id);
            if let Some(mention) =
                super::emoji_completion::popup(ui, &output, id, &mut edit.text, &mut completion)
            {
                edit.mentions.push(mention);
            }
            // The timeline scrolls at its edges while a selection is dragged here.
            output.response.dragged_by(egui::PointerButton::Primary)
        })
        .inner;
    ui.horizontal(|ui| {
        if ui
            .add_enabled(!edit.saving, egui::Button::new("Cancel"))
            .clicked()
        {
            action = Some(MessageAction::CancelEdit);
        }
        let label = if edit.saving { "Saving…" } else { "Save" };
        if ui
            .add_enabled(
                !edit.saving && !edit.text.trim().is_empty(),
                egui::Button::new(label),
            )
            .clicked()
        {
            action = Some(MessageAction::SaveEdit);
        }
    });
    if let Some(error) = &edit.error {
        ui.colored_label(theme::SELF_MENTION_TEXT, error);
    }
    (action, selecting)
}

/// Author names and times select like message text, so a drag from them also
/// scrolls the pane at its edges.
fn header_label(ui: &mut egui::Ui, text: RichText, offscreen: &egui::Ui) -> egui::Response {
    crate::ui::rich_text::selectable_label(ui, egui::Label::new(text), Some(offscreen))
}

fn attachment_action(click: AttachmentClick, attachment: &Attachment) -> MessageAction {
    let attachment = attachment.clone();
    match click {
        AttachmentClick::View => MessageAction::OpenImage(attachment),
        AttachmentClick::Download => MessageAction::Download(attachment),
        AttachmentClick::CopyImage => MessageAction::CopyImage(attachment),
        AttachmentClick::Delete => MessageAction::DeleteFile(attachment),
    }
}

enum CardClick {
    File(MessageAction),
    OpenInSlack,
}

struct ShownCard {
    fade: Option<(egui::layers::ShapeIdx, egui::Rect)>,
    selecting: bool,
    click: Option<CardClick>,
}

/// What an app attached to its message, or a link's preview, beside a colored bar.
fn message_card(
    ui: &mut egui::Ui,
    card: &DisplayCard,
    fold: egui::Id,
    context: &mut MessageContext<'_>,
    offscreen: &egui::Ui,
) -> ShownCard {
    let mut shown = ShownCard {
        fade: None,
        selecting: false,
        click: None,
    };
    ui.add_space(4.0);
    let frame = egui::Frame::new()
        .inner_margin(egui::Margin {
            left: 12,
            right: 0,
            top: 2,
            bottom: 2,
        })
        .show(ui, |ui| {
            ui.set_max_width(ui.available_width().min(SHARE_MAX_WIDTH));
            let mut caption = |ui: &mut egui::Ui, text: &str| {
                let text = RichText::new(text).small().color(theme::TEXT_MUTED);
                shown.selecting |=
                    header_label(ui, text, offscreen).dragged_by(egui::PointerButton::Primary);
            };
            if let Some(source) = &card.source {
                caption(ui, source);
            }
            let (fade, selecting) = folded_blocks(ui, &card.blocks, fold, context, offscreen);
            for attachment in &card.attachments {
                ui.add_space(4.0);
                if let Some(click) = attachment_view(ui, attachment, context.images, false) {
                    shown.click = Some(CardClick::File(attachment_action(click, attachment)));
                }
            }
            if extras_row(ui, &card.blocks, &card.extras) {
                shown.click = Some(CardClick::OpenInSlack);
            }
            if let Some(footer) = &card.footer {
                caption(ui, footer);
            }
            shown.fade = fade;
            shown.selecting |= selecting;
        });
    let rect = frame.response.rect;
    let color = card.color.map_or(theme::QUOTE_BAR, |[red, green, blue]| {
        egui::Color32::from_rgb(red, green, blue)
    });
    ui.painter().rect_filled(
        egui::Rect::from_min_size(rect.min, egui::vec2(CARD_BAR_WIDTH, rect.height())),
        2.0,
        color,
    );
    shown
}

/// An app's buttons, and a note when some content is not shown. Link buttons
/// open their page; returns whether to open the message in Slack for the rest.
fn extras_row(ui: &mut egui::Ui, blocks: &[Block], extras: &Extras) -> bool {
    let mut open = false;
    if !extras.buttons.is_empty() {
        ui.horizontal_wrapped(|ui| {
            for button in &extras.buttons {
                match &button.url {
                    Some(url) => {
                        if ui.button(&button.label).on_hover_text(url).clicked() {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                        }
                    }
                    None => {
                        let mut label = egui::text::LayoutJob::default();
                        let font = egui::TextStyle::Button.resolve(ui.style());
                        let small = egui::TextStyle::Small.resolve(ui.style());
                        for (text, font, color) in [
                            (button.label.as_str(), font, theme::TEXT),
                            ("  in Slack", small, theme::TEXT_MUTED),
                        ] {
                            label.append(text, 0.0, egui::TextFormat::simple(font, color));
                        }
                        open |= ui
                            .button(label)
                            .on_hover_text("Opens this message in Slack, where the button works")
                            .clicked();
                    }
                }
            }
        });
    }
    let unsupported = blocks
        .iter()
        .any(|block| matches!(block, Block::Unsupported(_)));
    if extras.partial || unsupported {
        ui.horizontal_wrapped(|ui| {
            if extras.partial {
                let note = RichText::new("Some content isn't shown ·").small();
                ui.label(note.color(theme::TEXT_MUTED));
            }
            open |= ui.link(RichText::new("Open in Slack").small()).clicked();
        });
    }
    open
}

/// A shared message or pasted message link, quoted as a card like Slack does.
fn shared_card(
    ui: &mut egui::Ui,
    share: &DisplayShare,
    fold: egui::Id,
    context: &mut MessageContext<'_>,
    offscreen: &egui::Ui,
    fades: &mut Vec<(egui::layers::ShapeIdx, egui::Rect)>,
) -> (bool, Option<MessageAction>) {
    let mut selecting = false;
    let mut header_selecting = false;
    let mut place_rect = None;
    let mut file_action = None;
    let mut files_top = None;
    ui.add_space(4.0);
    let card = egui::Frame::new()
        .stroke(egui::Stroke::new(1.0, theme::BORDER))
        .corner_radius(6)
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_max_width(ui.available_width().min(SHARE_MAX_WIDTH));
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                avatar_image(
                    ui,
                    share.avatar_url.as_deref(),
                    &share.author,
                    context.images,
                    SHARE_AVATAR_SIZE,
                );
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.horizontal_wrapped(|ui| {
                        let author = header_label(
                            ui,
                            RichText::new(&share.author)
                                .strong()
                                .color(theme::TEXT_STRONG),
                            offscreen,
                        );
                        header_selecting |= author.dragged_by(egui::PointerButton::Primary);
                        if let Some(ts) = &share.ts {
                            let time = local_time(ts);
                            let format = if time.date_naive() == Local::now().date_naive() {
                                "%H:%M"
                            } else {
                                "%b %e at %H:%M"
                            };
                            let stamp = header_label(
                                ui,
                                RichText::new(time.format(format).to_string())
                                    .small()
                                    .color(theme::TEXT_MUTED),
                                offscreen,
                            );
                            header_selecting |= stamp.dragged_by(egui::PointerButton::Primary);
                            stamp.on_hover_text(
                                time.format("%A, %B %e, %Y at %H:%M:%S").to_string(),
                            );
                        }
                    });
                    if let Some(place) = &share.context {
                        let linked = share.channel_id.is_some() && share.channel_name.is_some();
                        let color = if linked {
                            theme::LINK
                        } else {
                            theme::TEXT_MUTED
                        };
                        let label =
                            header_label(ui, RichText::new(place).small().color(color), offscreen);
                        header_selecting |= label.dragged_by(egui::PointerButton::Primary);
                        if linked {
                            place_rect = Some(label.rect);
                        }
                    }
                });
            });
            ui.add_space(4.0);
            selecting = header_selecting
                | render_blocks(
                    ui,
                    &share.blocks,
                    context.emoji,
                    context.images,
                    Some(offscreen),
                );
            // Controls have clicks of their own, so the card's click ends above them.
            let extras_top = ui.cursor().top();
            let open = extras_row(ui, &share.blocks, &share.extras);
            if ui.cursor().top() > extras_top {
                files_top = Some(extras_top);
            }
            if open && let (Some(id), Some(ts)) = (&share.channel_id, &share.ts) {
                file_action = Some(MessageAction::OpenInSlack {
                    conversation_id: Some(id.clone()),
                    ts: ts.clone(),
                });
            }
            for attachment in &share.attachments {
                ui.add_space(4.0);
                files_top.get_or_insert(ui.cursor().top());
                if let Some(click) = attachment_view(ui, attachment, context.images, false) {
                    file_action = Some(attachment_action(click, attachment));
                }
            }
            for (index, card) in share.cards.iter().enumerate() {
                files_top.get_or_insert(ui.cursor().top());
                let shown = message_card(ui, card, fold.with(index), context, offscreen);
                fades.extend(shown.fade);
                selecting |= shown.selecting;
                match shown.click {
                    Some(CardClick::File(action)) => file_action = Some(action),
                    Some(CardClick::OpenInSlack) => {
                        file_action = share.channel_id.clone().zip(share.ts.clone()).map(
                            |(conversation_id, ts)| MessageAction::OpenInSlack {
                                conversation_id: Some(conversation_id),
                                ts,
                            },
                        );
                    }
                    None => {}
                }
            }
        })
        .response;
    let target = share
        .channel_id
        .clone()
        .zip(share.thread_ts.clone().or(share.ts.clone()));
    let Some((conversation_id, ts)) = target else {
        return (selecting, file_action);
    };
    // Added last so a click anywhere opens it; drags still select the text
    // beneath. Files below the text have clicks of their own.
    let mut open_rect = card.rect;
    if let Some(top) = files_top {
        open_rect.max.y = top;
    }
    let open = ui
        .interact(open_rect, card.id.with("open"), egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Open message");
    let mut opened = open.clicked().then_some(MessageAction::OpenShare {
        conversation_id: conversation_id.clone(),
        ts,
    });
    // On top of the card: the place it was posted opens that channel.
    if let (Some(rect), Some(name)) = (place_rect, &share.channel_name) {
        let place = ui
            .interact(rect, card.id.with("place"), egui::Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(format!("Go to #{name}"));
        if place.hovered() {
            ui.painter().line_segment(
                [rect.left_bottom(), rect.right_bottom()],
                egui::Stroke::new(1.0, theme::LINK),
            );
        }
        if place.clicked() {
            opened = Some(MessageAction::OpenChannel {
                conversation_id,
                name: name.clone(),
                thread_ts: share.thread_ts.clone(),
            });
        }
    }
    (selecting, file_action.or(opened))
}

fn quick_reaction_button(
    ui: &mut egui::Ui,
    name: &str,
    label: &str,
    mine: bool,
    context: &mut MessageContext<'_>,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::click());
    let description = format!("{} {label} reaction", if mine { "Remove" } else { "Add" });
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &description)
    });
    if mine || response.hovered() || response.has_focus() {
        ui.painter().rect_filled(
            rect,
            2,
            if mine {
                theme::REACTION_MINE
            } else {
                theme::ACCENT
            },
        );
    }
    if let Some(image) = context
        .emoji
        .image_url(name)
        .and_then(|url| context.images.image(&url))
    {
        image.paint_at(
            ui,
            egui::Rect::from_center_size(rect.center(), egui::vec2(18.0, 18.0)),
        );
    } else {
        let glyph = match context.emoji.resolve(name) {
            EmojiGlyph::Unicode(glyph) => glyph,
            _ => "·".into(),
        };
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            glyph,
            egui::FontId::proportional(18.0),
            theme::TEXT,
        );
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(description)
}

pub(super) fn avatar(ui: &mut egui::Ui, message: &DisplayMessage, images: &mut ImageCache) {
    avatar_image(
        ui,
        message.avatar_url.as_deref(),
        &message.author,
        images,
        AVATAR_SIZE,
    );
}

fn avatar_image(
    ui: &mut egui::Ui,
    url: Option<&str>,
    author: &str,
    images: &mut ImageCache,
    side: f32,
) {
    let size = egui::vec2(side, side);
    if !ui.is_rect_visible(egui::Rect::from_min_size(ui.next_widget_position(), size)) {
        ui.allocate_exact_size(size, egui::Sense::hover());
        return;
    }
    let radius = 6.0 * side / AVATAR_SIZE;
    if let Some(image) = url.and_then(|url| images.image(url)) {
        ui.add(image.fit_to_exact_size(size).corner_radius(radius))
            .on_hover_text(author);
        return;
    }
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().rect_filled(rect, radius, theme::ACCENT);
    let initials: String = author
        .split_whitespace()
        .take(2)
        .filter_map(|word| word.chars().next())
        .collect();
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        initials.to_uppercase(),
        egui::FontId::proportional(14.0 * side / AVATAR_SIZE),
        theme::TEXT_STRONG,
    );
    response.on_hover_text(author);
}

pub fn emoji_button(
    ui: &mut egui::Ui,
    name: &str,
    label: &str,
    selected: bool,
    emoji: &EmojiCatalog,
    images: &mut ImageCache,
) -> egui::Response {
    let image = emoji.image_url(name).and_then(|url| images.image(&url));
    let button = if let Some(image) = image {
        let size = if label.is_empty() { 24.0 } else { 18.0 };
        let image = image.fit_to_exact_size(egui::vec2(size, size));
        if label.is_empty() {
            egui::Button::new(image)
        } else {
            egui::Button::new((image, label))
        }
    } else if label.is_empty() {
        egui::Button::new("·")
    } else {
        match emoji.resolve(name) {
            EmojiGlyph::Unicode(glyph) => egui::Button::new(format!("{glyph} {label}")),
            EmojiGlyph::Image(url) => match images.image(&url) {
                Some(image) => egui::Button::image_and_text(
                    image.fit_to_exact_size(egui::vec2(18.0, 18.0)),
                    label,
                ),
                None => egui::Button::new(format!(":{name}: {label}")),
            },
            EmojiGlyph::Missing(_) => egui::Button::new(format!(":{name}: {label}")),
        }
    };
    let button = if label.is_empty() {
        button
            .min_size(egui::vec2(40.0, 36.0))
            .frame_when_inactive(false)
    } else {
        button
            .fill(if selected {
                theme::REACTION_MINE
            } else {
                theme::SURFACE
            })
            .stroke(egui::Stroke::new(
                1.0,
                if selected {
                    theme::REACTION_MINE_BORDER
                } else {
                    theme::BORDER
                },
            ))
    };
    ui.add(button)
}

fn reaction_button(
    ui: &mut egui::Ui,
    reaction: &Reaction,
    reactors: &std::collections::BTreeMap<String, String>,
    context: &mut MessageContext<'_>,
) -> egui::Response {
    let mine = reaction
        .user_ids
        .iter()
        .any(|id| id == context.self_user_id);
    emoji_button(
        ui,
        &reaction.name,
        &reaction.count.to_string(),
        mine,
        context.emoji,
        context.images,
    )
    .on_hover_text(format!(
        "{}\n{}",
        reacted_by(reaction, reactors, context.self_user_id),
        if mine {
            "Click to remove your reaction"
        } else {
            "Click to react"
        }
    ))
}

/// "Anna, Bo and you reacted with :heart:", as Slack's reaction tooltip says.
fn reacted_by(
    reaction: &Reaction,
    reactors: &std::collections::BTreeMap<String, String>,
    self_user_id: &str,
) -> String {
    let mut names: Vec<String> = reaction
        .user_ids
        .iter()
        .filter(|id| *id != self_user_id)
        .map(|id| reactors.get(id).cloned().unwrap_or_else(|| id.clone()))
        .collect();
    if reaction.user_ids.iter().any(|id| id == self_user_id) {
        names.push("you".into());
    }
    let others = (reaction.count as usize).saturating_sub(reaction.user_ids.len());
    if others > 0 {
        names.push(match others {
            1 => "1 other".into(),
            n => format!("{n} others"),
        });
    }
    let people = match names.split_last() {
        None => "Nobody".into(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    };
    let people = match people.strip_prefix("you") {
        Some(rest) => format!("You{rest}"),
        None => people,
    };
    format!("{people} reacted with :{}:", reaction.name)
}

pub enum AttachmentClick {
    View,
    Download,
    CopyImage,
    Delete,
}

/// Right-click actions for a file, as in Slack. Copy link is handled here;
/// Delete is offered when `deletable`.
pub(super) fn image_menu(
    response: &egui::Response,
    attachment: &Attachment,
    deletable: bool,
) -> Option<AttachmentClick> {
    let mut click = None;
    response.context_menu(|ui| {
        if !attachment.video && attachment.document.is_none() && ui.button("Copy image").clicked() {
            click = Some(AttachmentClick::CopyImage);
            ui.close();
        }
        if attachment.full_url.is_some() && ui.button("Download").clicked() {
            click = Some(AttachmentClick::Download);
            ui.close();
        }
        if let Some(link) = &attachment.permalink
            && ui.button("Copy link to file").clicked()
        {
            ui.ctx().copy_text(link.clone());
            ui.close();
        }
        if deletable && attachment.file_id.is_some() {
            ui.separator();
            if ui
                .button(RichText::new("Delete file…").color(theme::DANGER))
                .clicked()
            {
                click = Some(AttachmentClick::Delete);
                ui.close();
            }
        }
    });
    click
}

/// A document: its name and kind, over its first page when Slack has a
/// picture of it. Clicking opens a PDF and downloads anything else.
fn document_card(
    ui: &mut egui::Ui,
    attachment: &Attachment,
    kind: &str,
    images: &mut ImageCache,
    deletable: bool,
) -> Option<AttachmentClick> {
    let width = ui.available_width().min(DOCUMENT_WIDTH);
    let page = attachment.preview_url.as_deref().map(|url| {
        let ratio = match (attachment.width, attachment.height) {
            (Some(w), Some(h)) if w > 0 && h > 0 => h as f32 / w as f32,
            _ => 1.0,
        };
        (url, (width * ratio).min(DOCUMENT_PAGE_HEIGHT))
    });
    let height = DOCUMENT_HEADER_HEIGHT + page.map_or(0.0, |(_, height)| height);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &attachment.name)
    });
    let opening = attachment.is_pdf() && video_opening(ui.ctx(), attachment);
    if ui.is_rect_visible(rect) {
        let header = egui::Rect::from_min_size(rect.min, egui::vec2(width, DOCUMENT_HEADER_HEIGHT));
        ui.painter().rect_filled(rect, 6.0, theme::SURFACE);
        let badge = egui::Rect::from_min_size(
            header.min + egui::vec2(10.0, 10.0),
            egui::Vec2::splat(DOCUMENT_HEADER_HEIGHT - 20.0),
        );
        ui.painter().rect_filled(
            badge,
            4.0,
            if attachment.is_pdf() {
                theme::DANGER
            } else {
                theme::BADGE
            },
        );
        let extension: String = attachment
            .name
            .rsplit_once('.')
            .map_or("FILE", |(_, extension)| extension)
            .chars()
            .take(4)
            .collect();
        ui.painter().text(
            badge.center(),
            egui::Align2::CENTER_CENTER,
            extension.to_uppercase(),
            egui::FontId::proportional(10.0),
            egui::Color32::WHITE,
        );
        let text = egui::Rect::from_min_max(
            egui::pos2(badge.right() + 10.0, badge.top()),
            egui::pos2(header.right() - 10.0, badge.bottom()),
        );
        let caption = if opening { "Opening…" } else { kind };
        for (line, font, color, align) in [
            (
                attachment.name.as_str(),
                egui::TextStyle::Body,
                theme::TEXT_STRONG,
                egui::Align2::LEFT_TOP,
            ),
            (
                caption,
                egui::TextStyle::Small,
                theme::TEXT_MUTED,
                egui::Align2::LEFT_BOTTOM,
            ),
        ] {
            let mut job = egui::text::LayoutJob::simple_singleline(
                line.to_owned(),
                font.resolve(ui.style()),
                color,
            );
            job.wrap = egui::text::TextWrapping::truncate_at_width(text.width());
            let galley = ui.painter().layout_job(job);
            let at = align.align_size_within_rect(galley.size(), text).min;
            ui.painter().galley(at, galley, color);
        }
        if let Some((url, page_height)) = page {
            let area =
                egui::Rect::from_min_size(header.left_bottom(), egui::vec2(width, page_height));
            if let Some(image) = images.image(url) {
                // The top of the page, across the whole card.
                let shown = image.size().map_or(1.0, |size| {
                    (page_height / (width * size.y / size.x.max(1.0))).min(1.0)
                });
                image
                    .uv(egui::Rect::from_min_max(
                        egui::Pos2::ZERO,
                        egui::pos2(1.0, shown),
                    ))
                    .corner_radius(egui::CornerRadius {
                        sw: 6,
                        se: 6,
                        ..Default::default()
                    })
                    .paint_at(ui, area);
            } else {
                ui.painter().text(
                    area.center(),
                    egui::Align2::CENTER_CENTER,
                    if images.failed(url) {
                        "Preview unavailable"
                    } else {
                        "Loading preview…"
                    },
                    egui::TextStyle::Small.resolve(ui.style()),
                    theme::TEXT_MUTED,
                );
            }
        }
        ui.painter().rect_stroke(
            rect,
            6.0,
            egui::Stroke::new(
                1.0,
                if response.hovered() {
                    theme::LINK
                } else {
                    theme::BORDER
                },
            ),
            egui::StrokeKind::Inside,
        );
    }
    let menu = image_menu(&response, attachment, deletable);
    let (hint, click) = if attachment.is_pdf() {
        ("Open in your PDF viewer", AttachmentClick::View)
    } else {
        (
            "Download to your Downloads folder",
            AttachmentClick::Download,
        )
    };
    let clicked = response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(hint)
        .clicked();
    menu.or(clicked.then_some(click))
}

pub(super) fn attachment_view(
    ui: &mut egui::Ui,
    attachment: &Attachment,
    images: &mut ImageCache,
    deletable: bool,
) -> Option<AttachmentClick> {
    if let Some(kind) = &attachment.document
        && attachment.full_url.is_some()
    {
        return document_card(ui, attachment, kind, images, deletable);
    }
    let mut open = false;
    let mut menu = None;
    let target = attachment
        .permalink
        .as_ref()
        .or(attachment.full_url.as_ref());
    let slot_id = ui.id().with((
        "image_slot",
        attachment
            .file_id
            .as_deref()
            .or(attachment.preview_url.as_deref())
            .unwrap_or(&attachment.name),
    ));
    let previous_size = ui.ctx().data(|data| data.get_temp::<egui::Vec2>(slot_id));
    let playable = attachment.video && attachment.full_url.is_some();
    if attachment.preview_url.is_some()
        || attachment.preview_pending
        || previous_size.is_some()
        || playable
    {
        // Keep the initial slot's aspect ratio when missing metadata arrives.
        // The image fits inside it; resizing the window still scales the slot.
        let native_size =
            previous_size.unwrap_or_else(|| match (attachment.width, attachment.height) {
                (Some(w), Some(h)) if w > 0 && h > 0 => egui::vec2(w as f32, h as f32),
                _ => egui::vec2(320.0, 180.0),
            });
        ui.ctx()
            .data_mut(|data| data.insert_temp(slot_id, native_size));
        // Slack's 720 px preview fits; wide screenshots stay readable.
        let max_size = egui::vec2(ui.available_width().clamp(1.0, 720.0), 360.0);
        let scale = (max_size.x / native_size.x)
            .min(max_size.y / native_size.y)
            .min(1.0);
        let size = native_size * scale;
        let sense = if attachment.preview_url.is_some() || playable {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        };
        let (rect, response) = ui.allocate_exact_size(size, sense);
        if playable {
            menu = image_menu(&response, attachment, deletable);
            open = response
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text("Play video")
                .clicked();
        } else if attachment.preview_url.is_some() {
            menu = image_menu(&response, attachment, deletable);
            open = response
                .on_hover_cursor(egui::CursorIcon::ZoomIn)
                .on_hover_text("View image")
                .clicked();
        }
        if ui.is_rect_visible(rect) {
            if let Some(image) = attachment
                .preview_url
                .as_deref()
                .and_then(|url| images.image(url))
            {
                let native = image.size().unwrap_or(size);
                let scale = (size.x / native.x).min(size.y / native.y);
                image.corner_radius(4).paint_at(
                    ui,
                    egui::Rect::from_center_size(rect.center(), native * scale),
                );
            } else {
                ui.painter().rect_filled(rect, 4.0, theme::SURFACE);
                let label = match attachment.preview_url.as_deref() {
                    _ if playable => "",
                    Some(url) if images.failed(url) => "Image unavailable · click to retry",
                    None if !attachment.preview_pending => "Image unavailable",
                    _ => "Loading image…",
                };
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    label,
                    egui::TextStyle::Small.resolve(ui.style()),
                    theme::TEXT_MUTED,
                );
                if open && let Some(url) = &attachment.preview_url {
                    images.retry(url);
                }
            }
            if playable {
                play_badge(ui, rect.center(), video_opening(ui.ctx(), attachment));
            }
        }
    }

    let name = if playable {
        let link = ui
            .link(RichText::new(&attachment.name).small())
            .on_hover_text("Play video");
        open |= link.clicked();
        link
    } else if attachment.preview_url.is_some() {
        let link = ui.link(RichText::new(&attachment.name).small());
        open |= link.clicked();
        link
    } else if attachment.full_url.is_some() {
        // Slack's file page only redirects to the desktop app; fetch the file itself.
        let link = ui
            .link(RichText::new(&attachment.name).small())
            .on_hover_text("Download to your Downloads folder");
        if link.clicked() {
            return Some(AttachmentClick::Download);
        }
        link
    } else if let Some(target) = target {
        ui.hyperlink_to(RichText::new(&attachment.name).small(), target)
    } else {
        ui.weak(RichText::new(&attachment.name).small())
    };
    menu = menu.or(image_menu(&name, attachment, deletable));
    menu.or(open.then_some(AttachmentClick::View))
}

/// A round play button over a video's still frame; a spinner while it opens.
fn play_badge(ui: &egui::Ui, center: egui::Pos2, opening: bool) {
    let painter = ui.painter();
    painter.circle_filled(center, 24.0, egui::Color32::from_black_alpha(170));
    if opening {
        let angle = ui.input(|input| input.time) as f32 * 6.0;
        let points: Vec<_> = (0..=20)
            .map(|step| {
                let a = angle + step as f32 / 20.0 * std::f32::consts::PI * 1.5;
                center + 11.0 * egui::vec2(a.cos(), a.sin())
            })
            .collect();
        painter.add(egui::Shape::line(
            points,
            egui::Stroke::new(2.5, egui::Color32::WHITE),
        ));
        ui.ctx().request_repaint();
    } else {
        painter.add(egui::Shape::convex_polygon(
            vec![
                center + egui::vec2(-7.0, -11.0),
                center + egui::vec2(12.0, 0.0),
                center + egui::vec2(-7.0, 11.0),
            ],
            egui::Color32::WHITE,
            egui::Stroke::NONE,
        ));
    }
}

/// Whether a video is being fetched for the player; set by the app.
pub(super) fn video_opening(ctx: &egui::Context, attachment: &Attachment) -> bool {
    ctx.data(|data| data.get_temp::<bool>(video_opening_id(attachment)))
        .unwrap_or(false)
}

pub(super) fn video_opening_id(attachment: &Attachment) -> egui::Id {
    egui::Id::new((
        "video_opening",
        attachment
            .file_id
            .as_deref()
            .or(attachment.full_url.as_deref()),
    ))
}

/// Long bodies (alert tracebacks and the like) start folded, as in Slack.
/// Returns a placeholder for the fade, painted once the row background is known.
fn folded_blocks(
    ui: &mut egui::Ui,
    blocks: &[Block],
    id: egui::Id,
    context: &mut MessageContext<'_>,
    offscreen: &egui::Ui,
) -> (Option<(egui::layers::ShapeIdx, egui::Rect)>, bool) {
    let expanded = ui.data(|data| data.get_temp::<bool>(id)).unwrap_or(false);
    let top = ui.cursor().min;
    let width = ui.available_width();
    let mut body = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(egui::Rect::from_min_size(
                top,
                egui::vec2(width, f32::INFINITY),
            ))
            .layout(*ui.layout()),
    );
    // Clip only bodies measured as foldable on an earlier pass; shorter ones
    // must render in full even though they exceed the folded height.
    let height_id = id.with("height");
    let measured = ui.data(|data| data.get_temp::<f32>(height_id));
    let folded = !expanded && measured.is_some_and(|height| height > FOLD_THRESHOLD);
    if folded {
        let mut clip = body.clip_rect();
        clip.max.y = clip.max.y.min(top.y + FOLDED_HEIGHT);
        body.set_clip_rect(clip);
    }
    let selecting = render_blocks(
        &mut body,
        blocks,
        context.emoji,
        context.images,
        Some(offscreen),
    );
    let full = body.min_rect();
    ui.data_mut(|data| data.insert_temp(height_id, full.height()));
    let foldable = full.height() > FOLD_THRESHOLD;
    if foldable && !expanded && !folded {
        ui.ctx().request_discard("message fold measured");
    }
    let shown = if foldable && !expanded {
        egui::Rect::from_min_size(full.min, egui::vec2(full.width(), FOLDED_HEIGHT))
    } else {
        full
    };
    ui.advance_cursor_after_rect(shown);
    if !foldable {
        return (None, selecting);
    }
    let fade = (!expanded).then(|| (ui.painter().add(egui::Shape::Noop), shown));
    if ui
        .link(if expanded { "Show less" } else { "Show more" })
        .clicked()
    {
        ui.data_mut(|data| data.insert_temp(id, !expanded));
    }
    (fade, selecting)
}

fn fold_scope(ui: &egui::Ui, id_salt: &str) -> egui::Id {
    ui.id().with(("message_fold", id_salt))
}

fn fold_id(folds: egui::Id, ts: &str) -> egui::Id {
    folds.with(ts)
}

fn fade_out(rect: egui::Rect, color: egui::Color32) -> egui::Shape {
    let fade =
        egui::Rect::from_x_y_ranges(rect.x_range(), rect.bottom() - FADE_HEIGHT..=rect.bottom());
    let mut mesh = egui::Mesh::default();
    let clear = color.gamma_multiply(0.0);
    mesh.colored_vertex(fade.left_top(), clear);
    mesh.colored_vertex(fade.right_top(), clear);
    mesh.colored_vertex(fade.left_bottom(), color);
    mesh.colored_vertex(fade.right_bottom(), color);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 2, 3);
    egui::Shape::mesh(mesh)
}

const FOLD_THRESHOLD: f32 = 360.0;
const FOLDED_HEIGHT: f32 = 220.0;
const FADE_HEIGHT: f32 = 48.0;

fn new_separator(ui: &mut egui::Ui) {
    ui.add_space(8.0);
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 16.0), egui::Sense::hover());
    let galley = ui.painter().layout_no_wrap(
        "New".into(),
        egui::TextStyle::Small.resolve(ui.style()),
        theme::UNREAD_DOT,
    );
    let text_rect = egui::Align2::RIGHT_CENTER.align_size_within_rect(galley.size(), rect);
    ui.painter().hline(
        rect.left()..=text_rect.left() - 8.0,
        rect.center().y,
        egui::Stroke::new(1.0, theme::UNREAD_DOT),
    );
    ui.put(text_rect, egui::Label::new(galley));
}

fn day_separator(ui: &mut egui::Ui, time: &DateTime<Local>) {
    ui.add_space(12.0);
    let today = Local::now().date_naive();
    let label = if time.date_naive() == today {
        "Today".into()
    } else if Some(time.date_naive()) == today.pred_opt() {
        "Yesterday".into()
    } else {
        time.format("%A, %B %e, %Y").to_string()
    };
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 24.0), egui::Sense::hover());
    let galley = ui.painter().layout_no_wrap(
        label,
        egui::TextStyle::Small.resolve(ui.style()),
        theme::TEXT_MUTED,
    );
    let text_rect = egui::Rect::from_center_size(rect.center(), galley.size());
    let stroke = egui::Stroke::new(1.0, theme::BORDER);
    if text_rect.left() - 12.0 > rect.left() {
        ui.painter().hline(
            rect.left()..=text_rect.left() - 12.0,
            rect.center().y,
            stroke,
        );
        ui.painter().hline(
            text_rect.right() + 12.0..=rect.right(),
            rect.center().y,
            stroke,
        );
    }
    ui.put(text_rect, egui::Label::new(galley));
    ui.add_space(4.0);
}

fn local_time(ts: &str) -> DateTime<Local> {
    Local
        .timestamp_opt(ts_seconds(ts) as i64, 0)
        .single()
        .unwrap_or_default()
}

const AVATAR_SIZE: f32 = 28.0;
const SHARE_AVATAR_SIZE: f32 = 32.0;
const DOCUMENT_WIDTH: f32 = 420.0;
const DOCUMENT_HEADER_HEIGHT: f32 = 52.0;
const DOCUMENT_PAGE_HEIGHT: f32 = 220.0;
const CARD_BAR_WIDTH: f32 = 4.0;
const SHARE_MAX_WIDTH: f32 = 720.0;
const GROUP_WINDOW_SECONDS: f64 = 5.0 * 60.0;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::chat_service::ChatService;
    use crate::domain::message_text::{Block, Inline, TextStyle};
    use crate::infrastructure::demo::DemoGateway;
    use std::sync::Arc;

    #[test]
    fn hover_reactions_toggle_the_right_message_without_shifting_rows() {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        ctx.enable_accesskit();
        let service = Arc::new(ChatService::new(Arc::new(DemoGateway::new())));
        let template = service.messages("C1").unwrap().remove(0);
        let mut messages: Vec<_> = ["First message", "Second message", "Third message"]
            .into_iter()
            .enumerate()
            .map(|(index, text)| {
                let mut message = template.clone();
                message.ts = (1_790_000_000 + index).to_string();
                message.avatar_url = None;
                message.attachments.clear();
                message.reactions.clear();
                message.reply_count = 0;
                message.blocks = vec![Block::Paragraph(vec![Inline::Text {
                    text: text.into(),
                    style: Default::default(),
                }])];
                message
            })
            .collect();
        let emoji = EmojiCatalog::default();
        let mut images = ImageCache::new(service, ctx.clone());
        let outbox = Outbox::default();
        let mut frame = |messages: &[DisplayMessage], allow_threads, events| {
            let mut action = None;
            let mut height = 0.0;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(320.0, 500.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    egui::Frame::new().inner_margin(16).show(ui, |ui| {
                        action = message_list(
                            ui,
                            "quick_reactions",
                            messages,
                            &mut MessageContext {
                                huddles: &Default::default(),
                                huddle_call: None,
                                people: &[],
                                preferred: &[],
                                emoji: &emoji,
                                images: &mut images,
                                self_user_id: "me",
                                allow_threads,
                                outbox: &outbox,
                                new_after: None,
                                edit: None,
                            },
                        )
                        .action;
                        height = ui.min_rect().height();
                    });
                },
            );
            let nodes: std::collections::HashMap<_, _> = output
                .platform_output
                .accesskit_update
                .unwrap()
                .nodes
                .into_iter()
                .filter_map(|(_, node)| {
                    let label = node.label().or(node.value())?.to_owned();
                    let bounds = node.bounds()?;
                    Some((
                        label,
                        egui::Rect::from_min_max(
                            egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                            egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                        ),
                    ))
                })
                .collect();
            output.textures_delta.clear();
            (action, nodes, height)
        };
        let click = |point| {
            vec![
                egui::Event::PointerMoved(point),
                egui::Event::PointerButton {
                    pos: point,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
                egui::Event::PointerButton {
                    pos: point,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                },
            ]
        };
        let (_, initial, height) = frame(&messages, true, vec![]);
        assert!(!initial.contains_key("Add Thumbs up reaction"));
        let body = initial["Second message"];
        let (_, hovered, hover_height) = frame(
            &messages,
            true,
            vec![egui::Event::PointerMoved(egui::pos2(
                body.left() + 2.0,
                body.center().y,
            ))],
        );
        assert_eq!(height, hover_height);
        assert_eq!(initial["Third message"], hovered["Third message"]);
        for (_, label) in QUICK_REACTIONS {
            let rect = hovered[&format!("Add {label} reaction")];
            assert!(
                rect.left() >= 16.0 && rect.right() <= 304.0,
                "toolbar stays inside narrow timeline gutters"
            );
        }
        // Hover the bottom of the toolbar, below this short grouped message.
        let button = hovered["Add Thumbs up reaction"];
        let point = egui::pos2(button.center().x, button.bottom() - 1.0);
        let (_, held, held_height) = frame(&messages, true, vec![egui::Event::PointerMoved(point)]);
        assert_eq!(held["Add Thumbs up reaction"], button);
        assert_eq!(height, held_height);
        for (name, label) in QUICK_REACTIONS {
            let point = held[&format!("Add {label} reaction")].center();
            let (action, _, _) = frame(&messages, true, click(point));
            assert!(
                matches!(action, Some(MessageAction::ToggleReaction { ts, name: chosen, add: true }) if ts == messages[1].ts && chosen == name)
            );
        }
        messages[1].reactions.push(Reaction {
            name: "+1".into(),
            count: 1,
            user_ids: vec!["me".into()],
        });
        let (_, selected, _) = frame(&messages, true, vec![]);
        let (action, _, _) = frame(
            &messages,
            true,
            click(selected["Remove Thumbs up reaction"].center()),
        );
        assert!(
            matches!(action, Some(MessageAction::ToggleReaction { ts, name, add: false }) if ts == messages[1].ts && name == "+1")
        );
        let (action, _, _) = frame(&messages, true, click(selected["React"].center()));
        assert!(matches!(action, Some(MessageAction::PickReaction(ts)) if ts == messages[1].ts));
        let (_, thread, _) = frame(
            &messages,
            false,
            vec![egui::Event::PointerMoved(body.center())],
        );
        assert!(thread.contains_key("Add Check mark reaction"));
        assert!(!thread.contains_key("Reply"));

        // Right-click a message for more actions; the row only senses hover.
        let point = egui::pos2(body.left() + 2.0, body.center().y);
        let secondary = |pressed| egui::Event::PointerButton {
            pos: point,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: Default::default(),
        };
        frame(&messages, true, vec![egui::Event::PointerMoved(point)]);
        frame(&messages, true, vec![secondary(true), secondary(false)]);
        let (_, menu, _) = frame(&messages, true, vec![]);
        let (action, _, _) = frame(&messages, true, click(menu["Mark unread"].center()));
        assert!(matches!(action, Some(MessageAction::MarkUnread(ts)) if ts == messages[1].ts));
        let (_, closed, _) = frame(&messages, true, vec![]);
        assert!(
            !closed.contains_key("Mark unread"),
            "choosing closes the menu"
        );

        // The toolbar's ⋯ opens the same menu.
        let (_, hovered, _) = frame(&messages, true, vec![egui::Event::PointerMoved(point)]);
        frame(&messages, true, click(hovered["⋯"].center()));
        let (_, menu, _) = frame(&messages, true, vec![]);
        assert!(menu.contains_key("Remind me about this ⏵"));
        assert!(menu.contains_key("Copy message text"));
    }

    #[test]
    fn deferred_image_metadata_keeps_its_slot_and_resizes_with_the_window() {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let service = Arc::new(ChatService::new(Arc::new(DemoGateway::new())));
        let mut images = ImageCache::new(service, ctx.clone());
        let mut attachment = Attachment {
            file_id: Some("F1".into()),
            name: "image.png".into(),
            preview_url: None,
            full_url: None,
            permalink: None,
            width: None,
            height: None,
            preview_pending: true,
            video: false,
            document: None,
        };
        let mut frame = |attachment: &Attachment, width| {
            let mut height = 0.0;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 600.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    let top = ui.cursor().top();
                    attachment_view(ui, attachment, &mut images, false);
                    height = ui.cursor().top() - top;
                },
            );
            output.textures_delta.clear();
            height
        };
        let pending_height = frame(&attachment, 700.0);
        attachment.preview_pending = false;
        attachment.preview_url = Some("demo://preview.png".into());
        attachment.width = Some(600);
        attachment.height = Some(1600);
        let resolved_height = frame(&attachment, 700.0);
        assert!(
            (pending_height - resolved_height).abs() < 1.0,
            "metadata arriving must not shift messages below the image: {pending_height} / {resolved_height}"
        );
        assert!(frame(&attachment, 200.0) < resolved_height);
        assert!((frame(&attachment, 700.0) - resolved_height).abs() < 1.0);
    }

    #[test]
    fn dragging_a_selection_to_the_top_scrolls_and_keeps_the_offscreen_anchor() {
        drag_selection_to_the_top_from("Message 39");
    }

    #[test]
    fn dragging_from_an_author_name_scrolls_too() {
        drag_selection_to_the_top_from("Newest Author");
    }

    fn drag_selection_to_the_top_from(start_label: &str) {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        ctx.enable_accesskit();
        let service = Arc::new(ChatService::new(Arc::new(DemoGateway::new())));
        let workspace = service.load_workspace().unwrap();
        let template = service.messages("C1").unwrap().remove(0);
        let messages: Vec<_> = (0..40)
            .map(|index| {
                let mut message = template.clone();
                // Far enough apart that every row has its own header.
                message.ts = (1_790_000_000 + index * 4000).to_string();
                message.avatar_url = None;
                message.attachments.clear();
                message.reactions.clear();
                message.reply_count = 0;
                if index == 39 {
                    message.author = "Newest Author".into();
                }
                message.blocks = vec![Block::Paragraph(vec![Inline::Text {
                    text: format!("Message {index:02}"),
                    style: TextStyle::default(),
                }])];
                message
            })
            .collect();
        let mut images = ImageCache::new(service, ctx.clone());
        let mut time = 0.0;
        let mut frame = |events| {
            time += 1.0 / 60.0;
            let mut offset = 0.0;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    time: Some(time),
                    events,
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(500.0, 400.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    let scroll = egui::ScrollArea::vertical()
                        .id_salt("selection_scroll")
                        .stick_to_bottom(true)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let list = message_list(
                                ui,
                                "selection",
                                &messages,
                                &mut MessageContext {
                                    huddles: &Default::default(),
                                    huddle_call: None,
                                    people: &[],
                                    preferred: &[],
                                    emoji: &workspace.emoji,
                                    images: &mut images,
                                    self_user_id: "me",
                                    allow_threads: true,
                                    outbox: &Outbox::default(),
                                    new_after: None,
                                    edit: None,
                                },
                            );
                            crate::ui::rich_text::scroll_text_selection(ui, list.selecting);
                        });
                    offset = scroll.state.offset.y;
                },
            );
            let last = output
                .platform_output
                .accesskit_update
                .take()
                .and_then(|update| {
                    update.nodes.into_iter().find_map(|(_, node)| {
                        (node.value().or(node.label()) == Some(start_label))
                            .then(|| node.bounds())
                            .flatten()
                    })
                })
                .map(|b| egui::pos2(b.x0 as f32 + 4.0, ((b.y0 + b.y1) / 2.0) as f32));
            output.textures_delta.clear();
            (offset, last, output.platform_output.commands)
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(vec![]);
        let (bottom, last, _) = frame(vec![]);
        let start = last.expect("the newest message is visible at the bottom");
        frame(vec![egui::Event::PointerMoved(start), button(start, true)]);
        frame(vec![egui::Event::PointerMoved(egui::pos2(start.x, 2.0))]);
        for _ in 0..240 {
            frame(vec![]);
        }
        let (offset, _, commands) = frame(vec![egui::Event::Copy]);
        assert!(
            offset < bottom - 500.0,
            "drag at the top must scroll up: {offset} from {bottom}"
        );
        let copied = commands
            .iter()
            .find_map(|command| match command {
                egui::OutputCommand::CopyText(text) => Some(text.as_str()),
                _ => None,
            })
            .expect("the selection must survive its anchor scrolling away");
        assert!(copied.contains(start_label), "{copied}");
        assert!(copied.contains("Message 30"), "{copied}");
    }

    #[test]
    fn shared_messages_show_as_cards_and_own_messages_edit_in_place() {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let service = Arc::new(ChatService::new(Arc::new(DemoGateway::new())));
        let workspace = service.load_workspace().unwrap();
        let mut message = service.messages("C1").unwrap().remove(0);
        message.author_key = "me".into();
        message.avatar_url = None;
        message.attachments.clear();
        message.blocks = vec![Block::Paragraph(vec![Inline::Text {
            text: "original body".into(),
            style: TextStyle::default(),
        }])];
        message.shares = vec![DisplayShare {
            cards: Vec::new(),
            extras: Default::default(),
            author: "Mart Bakler".into(),
            avatar_url: None,
            ts: Some(message.ts.clone()),
            context: Some("Thread in #reflection-vend".into()),
            blocks: vec![Block::Paragraph(vec![Inline::Text {
                text: "Out of interest".into(),
                style: TextStyle::default(),
            }])],
            channel_id: Some("C9".into()),
            thread_ts: Some("1.0".into()),
            channel_name: Some("reflection-vend".into()),
            attachments: Vec::new(),
        }];
        let mut images = ImageCache::new(service, ctx.clone());
        let mut edit = MessageEdit::new(message.ts.clone(), "draft edit".into());
        let mut texts = |editing: bool| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(700.0, 600.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    message_list(
                        ui,
                        "share",
                        std::slice::from_ref(&message),
                        &mut MessageContext {
                            huddles: &Default::default(),
                            huddle_call: None,
                            people: &[],
                            preferred: &[],
                            emoji: &workspace.emoji,
                            images: &mut images,
                            self_user_id: "me",
                            allow_threads: true,
                            outbox: &Outbox::default(),
                            new_after: None,
                            edit: editing.then_some(&mut edit),
                        },
                    );
                },
            );
            output.textures_delta.clear();
            output
                .shapes
                .iter()
                .filter_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let shown = texts(false);
        for expected in [
            "original body",
            "Mart Bakler",
            "Thread in #reflection-vend",
            "Out of interest",
        ] {
            assert!(shown.contains(expected), "{expected} missing from {shown}");
        }
        let editing = texts(true);
        assert!(
            editing.contains("draft edit") && editing.contains("Save") && editing.contains("</>")
        );
        assert!(
            !editing.contains("original body"),
            "the editor replaces the body"
        );
        assert!(editing.contains("Out of interest"), "shares stay visible");
    }

    #[test]
    fn a_file_in_a_shared_message_has_its_own_click() {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let service = Arc::new(ChatService::new(Arc::new(DemoGateway::new())));
        let workspace = service.load_workspace().unwrap();
        let mut message = service.messages("C1").unwrap().remove(0);
        message.attachments.clear();
        message.reactions.clear();
        let mut images = ImageCache::new(service, ctx.clone());
        let file = |name: &str| Attachment {
            file_id: Some(name.into()),
            name: name.into(),
            preview_url: Some("demo://preview.png".into()),
            full_url: Some("demo://file".into()),
            permalink: None,
            width: Some(900),
            height: Some(1200),
            preview_pending: false,
            video: false,
            document: Some("Document".into()),
        };
        for name in ["review.pdf", "notes.docx"] {
            message.shares = vec![DisplayShare {
                cards: Vec::new(),
                extras: Default::default(),
                author: "Radu".into(),
                avatar_url: None,
                ts: Some("1.5".into()),
                context: None,
                blocks: vec![],
                channel_id: Some("C9".into()),
                thread_ts: None,
                channel_name: None,
                attachments: vec![file(name)],
            }];
            let mut at = egui::Pos2::ZERO;
            let mut frame = |pressed: Option<bool>| {
                let mut events = vec![egui::Event::PointerMoved(at)];
                events.extend(pressed.map(|pressed| egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }));
                let mut action = None;
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        events,
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(700.0, 700.0),
                        )),
                        ..Default::default()
                    },
                    |ui| {
                        action = message_list(
                            ui,
                            "share_file",
                            std::slice::from_ref(&message),
                            &mut MessageContext {
                                huddles: &Default::default(),
                                huddle_call: None,
                                people: &[],
                                preferred: &[],
                                emoji: &workspace.emoji,
                                images: &mut images,
                                self_user_id: "me",
                                allow_threads: true,
                                outbox: &Outbox::default(),
                                new_after: None,
                                edit: None,
                            },
                        )
                        .action;
                    },
                );
                output.textures_delta.clear();
                for clipped in &output.shapes {
                    if let egui::Shape::Text(text) = &clipped.shape
                        && text.galley.text() == name
                    {
                        at = text.visual_bounding_rect().center();
                    }
                }
                (action, at)
            };
            frame(None);
            let (_, found) = frame(None);
            assert!(found != egui::Pos2::ZERO, "{name} is shown");
            frame(None);
            frame(Some(true));
            let (action, _) = frame(Some(false));
            match name {
                "review.pdf" => assert!(
                    matches!(&action, Some(MessageAction::OpenImage(file)) if file.is_pdf())
                ),
                _ => assert!(matches!(&action, Some(MessageAction::Download(_)))),
            }
        }
    }

    #[test]
    fn clicking_a_shared_message_opens_its_thread() {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let service = Arc::new(ChatService::new(Arc::new(DemoGateway::new())));
        let workspace = service.load_workspace().unwrap();
        let mut message = service.messages("C1").unwrap().remove(0);
        message.avatar_url = None;
        message.attachments.clear();
        message.reactions.clear();
        message.shares = vec![DisplayShare {
            cards: Vec::new(),
            extras: Default::default(),
            author: "Mart Bakler".into(),
            avatar_url: None,
            ts: Some("1.5".into()),
            context: Some("Thread in #reflection-vend".into()),
            blocks: vec![Block::Paragraph(vec![Inline::Text {
                text: "Out of interest".into(),
                style: TextStyle::default(),
            }])],
            channel_id: Some("C9".into()),
            thread_ts: Some("1.0".into()),
            channel_name: Some("reflection-vend".into()),
            attachments: Vec::new(),
        }];
        let mut images = ImageCache::new(service, ctx.clone());
        let card_text = std::cell::Cell::new(egui::Rect::NOTHING);
        let mut frame = |events: Vec<egui::Event>| {
            let mut action = None;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events,
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(700.0, 600.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    action = message_list(
                        ui,
                        "open_share",
                        std::slice::from_ref(&message),
                        &mut MessageContext {
                            huddles: &Default::default(),
                            huddle_call: None,
                            people: &[],
                            preferred: &[],
                            emoji: &workspace.emoji,
                            images: &mut images,
                            self_user_id: "me",
                            allow_threads: true,
                            outbox: &Outbox::default(),
                            new_after: None,
                            edit: None,
                        },
                    )
                    .action;
                },
            );
            output.textures_delta.clear();
            for clipped in &output.shapes {
                if let egui::Shape::Text(text) = &clipped.shape
                    && text.galley.text() == "Out of interest"
                {
                    card_text.set(text.visual_bounding_rect());
                }
            }
            action
        };
        frame(vec![]);
        frame(vec![]);
        let at = card_text.get().center();
        assert!(card_text.get().is_positive(), "shared text drawn");
        let click = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(vec![egui::Event::PointerMoved(at)]);
        frame(vec![click(true)]);
        let action = frame(vec![click(false)]);
        assert!(
            matches!(&action, Some(MessageAction::OpenShare { conversation_id, ts })
                if conversation_id == "C9" && ts == "1.0"),
            "a click opens the thread the original lives in"
        );
    }

    #[test]
    fn app_buttons_open_their_page_or_the_message_in_slack() {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let service = Arc::new(ChatService::new(Arc::new(DemoGateway::new())));
        let workspace = service.load_workspace().unwrap();
        let mut message = service.messages("C1").unwrap().remove(0);
        message.avatar_url = None;
        message.attachments.clear();
        message.reactions.clear();
        message.shares.clear();
        message.blocks.clear();
        message.cards = vec![DisplayCard {
            link_preview: false,
            color: Some([1, 2, 3]),
            source: Some("CI".into()),
            blocks: vec![Block::Paragraph(vec![Inline::Text {
                text: "Deploy 482".into(),
                style: TextStyle::default(),
            }])],
            footer: Some("build bot".into()),
            attachments: Vec::new(),
            extras: Extras {
                buttons: [
                    ("View logs", Some("https://ci.test/482")),
                    ("Approve", None),
                ]
                .map(|(label, url)| crate::domain::model::MessageButton {
                    label: label.into(),
                    url: url.map(str::to_owned),
                })
                .into(),
                partial: true,
            },
        }];
        let mut images = ImageCache::new(service, ctx.clone());
        let drawn = std::cell::RefCell::new(Vec::<(String, egui::Rect)>::new());
        let bar = std::cell::Cell::new(egui::Rect::NOTHING);
        let mut frame = |events: Vec<egui::Event>| {
            let mut action = None;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events,
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(700.0, 600.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    action = message_list(
                        ui,
                        "open_share",
                        std::slice::from_ref(&message),
                        &mut MessageContext {
                            huddles: &Default::default(),
                            huddle_call: None,
                            people: &[],
                            preferred: &[],
                            emoji: &workspace.emoji,
                            images: &mut images,
                            self_user_id: "me",
                            allow_threads: true,
                            outbox: &Outbox::default(),
                            new_after: None,
                            edit: None,
                        },
                    )
                    .action;
                },
            );
            output.textures_delta.clear();
            drawn.borrow_mut().clear();
            for clipped in &output.shapes {
                match &clipped.shape {
                    egui::Shape::Text(text) => drawn
                        .borrow_mut()
                        .push((text.galley.text().to_owned(), text.visual_bounding_rect())),
                    egui::Shape::Rect(rect) if rect.fill == egui::Color32::from_rgb(1, 2, 3) => {
                        bar.set(rect.rect);
                    }
                    _ => {}
                }
            }
            let opened = output
                .platform_output
                .commands
                .iter()
                .find_map(|command| match command {
                    egui::OutputCommand::OpenUrl(open) => Some(open.url.clone()),
                    _ => None,
                });
            (action, opened)
        };
        frame(vec![]);
        frame(vec![]);
        let find = |wanted: &str| {
            let drawn = drawn.borrow();
            let found = drawn.iter().find(|(text, _)| text.starts_with(wanted));
            found.unwrap_or_else(|| panic!("{wanted}: {drawn:?}")).1
        };
        // Everything sits beside the bar, one under the other.
        let mut above = f32::NEG_INFINITY;
        for text in ["CI", "Deploy 482", "View logs", "Some content", "build bot"] {
            let rect = find(text);
            assert!(rect.left() > bar.get().right(), "{text}");
            assert!(bar.get().y_range().contains(rect.center().y), "{text}");
            assert!(rect.top() >= above, "{text} overlaps");
            above = rect.bottom();
        }
        let mut click = |text: &str| {
            let at = find(text).center();
            let button = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            frame(vec![egui::Event::PointerMoved(at)]);
            frame(vec![button(true)]);
            frame(vec![button(false)])
        };
        let (action, opened) = click("View logs");
        assert!(action.is_none());
        assert_eq!(opened.as_deref(), Some("https://ci.test/482"));
        for text in ["Approve", "Open in Slack"] {
            let (action, opened) = click(text);
            assert!(opened.is_none());
            assert!(
                matches!(&action, Some(MessageAction::OpenInSlack { conversation_id: None, ts })
                    if *ts == message.ts),
                "{text}"
            );
        }
    }

    #[test]
    fn reaction_tooltips_name_who_reacted() {
        let reactors = [("U1", "Anna"), ("U2", "Bo")]
            .map(|(id, name)| (id.to_owned(), name.to_owned()))
            .into();
        let reaction = |ids: &[&str], count| Reaction {
            name: "heart".into(),
            count,
            user_ids: ids.iter().map(|id| id.to_string()).collect(),
        };
        assert_eq!(
            reacted_by(&reaction(&["U1"], 1), &reactors, "me"),
            "Anna reacted with :heart:"
        );
        assert_eq!(
            reacted_by(&reaction(&["me", "U1", "U2"], 3), &reactors, "me"),
            "Anna, Bo and you reacted with :heart:"
        );
        assert_eq!(
            reacted_by(&reaction(&["me"], 1), &reactors, "me"),
            "You reacted with :heart:"
        );
        assert_eq!(
            reacted_by(&reaction(&["U9", "U1"], 4), &reactors, "me"),
            "U9, Anna and 2 others reacted with :heart:"
        );
    }

    #[test]
    fn right_clicking_an_image_offers_copy_image() {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let service = Arc::new(ChatService::new(Arc::new(DemoGateway::new())));
        let workspace = service.load_workspace().unwrap();
        let mut message = service.messages("C1").unwrap().remove(0);
        message.avatar_url = None;
        message.shares.clear();
        message.attachments = vec![Attachment {
            file_id: Some("F1".into()),
            name: "photo.jpg".into(),
            preview_url: Some("demo://preview.png".into()),
            full_url: Some("demo://preview.png".into()),
            permalink: Some("https://example.test/files/F1".into()),
            width: Some(400),
            height: Some(200),
            preview_pending: false,
            video: false,
            document: None,
        }];
        let mut images = ImageCache::new(service, ctx.clone());
        let image_rect = std::cell::Cell::new(egui::Rect::NOTHING);
        let mut frame = |events: Vec<egui::Event>| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events,
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(700.0, 600.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    message_list(
                        ui,
                        "image_menu",
                        std::slice::from_ref(&message),
                        &mut MessageContext {
                            huddles: &Default::default(),
                            huddle_call: None,
                            people: &[],
                            preferred: &[],
                            emoji: &workspace.emoji,
                            images: &mut images,
                            self_user_id: "me",
                            allow_threads: true,
                            outbox: &Outbox::default(),
                            new_after: None,
                            edit: None,
                        },
                    );
                },
            );
            output.textures_delta.clear();
            output
                .shapes
                .iter()
                .filter_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                    egui::Shape::Rect(rect) if rect.fill == theme::SURFACE => {
                        image_rect.set(image_rect.get().union(rect.rect));
                        None
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        frame(vec![]);
        frame(vec![]);
        assert!(image_rect.get().is_positive(), "image placeholder drawn");
        let at = image_rect.get().center();
        let click = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(vec![egui::Event::PointerMoved(at)]);
        frame(vec![click(true)]);
        frame(vec![click(false)]);
        let shown = frame(vec![]);
        assert!(shown.contains("Copy image"), "{shown}");
        assert!(shown.contains("Copy link to file"));
        assert!(
            !shown.contains("Copy message text"),
            "only the image menu opens"
        );
    }

    #[test]
    fn long_messages_fold_until_expanded() {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let service = Arc::new(ChatService::new(Arc::new(DemoGateway::new())));
        let workspace = service.load_workspace().unwrap();
        let template = service.messages("C1").unwrap().remove(0);
        let message = |ts: &str, lines: usize| {
            let mut message = template.clone();
            message.ts = ts.into();
            message.avatar_url = None;
            message.attachments.clear();
            message.reactions.clear();
            message.reply_count = 0;
            message.blocks = vec![Block::Paragraph(vec![Inline::Text {
                text: vec!["File \"service.py\", line 1, in start"; lines].join("\n"),
                style: TextStyle::default(),
            }])];
            message
        };
        let mut images = ImageCache::new(service, ctx.clone());
        let scope = std::cell::Cell::new(egui::Id::NULL);
        let mut height = |messages: &[DisplayMessage]| {
            let mut height = 0.0;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(700.0, 2000.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    scope.set(fold_scope(ui, "fold"));
                    message_list(
                        ui,
                        "fold",
                        messages,
                        &mut MessageContext {
                            huddles: &Default::default(),
                            huddle_call: None,
                            people: &[],
                            preferred: &[],
                            emoji: &workspace.emoji,
                            images: &mut images,
                            self_user_id: "me",
                            allow_threads: true,
                            outbox: &Outbox::default(),
                            new_after: None,
                            edit: None,
                        },
                    );
                    height = ui.min_rect().height();
                },
            );
            output.textures_delta.clear();
            let clipped = output.shapes.iter().any(|clipped| {
                matches!(&clipped.shape, egui::Shape::Text(text)
                    if !clipped.clip_rect.contains_rect(text.visual_bounding_rect()))
            });
            (height, clipped)
        };
        let expand = |ts: &str, expanded: bool| {
            ctx.data_mut(|data| data.insert_temp(fold_id(scope.get(), ts), expanded));
        };
        let long = [message("1790000000", 60)];
        let (folded, clipped) = height(&long);
        assert!(clipped, "folded bodies are clipped");
        expand("1790000000", true);
        let (expanded, clipped) = height(&long);
        assert!(!clipped);
        assert!(folded < FOLD_THRESHOLD, "folded height {folded}");
        assert!(expanded > folded + 400.0, "{expanded} vs {folded}");
        expand("1790000000", false);
        assert!((height(&long).0 - folded).abs() < 1.0);

        let short = [message("1790000001", 3)];
        let (before, _) = height(&short);
        expand("1790000001", true);
        assert!(
            (height(&short).0 - before).abs() < 1.0,
            "short messages never fold"
        );

        // Taller than the folded height but below the threshold: shown in full.
        let medium = [message("1790000002", 15)];
        let (medium_height, clipped) = height(&medium);
        assert!(
            medium_height > FOLDED_HEIGHT && medium_height < FOLD_THRESHOLD,
            "medium height {medium_height}"
        );
        assert!(!clipped, "medium messages are not cut off");
    }

    #[test]
    fn a_thread_root_folds_in_the_thread_even_while_its_channel_shows_it_whole() {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let service = Arc::new(ChatService::new(Arc::new(DemoGateway::new())));
        let workspace = service.load_workspace().unwrap();
        let mut root = service.messages("C1").unwrap().remove(0);
        root.avatar_url = None;
        root.attachments.clear();
        root.reactions.clear();
        root.reply_count = 0;
        // Wraps to a few lines in the wide channel, past the fold in the narrow thread.
        root.blocks = vec![Block::Paragraph(vec![Inline::Text {
            text: "supplier order confirmations omit the invoice block ".repeat(40),
            style: TextStyle::default(),
        }])];
        let mut images = ImageCache::new(service, ctx.clone());
        let mut frame = || {
            let mut thread = egui::Rect::NOTHING;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1400.0, 1200.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    let mut context = MessageContext {
                        huddles: &Default::default(),
                        huddle_call: None,
                        people: &[],
                        preferred: &[],
                        emoji: &workspace.emoji,
                        images: &mut images,
                        self_user_id: "me",
                        allow_threads: true,
                        outbox: &Outbox::default(),
                        new_after: None,
                        edit: None,
                    };
                    let pane = |ui: &mut egui::Ui, x: f32, width: f32| {
                        ui.new_child(egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(
                            egui::pos2(x, 0.0),
                            egui::vec2(width, 1200.0),
                        )))
                    };
                    let mut channel = pane(ui, 0.0, 1000.0);
                    message_list(
                        &mut channel,
                        "C1",
                        std::slice::from_ref(&root),
                        &mut context,
                    );
                    let mut side = pane(ui, 1020.0, 360.0);
                    message_list(
                        &mut side,
                        "thread",
                        std::slice::from_ref(&root),
                        &mut context,
                    );
                    thread = side.min_rect();
                },
            );
            output.textures_delta.clear();
            let leaked = output.shapes.iter().any(|clipped| {
                matches!(&clipped.shape, egui::Shape::Text(text)
                    if text.pos.x > 1010.0
                        && clipped.clip_rect.intersect(text.visual_bounding_rect()).max.y
                            > thread.max.y + 1.0)
            });
            (thread.height(), leaked)
        };
        for _ in 0..4 {
            let (height, leaked) = frame();
            assert!(height < FOLD_THRESHOLD, "thread root height {height}");
            assert!(!leaked, "folded text drawn below the thread root");
        }
    }

    #[test]
    fn offscreen_rows_keep_scroll_geometry_stable_and_resize_reflows() {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let service = Arc::new(ChatService::new(Arc::new(DemoGateway::new())));
        let workspace = service.load_workspace().unwrap();
        let template = service.messages("C1").unwrap().remove(0);
        let messages: Vec<_> = (0..180).map(|index| {
            let mut message = template.clone();
            message.ts = (1_790_000_000 + index * 400).to_string();
            message.avatar_url = None;
            message.attachments.clear();
            message.reactions.clear();
            message.reply_count = 0;
            message.blocks = vec![Block::Paragraph(vec![Inline::Text {
                text: "A message long enough to wrap at a narrow window width, with enough words to expose layout and scroll height changes.".into(),
                style: TextStyle::default(),
            }])];
            message
        }).collect();
        let mut images = ImageCache::new(service, ctx.clone());
        let mut frame = |width: f32, offset: f32| {
            let mut height = 0.0;
            let start = std::time::Instant::now();
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 420.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    height = egui::ScrollArea::vertical()
                        .id_salt("test")
                        .vertical_scroll_offset(offset)
                        .show(ui, |ui| {
                            message_list(
                                ui,
                                "test",
                                &messages,
                                &mut MessageContext {
                                    huddles: &Default::default(),
                                    huddle_call: None,
                                    people: &[],
                                    preferred: &[],
                                    emoji: &workspace.emoji,
                                    images: &mut images,
                                    self_user_id: "me",
                                    allow_threads: true,
                                    outbox: &Outbox::default(),
                                    new_after: None,
                                    edit: None,
                                },
                            )
                        })
                        .content_size
                        .y;
                },
            );
            let elapsed = start.elapsed();
            let shapes = output.shapes.len();
            output.textures_delta.clear();
            (height, shapes, elapsed)
        };
        let first = frame(700.0, 0.0);
        let scrolled = frame(700.0, 3000.0);
        let again = frame(700.0, 6000.0);
        assert!(
            (first.0 - scrolled.0).abs() < 1.0,
            "{first:?} vs {scrolled:?}"
        );
        assert!((first.0 - again.0).abs() < 1.0);
        assert!(
            scrolled.1 < 250,
            "offscreen rows should not produce widgets: {scrolled:?}"
        );
        let narrow = frame(320.0, 3000.0);
        assert!(narrow.0 > first.0, "narrow text must reflow");
        let wide = frame(700.0, 3000.0);
        assert!((wide.0 - first.0).abs() < 1.0);
        eprintln!(
            "180 messages: initial {:?}, cached scroll {:?}; {} visible shapes",
            first.2, scrolled.2, scrolled.1
        );
        let mut drawn_offset = 0.0;
        let mut settled_offset = 0.0;
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(700.0, 420.0),
                )),
                ..Default::default()
            },
            |ui| {
                let output = egui::ScrollArea::vertical()
                    .id_salt("fresh_channel")
                    .stick_to_bottom(true)
                    .show_viewport(ui, |ui, viewport| {
                        drawn_offset = viewport.min.y;
                        message_list(
                            ui,
                            "fresh_channel",
                            &messages,
                            &mut MessageContext {
                                huddles: &Default::default(),
                                huddle_call: None,
                                people: &[],
                                preferred: &[],
                                emoji: &workspace.emoji,
                                images: &mut images,
                                self_user_id: "me",
                                allow_threads: true,
                                outbox: &Outbox::default(),
                                new_after: None,
                                edit: None,
                            },
                        );
                    });
                settled_offset = output.state.offset.y;
            },
        );
        output.textures_delta.clear();
        assert!(
            drawn_offset > 0.0,
            "first presented frame should already show recent messages"
        );
        assert!(
            (drawn_offset - settled_offset).abs() < 1.0,
            "channel entry must not show a scroll-to-bottom transition"
        );
    }
}
