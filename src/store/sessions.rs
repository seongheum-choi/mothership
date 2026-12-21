//! The session records in `state.json`: read, replaced and changed one or all at a time.

use super::Store;
use crate::shared::SessionRec;
use std::collections::HashMap;

impl Store {
    /// A copy of session `key`'s record.
    pub fn session(&self, key: &str) -> Option<SessionRec> {
        self.read(|s| s.sessions.get(key).cloned())
    }

    /// What `f` reads of the records, by session key, without copying them.
    pub fn read_sessions<T>(&self, f: impl FnOnce(&HashMap<String, SessionRec>) -> T) -> T {
        self.read(|s| f(&s.sessions))
    }

    /// Copies of the records `keep` accepts, by session key.
    pub fn sessions_where(
        &self,
        keep: impl Fn(&SessionRec) -> bool,
    ) -> HashMap<String, SessionRec> {
        self.read(|s| {
            (s.sessions.iter())
                .filter(|(_, rec)| keep(rec))
                .map(|(key, rec)| (key.clone(), rec.clone()))
                .collect()
        })
    }

    /// Records session `key` as `rec`, replacing any record it had.
    pub fn insert_session(&self, key: &str, rec: SessionRec) {
        self.update(|s| s.sessions.insert(key.to_string(), rec));
    }

    /// Applies `f` to session `key`'s record and saves it; `None`, changing nothing, when there
    /// is no such session.
    pub fn update_session<T>(&self, key: &str, f: impl FnOnce(&mut SessionRec) -> T) -> Option<T> {
        self.update(|s| s.sessions.get_mut(key).map(f))
    }

    /// Applies `f` to session `key`'s record, starting an empty one when there is none, and
    /// saves it.
    pub fn upsert_session<T>(&self, key: &str, f: impl FnOnce(&mut SessionRec) -> T) -> T {
        self.update(|s| f(s.sessions.entry(key.to_string()).or_default()))
    }

    /// Applies `f` to every record in one change saved once.
    pub fn update_each_session(&self, f: impl FnMut(&mut SessionRec)) {
        self.update(|s| s.sessions.values_mut().for_each(f));
    }

    /// Applies `f` to every record, by session key, in one change saved once, and collects
    /// what it returns.
    pub fn update_sessions<T>(
        &self,
        mut f: impl FnMut(&str, &mut SessionRec) -> Option<T>,
    ) -> Vec<T> {
        self.update(|s| {
            (s.sessions.iter_mut())
                .filter_map(|(key, rec)| f(key, rec))
                .collect()
        })
    }
}
