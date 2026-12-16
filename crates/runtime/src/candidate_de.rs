//! [`Candidate`] を中間表現に写さずに JSON から直接読みます。
//!
//! 内部タグ付き列挙型の派生実装は、タグを探すために要素全体を一度汎用の中間表現へ
//! 写し、入れ子の段ごとにそれを繰り返します。ここでは各フィールドを型どおりに直接
//! 読み、受理・拒否する入力と得られる値は派生実装と同じに保ちます。

use std::fmt;

use serde::de::{self, Deserialize, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use crate::{Candidate, ChoiceOption, Packet, TextMeta};

/// 候補の種類を表すタグ。
enum Kind {
    Text,
    Sequence,
    Choice,
}

const KINDS: &[&str] = &["text", "sequence", "choice"];

struct KindVisitor;

impl Visitor<'_> for KindVisitor {
    type Value = Kind;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("variant identifier")
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Kind, E> {
        match value {
            0 => Ok(Kind::Text),
            1 => Ok(Kind::Sequence),
            2 => Ok(Kind::Choice),
            _ => Err(E::invalid_value(
                de::Unexpected::Unsigned(value),
                &"variant index 0 <= i < 3",
            )),
        }
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Kind, E> {
        match value {
            "text" => Ok(Kind::Text),
            "sequence" => Ok(Kind::Sequence),
            "choice" => Ok(Kind::Choice),
            other => Err(E::unknown_variant(other, KINDS)),
        }
    }

    fn visit_bytes<E: de::Error>(self, value: &[u8]) -> Result<Kind, E> {
        match value {
            b"text" => Ok(Kind::Text),
            b"sequence" => Ok(Kind::Sequence),
            b"choice" => Ok(Kind::Choice),
            other => Err(E::unknown_variant(&String::from_utf8_lossy(other), KINDS)),
        }
    }
}

/// タグの読み方。
///
/// 派生実装では、入れ子の候補は親が写した中間表現から読まれるため、タグに
/// 種類の番号（0〜2）も使えました。最上位の候補は JSON から直接読まれるので
/// 文字列だけでした。直接読む場合もこの違いをそのまま保ちます。
#[derive(Clone, Copy)]
struct KindSeed {
    nested: bool,
}

impl<'de> de::DeserializeSeed<'de> for KindSeed {
    type Value = Kind;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Kind, D::Error> {
        if self.nested {
            deserializer.deserialize_any(KindVisitor)
        } else {
            deserializer.deserialize_identifier(KindVisitor)
        }
    }
}

enum Key {
    Type,
    Text,
    Meta,
    Items,
    Options,
}

const ALL_FIELDS: &[&str] = &["type", "text", "meta", "items", "options"];

impl<'de> Deserialize<'de> for Key {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyVisitor;
        impl Visitor<'_> for KeyVisitor {
            type Value = Key;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("field identifier")
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Key, E> {
                match value {
                    "type" => Ok(Key::Type),
                    "text" => Ok(Key::Text),
                    "meta" => Ok(Key::Meta),
                    "items" => Ok(Key::Items),
                    "options" => Ok(Key::Options),
                    other => Err(E::unknown_field(other, ALL_FIELDS)),
                }
            }
        }
        deserializer.deserialize_identifier(KeyVisitor)
    }
}

/// 省略は許可し、明示的な null は拒否する値。
struct NonNull<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for NonNull<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match crate::json::optional_non_null(deserializer)? {
            Some(value) => Ok(Self(value)),
            None => Err(de::Error::custom(
                "explicit null is not allowed; omit the field",
            )),
        }
    }
}

/// 入れ子の候補。
struct Nested(Candidate);

impl<'de> Deserialize<'de> for Nested {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer
            .deserialize_any(CandidateVisitor { nested: true })
            .map(Self)
    }
}

/// 入れ子の候補を持つ選択肢。形は [`ChoiceOption`] の派生実装と同じです。
struct NestedOption(ChoiceOption);

