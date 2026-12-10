//! 候補表示UIの描画記述（#307）。
//!
//! UIノードは「何をどう描くか」を決まった部品（行・列・枠・文字）の木として返すだけで、
//! ウィンドウ・位置・フォーカス・OS操作は信頼側の本体が行う。初版の組み込みUI
//! （縦一覧・横一覧・文節ツリー）もこの記述を経由して描く。外部のUIノードを将来扱う
//! 場合も、この形式を検証してから描くだけで、OSの権限は渡さない。

use diy_ime2_runtime::{Candidate, Packet, graph::ImeOutputUi};
use serde::{Deserialize, Serialize};

/// 1つの記述に含められる部品の上限。
pub const MAX_ELEMENTS: usize = 1024;
/// 入れ子の深さの上限。
pub const MAX_DEPTH: usize = 16;
/// 記述全体の文字数（UTF-16）の上限。
pub const MAX_TEXT_UTF16: usize = 16 * 1024;
/// 余白・間隔・角丸の上限（論理ピクセル）。
pub const MAX_SPACING: u16 = 64;
/// 文節ツリーで扱う文節数と、各文節で表示する別候補の上限。
pub const MAX_SEGMENTS: usize = 64;
pub const MAX_ALTERNATIVES: usize = 3;
const MAX_SEGMENT_OPTIONS: usize = 16;
const MAX_ITEM_UTF16: usize = 4096;

/// `#rrggbb` で表す色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color(pub u32);

impl Color {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self(((r as u32) << 16) | ((g as u32) << 8) | b as u32)
    }
    pub fn red(self) -> u8 {
        (self.0 >> 16) as u8
    }
    pub fn green(self) -> u8 {
        (self.0 >> 8) as u8
    }
    pub fn blue(self) -> u8 {
        self.0 as u8
    }
}

impl Serialize for Color {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&format!("#{:06x}", self.0 & 0xff_ffff))
    }
}

