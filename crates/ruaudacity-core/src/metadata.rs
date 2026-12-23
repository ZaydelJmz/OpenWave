//! Track metadata (title/artist/…) and its serialization for the export
//! formats in [`crate::encode`]: Vorbis comments (FLAC / Ogg Vorbis) and
//! ID3v2.3 (MP3).
//!
//! Field mapping:
//!
//! | Field          | Vorbis comment | ID3v2.3 frame |
//! |----------------|----------------|---------------|
//! | `title`        | `TITLE`        | `TIT2`        |
//! | `artist`       | `ARTIST`       | `TPE1`        |
//! | `album`        | `ALBUM`        | `TALB`        |
//! | `track_number` | `TRACKNUMBER`  | `TRCK`        |
//! | `year`         | `DATE`         | `TYER`        |
//! | `genre`        | `GENRE`        | `TCON`        |
//! | `comments`     | `COMMENT`      | `COMM`        |

use serde::{Deserialize, Serialize};

/// Vendor string written into Vorbis comment blocks/headers.
pub const VORBIS_VENDOR: &str = "ruAudacity";

/// User-editable track metadata. Every field is optional; empty strings are
/// treated as absent when serializing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Metadata {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub track_number: Option<u32>,
    pub year: Option<u32>,
    pub genre: Option<String>,
    pub comments: Option<String>,
}

