//! 変換中の単語登録（#420）。
//!
//! 利用者が変換中に決まったキー（Ctrl+F7）を押すと、IME は今の読みを持った小さな登録窓を開く。
//! 表記を入れて「登録」を押すと、IME の Host 接続から個人辞書（#418）へ1語だけ登録する。
//! 保存できたら、登録窓を開く前と同じ文書・同じ位置に戻ったときだけ、元の入力をもう一度変換して
//! 登録した語を候補に出す。取消・保存失敗・文書の切り替え・遅れて届いた結果・保護中の入力では
//! 何も確定しない。
//!
//! この型は画面にも文書にも触れない。TSF の側（crates/tsf）が窓と文書を受け持ち、ここでは
//! 「いつ何をしてよいか」だけを決める。仕様：docs/personal-dictionary-proposal.md §4。

use serde_json::{Value, json};

/// 読みの上限（文字）。個人辞書の保存側（#418）と同じ。
pub const MAX_READING_CHARS: usize = 64;
/// 表記の上限（UTF-16 単位）。個人辞書の保存側と同じ。
pub const MAX_SURFACE_UTF16: usize = 256;

/// 読みとして登録できるか。保存側（#418）と同じ規則：1〜64文字の、ひらがな・長音・
/// 日本語の句読点と、ASCII・全角の英字・数字・記号。漢字・カタカナ・空白・制御文字は不可。
pub fn valid_reading(reading: &str) -> bool {
    let count = reading.chars().count();
    (1..=MAX_READING_CHARS).contains(&count)
        && reading.chars().all(|c| {
            matches!(c,
                '\u{3041}'..='\u{309F}'
                | 'ー' | '・' | '、' | '。' | '「' | '」' | '〜'
                | '!'..='~'
                | '\u{FF01}'..='\u{FF5E}')
        })
}

/// 登録窓に表示し、利用者に読んでもらう文。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Message {
    /// IME の構成に個人辞書がつながっていない。
    NoDictionary,
    /// 表記が空。
    EmptySurface,
    /// 表記が長すぎる・改行などを含む。
    BadSurface,
    /// 保存中。
    Saving,
    /// 保存側が読みか表記を受け付けなかった。
    Invalid,
    /// 個人辞書が上限に達している。
    Full,
    /// 保存先が一時的に使用中。
    Busy,
    /// 保存できなかった（Host が使えない・時間切れなど）。
    Failed,
}

impl Message {
    pub fn text(self) -> &'static str {
        match self {
            Self::NoDictionary => {
                "IMEの構成に個人辞書が入っていません。エディタの「個人辞書」で「IMEで使う」を選んでから登録してください。"
            }
            Self::EmptySurface => "表記を入力してください。",
            Self::BadSurface => "表記は256文字以内で、改行などは入れられません。",
            Self::Saving => "保存しています…",
            Self::Invalid => "この読みか表記は登録できません。",
            Self::Full => "個人辞書が上限（50,000語）に達しています。",
            Self::Busy => "保存先が使用中です。もう一度「登録」を押してください。",
            Self::Failed => "個人辞書に保存できませんでした。",
        }
    }
}

/// 入力欄の文字から登録する表記を作る。前後の空白は取り除く（保存側は前後の空白を受け付けない）。
pub fn surface_from_input(input: &str) -> Result<String, Message> {
    let surface = input.trim();
    if surface.is_empty() {
        return Err(Message::EmptySurface);
    }
    if surface.encode_utf16().count() > MAX_SURFACE_UTF16 || surface.chars().any(char::is_control) {
        return Err(Message::BadSurface);
    }
    Ok(surface.to_owned())
}

/// Host へ送る1語の登録。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registration {
    /// 登録窓ごとの番号。結果を同じ窓に結び付ける。
    pub id: u64,
    pub dictionary: String,
    pub reading: String,
    pub surface: String,
}

impl Registration {
    /// Host の `personalAdd`（#418）。1語だけ、取り消しのない登録。
    pub fn request(&self) -> Value {
        json!({
            "method": "personalAdd",
            "dictionary": self.dictionary,
            "words": [{"reading": self.reading, "surface": self.surface}],
            "dryRun": false,
        })
    }
}

/// Host の返事を読んだ結果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Added,
    /// 既に同じ語が登録されていた。登録できたのと同じに扱う。
    AlreadyRegistered,
    Refused(Message),
}

impl Outcome {
    /// `Ok` は返事の `data`、`Err` は失敗の分類（`error.code`）。分類が分からないときは `None`。
    pub fn from_reply(reply: Result<&Value, Option<&str>>) -> Self {
        match reply {
            Ok(data) => match (data["added"].as_u64(), data["existing"].as_u64()) {
                (Some(1), _) => Self::Added,
                (Some(0), Some(1)) => Self::AlreadyRegistered,
                _ => Self::Refused(Message::Failed),
            },
            Err(Some("personal-invalid")) => Self::Refused(Message::Invalid),
            Err(Some("personal-full")) => Self::Refused(Message::Full),
            Err(Some("personal-busy")) => Self::Refused(Message::Busy),
            Err(_) => Self::Refused(Message::Failed),
        }
    }
}

