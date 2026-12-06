//! 親（実行Host）と推論Workerの枠付き通信。
//!
//! 1つの枠は「4バイトのリトルエンディアン長さ＋UTF-8のJSON」。長さの上限を超える枠、
//! 未知の項目は拒否する。1つの要求に1つの応答を返す。

use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize};

/// 1つの枠の上限。プロンプトと候補は短い文字列なので十分に小さくする。
pub const MAX_FRAME_BYTES: usize = 256 * 1024;
/// 1回の要求で扱う文字列の上限（UTF-8バイト）。
pub const MAX_TEXT_BYTES: usize = 16 * 1024;
/// 生成できるトークン数の上限。
pub const MAX_GENERATE_TOKENS: u32 = 256;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "method",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Request {
    /// 下書きの検証。`prompt` の直後に `candidate` が続くとして、候補の各トークンを評価する。
    Verify { prompt: String, candidate: String },
    /// `prompt`＋`prefix` の続きを貪欲法で生成する。
    Generate {
        prompt: String,
        #[serde(default)]
        prefix: String,
        max_tokens: u32,
    },
}

impl Request {
    pub fn validate(&self) -> Result<(), ErrorCode> {
        let (texts, max_tokens) = match self {
            Self::Verify { prompt, candidate } => ([prompt, candidate], 1),
            Self::Generate {
                prompt,
                prefix,
                max_tokens,
            } => ([prompt, prefix], *max_tokens),
        };
        if texts.iter().any(|text| text.len() > MAX_TEXT_BYTES) {
            return Err(ErrorCode::TooLarge);
        }
        if max_tokens == 0 || max_tokens > MAX_GENERATE_TOKENS {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(())
    }
}

/// 候補の1トークンの評価。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TokenCheck {
    /// 候補のトークンの文字列（UTF-8の途中で切れる場合は置換文字を含む）。
    pub piece: String,
    /// そのトークンの対数確率（自然対数）。
    pub logprob: f32,
    /// モデルが最も確からしいとしたトークンと一致したか。
    pub matched: bool,
    /// 一致しなかった場合に、モデルが最も確からしいとしたトークンの文字列。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "result",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Response {
    Verify {
        tokens: Vec<TokenCheck>,
        /// 最初に一致しなかった候補トークンの位置。すべて一致すれば None。
        first_mismatch: Option<usize>,
        /// 候補の直後で終端トークンが来る対数確率（候補が出力として完結しているかの目安）。
        end_logprob: f32,
    },
    Generate {
        text: String,
        tokens: u32,
        /// 終端トークンで止まったか（false なら上限で止まった）。
        ended: bool,
    },
    Error {
        code: ErrorCode,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ErrorCode {
    InvalidRequest,
    TooLarge,
    /// 文脈長を超える。
    ContextExceeded,
    /// 推論エンジンが失敗した。
    InferenceFailed,
}

pub fn read_frame(reader: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut length = [0; 4];
    match reader.read_exact(&mut length) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let length = u32::from_le_bytes(length) as usize;
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame length"));
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    Ok(Some(body))
}

pub fn write_frame(writer: &mut impl Write, body: &[u8]) -> io::Result<()> {
    if body.is_empty() || body.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame length"));
    }
    writer.write_all(&(body.len() as u32).to_le_bytes())?;
    writer.write_all(body)?;
    writer.flush()
}

pub fn parse_request(body: &[u8]) -> Result<Request, ErrorCode> {
    let request: Request = serde_json::from_slice(body).map_err(|_| ErrorCode::InvalidRequest)?;
    request.validate()?;
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_and_reject_bad_lengths() {
        let mut buffer = Vec::new();
        write_frame(
            &mut buffer,
            br#"{"method":"verify","prompt":"p","candidate":"c"}"#,
        )
        .unwrap();
        let mut reader = buffer.as_slice();
        let body = read_frame(&mut reader).unwrap().unwrap();
        assert_eq!(
            parse_request(&body).unwrap(),
            Request::Verify {
                prompt: "p".into(),
                candidate: "c".into()
            }
        );
        assert!(read_frame(&mut reader).unwrap().is_none());
        let huge = ((MAX_FRAME_BYTES + 1) as u32).to_le_bytes();
        assert!(read_frame(&mut huge.as_slice()).is_err());
        assert!(read_frame(&mut [0u8, 0, 0, 0].as_slice()).is_err());
        assert!(write_frame(&mut Vec::new(), &[]).is_err());
    }

    #[test]
    fn requests_are_strict_and_bounded() {
        assert_eq!(
            parse_request(br#"{"method":"verify","prompt":"p","candidate":"c","x":1}"#),
            Err(ErrorCode::InvalidRequest)
        );
        assert_eq!(
            parse_request(br#"{"method":"shell","command":"x"}"#),
            Err(ErrorCode::InvalidRequest)
        );
        assert_eq!(
            parse_request(br#"{"method":"generate","prompt":"p","maxTokens":0}"#),
            Err(ErrorCode::InvalidRequest)
        );
        assert_eq!(
            parse_request(br#"{"method":"generate","prompt":"p","maxTokens":257}"#),
            Err(ErrorCode::InvalidRequest)
        );
        let long = format!(
            r#"{{"method":"verify","prompt":"{}","candidate":""}}"#,
            "a".repeat(MAX_TEXT_BYTES + 1)
        );
        assert_eq!(parse_request(long.as_bytes()), Err(ErrorCode::TooLarge));
        assert!(parse_request(br#"{"method":"generate","prompt":"p","maxTokens":8}"#).is_ok());
    }

    #[test]
    fn responses_serialize_with_stable_names() {
        let json = serde_json::to_string(&Response::Verify {
            tokens: vec![TokenCheck {
                piece: "今".into(),
                logprob: -0.5,
                matched: false,
                expected: Some("京".into()),
            }],
            first_mismatch: Some(0),
            end_logprob: -3.0,
        })
        .unwrap();
        assert!(json.contains(r#""result":"verify""#) && json.contains(r#""firstMismatch":0"#));
        let error = serde_json::to_string(&Response::Error {
            code: ErrorCode::ContextExceeded,
        })
        .unwrap();
        assert_eq!(error, r#"{"result":"error","code":"contextExceeded"}"#);
    }
}