fn present(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

impl Metadata {
    /// True when no field carries a value (empty strings count as absent).
    pub fn is_empty(&self) -> bool {
        self.vorbis_pairs().is_empty()
    }

    /// Vorbis comment key/value pairs, in a stable order, skipping absent
    /// fields. Keys are the conventional upper-case field names.
    pub fn vorbis_pairs(&self) -> Vec<(String, String)> {
        let mut pairs: Vec<(String, String)> = Vec::new();
        let mut push = |key: &str, value: Option<String>| {
            if let Some(value) = value {
                pairs.push((key.to_string(), value));
            }
        };
        push("TITLE", present(&self.title).map(str::to_string));
        push("ARTIST", present(&self.artist).map(str::to_string));
        push("ALBUM", present(&self.album).map(str::to_string));
        push(
            "TRACKNUMBER",
            self.track_number.filter(|n| *n > 0).map(|n| n.to_string()),
        );
        push("DATE", self.year.filter(|y| *y > 0).map(|y| y.to_string()));
        push("GENRE", present(&self.genre).map(str::to_string));
        push("COMMENT", present(&self.comments).map(str::to_string));
        pairs
    }

    /// Build metadata from Vorbis comment pairs (keys matched
    /// case-insensitively; unknown keys are ignored). `DESCRIPTION` is
    /// accepted as an alias for `COMMENT`, and `DATE` values such as
    /// `2026-12-23` contribute their leading year.
    pub fn from_vorbis_pairs(pairs: &[(String, String)]) -> Self {
        let mut meta = Metadata::default();
        for (key, value) in pairs {
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            match key.to_ascii_uppercase().as_str() {
                "TITLE" => meta.title = Some(value.to_string()),
                "ARTIST" => meta.artist = Some(value.to_string()),
                "ALBUM" => meta.album = Some(value.to_string()),
                "TRACKNUMBER" => {
                    // Accept "3" and "3/12".
                    let head = value.split('/').next().unwrap_or(value).trim();
                    meta.track_number = head.parse().ok();
                }
                "DATE" | "YEAR" => {
                    let digits: String = value.chars().take_while(|c| c.is_ascii_digit()).collect();
                    meta.year = digits.get(..4).and_then(|y| y.parse().ok());
                }
                "GENRE" => meta.genre = Some(value.to_string()),
                "COMMENT" | "DESCRIPTION" => meta.comments = Some(value.to_string()),
                _ => {}
            }
        }
        meta
    }

    /// The payload of a FLAC `VORBIS_COMMENT` metadata block (block type 4):
    /// little-endian vendor length + vendor, comment count, then each
    /// `KEY=value` string length-prefixed. This is the same body an Ogg
    /// Vorbis comment header carries after its `\x03vorbis` prefix and
    /// before its framing bit.
    pub fn vorbis_comment_block(&self) -> Vec<u8> {
        let pairs = self.vorbis_pairs();
        let mut out = Vec::new();
        out.extend_from_slice(&(VORBIS_VENDOR.len() as u32).to_le_bytes());
        out.extend_from_slice(VORBIS_VENDOR.as_bytes());
        out.extend_from_slice(&(pairs.len() as u32).to_le_bytes());
        for (key, value) in &pairs {
            let entry = format!("{key}={value}");
            out.extend_from_slice(&(entry.len() as u32).to_le_bytes());
            out.extend_from_slice(entry.as_bytes());
        }
        out
    }

    /// A complete ID3v2.3 tag (`ID3` header + frames), or an empty vector
    /// when there is nothing to write, so callers can unconditionally
    /// prepend the result to an MP3 stream.
    ///
    /// Text frames use encoding byte 3 (UTF-8). Strictly that encoding was
    /// introduced in ID3v2.4, but it is what current players and taggers
    /// (including symphonia's reader) expect in practice, and it avoids the
    /// UTF-16 BOM dance for non-ASCII titles.
    pub fn to_id3v23(&self) -> Vec<u8> {
        let mut frames = Vec::new();
        let mut text_frame = |id: &[u8; 4], value: Option<String>| {
            if let Some(value) = value {
                let mut body = Vec::with_capacity(value.len() + 1);
                body.push(3); // UTF-8
                body.extend_from_slice(value.as_bytes());
                write_id3_frame(&mut frames, id, &body);
            }
        };
        text_frame(b"TIT2", present(&self.title).map(str::to_string));
        text_frame(b"TPE1", present(&self.artist).map(str::to_string));
        text_frame(b"TALB", present(&self.album).map(str::to_string));
        text_frame(
            b"TRCK",
            self.track_number.filter(|n| *n > 0).map(|n| n.to_string()),
        );
        text_frame(b"TYER", self.year.filter(|y| *y > 0).map(|y| y.to_string()));
        text_frame(b"TCON", present(&self.genre).map(str::to_string));
        if let Some(comment) = present(&self.comments) {
            // COMM: encoding, language, empty short description, text.
            let mut body = Vec::with_capacity(comment.len() + 5);
            body.push(3); // UTF-8
            body.extend_from_slice(b"eng");
            body.push(0); // terminator of the empty description
            body.extend_from_slice(comment.as_bytes());
            write_id3_frame(&mut frames, b"COMM", &body);
        }
        if frames.is_empty() {
            return Vec::new();
        }
        let mut tag = Vec::with_capacity(frames.len() + 10);
        tag.extend_from_slice(b"ID3");
        tag.extend_from_slice(&[3, 0]); // version 2.3.0
        tag.push(0); // flags: no unsynchronisation, no extended header
                     // Tag size as a synchsafe integer (7 bits per byte).
        let size = frames.len() as u32;
        tag.extend_from_slice(&[
            ((size >> 21) & 0x7f) as u8,
            ((size >> 14) & 0x7f) as u8,
            ((size >> 7) & 0x7f) as u8,
            (size & 0x7f) as u8,
        ]);
        tag.extend_from_slice(&frames);
        tag
    }
}

fn write_id3_frame(out: &mut Vec<u8>, id: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(id);
    // ID3v2.3 frame sizes are plain big-endian u32 (synchsafe came in 2.4).
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&[0, 0]); // frame flags
    out.extend_from_slice(body);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Metadata {
        Metadata {
            title: Some("Sine Test".to_string()),
            artist: Some("ruAudacity".to_string()),
            album: Some("Unit Tests".to_string()),
            track_number: Some(3),
            year: Some(2026),
            genre: Some("Electronic".to_string()),
            comments: Some("generated".to_string()),
        }
    }

    #[test]
    fn metadata_vorbis_pairs_correct() {
        let pairs = sample().vorbis_pairs();
        assert_eq!(
            pairs,
            vec![
                ("TITLE".to_string(), "Sine Test".to_string()),
                ("ARTIST".to_string(), "ruAudacity".to_string()),
                ("ALBUM".to_string(), "Unit Tests".to_string()),
                ("TRACKNUMBER".to_string(), "3".to_string()),
                ("DATE".to_string(), "2026".to_string()),
                ("GENRE".to_string(), "Electronic".to_string()),
                ("COMMENT".to_string(), "generated".to_string()),
            ]
        );
        // Round-trip through the parser.
        assert_eq!(Metadata::from_vorbis_pairs(&pairs), sample());
        // Empty / whitespace-only fields are skipped.
        let sparse = Metadata {
            title: Some("  ".to_string()),
            ..Default::default()
        };
        assert!(sparse.is_empty());
        assert!(sparse.vorbis_pairs().is_empty());
    }

    #[test]
    fn metadata_id3v23_contains_title_and_frames() {
        let tag = sample().to_id3v23();
        assert_eq!(&tag[0..3], b"ID3");
        assert_eq!(&tag[3..5], &[3, 0]);
        // Synchsafe size must match the frame payload length.
        let size = ((tag[6] as usize) << 21)
            | ((tag[7] as usize) << 14)
            | ((tag[8] as usize) << 7)
            | tag[9] as usize;
        assert_eq!(size, tag.len() - 10);
        let text = String::from_utf8_lossy(&tag);
        for needle in [
            "TIT2",
            "Sine Test",
            "TPE1",
            "TALB",
            "Unit Tests",
            "TRCK",
            "TYER",
            "2026",
            "TCON",
            "Electronic",
            "COMM",
            "generated",
        ] {
            assert!(text.contains(needle), "ID3 tag missing {needle}");
        }
        // Nothing to write -> no tag at all.
        assert!(Metadata::default().to_id3v23().is_empty());
    }

    #[test]
    fn metadata_vorbis_comment_block_layout() {
        let block = sample().vorbis_comment_block();
        let vendor_len = u32::from_le_bytes(block[0..4].try_into().unwrap()) as usize;
        assert_eq!(&block[4..4 + vendor_len], VORBIS_VENDOR.as_bytes());
        let count_at = 4 + vendor_len;
        let count = u32::from_le_bytes(block[count_at..count_at + 4].try_into().unwrap());
        assert_eq!(count, 7);
        let text = String::from_utf8_lossy(&block);
        assert!(text.contains("TITLE=Sine Test"));
        assert!(text.contains("TRACKNUMBER=3"));
    }
}