/// 登録窓が閉じたあと、元の文書で何をするか。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Return {
    /// 保存できた：元の入力をもう一度変換する（登録した語が候補に出る）。
    Reconvert(String),
    /// 取り消した：元の入力を、変換前の入力中の文字として戻すだけ。
    Restore(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
    Editing,
    Saving(u64),
    /// 窓は閉じた。元の文書に戻るのを待つ。
    Returning(Return),
    Closed,
}

/// 窓へ伝えること。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Show(Message),
    /// 窓を閉じ、元の文書へ戻るのを待つ。
    Close,
}

/// 1つの登録窓の状態。
#[derive(Debug)]
pub struct RegisterSession {
    id: u64,
    reading: String,
    raw: String,
    dictionary: Option<String>,
    phase: Phase,
}

impl RegisterSession {
    /// 読みが登録できる形で、元の入力（`raw`）があるときだけ開ける。
    /// `dictionary` は IME の構成でつながっている個人辞書の名前。なければ窓は保存しない。
    pub fn new(id: u64, reading: String, raw: String, dictionary: Option<String>) -> Option<Self> {
        (valid_reading(&reading) && !raw.is_empty()).then_some(Self {
            id,
            reading,
            raw,
            dictionary,
            phase: Phase::Editing,
        })
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn reading(&self) -> &str {
        &self.reading
    }

    /// 窓を開いたときに出す文（個人辞書がないときだけ）。
    pub fn initial_message(&self) -> Option<Message> {
        self.dictionary.is_none().then_some(Message::NoDictionary)
    }

    /// 保存を待っている間は、取消以外の操作を受け付けない。
    pub fn saving(&self) -> bool {
        matches!(self.phase, Phase::Saving(_))
    }

    pub fn closed(&self) -> bool {
        matches!(self.phase, Phase::Closed)
    }

    /// 「登録」。送る登録を返す。送れないときは窓に出す文を返す。
    pub fn submit(&mut self, input: &str) -> Result<Registration, Message> {
        if self.phase != Phase::Editing {
            return Err(Message::Saving);
        }
        let dictionary = self.dictionary.clone().ok_or(Message::NoDictionary)?;
        let surface = surface_from_input(input)?;
        self.phase = Phase::Saving(self.id);
        Ok(Registration {
            id: self.id,
            dictionary,
            reading: self.reading.clone(),
            surface,
        })
    }

    /// Host から結果が届いた。この窓の保存を待っているときだけ使う（遅れて届いた結果・別の窓の結果は捨てる）。
    pub fn finish(&mut self, id: u64, outcome: Outcome) -> Option<Step> {
        if self.phase != Phase::Saving(id) {
            return None;
        }
        Some(match outcome {
            Outcome::Added | Outcome::AlreadyRegistered => {
                self.phase = Phase::Returning(Return::Reconvert(self.raw.clone()));
                Step::Close
            }
            Outcome::Refused(message) => {
                self.phase = Phase::Editing;
                Step::Show(message)
            }
        })
    }

    /// 「取消」・Esc・窓を閉じた。保存を待っていたなら、届く結果は捨てる（語は保存されうるが、何も確定しない）。
    pub fn cancel(&mut self) {
        if matches!(self.phase, Phase::Editing | Phase::Saving(_)) {
            self.phase = Phase::Returning(Return::Restore(self.raw.clone()));
        }
    }

    /// 保護された入力になった・IME が止まった：何もせずに終える。
    pub fn abandon(&mut self) {
        self.phase = Phase::Closed;
    }

    /// 窓を閉じたあと、元の文書へ戻ったか確かめた結果を渡す。戻っていれば、するべきことを一度だけ返す。
    /// 別の文書へ移った・保護された入力だったときは何もしない。
    pub fn returned(&mut self, same_document: bool, protected: bool) -> Option<Return> {
        if !self.returning() {
            return None;
        }
        let Phase::Returning(action) = std::mem::replace(&mut self.phase, Phase::Closed) else {
            return None;
        };
        (same_document && !protected).then_some(action)
    }

    /// 元の文書へ戻るのを待っているか。
    pub fn returning(&self) -> bool {
        matches!(self.phase, Phase::Returning(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(dictionary: Option<&str>) -> RegisterSession {
        RegisterSession::new(
            7,
            "こうすい".into(),
            "kousui".into(),
            dictionary.map(str::to_owned),
        )
        .unwrap()
    }

    #[test]
    fn readings_follow_the_personal_dictionary_rules() {
        for reading in ["こうすい", "でぃーぴー", "abc1", "ｗｗ", "ー・、。"] {
            assert!(valid_reading(reading), "{reading}");
        }
        for reading in ["", "降水", "コウスイ", "こう すい", "こう\nすい"] {
            assert!(!valid_reading(reading), "{reading}");
        }
        assert!(valid_reading(&"あ".repeat(64)));
        assert!(!valid_reading(&"あ".repeat(65)));
        assert!(RegisterSession::new(1, "降水".into(), "kousui".into(), None).is_none());
        assert!(RegisterSession::new(1, "こうすい".into(), String::new(), None).is_none());
    }

    #[test]
    fn surfaces_are_trimmed_and_checked() {
        assert_eq!(surface_from_input("  硬水 ").unwrap(), "硬水");
        assert_eq!(surface_from_input(" \t"), Err(Message::EmptySurface));
        assert_eq!(surface_from_input("硬\n水"), Err(Message::BadSurface));
        assert_eq!(
            surface_from_input(&"字".repeat(257)),
            Err(Message::BadSurface)
        );
        assert!(surface_from_input(&"字".repeat(256)).is_ok());
    }

    #[test]
    fn a_saved_word_reconverts_only_in_the_same_document() {
        let mut first = session(Some("個人"));
        let registration = first.submit("硬水").unwrap();
        assert_eq!(
            registration.request(),
            json!({"method": "personalAdd", "dictionary": "個人",
                   "words": [{"reading": "こうすい", "surface": "硬水"}], "dryRun": false})
        );
        assert!(first.saving());
        assert_eq!(first.submit("硬水"), Err(Message::Saving));
        assert_eq!(first.finish(7, Outcome::Added), Some(Step::Close));
        assert!(first.returning());
        assert_eq!(
            first.returned(true, false),
            Some(Return::Reconvert("kousui".into()))
        );
        // 一度だけ。
        assert_eq!(first.returned(true, false), None);
        assert!(first.closed());

        let mut moved = session(Some("個人"));
        moved.submit("硬水").unwrap();
        moved.finish(7, Outcome::AlreadyRegistered);
        assert_eq!(moved.returned(false, false), None);

        let mut protected = session(Some("個人"));
        protected.submit("硬水").unwrap();
        protected.finish(7, Outcome::Added);
        assert_eq!(protected.returned(true, true), None);
    }

    #[test]
    fn a_refused_save_keeps_the_window_open_and_commits_nothing() {
        let mut session = session(Some("個人"));
        session.submit("硬水").unwrap();
        assert_eq!(
            session.finish(7, Outcome::Refused(Message::Full)),
            Some(Step::Show(Message::Full))
        );
        assert!(!session.saving() && !session.returning());
        assert_eq!(session.returned(true, false), None);
        // 直して送り直せる。
        assert!(session.submit("硬水").is_ok());
    }

    #[test]
    fn late_or_foreign_results_are_ignored() {
        let mut session = session(Some("個人"));
        // 送る前の結果。
        assert_eq!(session.finish(7, Outcome::Added), None);
        session.submit("硬水").unwrap();
        // 別の窓の結果。
        assert_eq!(session.finish(8, Outcome::Added), None);
        // 取消のあとに届いた結果。
        session.cancel();
        assert_eq!(session.finish(7, Outcome::Added), None);
        assert_eq!(
            session.returned(true, false),
            Some(Return::Restore("kousui".into()))
        );
    }

    #[test]
    fn without_a_personal_dictionary_nothing_is_sent() {
        let mut session = session(None);
        assert_eq!(session.initial_message(), Some(Message::NoDictionary));
        assert_eq!(session.submit("硬水"), Err(Message::NoDictionary));
        assert!(!session.saving());
        session.cancel();
        assert_eq!(
            session.returned(true, false),
            Some(Return::Restore("kousui".into()))
        );
    }

    #[test]
    fn protection_abandons_the_registration() {
        let mut session = session(Some("個人"));
        session.submit("硬水").unwrap();
        session.abandon();
        assert_eq!(session.finish(7, Outcome::Added), None);
        assert_eq!(session.returned(true, false), None);
    }

    #[test]
    fn host_replies_map_to_messages() {
        assert_eq!(
            Outcome::from_reply(Ok(&json!({"added": 1, "existing": 0, "dryRun": false}))),
            Outcome::Added
        );
        assert_eq!(
            Outcome::from_reply(Ok(&json!({"added": 0, "existing": 1, "dryRun": false}))),
            Outcome::AlreadyRegistered
        );
        assert_eq!(
            Outcome::from_reply(Ok(&json!({}))),
            Outcome::Refused(Message::Failed)
        );
        for (code, message) in [
            (Some("personal-invalid"), Message::Invalid),
            (Some("personal-full"), Message::Full),
            (Some("personal-busy"), Message::Busy),
            (Some("personal-unavailable"), Message::Failed),
            (None, Message::Failed),
        ] {
            assert_eq!(Outcome::from_reply(Err(code)), Outcome::Refused(message));
        }
    }
}