impl<'de> Deserialize<'de> for Color {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let hex = text
            .strip_prefix('#')
            .filter(|hex| hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or_else(|| serde::de::Error::custom("color must be #rrggbb"))?;
        u32::from_str_radix(hex, 16)
            .map(Color)
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum TextSize {
    Small,
    #[default]
    Normal,
}

/// 描画記述の部品。並べ方（行・列）と見た目（枠・文字）だけを表す。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum Element {
    /// 子を横に並べる。`align` が `start` なら上揃え、`center` なら中央揃え。
    Row {
        #[serde(default)]
        gap: u16,
        #[serde(default)]
        align: Align,
        children: Vec<Element>,
    },
    /// 子を縦に並べる（左揃え）。
    Column {
        #[serde(default)]
        gap: u16,
        children: Vec<Element>,
    },
    /// 余白・背景・枠線・角丸を持つ1つの子の入れ物。
    Panel {
        #[serde(default)]
        padding: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        background: Option<Color>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        border: Option<Color>,
        #[serde(default)]
        radius: u16,
        child: Box<Element>,
    },
    /// 1行の文字。改行などの制御文字は空白として描く。
    Text {
        text: String,
        color: Color,
        #[serde(default)]
        size: TextSize,
        #[serde(default)]
        bold: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum Align {
    #[default]
    Start,
    Center,
}

/// ウィンドウ全体の背景と、描く内容。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Description {
    pub background: Color,
    pub border: Color,
    pub content: Element,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DescriptionError {
    TooManyElements,
    TooDeep,
    TooMuchText,
    SpacingTooLarge,
}

impl Description {
    /// 本体が描く前の検査。上限を超える記述は描かない。
    pub fn validate(&self) -> Result<(), DescriptionError> {
        let mut count = 0;
        let mut text = 0;
        validate(&self.content, 1, &mut count, &mut text)
    }
}

fn validate(
    element: &Element,
    depth: usize,
    count: &mut usize,
    text: &mut usize,
) -> Result<(), DescriptionError> {
    if depth > MAX_DEPTH {
        return Err(DescriptionError::TooDeep);
    }
    *count += 1;
    if *count > MAX_ELEMENTS {
        return Err(DescriptionError::TooManyElements);
    }
    let spacing_ok = |value: u16| value <= MAX_SPACING;
    match element {
        Element::Row { gap, children, .. } | Element::Column { gap, children } => {
            if !spacing_ok(*gap) {
                return Err(DescriptionError::SpacingTooLarge);
            }
            for child in children {
                validate(child, depth + 1, count, text)?;
            }
        }
        Element::Panel {
            padding,
            radius,
            child,
            ..
        } => {
            if !spacing_ok(*padding) || !spacing_ok(*radius) {
                return Err(DescriptionError::SpacingTooLarge);
            }
            validate(child, depth + 1, count, text)?;
        }
        Element::Text { text: value, .. } => {
            *text += value.encode_utf16().count();
            if *text > MAX_TEXT_UTF16 {
                return Err(DescriptionError::TooMuchText);
            }
        }
    }
    Ok(())
}

/// 文節ツリーの1文節。`chosen` は表示・確定に使われている選択肢。
#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub options: Vec<SegmentOption>,
    pub chosen: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SegmentOption {
    pub text: String,
    pub score: Option<f64>,
}

/// 文章Packetから文節ツリーの表示用データを作る。根は `Sequence` で、各要素は
/// `Choice`（選択肢は Text）または Text。選ばれている選択肢はスコアが最大のもの
/// （同点・未設定は先頭）とし、上流の選択と同じ規則で表示を決める。
pub fn segments_from_packet(packet: &Packet) -> Option<Vec<Segment>> {
    packet.validate().ok()?;
    let Candidate::Sequence { items } = &packet.root else {
        return None;
    };
    let mut segments = Vec::new();
    for item in items.iter().take(MAX_SEGMENTS) {
        let options: Vec<SegmentOption> = match item {
            Candidate::Text { text, .. } => vec![SegmentOption {
                text: text.clone(),
                score: None,
            }],
            Candidate::Choice { options } => options
                .iter()
                .take(MAX_SEGMENT_OPTIONS)
                .filter_map(|option| match &option.value {
                    Candidate::Text { text, .. } => Some(SegmentOption {
                        text: text.clone(),
                        score: option.score,
                    }),
                    _ => None,
                })
                .collect(),
            Candidate::Sequence { .. } => return None,
        };
        if options.is_empty()
            || options
                .iter()
                .any(|option| option.text.encode_utf16().count() > MAX_ITEM_UTF16)
        {
            return None;
        }
        let mut chosen = 0;
        for (index, option) in options.iter().enumerate() {
            if let (Some(score), Some(best)) = (option.score, options[chosen].score)
                && score > best
            {
                chosen = index;
            } else if option.score.is_some() && options[chosen].score.is_none() {
                chosen = index;
            }
        }
        segments.push(Segment { options, chosen });
    }
    Some(segments)
}

/// UIノードに渡す表示状態。
pub enum View<'a> {
    /// 変換後の候補一覧。選択位置は本体が管理する。
    Candidates {
        items: &'a [String],
        selected: usize,
        page_start: usize,
        page_end: usize,
        page: usize,
        pages: usize,
    },
    /// 入力中の文節ツリー。
    Segments(&'a [Segment]),
}

const BACKGROUND: Color = Color::rgb(0x1f, 0x1f, 0x22);
const BORDER: Color = Color::rgb(0x3a, 0x3a, 0x40);
const TEXT: Color = Color::rgb(0xf2, 0xf2, 0xf2);
const DIM: Color = Color::rgb(0x9a, 0x9a, 0xa2);
const SELECTED: Color = Color::rgb(0x2f, 0x6f, 0xdb);
const ALTERNATIVE: Color = Color::rgb(0x2a, 0x2a, 0x30);
const CONFIDENT: Color = Color::rgb(0x2f, 0x6f, 0xdb);
const UNSURE: Color = Color::rgb(0xd0, 0x72, 0x2a);
const DOUBTFUL: Color = Color::rgb(0x84, 0x52, 0xd0);

/// 組み込みUIノードの見せ方。UIの種類と表示状態から描画記述を作る。
pub fn describe(ui: ImeOutputUi, view: &View<'_>) -> Option<Description> {
    let content = match (ui, view) {
        (
            ImeOutputUi::VerticalList | ImeOutputUi::SegmentTree,
            View::Candidates {
                items,
                selected,
                page_start,
                page_end,
                page,
                pages,
            },
        ) => {
            let mut rows: Vec<Element> = items
                .get(*page_start..*page_end)?
                .iter()
                .enumerate()
                .map(|(offset, item)| {
                    candidate(
                        page_start + offset,
                        item,
                        page_start + offset == *selected,
                        6,
                    )
                })
                .collect();
            if *pages > 1 {
                rows.push(page_label(*page, *pages));
            }
            Element::Column {
                gap: 2,
                children: rows,
            }
        }
        (
            ImeOutputUi::HorizontalList,
            View::Candidates {
                items,
                selected,
                page_start,
                page_end,
                page,
                pages,
            },
        ) => {
            let mut cells: Vec<Element> = items
                .get(*page_start..*page_end)?
                .iter()
                .enumerate()
                .map(|(offset, item)| {
                    candidate(
                        page_start + offset,
                        item,
                        page_start + offset == *selected,
                        6,
                    )
                })
                .collect();
            if *pages > 1 {
                cells.push(page_label(*page, *pages));
            }
            Element::Row {
                gap: 4,
                align: Align::Center,
                children: cells,
            }
        }
        (ImeOutputUi::SegmentTree, View::Segments(segments)) if !segments.is_empty() => {
            segment_tree(segments)
        }
        _ => return None,
    };
    let description = Description {
        background: BACKGROUND,
        border: BORDER,
        content,
    };
    description.validate().ok()?;
    Some(description)
}

fn single_line(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect()
}

fn candidate(index: usize, item: &str, selected: bool, padding: u16) -> Element {
    Element::Panel {
        padding,
        background: selected.then_some(SELECTED),
        border: None,
        radius: 4,
        child: Box::new(Element::Row {
            gap: 6,
            align: Align::Center,
            children: vec![
                Element::Text {
                    text: ((index % 9) + 1).to_string(),
                    color: if selected { TEXT } else { DIM },
                    size: TextSize::Small,
                    bold: false,
                },
                Element::Text {
                    text: single_line(item),
                    color: TEXT,
                    size: TextSize::Normal,
                    bold: selected,
                },
            ],
        }),
    }
}

fn page_label(page: usize, pages: usize) -> Element {
    Element::Panel {
        padding: 4,
        background: None,
        border: None,
        radius: 0,
        child: Box::new(Element::Text {
            text: format!("{}/{}", page + 1, pages),
            color: DIM,
            size: TextSize::Small,
            bold: false,
        }),
    }
}

/// スコアの数値表示。整数に近ければ整数、そうでなければ小数1桁。
pub fn score_label(score: f64) -> String {
    if (score - score.round()).abs() < 0.05 {
        format!("{}", score.round() as i64)
    } else {
        format!("{score:.1}")
    }
}

/// 選ばれた選択肢の確からしさの段階。正のスコアの合計に占める割合で決める。
/// スコアがなければ判断しない（確かとして扱う）。
fn confidence_color(segment: &Segment) -> Color {
    let chosen = segment.options[segment.chosen].score;
    let total: f64 = segment
        .options
        .iter()
        .filter_map(|option| option.score)
        .filter(|score| *score > 0.0)
        .sum();
    match chosen {
        Some(score) if total > 0.0 && segment.options.len() > 1 => {
            let share = score.max(0.0) / total;
            if share >= 0.6 {
                CONFIDENT
            } else if share >= 0.4 {
                UNSURE
            } else {
                DOUBTFUL
            }
        }
        _ => CONFIDENT,
    }
}

fn segment_tree(segments: &[Segment]) -> Element {
    let columns = segments
        .iter()
        .map(|segment| {
            let chosen = &segment.options[segment.chosen];
            let mut children = vec![Element::Panel {
                padding: 5,
                background: Some(confidence_color(segment)),
                border: None,
                radius: 5,
                child: Box::new(Element::Text {
                    text: single_line(&chosen.text),
                    color: TEXT,
                    size: TextSize::Normal,
                    bold: true,
                }),
            }];
            if let Some(score) = chosen.score {
                children.push(small(score_label(score), DIM));
            }
            let alternatives = segment
                .options
                .iter()
                .enumerate()
                .filter(|(index, _)| *index != segment.chosen)
                .take(MAX_ALTERNATIVES);
            for (_, option) in alternatives {
                children.push(Element::Panel {
                    padding: 3,
                    background: Some(ALTERNATIVE),
                    border: None,
                    radius: 4,
                    child: Box::new(Element::Text {
                        text: single_line(&option.text),
                        color: DIM,
                        size: TextSize::Normal,
                        bold: false,
                    }),
                });
                if let Some(score) = option.score {
                    children.push(small(score_label(score), DIM));
                }
            }
            Element::Column { gap: 2, children }
        })
        .collect();
    Element::Row {
        gap: 6,
        align: Align::Start,
        children: columns,
    }
}

fn small(text: String, color: Color) -> Element {
    Element::Text {
        text,
        color,
        size: TextSize::Small,
        bold: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use diy_ime2_runtime::ChoiceOption;

    fn text(value: &str) -> Candidate {
        Candidate::Text {
            text: value.into(),
            meta: None,
        }
    }

    fn choice(options: &[(&str, Option<f64>)]) -> Candidate {
        Candidate::Choice {
            options: options
                .iter()
                .map(|(value, score)| ChoiceOption {
                    value: text(value),
                    score: *score,
                })
                .collect(),
        }
    }

    #[test]
    fn segments_follow_the_highest_score_and_keep_plain_text() {
        let packet = Packet::new(Candidate::Sequence {
            items: vec![
                choice(&[
                    ("この世", Some(29.0)),
                    ("このように", Some(41.0)),
                    ("来", Some(21.0)),
                ]),
                text("、"),
                choice(&[("中を", None), ("仲を", None)]),
            ],
        });
        let segments = segments_from_packet(&packet).unwrap();
        assert_eq!(segments.len(), 3);
        assert_eq!(segments[0].options[segments[0].chosen].text, "このように");
        assert_eq!(segments[1].options.len(), 1);
        assert_eq!(segments[2].chosen, 0);
    }

    #[test]
    fn non_sequence_roots_and_nested_sequences_are_not_segments() {
        assert!(segments_from_packet(&Packet::new(text("かな"))).is_none());
        let nested = Packet::new(Candidate::Sequence {
            items: vec![Candidate::Sequence { items: vec![] }],
        });
        assert!(segments_from_packet(&nested).is_none());
        let empty_choice = Packet::new(Candidate::Sequence {
            items: vec![Candidate::Choice { options: vec![] }],
        });
        assert!(segments_from_packet(&empty_choice).is_none());
    }

    #[test]
    fn every_built_in_ui_describes_candidates_within_limits() {
        let items: Vec<String> = (0..12).map(|index| format!("候補{index}")).collect();
        let view = View::Candidates {
            items: &items,
            selected: 9,
            page_start: 8,
            page_end: 12,
            page: 1,
            pages: 2,
        };
        for ui in ImeOutputUi::ALL {
            let description = describe(ui, &view).unwrap();
            let json = serde_json::to_string(&description).unwrap();
            assert!(json.contains("候補9") && json.contains("2/2"), "{json}");
            let parsed: Description = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, description);
        }
        let vertical = describe(ImeOutputUi::VerticalList, &view).unwrap();
        let horizontal = describe(ImeOutputUi::HorizontalList, &view).unwrap();
        assert!(matches!(vertical.content, Element::Column { .. }));
        assert!(matches!(horizontal.content, Element::Row { .. }));
    }

    #[test]
    fn segment_tree_shows_chosen_alternatives_and_scores() {
        let segments = segments_from_packet(&Packet::new(Candidate::Sequence {
            items: vec![
                choice(&[
                    ("中を", Some(45.0)),
                    ("仲を", Some(38.0)),
                    ("なかを", Some(16.0)),
                ]),
                choice(&[("確率的に", Some(98.0)), ("確立的に", Some(2.0))]),
            ],
        }))
        .unwrap();
        let description = describe(ImeOutputUi::SegmentTree, &View::Segments(&segments)).unwrap();
        let json = serde_json::to_string(&description).unwrap();
        for expected in ["中を", "仲を", "なかを", "45", "98", "#2f6fdb", "#d0722a"] {
            assert!(json.contains(expected), "{expected} in {json}");
        }
        assert!(describe(ImeOutputUi::VerticalList, &View::Segments(&segments)).is_none());
        assert!(describe(ImeOutputUi::SegmentTree, &View::Segments(&[])).is_none());
    }

    #[test]
    fn segment_tree_limits_unscored_alternatives() {
        let packet = Packet::new(Candidate::Sequence {
            items: vec![choice(&[
                ("別候補A", None),
                ("別候補B", None),
                ("選択済み", Some(1.0)),
                ("別候補C", None),
                ("別候補D", None),
            ])],
        });
        let segments = segments_from_packet(&packet).unwrap();
        let description = describe(ImeOutputUi::SegmentTree, &View::Segments(&segments)).unwrap();
        let json = serde_json::to_string(&description).unwrap();
        for expected in ["選択済み", "別候補A", "別候補B", "別候補C"] {
            assert!(json.contains(expected));
        }
        assert!(!json.contains("別候補D"));
    }

    #[test]
    fn descriptions_beyond_the_limits_are_refused() {
        let deep = (0..MAX_DEPTH).fold(
            Element::Text {
                text: "x".into(),
                color: TEXT,
                size: TextSize::Normal,
                bold: false,
            },
            |child, _| Element::Column {
                gap: 0,
                children: vec![child],
            },
        );
        let description = |content| Description {
            background: BACKGROUND,
            border: BORDER,
            content,
        };
        assert_eq!(description(deep).validate(), Err(DescriptionError::TooDeep));
        let wide = Element::Row {
            gap: 0,
            align: Align::Start,
            children: vec![small("x".into(), DIM); MAX_ELEMENTS],
        };
        assert_eq!(
            description(wide).validate(),
            Err(DescriptionError::TooManyElements)
        );
        let spaced = Element::Row {
            gap: MAX_SPACING + 1,
            align: Align::Start,
            children: vec![],
        };
        assert_eq!(
            description(spaced).validate(),
            Err(DescriptionError::SpacingTooLarge)
        );
        let long = small("あ".repeat(MAX_TEXT_UTF16 + 1), DIM);
        assert_eq!(
            description(long).validate(),
            Err(DescriptionError::TooMuchText)
        );
        assert!(serde_json::from_str::<Color>("\"red\"").is_err());
        assert!(
            serde_json::from_str::<Element>(
                r##"{"type":"text","text":"x","color":"#ffffff","script":"x"}"##
            )
            .is_err()
        );
    }
}