impl<'de> Deserialize<'de> for NestedOption {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        const FIELDS: &[&str] = &["value", "score"];
        enum Field {
            Value,
            Score,
        }
        impl<'de> Deserialize<'de> for Field {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct FieldVisitor;
                impl Visitor<'_> for FieldVisitor {
                    type Value = Field;
                    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                        formatter.write_str("field identifier")
                    }
                    fn visit_str<E: de::Error>(self, value: &str) -> Result<Field, E> {
                        match value {
                            "value" => Ok(Field::Value),
                            "score" => Ok(Field::Score),
                            other => Err(E::unknown_field(other, FIELDS)),
                        }
                    }
                }
                deserializer.deserialize_identifier(FieldVisitor)
            }
        }
        struct OptionVisitor;
        impl<'de> Visitor<'de> for OptionVisitor {
            type Value = NestedOption;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("struct ChoiceOption")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<NestedOption, A::Error> {
                let mut value = None;
                let mut score = None;
                while let Some(key) = map.next_key::<Field>()? {
                    match key {
                        Field::Value => set(&mut value, map.next_value::<Nested>()?.0, "value")?,
                        Field::Score => {
                            set(&mut score, map.next_value::<NonNull<f64>>()?.0, "score")?
                        }
                    }
                }
                let value = value.ok_or_else(|| de::Error::missing_field("value"))?;
                Ok(NestedOption(ChoiceOption { value, score }))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<NestedOption, A::Error> {
                let value = seq.next_element::<Nested>()?.ok_or_else(|| {
                    de::Error::invalid_length(0, &"struct ChoiceOption with 2 elements")
                })?;
                let score = seq.next_element::<NonNull<f64>>()?.map(|score| score.0);
                Ok(NestedOption(ChoiceOption {
                    value: value.0,
                    score,
                }))
            }
        }
        deserializer.deserialize_struct("ChoiceOption", FIELDS, OptionVisitor)
    }
}

fn set<T, E: de::Error>(slot: &mut Option<T>, value: T, name: &'static str) -> Result<(), E> {
    if slot.is_some() {
        return Err(E::duplicate_field(name));
    }
    *slot = Some(value);
    Ok(())
}

fn unwrap_all<T, U>(items: Vec<T>, unwrap: impl FnMut(T) -> U) -> Vec<U> {
    items.into_iter().map(unwrap).collect()
}

const TEXT_FIELDS: &[&str] = &["text", "meta"];
const SEQUENCE_FIELDS: &[&str] = &["items"];
const CHOICE_FIELDS: &[&str] = &["options"];

struct CandidateVisitor {
    nested: bool,
}

impl<'de> Visitor<'de> for CandidateVisitor {
    type Value = Candidate;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("internally tagged enum Candidate")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Candidate, A::Error> {
        let seed = KindSeed {
            nested: self.nested,
        };
        let mut kind = None;
        let mut text = None;
        let mut meta = None;
        let mut items = None;
        let mut options = None;
        while let Some(key) = map.next_key::<Key>()? {
            match key {
                Key::Type => set(&mut kind, map.next_value_seed(seed)?, "type")?,
                Key::Text => set(&mut text, map.next_value::<String>()?, "text")?,
                Key::Meta => set(&mut meta, map.next_value::<NonNull<TextMeta>>()?.0, "meta")?,
                Key::Items => set(&mut items, map.next_value::<Vec<Nested>>()?, "items")?,
                Key::Options => set(
                    &mut options,
                    map.next_value::<Vec<NestedOption>>()?,
                    "options",
                )?,
            }
        }
        // 他の種類のフィールドは、派生実装と同じく未知のフィールドとして拒否します。
        let unknown = |name, expected| Err(de::Error::unknown_field(name, expected));
        match kind.ok_or_else(|| de::Error::missing_field("type"))? {
            Kind::Text => {
                if items.is_some() {
                    return unknown("items", TEXT_FIELDS);
                }
                if options.is_some() {
                    return unknown("options", TEXT_FIELDS);
                }
                let text = text.ok_or_else(|| de::Error::missing_field("text"))?;
                Ok(Candidate::Text { text, meta })
            }
            Kind::Sequence => {
                if text.is_some() {
                    return unknown("text", SEQUENCE_FIELDS);
                }
                if meta.is_some() {
                    return unknown("meta", SEQUENCE_FIELDS);
                }
                if options.is_some() {
                    return unknown("options", SEQUENCE_FIELDS);
                }
                let items = items.ok_or_else(|| de::Error::missing_field("items"))?;
                Ok(Candidate::Sequence {
                    items: unwrap_all(items, |item| item.0),
                })
            }
            Kind::Choice => {
                if text.is_some() {
                    return unknown("text", CHOICE_FIELDS);
                }
                if meta.is_some() {
                    return unknown("meta", CHOICE_FIELDS);
                }
                if items.is_some() {
                    return unknown("items", CHOICE_FIELDS);
                }
                let options = options.ok_or_else(|| de::Error::missing_field("options"))?;
                Ok(Candidate::Choice {
                    options: unwrap_all(options, |option| option.0),
                })
            }
        }
    }

