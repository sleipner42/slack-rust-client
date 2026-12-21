//! Preserve Slack's visible message structure instead of its notification fallback.
use serde_json::Value;

use crate::domain::message_text::{Align, table_markup, unsupported_markup};
use crate::domain::model::{Attachment, Card, Extras, MessageButton};

/// Slack draws a picture beside a section this small.
const ACCESSORY_SIZE: u32 = 88;

/// What a message or attachment shows, gathered from its blocks.
#[derive(Default)]
pub struct Content {
    /// Slack markup.
    pub text: String,
    pub attachments: Vec<Attachment>,
    pub extras: Extras,
}

impl Content {
    fn read(blocks: &Value) -> (Self, Option<String>) {
        let mut content = Self {
            text: block_text(blocks),
            ..Self::default()
        };
        let mut missing = None;
        for block in blocks.as_array().into_iter().flatten() {
            let kind = block["type"].as_str().unwrap_or("content");
            let shown = match kind {
                "divider" | "header" | "markdown" | "rich_text" | "context" => true,
                "section" => {
                    let accessory = &block["accessory"];
                    match accessory["type"].as_str() {
                        None => true,
                        Some("image") => content.add_image(accessory, Some(ACCESSORY_SIZE)),
                        Some(_) => content.add_control(accessory),
                    }
                }
                "image" => content.add_image(block, None),
                "actions" | "context_actions" => {
                    let mut shown = true;
                    for control in block["elements"].as_array().into_iter().flatten() {
                        shown &= content.add_control(control);
                    }
                    shown
                }
                // Its title links to the page that plays it.
                "video" => block["title_url"].is_string(),
                _ => !block_text(&Value::Array(vec![block.clone()])).is_empty(),
            };
            if !shown {
                missing.get_or_insert_with(|| kind.replace('_', " "));
            }
        }
        (content, missing)
    }

    /// Use Slack's plain text where the blocks have none, and name what is
    /// missing when there is nothing to show at all.
    fn settle(mut self, missing: Option<String>, fallback: &str, has_more: bool) -> Self {
        let placeholder = is_placeholder(fallback);
        self.extras.partial = missing.is_some();
        if !self.text.is_empty() {
            return self;
        }
        let has_more = has_more || !self.attachments.is_empty() || !self.extras.buttons.is_empty();
        if !placeholder && !fallback.is_empty() {
            self.text = fallback.to_owned();
        } else if !has_more {
            match missing {
                Some(kind) => {
                    self.text = unsupported_markup(&kind);
                    self.extras.partial = false;
                }
                None => self.text = fallback.to_owned(),
            }
        }
        self
    }

    fn is_empty(&self) -> bool {
        self.text.is_empty() && self.attachments.is_empty() && self.extras == Extras::default()
    }

