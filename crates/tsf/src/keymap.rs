use unicode_segmentation::UnicodeSegmentation as _;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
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
}

/// A view of the trusted input session at the time of the key event.
pub struct Context<'a> {
    pub editable: bool,
    pub preedit: &'a str,
    pub selecting_candidate: bool,
}

#[derive(Clone, Copy)]
enum Command {
    Convert,
    NextCandidate,
    PreviousCandidate,
    Commit,
    ReturnToPreedit,
    Cancel,
    DeleteLastGrapheme,
}

pub(crate) struct Keymap {
    preedit: &'static [(Key, Command)],
    candidates: &'static [(Key, Command)],
}

impl Keymap {
    pub(crate) const STAGE_B: Self = Self {
        preedit: &[
            (Key::Space, Command::Convert),
            (Key::Enter, Command::Commit),
            (Key::Escape, Command::Cancel),
            (Key::Backspace, Command::DeleteLastGrapheme),
        ],
        candidates: &[
            (Key::Space, Command::NextCandidate),
            (Key::Up, Command::PreviousCandidate),
            (Key::Down, Command::NextCandidate),
            (Key::Enter, Command::Commit),
            (Key::Escape, Command::ReturnToPreedit),
            (Key::Backspace, Command::DeleteLastGrapheme),
        ],
    };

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

        let bindings = if context.selecting_candidate {
            self.candidates
        } else {
            self.preedit
        };
        let (_, command) = bindings.iter().find(|(bound_key, _)| key == *bound_key)?;
        match command {
            Command::Convert => Some(Action::Convert),
            Command::NextCandidate if context.selecting_candidate => Some(Action::NextCandidate),
            Command::PreviousCandidate if context.selecting_candidate => {
                Some(Action::PreviousCandidate)
            }
            Command::ReturnToPreedit if context.selecting_candidate => {
                Some(Action::ReturnToPreedit)
            }
            Command::NextCandidate | Command::PreviousCandidate | Command::ReturnToPreedit => None,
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
        let keymap = Keymap {
            preedit: &[
                (Key::Enter, Command::Convert),
                (Key::Up, Command::NextCandidate),
            ],
            candidates: &[
                (Key::Enter, Command::NextCandidate),
                (Key::Space, Command::Commit),
            ],
        };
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
}
