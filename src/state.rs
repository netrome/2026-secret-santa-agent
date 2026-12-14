//! The whole operation in one JSON file: who has been in touch, who is
//! recruited, and — after the draw — who gives to whom.

use std::collections::BTreeMap;
use std::path::Path;

use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};

/// How many chat turns per person are kept as LLM context.
const HISTORY_TURNS: usize = 24;
const MAX_NAME_CHARS: usize = 40;
const MAX_NOTES: usize = 20;
const MAX_NOTE_CHARS: usize = 200;

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct State {
    /// Everyone who has written to the handler, by device key (hex).
    pub agents: BTreeMap<String, Agent>,
    /// Set by the draw; recruitment is closed from then on.
    pub drawn: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Agent {
    /// The real first name they joined under. `None` = has chatted, not joined.
    pub name: Option<String>,
    /// Device key (hex) of the person they give to. Set by the draw.
    pub target: Option<String>,
    /// Whether their mission message has been handed to zink for delivery.
    pub briefed: bool,
    pub history: Vec<Turn>,
    /// A greeting the handler has proposed to pass on and the person has
    /// not yet said yes to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<Greeting>,
    /// Their file: gift-relevant things they have told the handler (wishes,
    /// dislikes, sizes). Shown to whoever gives to them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// The language they last wrote in.
    #[serde(default)]
    pub lang: Lang,
}

/// A language the handler speaks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    #[default]
    Sv,
    En,
}

impl Lang {
    /// The language `text` is written in, when it is clear enough to tell:
    /// a count of everyday words, with å/ä/ö settling it for Swedish. A
    /// name or a "ok" on its own says nothing.
    pub fn detect(text: &str) -> Option<Self> {
        const SV: &[&str] = &[
            "och", "jag", "är", "det", "inte", "att", "en", "ett", "vad", "hej", "har", "vill",
            "till", "på", "som", "du", "mig", "min", "mitt", "ja", "nej", "tack", "heter", "kan",
            "med", "för", "vem", "hur", "när", "önskar", "hälsa", "skicka", "snälla",
        ];
        const EN: &[&str] = &[
            "the", "is", "and", "you", "what", "my", "hi", "hello", "to", "of", "it", "do", "want",
            "yes", "no", "thanks", "thank", "please", "name", "am", "who", "for", "with", "can",
            "would", "like", "have", "send", "tell", "wish", "how", "when", "are", "this", "that",
            "i'm",
        ];
        let lowered = text.to_lowercase();
        let (mut sv, mut en) = (0, 0);
        if lowered.contains(['å', 'ä', 'ö']) {
            sv += 2;
        }
        for word in lowered.split(|c: char| !c.is_alphanumeric() && c != '\'') {
            sv += usize::from(SV.contains(&word));
            en += usize::from(EN.contains(&word));
        }
        match sv.cmp(&en) {
            std::cmp::Ordering::Greater => Some(Self::Sv),
            std::cmp::Ordering::Less => Some(Self::En),
            std::cmp::Ordering::Equal => None,
        }
    }
}

