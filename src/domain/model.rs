#[derive(Clone, Debug)]
pub struct Credentials {
    pub token: String,
    pub cookie: String,
    pub workspace_url: String,
    pub team_name: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ConversationKind {
    PublicChannel,
    PrivateChannel,
    DirectMessage { user_id: String },
    GroupMessage,
}

#[derive(Clone, Debug)]
pub struct Conversation {
    pub id: String,
    pub name: String,
    pub kind: ConversationKind,
}

impl Conversation {
    pub fn is_direct(&self) -> bool {
        matches!(
            self.kind,
            ConversationKind::DirectMessage { .. } | ConversationKind::GroupMessage
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SectionKind {
    Channels,
    DirectMessages,
    Starred,
    Custom,
}

#[derive(Clone, Debug)]
pub struct SidebarSection {
    pub kind: SectionKind,
    pub name: String,
    pub conversation_ids: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReadState {
    pub latest_ts: Option<String>,
    pub last_read_ts: Option<String>,
    pub has_unreads: bool,
    pub mention_count: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Author {
    User(String),
    Named(String),
    Bot {
        id: String,
        name: Option<String>,
        avatar_url: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Reaction {
    pub name: String,
    pub count: u32,
    pub user_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Attachment {
    pub file_id: Option<String>,
    pub name: String,
    pub preview_url: Option<String>,
    pub full_url: Option<String>,
    pub permalink: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    #[serde(default)]
    pub preview_pending: bool,
    /// Plays in the system video player; `preview_url` is a still frame.
    #[serde(default)]
    pub video: bool,
    /// What kind of file this is, such as "PDF", when it is neither an image
    /// nor a video; `preview_url` is then a picture of its first page.
    #[serde(default)]
    pub document: Option<String>,
}

impl Attachment {
    /// A PDF, which opens in the system's viewer. Other documents are only
    /// downloaded, since opening them could run something.
    pub fn is_pdf(&self) -> bool {
        self.document.is_some() && self.name.to_lowercase().ends_with(".pdf")
    }
}

/// A control an app put on its message.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MessageButton {
    pub label: String,
    /// The page a link button opens. Anything else only works in Slack itself.
    pub url: Option<String>,
}

/// What content has besides text and files.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Extras {
    pub buttons: Vec<MessageButton>,
    /// Some of the content is of a kind the app cannot show.
    pub partial: bool,
}

/// An app's attachment to a message, or the preview of a link in it.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub link_preview: bool,
    /// The bar beside it, often a status, as RGB.
    pub color: Option<[u8; 3]>,
    /// The site or author it comes from.
    pub source: Option<String>,
    pub text: String,
    pub footer: Option<String>,
    pub attachments: Vec<Attachment>,
    pub extras: Extras,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub client_msg_id: Option<String>,
    pub ts: String,
    pub author: Author,
    pub text: String,
    pub thread_ts: Option<String>,
    pub reply_count: u32,
    pub reactions: Vec<Reaction>,
    pub attachments: Vec<Attachment>,
    pub shares: Vec<SharedMessage>,
    pub cards: Vec<Card>,
    pub extras: Extras,
    pub edited: bool,
    /// The huddle a "huddle started" message stands for.
    pub huddle: Option<Huddle>,
}

/// A huddle (Slack's audio call) as Slack last described it.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Huddle {
    pub id: String,
    pub conversation_id: String,
    /// Who is in it now.
    pub participants: Vec<String>,
    /// Everyone who joined at some point.
    pub joined_ever: Vec<String>,
    /// Opens the huddle in Slack's web client.
    pub link: Option<String>,
    pub ended: bool,
    /// Unix seconds.
    pub started: i64,
    pub ended_at: i64,
}

/// What it takes to join a huddle's audio: Slack hands these out when you
/// start, join or are invited to a huddle.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChimeJoin {
    /// Slack's ID for the call (`R…`).
    pub call_id: String,
    pub conversation_id: String,
    pub attendee_id: String,
    pub join_token: String,
    pub signaling_url: String,
    pub audio_host_url: String,
}

impl Huddle {
    pub fn is_live(&self) -> bool {
        !self.ended && !self.participants.is_empty()
    }
}

/// What an unsent message holds, for comparing Slack's and the composer's.
#[derive(Clone, Debug, Default, PartialEq, PartialOrd, Eq, Ord)]
pub struct DraftContent {
    /// Composer markup.
    pub text: String,
    /// Slack's IDs of attached files, sorted.
    pub file_ids: Vec<String>,
}

impl DraftContent {
    pub fn new(text: String, mut file_ids: Vec<String>) -> Self {
        file_ids.sort();
        Self { text, file_ids }
    }

    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.file_ids.is_empty()
    }
}

impl From<&str> for DraftContent {
    fn from(text: &str) -> Self {
        Self::new(text.into(), Vec::new())
    }
}

impl RemoteDraft {
    pub fn content(&self) -> DraftContent {
        DraftContent::new(self.text.clone(), self.file_ids.clone())
    }
}

/// An unsent message saved in Slack, so it follows the user between devices.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteDraft {
    pub id: String,
    pub conversation_id: String,
    pub thread_ts: Option<String>,
    /// Composer markup.
    pub text: String,
    /// Files attached to it.
    pub file_ids: Vec<String>,
    /// Slack's last change, in Unix seconds.
    pub updated: f64,
}

/// A message shared into another one, or unfurled from a pasted message link.
#[derive(Clone, Debug, PartialEq)]
pub struct SharedMessage {
    pub author: Author,
    pub avatar_url: Option<String>,
    pub ts: Option<String>,
    pub channel_id: Option<String>,
    pub in_thread: bool,
    /// Root of the thread the original belongs to, if any.
    pub thread_ts: Option<String>,
    /// Slack's own "Thread in #channel" style caption, used when the channel is unknown.
    pub footer: Option<String>,
    pub text: String,
    pub attachments: Vec<Attachment>,
    pub extras: Extras,
    /// Link previews and app attachments of the original.
    pub cards: Vec<Card>,
}

/// Where a message is.
#[derive(Clone, Debug, PartialEq)]
pub struct MessageRef {
    pub conversation_id: String,
    pub ts: String,
}

impl Message {
    /// Whether it mentions the user, also in what an app attached to it.
    pub fn mentions(&self, user_id: &str) -> bool {
        std::iter::once(&self.text)
            .chain(self.cards.iter().map(|card| &card.text))
            .any(|text| crate::domain::message_text::mentions_user(text, user_id))
    }

