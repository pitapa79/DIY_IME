use std::borrow::Cow;

use serde::Deserialize;
use unicode_segmentation::UnicodeSegmentation as _;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Key {
    #[serde(skip)]
    Character(char),
    Space,
    Up,
    Down,
    Enter,
    Escape,
    Backspace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Append(char),
    ReplaceWithPrefix(usize),
    Convert,
    NextCandidate,
    PreviousCandidate,
    Commit,
    ReturnToPreedit,
    Cancel,
    /// 単語登録の窓を閉じたあと、元の入力を入力中の文字として戻す（#420）。キーからは作らない。
    Restart,
}

/// A view of the trusted input session at the time of the key event.
pub struct Context<'a> {
    pub editable: bool,
    pub preedit: &'a str,
    pub selecting_candidate: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Command {
    Convert,
    NextCandidate,
    PreviousCandidate,
    Commit,
    ReturnToPreedit,
    Cancel,
    DeleteLastGrapheme,
}

pub struct Keymap {
    preedit: Cow<'static, [(Key, Command)]>,
    candidates: Cow<'static, [(Key, Command)]>,
}

impl Keymap {
    pub(crate) const STAGE_B: Self = Self {
        preedit: Cow::Borrowed(&[
            (Key::Space, Command::Convert),
            (Key::Enter, Command::Commit),
            (Key::Escape, Command::Cancel),
            (Key::Backspace, Command::DeleteLastGrapheme),
        ]),
        candidates: Cow::Borrowed(&[
            (Key::Space, Command::NextCandidate),
            (Key::Up, Command::PreviousCandidate),
            (Key::Down, Command::NextCandidate),
            (Key::Enter, Command::Commit),
            (Key::Escape, Command::ReturnToPreedit),
            (Key::Backspace, Command::DeleteLastGrapheme),
        ]),
    };

    /// Builds bindings for a trusted profile. Characters retain the input
    /// path, and a command key may appear only once in each phase.
    pub fn new(preedit: Vec<(Key, Command)>, candidates: Vec<(Key, Command)>) -> Option<Self> {
        for (bindings, selecting_candidate) in [(&preedit, false), (&candidates, true)] {
            for (index, (key, command)) in bindings.iter().enumerate() {
                if matches!(key, Key::Character(_))
                    || bindings[..index].iter().any(|(earlier, _)| key == earlier)
                    || (!selecting_candidate
                        && matches!(
                            command,
                            Command::NextCandidate
                                | Command::PreviousCandidate
                                | Command::ReturnToPreedit
                        ))
                {
                    return None;
                }
            }
        }
        Some(Self {
            preedit: Cow::Owned(preedit),
            candidates: Cow::Owned(candidates),
        })
    }

    pub(crate) fn command(&self, key: Key, selecting_candidate: bool) -> Option<Command> {
        let bindings = if selecting_candidate {
            &self.candidates
        } else {
            &self.preedit
        };
        bindings
            .iter()
            .find_map(|(bound_key, command)| (key == *bound_key).then_some(*command))
    }

    pub(crate) fn action(&self, key: Key, context: Context<'_>) -> Option<Action> {
        if !context.editable {
            return None;
        }

        if let Key::Character(character) = key {
            return (character.is_ascii_alphabetic() || character == '\'')
                .then_some(Action::Append(character));
        }
        if context.preedit.is_empty() {
            return None;
        }

        match self.command(key, context.selecting_candidate)? {
            Command::Convert => Some(Action::Convert),
            Command::NextCandidate => Some(Action::NextCandidate),
            Command::PreviousCandidate => Some(Action::PreviousCandidate),
            Command::ReturnToPreedit => Some(Action::ReturnToPreedit),
            Command::Commit => Some(Action::Commit),
            Command::Cancel => Some(Action::Cancel),
            Command::DeleteLastGrapheme => context
                .preedit
                .grapheme_indices(true)
                .next_back()
                .map(|(start, _)| Action::ReplaceWithPrefix(start)),
        }
    }
}

/// Classifies a key using the standard bindings without changing input or document state.
pub fn action(key: Key, context: Context<'_>) -> Option<Action> {
    Keymap::STAGE_B.action(key, context)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternate_bindings_are_resolved_in_the_current_input_phase() {
        let keymap = Keymap::new(
            vec![(Key::Enter, Command::Convert)],
            vec![
                (Key::Enter, Command::NextCandidate),
                (Key::Space, Command::Commit),
            ],
        )
        .unwrap();
        let resolve = |key, selecting_candidate| {
            keymap.action(
                key,
                Context {
                    editable: true,
                    preedit: "ka",
                    selecting_candidate,
                },
            )
        };

        assert_eq!(resolve(Key::Enter, false), Some(Action::Convert));
        assert_eq!(resolve(Key::Enter, true), Some(Action::NextCandidate));
        assert_eq!(resolve(Key::Space, true), Some(Action::Commit));
        assert_eq!(resolve(Key::Space, false), None);
        assert_eq!(resolve(Key::Escape, true), None);
        assert_eq!(resolve(Key::Up, false), None);
    }

    #[test]
    fn profiles_reject_ambiguous_keys_and_commands_in_the_wrong_phase() {
        for preedit in [
            vec![(Key::Character('a'), Command::Convert)],
            vec![(Key::Up, Command::NextCandidate)],
            vec![(Key::Up, Command::Convert), (Key::Up, Command::Commit)],
        ] {
            assert!(Keymap::new(preedit, vec![]).is_none());
        }
    }
}