/// A message one person sends another through the handler.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Greeting {
    pub to: Recipient,
    /// The handler's own wording of it.
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Recipient {
    /// The person the sender gives to. Must not learn who the sender is.
    Target,
    /// Whoever gives to the sender. The sender does not know who that is.
    Santa,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Turn {
    /// `user` or `assistant`.
    pub role: String,
    pub text: String,
}

#[derive(Debug, PartialEq)]
pub enum JoinError {
    Closed,
    InvalidName,
    NameTaken,
}

#[derive(Debug, PartialEq)]
pub enum DrawError {
    AlreadyDrawn,
    TooFew(usize),
}

impl State {
    /// A missing file is a fresh operation; an unreadable one is an error —
    /// silently starting over could redo a draw.
    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read(path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Write-then-rename, so a crash mid-write leaves the old file intact.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, json).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Join, or change name if already joined. Returns the stored name.
    pub fn join(&mut self, key: &str, name: &str) -> Result<String, JoinError> {
        if self.drawn {
            return Err(JoinError::Closed);
        }
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
            return Err(JoinError::InvalidName);
        }
        let taken = self.agents.iter().any(|(other, agent)| {
            other != key
                && agent
                    .name
                    .as_deref()
                    .is_some_and(|existing| existing.to_lowercase() == name.to_lowercase())
        });
        if taken {
            return Err(JoinError::NameTaken);
        }
        self.agents.entry(key.to_string()).or_default().name = Some(name.clone());
        Ok(name)
    }

    /// Leave before the draw. `Ok(false)` = wasn't joined.
    pub fn leave(&mut self, key: &str) -> Result<bool, JoinError> {
        if self.drawn {
            return Err(JoinError::Closed);
        }
        Ok(self
            .agents
            .get_mut(key)
            .and_then(|agent| agent.name.take())
            .is_some())
    }

    pub fn name_of(&self, key: &str) -> Option<&str> {
        self.agents.get(key)?.name.as_deref()
    }

    /// The name of the person `key` gives to, once drawn.
    pub fn target_name_of(&self, key: &str) -> Option<&str> {
        self.name_of(self.agents.get(key)?.target.as_deref()?)
    }

    /// Key of the person `key` gives to, once drawn.
    pub fn target_of(&self, key: &str) -> Option<&str> {
        self.agents.get(key)?.target.as_deref()
    }

    /// Key of the person who gives to `key`, once drawn.
    pub fn santa_of(&self, key: &str) -> Option<&str> {
        self.agents
            .iter()
            .find(|(_, agent)| agent.target.as_deref() == Some(key))
            .map(|(santa, _)| santa.as_str())
    }

    /// Names of everyone who has joined, sorted.
    pub fn roster(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self
            .agents
            .values()
            .filter_map(|agent| agent.name.as_deref())
            .collect();
        names.sort_by_key(|name| name.to_lowercase());
        names
    }

    /// Shuffle everyone who joined and give each the next one in the list —
    /// one cycle, so nobody draws themself.
    pub fn draw(&mut self) -> Result<usize, DrawError> {
        if self.drawn {
            return Err(DrawError::AlreadyDrawn);
        }
        let mut keys: Vec<String> = self
            .agents
            .iter()
            .filter(|(_, agent)| agent.name.is_some())
            .map(|(key, _)| key.clone())
            .collect();
        if keys.len() < 2 {
            return Err(DrawError::TooFew(keys.len()));
        }
        keys.shuffle(&mut rand::rng());
        for (index, key) in keys.iter().enumerate() {
            let target = keys[(index + 1) % keys.len()].clone();
            if let Some(agent) = self.agents.get_mut(key) {
                agent.target = Some(target);
                agent.briefed = false;
            }
        }
        self.drawn = true;
        Ok(keys.len())
    }

    /// Keys whose mission message still has to go out.
    pub fn unbriefed(&self) -> Vec<String> {
        self.agents
            .iter()
            .filter(|(_, agent)| agent.target.is_some() && !agent.briefed)
            .map(|(key, _)| key.clone())
            .collect()
    }

    pub fn lang_of(&self, key: &str) -> Lang {
        self.agents
            .get(key)
            .map(|agent| agent.lang)
            .unwrap_or_default()
    }

    /// Note the language of something `key` wrote, if it can be told.
    pub fn heard(&mut self, key: &str, text: &str) {
        if let Some(lang) = Lang::detect(text) {
            self.agents.entry(key.to_string()).or_default().lang = lang;
        }
    }

    pub fn notes_of(&self, key: &str) -> &[String] {
        self.agents
            .get(key)
            .map(|agent| agent.notes.as_slice())
            .unwrap_or_default()
    }

    /// Add a note to `key`'s file. `Err` says why not, for the LLM.
    pub fn add_note(&mut self, key: &str, note: &str) -> Result<(), &'static str> {
        let note = note.split_whitespace().collect::<Vec<_>>().join(" ");
        if note.is_empty() || note.chars().count() > MAX_NOTE_CHARS {
            return Err("anteckningen saknas eller är för lång");
        }
        let notes = &mut self.agents.entry(key.to_string()).or_default().notes;
        if notes.len() >= MAX_NOTES {
            return Err("akten är full; stryk något först");
        }
        notes.push(note);
        Ok(())
    }

    /// Remove note `number` (1-based, as listed) from `key`'s file.
    pub fn remove_note(&mut self, key: &str, number: usize) -> Option<String> {
        let notes = &mut self.agents.get_mut(key)?.notes;
        (1..=notes.len())
            .contains(&number)
            .then(|| notes.remove(number - 1))
    }

    pub fn push_turn(&mut self, key: &str, role: &str, text: &str) {
        let history = &mut self.agents.entry(key.to_string()).or_default().history;
        history.push(Turn {
            role: role.to_string(),
            text: text.to_string(),
        });
        if history.len() > HISTORY_TURNS {
            let excess = history.len() - HISTORY_TURNS;
            history.drain(..excess);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joined(names: &[&str]) -> State {
        let mut state = State::default();
        for (index, name) in names.iter().enumerate() {
            state.join(&format!("key{index}"), name).expect("join");
        }
        state
    }

    #[test]
    fn draw_gives_everyone_exactly_one_other_person() {
        for _ in 0..200 {
            let mut state = joined(&["Anna", "Bo", "Cia", "Dag", "Eva"]);
            // Someone who only chatted must stay out of the draw.
            state.push_turn("lurker", "user", "hej");

            assert_eq!(state.draw(), Ok(5));

            let mut receivers = Vec::new();
            for (key, agent) in &state.agents {
                if key == "lurker" {
                    assert!(agent.target.is_none());
                    continue;
                }
                let target = agent.target.clone().expect("everyone gets a target");
                assert_ne!(&target, key, "nobody draws themself");
                receivers.push(target);
            }
            receivers.sort();
            receivers.dedup();
            assert_eq!(receivers.len(), 5, "everyone receives exactly once");
        }
    }

    #[test]
    fn draw_runs_once_and_closes_recruitment() {
        let mut state = joined(&["Anna", "Bo"]);
        assert_eq!(state.draw(), Ok(2));
        assert_eq!(state.draw(), Err(DrawError::AlreadyDrawn));
        assert_eq!(state.join("late", "Cia"), Err(JoinError::Closed));
        assert_eq!(state.leave("key0"), Err(JoinError::Closed));
        assert_eq!(state.target_name_of("key0"), Some("Bo"));
        assert_eq!(state.target_of("key0"), Some("key1"));
        assert_eq!(state.santa_of("key0"), Some("key1"));
        assert_eq!(state.santa_of("late"), None);
    }

    #[test]
    fn notes_are_kept_per_person() {
        let mut state = joined(&["Anna", "Bo"]);
        assert_eq!(
            state.add_note("key0", "  ullstrumpor,\n storlek 43 "),
            Ok(())
        );
        assert_eq!(state.add_note("key0", "inte choklad"), Ok(()));
        assert!(state.add_note("key0", " ").is_err());
        assert_eq!(
            state.notes_of("key0"),
            ["ullstrumpor, storlek 43", "inte choklad"]
        );
        assert!(state.notes_of("key1").is_empty());
        assert_eq!(state.remove_note("key0", 3), None);
        assert_eq!(state.remove_note("key0", 0), None);
        assert_eq!(
            state.remove_note("key0", 1).as_deref(),
            Some("ullstrumpor, storlek 43")
        );
        assert_eq!(state.notes_of("key0"), ["inte choklad"]);
    }

    #[test]
    fn language_follows_what_people_write() {
        assert_eq!(Lang::detect("Hej, jag heter Anna"), Some(Lang::Sv));
        assert_eq!(Lang::detect("hej"), Some(Lang::Sv));
        assert_eq!(Lang::detect("Hi! My name is Emma"), Some(Lang::En));
        assert_eq!(Lang::detect("I'm Emma, what is this?"), Some(Lang::En));
        assert_eq!(Lang::detect("yes"), Some(Lang::En));
        assert_eq!(Lang::detect("Vad önskar sig mitt mål?"), Some(Lang::Sv));
        assert_eq!(Lang::detect("Emma"), None);
        assert_eq!(Lang::detect("ok"), None);

        let mut state = joined(&["Anna"]);
        assert_eq!(state.lang_of("key0"), Lang::Sv);
        state.heard("key0", "hello there, who are you?");
        state.heard("key0", "Emma");
        assert_eq!(state.lang_of("key0"), Lang::En);
        state.heard("key0", "nej tack");
        assert_eq!(state.lang_of("key0"), Lang::Sv);
    }

    #[test]
    fn draw_needs_two() {
        let mut state = joined(&["Anna"]);
        assert_eq!(state.draw(), Err(DrawError::TooFew(1)));
        assert!(!state.drawn);
    }

    #[test]
    fn names_are_unique_but_your_own_can_change() {
        let mut state = joined(&["Anna"]);
        assert_eq!(state.join("other", " anna "), Err(JoinError::NameTaken));
        assert_eq!(state.join("key0", "Anna  Karin"), Ok("Anna Karin".into()));
        assert_eq!(state.join("other", "  "), Err(JoinError::InvalidName));
        assert_eq!(state.leave("key0"), Ok(true));
        assert_eq!(state.leave("key0"), Ok(false));
        assert!(state.roster().is_empty());
    }
}