    /// 派生実装と同じく、先頭要素をタグ、残りを各種類のフィールドの並びとして読みます。
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Candidate, A::Error> {
        let seed = KindSeed {
            nested: self.nested,
        };
        let kind = seq
            .next_element_seed(seed)?
            .ok_or_else(|| de::Error::missing_field("type"))?;
        match kind {
            Kind::Text => {
                let text = seq.next_element::<String>()?.ok_or_else(|| {
                    de::Error::invalid_length(0, &"struct variant Candidate::Text with 2 elements")
                })?;
                let meta = seq.next_element::<NonNull<TextMeta>>()?.map(|meta| meta.0);
                let count = if meta.is_some() { 2 } else { 1 };
                finish(seq, Candidate::Text { text, meta }, count)
            }
            Kind::Sequence => {
                let items = seq.next_element::<Vec<Nested>>()?.ok_or_else(|| {
                    de::Error::invalid_length(
                        0,
                        &"struct variant Candidate::Sequence with 1 element",
                    )
                })?;
                let items = unwrap_all(items, |item| item.0);
                finish(seq, Candidate::Sequence { items }, 1)
            }
            Kind::Choice => {
                let options = seq.next_element::<Vec<NestedOption>>()?.ok_or_else(|| {
                    de::Error::invalid_length(0, &"struct variant Candidate::Choice with 1 element")
                })?;
                let options = unwrap_all(options, |option| option.0);
                finish(seq, Candidate::Choice { options }, 1)
            }
        }
    }
}

/// 余分な要素があれば、派生実装と同じく要素数の誤りとして拒否します。
fn finish<'de, A: SeqAccess<'de>>(
    mut seq: A,
    candidate: Candidate,
    count: usize,
) -> Result<Candidate, A::Error> {
    let mut extra = 0;
    while seq.next_element::<IgnoredAny>()?.is_some() {
        extra += 1;
    }
    if extra > 0 {
        return Err(de::Error::invalid_length(
            count + extra,
            &format!("{count} elements in sequence").as_str(),
        ));
    }
    Ok(candidate)
}

impl<'de> Deserialize<'de> for Candidate {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(CandidateVisitor { nested: false })
    }
}

/// 内部タグ付きの値の中にある [`Packet`]。
///
/// 派生実装では、そうした Packet は外側の値ごと中間表現に写されてから読まれ、
/// 最上位の候補もタグに種類の番号を使えました。JSON から直接読む場合も同じ
/// 受理範囲になるよう、最上位の候補を入れ子の候補と同じに読みます。
/// ゲストの入力値を読むためのもので、それ以外では [`Packet`] を使います。
#[doc(hidden)]
pub struct PacketInTaggedValue(pub Packet);

impl<'de> Deserialize<'de> for PacketInTaggedValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        const FIELDS: &[&str] = &["version", "root"];
        enum Field {
            Version,
            Root,
        }
        impl<'de> Deserialize<'de> for Field {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct FieldVisitor;
                impl Visitor<'_> for FieldVisitor {
                    type Value = Field;
                    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                        formatter.write_str("field identifier")
                    }
                    fn visit_str<E: de::Error>(self, value: &str) -> Result<Field, E> {
                        match value {
                            "version" => Ok(Field::Version),
                            "root" => Ok(Field::Root),
                            other => Err(E::unknown_field(other, FIELDS)),
                        }
                    }
                }
                deserializer.deserialize_identifier(FieldVisitor)
            }
        }
        struct PacketVisitor;
        impl<'de> Visitor<'de> for PacketVisitor {
            type Value = PacketInTaggedValue;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("struct Packet")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<PacketInTaggedValue, A::Error> {
                let mut version = None;
                let mut root = None;
                while let Some(key) = map.next_key::<Field>()? {
                    match key {
                        Field::Version => set(&mut version, map.next_value::<u32>()?, "version")?,
                        Field::Root => set(&mut root, map.next_value::<Nested>()?.0, "root")?,
                    }
                }
                let version = version.ok_or_else(|| de::Error::missing_field("version"))?;
                let root = root.ok_or_else(|| de::Error::missing_field("root"))?;
                Ok(PacketInTaggedValue(Packet { version, root }))
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<PacketInTaggedValue, A::Error> {
                let version = seq.next_element::<u32>()?.ok_or_else(|| {
                    de::Error::invalid_length(0, &"struct Packet with 2 elements")
                })?;
                let root = seq.next_element::<Nested>()?.ok_or_else(|| {
                    de::Error::invalid_length(1, &"struct Packet with 2 elements")
                })?;
                Ok(PacketInTaggedValue(Packet {
                    version,
                    root: root.0,
                }))
            }
        }
        deserializer.deserialize_struct("Packet", FIELDS, PacketVisitor)
    }
}

#[cfg(test)]
#[path = "candidate_de_tests.rs"]
mod tests;