    fn add_image(&mut self, image: &Value, size: Option<u32>) -> bool {
        let file = &image["slack_file"];
        let url = image["image_url"].as_str().or(file["url"].as_str());
        let file_id = file["id"].as_str();
        if url.is_none() && file_id.is_none() {
            return false;
        }
        let name = image["title"]["text"]
            .as_str()
            .or(image["alt_text"].as_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("image");
        let side = |key: &str| size.or(image[key].as_u64().map(|side| side as u32));
        self.attachments.push(Attachment {
            file_id: file_id.map(str::to_owned),
            name: name.to_owned(),
            preview_url: url.map(str::to_owned),
            full_url: url.map(str::to_owned),
            permalink: None,
            width: side("image_width"),
            height: side("image_height"),
            preview_pending: false,
            video: false,
            document: None,
        });
        true
    }

    fn add_control(&mut self, control: &Value) -> bool {
        let label = |value: &Value| {
            let text = value["text"]
                .as_str()
                .or(value.as_str())
                .filter(|text| !text.trim().is_empty());
            text.map(str::to_owned)
        };
        if control["type"] == "feedback_buttons" {
            for key in ["positive_button", "negative_button"] {
                if let Some(label) = label(&control[key]["text"]) {
                    self.extras.buttons.push(MessageButton { label, url: None });
                }
            }
            return true;
        }
        let name = match control["type"].as_str().unwrap_or("") {
            "overflow" => "More",
            "datepicker" | "datetimepicker" => "Pick a date",
            "timepicker" => "Pick a time",
            "checkboxes" | "radio_buttons" => "Choose",
            kind if kind.ends_with("_select") => "Choose",
            // Buttons say what they do; legacy ones are called "button" too.
            _ => "",
        };
        let label = label(&control["text"])
            .or(label(&control["placeholder"]))
            .or((!name.is_empty()).then(|| name.to_owned()));
        let Some(label) = label else {
            return false;
        };
        let url = control["url"]
            .as_str()
            .filter(|url| url.starts_with("https://") || url.starts_with("http://"));
        self.extras.buttons.push(MessageButton {
            label,
            url: url.map(str::to_owned),
        });
        true
    }
}

pub fn message_content(message: &Value) -> Content {
    let (mut content, missing) = Content::read(&message["blocks"]);
    for attachment in attachments(message).filter(|attachment| is_bare_table(attachment)) {
        if !content.text.is_empty() {
            content.text.push_str("\n\n");
        }
        content.text.push_str(&block_text(&attachment["blocks"]));
    }
    let has_more = ["files", "attachments"].iter().any(|key| {
        message[*key]
            .as_array()
            .is_some_and(|list| !list.is_empty())
    });
    content.settle(missing, message["text"].as_str().unwrap_or(""), has_more)
}

/// What apps attached to the message, and previews of the links in it.
pub fn message_cards(message: &Value, own_text: &str) -> Vec<Card> {
    attachments(message)
        // Shared messages are shown as their own quoted card.
        .filter(|attachment| !is_shared_message(attachment) && !is_bare_table(attachment))
        .filter_map(|attachment| card(attachment, own_text))
        .collect()
}

/// What a shared message had attached: Slack nests it in the share.
pub fn shared_cards(share: &Value, own_text: &str) -> Vec<Card> {
    share["children"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|child| !is_shared_message(child) && child["hidden"].as_bool() != Some(true))
        .filter_map(|child| card(child, own_text))
        .collect()
}

fn attachments(message: &Value) -> impl Iterator<Item = &Value> {
    message["attachments"].as_array().into_iter().flatten()
}

/// A table alone in an attachment is part of the message itself.
fn is_bare_table(attachment: &Value) -> bool {
    attachment["blocks"].as_array().is_some_and(|blocks| {
        !blocks.is_empty() && blocks.iter().all(|block| block["type"] == "table")
    }) && ["title", "text", "pretext", "author_name", "from_url"]
        .iter()
        .all(|key| {
            attachment[*key]
                .as_str()
                .is_none_or(is_placeholder_or_empty)
        })
}

fn card(attachment: &Value, own_text: &str) -> Option<Card> {
    let filled = |key: &str| attachment[key].as_str().filter(|text| !text.is_empty());
    let (mut content, missing) = Content::read(&attachment["blocks"]);
    let mut detail = Vec::new();
    if let Some(pretext) = filled("pretext") {
        detail.push(pretext.to_owned());
    }
    if let Some(title) = filled("title") {
        detail.push(match filled("title_link") {
            Some(url) => format!("*<{url}|{title}>*"),
            None => format!("*{title}*"),
        });
    }
    if !content.text.is_empty() {
        detail.push(std::mem::take(&mut content.text));
    } else if let Some(text) = filled("text") {
        detail.push(text.to_owned());
    }
    for field in attachment["fields"].as_array().into_iter().flatten() {
        let title = field["title"].as_str().unwrap_or("");
        let value = field["value"].as_str().unwrap_or("");
        detail.push(if title.is_empty() {
            value.into()
        } else {
            format!("*{title}*\n{value}")
        });
    }
    content.text = detail.join("\n\n");
    if content.text == own_text {
        content.text.clear();
    }
    for control in attachment["actions"].as_array().into_iter().flatten() {
        content.add_control(control);
    }
    if filled("image_url").is_some() || filled("thumb_url").is_some() {
        content
            .attachments
            .push(super::slack_parsing::parse_attachment(attachment));
    }
    // The fallback only repeats what the message says when it has text itself.
    let fallback = filled("fallback").filter(|_| own_text.is_empty());
    let content = content.settle(missing, fallback.unwrap_or(""), !own_text.is_empty());
    if content.is_empty() {
        return None;
    }
    let url = filled("from_url").or(filled("original_url"));
    let mut source: Vec<&str> = ["service_name", "author_name"]
        .into_iter()
        .filter_map(filled)
        .collect();
    source.dedup();
    if source.is_empty() {
        source.extend(url.and_then(host));
    }
    Some(Card {
        link_preview: url.is_some() || attachment["is_app_unfurl"].as_bool() == Some(true),
        color: filled("color").and_then(color),
        source: (!source.is_empty()).then(|| source.join(" · ")),
        text: content.text,
        footer: filled("footer").map(str::to_owned),
        attachments: content.attachments,
        extras: content.extras,
    })
}

fn host(url: &str) -> Option<&str> {
    let host = url.split_once("://")?.1.split(['/', '?', '#']).next()?;
    Some(host.strip_prefix("www.").unwrap_or(host)).filter(|host| !host.is_empty())
}

fn color(name: &str) -> Option<[u8; 3]> {
    let hex = match name {
        "good" => "2eb886",
        "warning" => "daa038",
        "danger" => "a30200",
        hex => hex.trim_start_matches('#'),
    };
    let value = u32::from_str_radix(hex, 16)
        .ok()
        .filter(|_| hex.len() == 6)?;
    let [_, red, green, blue] = value.to_be_bytes();
    Some([red, green, blue])
}

/// Slack's own stand-ins for content it does not describe in text.
fn is_placeholder(text: &str) -> bool {
    matches!(
        text.trim(),
        "This message contains interactive elements." | "This content can't be displayed."
    )
}

fn is_placeholder_or_empty(text: &str) -> bool {
    text.is_empty() || is_placeholder(text)
}

pub fn is_shared_message(attachment: &Value) -> bool {
    attachment["is_msg_unfurl"].as_bool() == Some(true)
        || attachment["is_share"].as_bool() == Some(true)
        || attachment["message_blocks"].is_array()
}

/// A shared message, preferring its original blocks.
pub fn shared_content(attachment: &Value) -> Content {
    let blocks = attachment["message_blocks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry["message"]["blocks"].as_array())
        .flatten()
        .cloned()
        .collect();
    let (content, missing) = Content::read(&Value::Array(blocks));
    let has_files = attachment["files"]
        .as_array()
        .is_some_and(|f| !f.is_empty());
    content.settle(
        missing,
        attachment["text"].as_str().unwrap_or(""),
        has_files,
    )
}

fn block_text(blocks: &Value) -> String {
    blocks
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|block| {
            let text = match block["type"].as_str()? {
                "header" => format!("*{}*", text_object(&block["text"])),
                "section" => {
                    let mut parts = vec![text_object(&block["text"])];
                    parts.extend(
                        block["fields"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(text_object),
                    );
                    parts
                        .into_iter()
                        .filter(|part| !part.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n")
                }
                "markdown" => block["text"].as_str().unwrap_or("").into(),
                "rich_text" => rich_blocks(&block["elements"], 0),
                "table" | "data_table" => table(block),
                "video" => {
                    let title = text_object(&block["title"]);
                    let title = match block["title_url"].as_str() {
                        Some(url) => format!("*<{url}|{title}>*"),
                        None => format!("*{title}*"),
                    };
                    [title, text_object(&block["description"])]
                        .join("\n")
                        .trim()
                        .to_owned()
                }
                "context" => block["elements"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(text_object)
                    .filter(|text| !text.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · "),
                _ => return None,
            };
            (!text.is_empty()).then_some(text)
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn table(block: &Value) -> String {
    let rows: Vec<Vec<String>> = block["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| Some(row.as_array()?.iter().map(table_cell).collect()))
        .collect();
    if rows.iter().all(Vec::is_empty) {
        return String::new();
    }
    let align: Vec<Align> = block["column_settings"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|column| match column["align"].as_str() {
            Some("center") => Align::Center,
            Some("right") => Align::Right,
            _ => Align::Left,
        })
        .collect();
    table_markup(&align, &rows)
}

fn table_cell(cell: &Value) -> String {
    match cell["type"].as_str() {
        Some("rich_text") => rich_blocks(&cell["elements"], 0),
        _ => match cell["text"].as_str() {
            Some(text) => escape(text),
            None if cell["value"].is_number() => cell["value"].to_string(),
            None => String::new(),
        },
    }
}

/// Slack markup for the rich-text blocks in `blocks`, as the composer writes it.
pub fn rich_text_markup(blocks: &Value) -> String {
    blocks
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == "rich_text")
        .map(|block| rich_blocks(&block["elements"], 0))
        .collect::<Vec<_>>()
        .join("\n")
}

fn text_object(value: &Value) -> String {
    let text = value["text"].as_str().unwrap_or("");
    if value["type"].as_str() == Some("plain_text") {
        escape(text)
    } else {
        text.into()
    }
}

fn rich_blocks(elements: &Value, depth: usize) -> String {
    if depth > 16 {
        return String::new();
    }
    elements
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|element| {
            let text = match element["type"].as_str()? {
                "rich_text_section" => rich_inlines(&element["elements"], false),
                "rich_text_preformatted" => {
                    format!("```\n{}\n```", rich_inlines(&element["elements"], true))
                }
                "rich_text_quote" => rich_inlines(&element["elements"], false)
                    .lines()
                    .map(|line| format!("> {line}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
                "rich_text_list" => {
                    let ordered = element["style"].as_str() == Some("ordered");
                    let offset = element["offset"].as_u64().unwrap_or(0);
                    let indent =
                        "  ".repeat(element["indent"].as_u64().unwrap_or(0).min(8) as usize);
                    element["elements"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .enumerate()
                        .map(|(i, entry)| {
                            let prefix = if ordered {
                                format!("{}.", offset + i as u64 + 1)
                            } else {
                                "•".into()
                            };
                            let text = rich_blocks(&Value::Array(vec![entry.clone()]), depth + 1);
                            format!("{indent}{prefix} {text}")
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                }
                _ => return None,
            };
            Some(text)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn rich_inlines(elements: &Value, code: bool) -> String {
    elements
        .as_array()
        .into_iter()
        .flatten()
        .map(|element| {
            if code {
                return escape(
                    element["text"]
                        .as_str()
                        .or(element["url"].as_str())
                        .unwrap_or(""),
                );
            }
            match element["type"].as_str().unwrap_or("") {
                "text" => {
                    let mut text = escape(element["text"].as_str().unwrap_or(""));
                    for (style, marker) in [
                        ("code", "`"),
                        ("bold", "*"),
                        ("italic", "_"),
                        ("strike", "~"),
                    ] {
                        if element["style"][style].as_bool() == Some(true) {
                            text = format!("{marker}{text}{marker}");
                            if style == "code" {
                                break;
                            }
                        }
                    }
                    text
                }
                "link" => {
                    let url = element["url"].as_str().unwrap_or("");
                    let label = element["text"].as_str().unwrap_or(url);
                    format!("<{}|{}>", escape(url), escape(label))
                }
                "user" => format!("<@{}>", element["user_id"].as_str().unwrap_or("")),
                "channel" => format!("<#{}>", element["channel_id"].as_str().unwrap_or("")),
                "usergroup" => format!(
                    "<!subteam^{}>",
                    element["usergroup_id"].as_str().unwrap_or("")
                ),
                "broadcast" => format!("<!{}>", element["range"].as_str().unwrap_or("here")),
                "emoji" => format!(":{}:", element["name"].as_str().unwrap_or("")),
                "date" => format!(
                    "<!date^{}^{}{}|{}>",
                    element["timestamp"],
                    escape(element["format"].as_str().unwrap_or("{ago}")),
                    element["url"]
                        .as_str()
                        .map(|url| format!("^{}", escape(url)))
                        .unwrap_or_default(),
                    escape(element["fallback"].as_str().unwrap_or("")),
                ),
                "color" => escape(element["value"].as_str().unwrap_or("")),
                _ => escape(
                    element["text"]
                        .as_str()
                        .or(element["fallback"].as_str())
                        .unwrap_or(""),
                ),
            }
        })
        .collect()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::chat_service::ChatService;
    use crate::domain::message_text::Block;
    use crate::infrastructure::{demo::DemoGateway, slack_parsing::parse_message};
    use std::sync::Arc;

    #[test]
    fn bot_blocks_override_flat_notification_text_and_keep_traceback_whitespace() {
        let code = "Traceback (most recent call last):\n  File \"/app/example.py\", line 12\n    send_message()\n    ...<4 lines>...\nRuntimeError: example";
        let raw = serde_json::json!({
            "ts": "10.0", "bot_id": "B1", "text": "flattened notification fallback",
            "bot_profile": {"name": "Example Bot", "icons": {"image_72": "https://example.test/bot.png"}},
            "blocks": [
                {"type":"header", "text":{"type":"plain_text", "text":"🔴 Example service"}},
                {"type":"section", "text":{"type":"mrkdwn", "text":"Could not update the message."}},
                {"type":"section", "text":{"type":"mrkdwn", "text":format!("```{code}```")}}
            ]
        });
        let message = parse_message(&raw).unwrap();
        let service = ChatService::new(Arc::new(DemoGateway::new()));
        let display = service.display(&message);
        assert_eq!(display.author, "Example Bot");
        assert_eq!(
            display.avatar_url.as_deref(),
            Some("https://example.test/bot.png")
        );
        assert!(!message.text.contains("flattened"));
        assert!(message.text.contains("🔴 Example service"));
        assert_eq!(display.blocks.last(), Some(&Block::Code(code.into())));
    }

    #[test]
    fn rich_preformatted_and_legacy_attachment_content_are_preserved() {
        let raw = serde_json::json!({"blocks":[{"type":"rich_text", "elements":[
            {"type":"rich_text_section", "elements":[{"type":"text", "text":"Heading", "style":{"bold":true}}]},
            {"type":"rich_text_preformatted", "elements":[{"type":"text", "text":"  a < b\n    ...<9 lines>..."}]}
        ]}], "attachments":[{"title":"Details", "text":"```\n  legacy_code()\n```"}]});
        let text = message_content(&raw).text;
        assert!(text.contains("*Heading*"));
        assert!(text.contains("```\n  a &lt; b\n    ...&lt;9 lines&gt;...\n```"));
        let cards = message_cards(&raw, &text);
        assert_eq!(cards[0].text, "*Details*\n\n```\n  legacy_code()\n```");
    }

    fn dns_table() -> Value {
        let bold = |text: &str| {
            serde_json::json!({"type":"rich_text", "elements":[{"type":"rich_text_section",
                "elements":[{"type":"text", "text":text, "style":{"bold":true}}]}]})
        };
        serde_json::json!({"type":"table",
        "column_settings":[{}, {"align":"right"}],
        "rows":[
            [bold("Name"), bold("staging.example.test")],
            [{"type":"raw_text", "text":"IP <v4>"}, {"type":"raw_number", "value":1250, "text":"1,250"}]
        ]})
    }

    #[test]
    fn tables_show_in_messages_and_shares_instead_of_slacks_placeholder() {
        let placeholder = "This message contains interactive elements.";
        let sent = serde_json::json!({
            "ts": "10.0", "user": "U1", "text": placeholder, "blocks": [dns_table()]
        });
        let attached = serde_json::json!({
            "ts": "11.0", "user": "U1", "text": placeholder,
            "attachments": [{"fallback": placeholder, "blocks": [dns_table()]}]
        });
        let shared = serde_json::json!({
            "ts": "12.0", "user": "U1", "text": "look", "attachments": [{
                "is_share": true, "author_id": "U1", "text": placeholder,
                "message_blocks": [{"message": {"blocks": [dns_table()]}}]
            }]
        });
        let service = ChatService::new(Arc::new(DemoGateway::new()));
        let display = |raw: &Value| service.display(&parse_message(raw).unwrap());
        let shared = display(&shared).shares.remove(0).blocks;
        for blocks in [display(&sent).blocks, display(&attached).blocks, shared] {
            let [Block::Table(table)] = blocks.as_slice() else {
                panic!("expected only a table: {blocks:?}");
            };
            assert_eq!(table.align, [Align::Left, Align::Right]);
            assert_eq!(
                crate::domain::message_text::plain_text(&blocks),
                "Name\tstaging.example.test\nIP <v4>\t1,250"
            );
        }
    }

    #[test]
    fn content_without_readable_text_is_named_but_a_useful_fallback_stays() {
        let blocks = serde_json::json!([{"type":"divider"}, {"type":"task_card"}]);
        let raw = |text: &str| serde_json::json!({"text": text, "blocks": blocks.clone()});
        let named = unsupported_markup("task card");
        let text = |raw: &Value| message_content(raw).text;
        assert_eq!(
            text(&raw("This message contains interactive elements.")),
            named
        );
        assert_eq!(text(&raw("")), named);
        let useful = message_content(&raw("Deploy finished"));
        assert_eq!(useful.text, "Deploy finished");
        assert!(useful.extras.partial, "says that something is missing");
        let share = serde_json::json!({"message_blocks": [{"message": {"blocks": blocks}}]});
        assert_eq!(shared_content(&share).text, named);
    }

    #[test]
    fn images_buttons_and_dates_from_apps_are_kept() {
        let raw = serde_json::json!({"text": "fallback", "blocks": [
            {"type":"section", "text":{"type":"mrkdwn", "text":"Deploy #482"},
             "accessory":{"type":"button", "text":{"type":"plain_text", "text":"View logs"}, "url":"https://ci.test/482"}},
            {"type":"image", "image_url":"https://ci.test/chart.png", "alt_text":"Latency", "image_width":800, "image_height":400},
            {"type":"image", "slack_file":{"id":"F1"}, "alt_text":"In Slack"},
            {"type":"rich_text", "elements":[{"type":"rich_text_section", "elements":[
                {"type":"text", "text":"Started "},
                {"type":"date", "timestamp":1797843949, "format":"{date_num}", "fallback":"today"}]}]},
            {"type":"actions", "elements":[
                {"type":"button", "text":{"type":"plain_text", "text":"Approve"}},
                {"type":"button", "text":{"type":"plain_text", "text":"Odd"}, "url":"file:///etc/passwd"},
                {"type":"static_select", "placeholder":{"type":"plain_text", "text":"Pick a region"}}]}
        ]});
        let content = message_content(&raw);
        assert_eq!(
            content.text,
            "Deploy #482\n\nStarted <!date^1797843949^{date_num}|today>"
        );
        assert_eq!(content.attachments[0].name, "Latency");
        assert_eq!(content.attachments[0].width, Some(800));
        assert_eq!(content.attachments[1].file_id.as_deref(), Some("F1"));
        let buttons: Vec<_> = content
            .extras
            .buttons
            .iter()
            .map(|button| (button.label.as_str(), button.url.as_deref()))
            .collect();
        assert_eq!(
            buttons,
            [
                ("View logs", Some("https://ci.test/482")),
                ("Approve", None),
                ("Odd", None),
                ("Pick a region", None)
            ]
        );
        assert!(!content.extras.partial);
    }

    #[test]
    fn shared_messages_keep_the_previews_nested_in_them() {
        let raw = serde_json::json!({"ts": "1.0", "user": "U1", "text": "", "attachments": [{
            "is_share": true, "is_msg_unfurl": true, "author_id": "U2", "channel_id": "C1", "ts": "0.5",
            "message_blocks": [{"message": {"blocks": [{"type":"section", "text":{"type":"mrkdwn", "text":"Congrats"}}]}}],
            "children": [
                {"from_url":"https://x.test/1", "service_name":"X", "title":"Launch", "image_url":"https://x.test/1.png"},
                {"from_url":"https://x.test/2", "title":"Removed", "hidden": true}
            ]
        }]});
        let share = parse_message(&raw).unwrap().shares.remove(0);
        assert_eq!(share.text, "Congrats");
        let [card] = &share.cards[..] else {
            panic!("{:?}", share.cards);
        };
        assert_eq!(card.text, "*Launch*");
        assert_eq!(card.attachments.len(), 1);
    }

    #[test]
    fn link_previews_and_app_attachments_become_cards_apart_from_the_text() {
        let raw = serde_json::json!({"ts": "1.0", "user": "U1", "text": "see <https://x.test/1>", "attachments": [
            {"from_url":"https://x.test/1", "service_name":"X", "title":"A post", "title_link":"https://x.test/1",
             "text":"Body", "image_url":"https://x.test/1.png", "footer":"Posted today"},
            {"is_app_unfurl":true, "from_url":"https://www.tracker.test/7", "color":"#36a64f",
             "blocks":[{"type":"section", "text":{"type":"mrkdwn", "text":"Issue 7 for <@U1>"}},
                       {"type":"actions", "elements":[{"type":"button", "text":{"type":"plain_text", "text":"Close"}}]}]},
            {"color":"danger", "text":"Disk full on <@U9>"},
            {"fallback":"see it", "id":4}
        ]});
        let message = parse_message(&raw).unwrap();
        assert_eq!(message.text, "see <https://x.test/1>", "stays editable");
        assert!(message.attachments.is_empty(), "the picture is in its card");
        assert!(message.mentions("U9"));
        let [post, issue, alert] = &message.cards[..] else {
            panic!("{:?}", message.cards);
        };
        assert_eq!(post.source.as_deref(), Some("X"));
        assert_eq!(post.text, "*<https://x.test/1|A post>*\n\nBody");
        assert_eq!(post.footer.as_deref(), Some("Posted today"));
        assert_eq!(post.attachments.len(), 1);
        assert_eq!(issue.source.as_deref(), Some("tracker.test"));
        assert_eq!(issue.color, Some([0x36, 0xa6, 0x4f]));
        assert_eq!(issue.extras.buttons[0].label, "Close");
        assert!(issue.link_preview && !alert.link_preview);
        let service = ChatService::new(Arc::new(DemoGateway::new()));
        let shown = service.display(&message);
        assert!(shown.is_plain());
        let readable = crate::domain::message_text::plain_text(&shown.readable_blocks());
        assert!(readable.contains("Disk full") && !readable.contains("Issue 7"));
    }
}