    pub fn is_thread_reply(&self) -> bool {
        self.thread_ts
            .as_ref()
            .is_some_and(|thread_ts| thread_ts != &self.ts)
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct UserProfile {
    pub id: String,
    pub name: String,
    pub avatar_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SavedTodo {
    pub conversation_id: String,
    pub item_type: String,
    pub ts: String,
    pub created_at: i64,
    pub completed_at: i64,
}

#[derive(Clone, Debug, Default)]
pub struct SavedTodoPage {
    pub items: Vec<SavedTodo>,
    pub open_count: usize,
    pub completed_count: usize,
    pub next_cursor: String,
}

pub struct SavedMessage {
    pub message: Message,
    pub avatar_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LiveEvent {
    Connected,
    MessagePosted {
        conversation_id: String,
        message: Message,
        is_broadcast: bool,
    },
    MessageChanged {
        conversation_id: String,
        message: Message,
    },
    MessageDeleted {
        conversation_id: String,
        ts: String,
    },
    ConversationMarked {
        conversation_id: String,
        ts: String,
    },
    ReactionChanged {
        conversation_id: String,
        ts: String,
        name: String,
        user_id: String,
        added: bool,
    },
    /// A custom emoji was added, renamed or removed.
    EmojiChanged,
    /// The user joined or left a conversation, or one of theirs was renamed.
    ConversationsChanged,
    /// Someone joined a conversation the user is in, or the user joined one.
    MemberJoined {
        conversation_id: String,
        user_id: String,
    },
    /// A draft was saved, here or in another Slack client.
    DraftSaved(RemoteDraft),
    /// A draft was sent or discarded.
    DraftDeleted {
        id: String,
    },
    /// A huddle started, changed who is in it, or ended.
    HuddleChanged(Huddle),
    /// Someone is calling the user into a huddle.
    HuddleRinging {
        conversation_id: String,
        caller_id: String,
        /// Slack's ID for the call (`R…`).
        call_id: String,
    },
    /// The call stopped ringing: the caller hung up, or the user answered or
    /// declined somewhere else.
    HuddleRingStopped {
        conversation_id: String,
    },
}

#[derive(Clone, Debug)]
pub struct SlackError(pub String);

impl std::fmt::Display for SlackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

pub fn ts_seconds(ts: &str) -> f64 {
    ts.parse().unwrap_or(0.0)
}
