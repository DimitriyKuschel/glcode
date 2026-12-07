//! On-disk text encoding and line-ending detection.
//!
//! The editor works on UTF-8 text internally. Files are decoded on open and re-encoded on save,
//! so a UTF-8 file with a BOM or a UTF-16 file (with BOM) round-trips byte-for-byte. Bytes that
//! are not valid in any supported encoding are never silently replaced: such a document is
//! opened read-only (see [`DecodedText::lossy`]) so a save cannot overwrite the original bytes
//! with U+FFFD replacement characters.

use serde::{Deserialize, Serialize};

/// Encoding a document was read with and will be written back with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TextEncoding {
    /// UTF-8 without a byte order mark.
    #[default]
    Utf8,
    /// UTF-8 with a leading `EF BB BF` byte order mark.
    Utf8Bom,
    /// UTF-16 little endian with a `FF FE` byte order mark.
    Utf16Le,
    /// UTF-16 big endian with a `FE FF` byte order mark.
    Utf16Be,
}

impl TextEncoding {
    /// Short label for the status bar.
    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf8Bom => "UTF-8 BOM",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
        }
    }
}

/// Dominant line terminator of a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LineEnding {
    #[default]
    Lf,
    CrLf,
}

impl LineEnding {
    /// The terminator as a string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::CrLf => "\r\n",
        }
    }

    /// Short label for the status bar.
    pub fn label(self) -> &'static str {
        match self {
            Self::Lf => "LF",
            Self::CrLf => "CRLF",
        }
    }

    /// Detects the majority line ending of `text` (LF when there are no line breaks).
    pub fn detect(text: &str) -> Self {
        let bytes = text.as_bytes();
        let mut crlf = 0usize;
        let mut lf = 0usize;
        for (i, b) in bytes.iter().enumerate() {
            if *b == b'\n' {
                if i > 0 && bytes[i - 1] == b'\r' {
                    crlf += 1;
                } else {
                    lf += 1;
                }
            }
        }
        if crlf > lf {
            Self::CrLf
        } else {
            Self::Lf
        }
    }
}

/// Result of decoding a file's bytes.
#[derive(Debug, Clone)]
pub struct DecodedText {
    pub text: String,
    pub encoding: TextEncoding,
    /// `true` when some bytes were invalid and had to be replaced with U+FFFD.
    pub lossy: bool,
}

/// Decodes file bytes, honouring UTF-8 and UTF-16 byte order marks.
pub fn decode_text(bytes: &[u8]) -> DecodedText {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return decode_utf8(rest, TextEncoding::Utf8Bom);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16(rest, TextEncoding::Utf16Le);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16(rest, TextEncoding::Utf16Be);
    }
    decode_utf8(bytes, TextEncoding::Utf8)
}

fn decode_utf8(bytes: &[u8], encoding: TextEncoding) -> DecodedText {
    match std::str::from_utf8(bytes) {
        Ok(s) => DecodedText {
            text: s.to_string(),
            encoding,
            lossy: false,
        },
        Err(_) => DecodedText {
            text: String::from_utf8_lossy(bytes).into_owned(),
            encoding,
            lossy: true,
        },
    }
}

fn decode_utf16(bytes: &[u8], encoding: TextEncoding) -> DecodedText {
    let mut lossy = !bytes.len().is_multiple_of(2);
    let units = bytes.chunks_exact(2).map(|c| match encoding {
        TextEncoding::Utf16Be => u16::from_be_bytes([c[0], c[1]]),
        _ => u16::from_le_bytes([c[0], c[1]]),
    });
    let mut text = String::with_capacity(bytes.len() / 2);
    for r in char::decode_utf16(units) {
        match r {
            Ok(c) => text.push(c),
            Err(_) => {
                lossy = true;
                text.push(char::REPLACEMENT_CHARACTER);
            }
        }
    }
    DecodedText {
        text,
        encoding,
        lossy,
    }
}

/// Encodes UTF-8 `text` back into the bytes of `encoding` (including its BOM).
pub fn encode_text(text: &str, encoding: TextEncoding) -> Vec<u8> {
    match encoding {
        TextEncoding::Utf8 => text.as_bytes().to_vec(),
        TextEncoding::Utf8Bom => {
            let mut out = Vec::with_capacity(text.len() + 3);
            out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            out.extend_from_slice(text.as_bytes());
            out
        }
        TextEncoding::Utf16Le | TextEncoding::Utf16Be => {
            let be = encoding == TextEncoding::Utf16Be;
            let mut out = Vec::with_capacity(text.len() * 2 + 2);
            out.extend_from_slice(if be { &[0xFE, 0xFF] } else { &[0xFF, 0xFE] });
            for unit in text.encode_utf16() {
                out.extend_from_slice(&if be {
                    unit.to_be_bytes()
                } else {
                    unit.to_le_bytes()
                });
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_boms_and_flags_invalid_bytes() {
        for (bytes, enc) in [
            (
                b"plain \xd0\xbf\xd1\x80\xd0\xb8".to_vec(),
                TextEncoding::Utf8,
            ),
            (b"\xEF\xBB\xBFwith bom".to_vec(), TextEncoding::Utf8Bom),
            (
                encode_text("utf16 текст 😀", TextEncoding::Utf16Le),
                TextEncoding::Utf16Le,
            ),
            (
                encode_text("utf16 текст 😀", TextEncoding::Utf16Be),
                TextEncoding::Utf16Be,
            ),
        ] {
            let d = decode_text(&bytes);
            assert_eq!(d.encoding, enc);
            assert!(!d.lossy);
            assert!(!d.text.starts_with('\u{feff}'));
            assert_eq!(encode_text(&d.text, d.encoding), bytes);
        }
        // Windows-1251 "привет" is not valid UTF-8.
        let d = decode_text(b"\xef\xf0\xe8\xe2\xe5\xf2");
        assert!(d.lossy);
    }

    #[test]
    fn detects_line_endings() {
        assert_eq!(LineEnding::detect("a\nb\n"), LineEnding::Lf);
        assert_eq!(LineEnding::detect("a\r\nb\r\nc\n"), LineEnding::CrLf);
        assert_eq!(LineEnding::detect("single line"), LineEnding::Lf);
    }
}
