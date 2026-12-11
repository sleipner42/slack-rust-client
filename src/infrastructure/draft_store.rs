//! Unsent drafts on disk, so they survive a restart.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::domain::model::DraftContent;

/// Draft content per conversation and thread (`None` for the channel itself).
pub type Drafts = BTreeMap<(String, Option<String>), DraftContent>;
/// The content Slack last agreed on, per conversation and thread.
pub type Synced = HashMap<(String, Option<String>), DraftContent>;

#[derive(Serialize, Deserialize)]
struct StoredDraft {
    conversation_id: String,
    #[serde(default)]
    thread_ts: Option<String>,
    text: String,
    #[serde(default)]
    file_ids: Vec<String>,
    #[serde(default)]
    synced: Option<String>,
    #[serde(default)]
    synced_file_ids: Vec<String>,
}

pub struct DraftStore {
    path: Option<PathBuf>,
}

impl DraftStore {
    pub fn new(path: Option<PathBuf>) -> Self {
        Self { path }
    }

    /// The app's drafts file; none in tests.
    pub fn default_path() -> Option<PathBuf> {
        if cfg!(test) {
            return None;
        }
        Some(dirs::config_dir()?.join("better-slack").join("drafts.json"))
    }

    pub fn load(&self) -> (Drafts, Synced) {
        let Some(content) = self
            .path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
        else {
            return Default::default();
        };
        let (mut drafts, mut synced) = (Drafts::new(), Synced::new());
        for draft in serde_json::from_str::<Vec<StoredDraft>>(&content).unwrap_or_default() {
            let key = (draft.conversation_id, draft.thread_ts);
            if let Some(text) = draft.synced {
                synced.insert(key.clone(), DraftContent::new(text, draft.synced_file_ids));
            }
            let content = DraftContent::new(draft.text, draft.file_ids);
            if !content.is_empty() {
                drafts.insert(key, content);
            }
        }
        (drafts, synced)
    }

    pub fn save(&self, drafts: &Drafts, synced: &Synced) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let keys: std::collections::BTreeSet<_> = drafts.keys().chain(synced.keys()).collect();
        let stored: Vec<_> = keys
            .into_iter()
            .map(|key| {
                let content = drafts.get(key).cloned().unwrap_or_default();
                let synced = synced.get(key).cloned();
                StoredDraft {
                    conversation_id: key.0.clone(),
                    thread_ts: key.1.clone(),
                    text: content.text,
                    file_ids: content.file_ids,
                    synced: synced.as_ref().map(|synced| synced.text.clone()),
                    synced_file_ids: synced.map(|synced| synced.file_ids).unwrap_or_default(),
                }
            })
            .collect();
        // Write then rename, so a crash never leaves a half-written file.
        let partial = path.with_extension("json.part");
        std::fs::write(&partial, serde_json::to_vec_pretty(&stored)?)?;
        std::fs::rename(&partial, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drafts_round_trip_and_empty_ones_are_dropped() {
        let directory = std::env::temp_dir().join(format!("drafts-{}", uuid::Uuid::new_v4()));
        let store = DraftStore::new(Some(directory.join("drafts.json")));
        assert!(store.load().0.is_empty());
        let drafts = Drafts::from([
            (("C1".into(), None), "hello *there*".into()),
            (("C1".into(), Some("1.0".into())), "thread reply".into()),
            (("C2".into(), None), "   ".into()),
            (
                ("C4".into(), None),
                DraftContent::new(String::new(), vec!["F1".into()]),
            ),
        ]);
        let synced = Synced::from([(("C3".into(), None), "sent elsewhere?".into())]);
        store.save(&drafts, &synced).unwrap();
        let (loaded, loaded_synced) = store.load();
        assert_eq!(loaded_synced, synced);
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[&("C4".into(), None)].file_ids, ["F1"]);
        assert_eq!(loaded[&("C1".into(), None)].text, "hello *there*");
        assert_eq!(
            loaded[&("C1".into(), Some("1.0".into()))].text,
            "thread reply"
        );
        std::fs::remove_dir_all(directory).unwrap();
    }
}
