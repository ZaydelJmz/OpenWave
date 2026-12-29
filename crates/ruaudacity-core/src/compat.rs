//! Compatibility / extensibility: Audacity project import, plug-in
//! discovery, update checks, and sample-data export.
//!
//! Independent implementation written from the documented/observable file
//! formats; no Audacity code is used.
//!
//! # `.aup3` import ([`import_aup3`])
//!
//! An Audacity 3 project is a SQLite database. The schema this importer
//! understands (discovered defensively at runtime via `PRAGMA table_info`,
//! so extra columns/tables are tolerated):
//!
//! * `project(id INTEGER PRIMARY KEY, doc BLOB)` — `doc` is the project
//!   document as XML text: `<project rate="44100" projname="...">` holding
//!   `<wavetrack name channel linked mute solo rate gain pan>` elements,
//!   each with `<waveclip offset trimLeft trimRight>` children, each clip
//!   with one `<sequence sampleformat numsamples>` per channel, each
//!   sequence with `<waveblock start>` children wrapping
//!   `<simpleblockfile len blockid/>` (or `<silentblockfile len/>`).
//!   `<labeltrack><label t title/></labeltrack>` becomes markers.
//! * `autosave(id, doc)` — same XML shape; used only when `project` is
//!   missing/empty (crash-recovery files), and reported in
//!   [`Aup3ImportReport::used_autosave`].
//! * `sampleblocks(blockid INTEGER PRIMARY KEY, sampleformat INTEGER,
//!   summin REAL, summax REAL, sumrms REAL, summary256 BLOB,
//!   summary64k BLOB, samples BLOB)` — `samples` is the raw little-endian
//!   sample data for one block of one channel. The summary columns are
//!   ignored (peaks are recomputed by the model).
//!
//! Sample decoding does not trust the exact `sampleformat` constants:
//! bytes-per-sample is derived from `samples` blob length divided by the
//! block's declared `len`, giving int16 (2), packed int24 (3), or 4-byte
//! data, where 4-byte data is float32 when the format value looks like
//! Audacity's float format (low nibble `0xf`, e.g. `0x0004000f`) and
//! left-justified int24-in-int32 otherwise. Legacy linked stereo pairs
//! (`channel="0" linked="1"` followed by `channel="1"`) are merged into
//! one two-channel track; unified stereo clips with two `<sequence>`
//! children are also handled. Clip offsets/trims are baked into the track
//! (leading silence becomes [`Track::offset_frames`]).
//!
//! ## What may fail or be lost with real-world `.aup3` files
//!
//! * Envelopes, clip stretch/pitch-shift, spectral editing data, and
//!   per-clip effects are ignored (audio is imported unprocessed).
//! * `pcmaliasblockfile` blocks (audio aliased to an external file, from
//!   very old projects) are imported as silence with a warning.
//! * Note/MIDI tracks, time tracks, and other non-wave/label tracks are
//!   skipped with a warning.
//! * A `doc` blob that is not plain XML text (unknown future compression)
//!   fails with [`CompatError::Invalid`] rather than guessing.
//! * Clips starting before time zero are shifted to zero (the model has
//!   no negative offsets), with a warning.
//! * If a referenced `blockid` is missing from `sampleblocks`, that span
//!   becomes silence and a warning is recorded; import still succeeds.
//!
//! # `.aup4` investigation ([`import_aup4`])
//!
//! Findings from the Audacity reference tree available during development
//! (a sparse checkout containing only top-level files — no library
//! sources): its `CHANGELOG.txt` states that Audacity 4 uses the new
//! `.aup4` project format, that `.aup3` projects open and convert to
//! `.aup4` one-way (converted projects cannot be saved back to `.aup3`),
//! and that project files store preview thumbnails plus Audacity 4's
//! additional clip and appearance data. No `.aup4` schema documentation
//! was present in that tree, so the on-disk layout could not be confirmed
//! from source. [`import_aup4`] therefore sniffs the file: if it is a
//! SQLite database (the plausible evolution of `.aup3`), it attempts the
//! `.aup3` importer against it and reports precisely which tables were
//! found if that fails; non-SQLite containers are rejected with an honest
//! [`CompatError::Unsupported`] instead of a guessed parser.
//!
//! # Plug-in discovery ([`scan_plugins`])
//!
//! Scans the standard CLAP / VST3 / LV2 / LADSPA / VST2 locations (plus
//! `CLAP_PATH`, `VST3_PATH`, `LV2_PATH`, `LADSPA_PATH`, `VST_PATH`
//! environment overrides) and returns [`PluginInfo`] metadata. LV2 bundle
//! `.ttl` files are parsed for name/vendor and control ports; VST3
//! `moduleinfo.json` is scanned for name/vendor when present.
//!
//! **Hosting is not implemented.** [`process_plugin_offline`] always
//! returns [`CompatError::NotImplemented`] with a per-format reason.
//! Loading third-party native code (CLAP/VST/LADSPA via `dlopen`, LV2 via
//! its host API) is deliberately not attempted here: doing it safely
//! needs a sandboxed host process, which is out of scope for the core
//! crate. Discovery + parameter display only — no fake processing.
//!
//! # Update check ([`check_for_updates`])
//!
//! Queries the GitHub releases API for the latest ruAudacity release via
//! a `curl` subprocess with `--max-time 5` (never hangs), parses
//! `tag_name`, and compares it as semver against [`crate::VERSION`].
//! Without `curl` or network it returns [`CompatError::Offline`].

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::{Connection, OpenFlags};

use crate::model::{FrameRange, Marker, Project, Track};

/// Errors returned by the compatibility layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompatError {
    /// Filesystem / subprocess failure.
    Io(String),
    /// The file exists but is not what it claims to be.
    Invalid(String),
    /// A recognised format/variant this build cannot handle.
    Unsupported(String),
    /// Deliberately not implemented (e.g. plug-in hosting).
    NotImplemented(String),
    /// Network/update check could not run.
    Offline(String),
}

impl fmt::Display for CompatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CompatError::Io(m) => write!(f, "{m}"),
            CompatError::Invalid(m) => write!(f, "{m}"),
            CompatError::Unsupported(m) => write!(f, "{m}"),
            CompatError::NotImplemented(m) => write!(f, "{m}"),
            CompatError::Offline(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for CompatError {}

impl From<rusqlite::Error> for CompatError {
    fn from(e: rusqlite::Error) -> Self {
        CompatError::Invalid(format!("SQLite error: {e}"))
    }
}

type CompatResult<T> = Result<T, CompatError>;

// ---------------------------------------------------------------------------
// .aup3 / .aup4 import
// ---------------------------------------------------------------------------

/// Side information from an `.aup3` import, for honest UI reporting.
#[derive(Clone, Debug, Default)]
pub struct Aup3ImportReport {
    /// The document came from the `autosave` table, not `project`.
    pub used_autosave: bool,
    pub wave_tracks: usize,
    pub label_tracks: usize,
    pub blocks_decoded: usize,
    pub blocks_missing: usize,
    /// Non-fatal losses (skipped tracks, aliased blocks, ...).
    pub warnings: Vec<String>,
}

/// Import an Audacity 3 `.aup3` project. See module docs for the schema
/// understood and the known limitations.
pub fn import_aup3(path: &Path) -> CompatResult<Project> {
    Ok(import_aup3_with_report(path)?.0)
}

/// [`import_aup3`] plus an [`Aup3ImportReport`].
pub fn import_aup3_with_report(path: &Path) -> CompatResult<(Project, Aup3ImportReport)> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| CompatError::Io(format!("Cannot open {}: {e}", path.display())))?;
    import_from_sqlite(&conn, path)
}

/// Best-effort `.aup4` import. See the module docs: the format's schema
/// could not be confirmed from the available reference tree, so this
/// attempts the SQLite/`.aup3` path when the file is a SQLite database
/// and otherwise reports honestly instead of guessing.
pub fn import_aup4(path: &Path) -> CompatResult<Project> {
    Ok(import_aup4_with_report(path)?.0)
}

/// [`import_aup4`] plus an [`Aup3ImportReport`].
pub fn import_aup4_with_report(path: &Path) -> CompatResult<(Project, Aup3ImportReport)> {
    let mut header = [0u8; 16];
    {
        use std::io::Read;
        let mut file = std::fs::File::open(path)
            .map_err(|e| CompatError::Io(format!("Cannot open {}: {e}", path.display())))?;
        let _ = file.read(&mut header);
    }
    if &header != b"SQLite format 3\0" {
        let kind = if header.starts_with(b"PK\x03\x04") {
            "a ZIP container"
        } else {
            "an unrecognised container"
        };
        return Err(CompatError::Unsupported(format!(
            "{} is {kind}, not a SQLite database. The .aup4 layout is not \
             documented in the Audacity reference tree available to this \
             build, so ruAudacity cannot import it yet. Open it in \
             Audacity 4 and export stems, or save a copy as .aup3 from \
             Audacity 3 if you still have the original.",
            path.display()
        )));
    }
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| CompatError::Io(format!("Cannot open {}: {e}", path.display())))?;
    import_from_sqlite(&conn, path).map_err(|e| {
        let tables = table_names(&conn).join(", ");
        CompatError::Unsupported(format!(
            "{} is a SQLite database but does not match the .aup3 schema \
             this importer understands (tables found: {tables}). \
             Underlying error: {e}",
            path.display()
        ))
    })
}

fn table_names(conn: &Connection) -> Vec<String> {
    let Ok(mut stmt) =
        conn.prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
    else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0)) else {
        return Vec::new();
    };
    rows.filter_map(|r| r.ok()).collect()
}

fn table_columns(conn: &Connection, table: &str) -> Vec<String> {
    // Table names here are our own constants, never user input.
    let Ok(mut stmt) = conn.prepare(&format!("PRAGMA table_info({table})")) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) else {
        return Vec::new();
    };
    rows.filter_map(|r| r.ok()).collect()
}

/// Read the project document XML from `project`, falling back to
/// `autosave`. Returns `(xml, used_autosave)`.
fn read_project_doc(conn: &Connection) -> CompatResult<(String, bool)> {
    for (table, is_autosave) in [("project", false), ("autosave", true)] {
        let columns = table_columns(conn, table);
        if columns.is_empty() {
            continue;
        }
        let doc_col = columns
            .iter()
            .find(|c| c.eq_ignore_ascii_case("doc"))
            .or_else(|| columns.iter().find(|c| !c.eq_ignore_ascii_case("id")));
        let Some(doc_col) = doc_col else { continue };
        let sql = format!("SELECT \"{doc_col}\" FROM {table} ORDER BY rowid LIMIT 1");
        let blob: Option<Vec<u8>> = conn.query_row(&sql, [], |row| row.get(0)).ok().flatten();
        if let Some(bytes) = blob.filter(|b| !b.is_empty()) {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            if text.trim_start().starts_with('<') {
                return Ok((text, is_autosave));
            }
            return Err(CompatError::Invalid(format!(
                "The {table} document is not plain XML text ({} bytes, \
                 starts with {:?}); this .aup3 variant is not supported",
                bytes.len(),
                text.chars().take(16).collect::<String>()
            )));
        }
    }
    Err(CompatError::Invalid(
        "No project document found (expected a 'project' or 'autosave' \
         table with a 'doc' column)"
            .to_string(),
    ))
}

fn import_from_sqlite(conn: &Connection, path: &Path) -> CompatResult<(Project, Aup3ImportReport)> {
    let (xml, used_autosave) = read_project_doc(conn)?;
    let mut report = Aup3ImportReport {
        used_autosave,
        ..Default::default()
    };
    let doc = parse_project_xml(&xml, &mut report);

    let mut blocks = BlockStore::new(conn);
    let mut project = Project::new(doc.rate);
    project.name = doc.name.filter(|n| !n.is_empty()).unwrap_or_else(|| {
        path.file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Imported Project".to_string())
    });
    project.markers = doc.markers;

    let mut i = 0;
    while i < doc.wave_tracks.len() {
        let wt = &doc.wave_tracks[i];
        // Legacy linked stereo: left (channel 0, linked) + right (channel 1).
        let linked_pair = wt.linked
            && wt.channel == Some(0)
            && doc
                .wave_tracks
                .get(i + 1)
                .is_some_and(|next| next.channel == Some(1));
        if linked_pair {
            let right = &doc.wave_tracks[i + 1];
            let (left_channels, left_offset) =
                assemble_track(wt, doc.rate, &mut blocks, &mut report);
            let (right_channels, right_offset) =
                assemble_track(right, doc.rate, &mut blocks, &mut report);
            let offset = left_offset.min(right_offset);
            let mut channels = Vec::new();
            for (assembled, off) in [(left_channels, left_offset), (right_channels, right_offset)] {
                let mut ch = assembled.into_iter().next().unwrap_or_default();
                if off > offset {
                    let mut padded = vec![0.0; off - offset];
                    padded.append(&mut ch);
                    ch = padded;
                }
                channels.push(ch);
            }
            let mut track = Track::new(0, wt.name.clone(), channels, wt.rate_or(doc.rate));
            apply_track_settings(&mut track, wt);
            track.offset_frames = offset;
            project.add_track(track);
            i += 2;
        } else {
            let (channels, offset) = assemble_track(wt, doc.rate, &mut blocks, &mut report);
            let mut track = Track::new(0, wt.name.clone(), channels, wt.rate_or(doc.rate));
            apply_track_settings(&mut track, wt);
            track.offset_frames = offset;
            project.add_track(track);
            i += 1;
        }
    }
    report.wave_tracks = project.tracks.len();
    report.blocks_decoded = blocks.decoded;
    report.blocks_missing = blocks.missing;
    Ok((project, report))
}

fn apply_track_settings(track: &mut Track, wt: &WaveTrackData) {
    track.gain_db = if wt.gain_linear > 0.0 {
        (20.0 * wt.gain_linear.log10()) as f32
    } else {
        -60.0
    };
    track.pan = wt.pan.clamp(-1.0, 1.0) as f32;
    track.mute = wt.mute;
    track.solo = wt.solo;
}

// --- sample block store ----------------------------------------------------

struct BlockStore<'a> {
    conn: &'a Connection,
    cache: HashMap<i64, Option<Vec<f32>>>,
    decoded: usize,
    missing: usize,
    has_table: bool,
}

impl<'a> BlockStore<'a> {
    fn new(conn: &'a Connection) -> Self {
        Self {
            conn,
            cache: HashMap::new(),
            decoded: 0,
            missing: 0,
            has_table: !table_columns(conn, "sampleblocks").is_empty(),
        }
    }

    /// Decoded samples for a block, truncated/padded to `len` frames.
    fn block(&mut self, blockid: i64, len: usize, report: &mut Aup3ImportReport) -> Vec<f32> {
        if !self.cache.contains_key(&blockid) {
            let decoded = if self.has_table {
                self.conn
                    .query_row(
                        "SELECT sampleformat, samples FROM sampleblocks WHERE blockid = ?1",
                        [blockid],
                        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
                    )
                    .ok()
                    .and_then(|(format, bytes)| decode_samples(format, &bytes, len))
            } else {
                None
            };
            match &decoded {
                Some(_) => self.decoded += 1,
                None => {
                    self.missing += 1;
                    report.warnings.push(format!(
                        "Sample block {blockid} missing or undecodable; imported as silence"
                    ));
                }
            }
            self.cache.insert(blockid, decoded);
        }
        let mut out = self
            .cache
            .get(&blockid)
            .cloned()
            .flatten()
            .unwrap_or_default();
        out.resize(len, 0.0);
        out
    }
}

/// Decode raw little-endian block samples. `expected` is the block's
/// declared frame count, used to derive bytes-per-sample.
fn decode_samples(sampleformat: i64, bytes: &[u8], expected: usize) -> Option<Vec<f32>> {
    if expected == 0 {
        return Some(Vec::new());
    }
    let bytes_per = if bytes.len().is_multiple_of(expected) && !bytes.is_empty() {
        bytes.len() / expected
    } else {
        // Blob shorter/longer than declared: infer from the format value's
        // high bytes (Audacity encodes size in bits 16..), else float32.
        let hinted = ((sampleformat >> 16) & 0x1f) as usize;
        if (2..=4).contains(&hinted) {
            hinted
        } else {
            4
        }
    };
    let count = (bytes.len() / bytes_per.max(1)).min(expected);
    let mut out = Vec::with_capacity(expected);
    match bytes_per {
        2 => {
            for i in 0..count {
                let v = i16::from_le_bytes([bytes[i * 2], bytes[i * 2 + 1]]);
                out.push(v as f32 / 32768.0);
            }
        }
        3 => {
            for i in 0..count {
                let b = &bytes[i * 3..i * 3 + 3];
                let mut v = (b[0] as i32) | ((b[1] as i32) << 8) | ((b[2] as i32) << 16);
                if v & 0x0080_0000 != 0 {
                    v |= !0x00FF_FFFF;
                }
                out.push(v as f32 / 8_388_608.0);
            }
        }
        4 => {
            // Float formats have low nibble 0xf (e.g. 0x0004000f);
            // integer formats have low nibble 0x1 (int24-in-int32 here).
            let is_float = sampleformat == 0 || (sampleformat & 0xf) == 0xf;
            for i in 0..count {
                let raw = [
                    bytes[i * 4],
                    bytes[i * 4 + 1],
                    bytes[i * 4 + 2],
                    bytes[i * 4 + 3],
                ];
                if is_float {
                    let v = f32::from_le_bytes(raw);
                    out.push(if v.is_finite() { v } else { 0.0 });
                } else {
                    out.push(i32::from_le_bytes(raw) as f32 / 2_147_483_648.0);
                }
            }
        }
        _ => return None,
    }
    out.resize(expected, 0.0);
    Some(out)
}

// --- project XML scanning --------------------------------------------------

#[derive(Clone, Debug)]
enum BlockRef {
    Block { id: i64, len: usize },
    Silence { len: usize },
}

#[derive(Clone, Debug, Default)]
struct ClipData {
    offset_sec: f64,
    trim_left_sec: f64,
    trim_right_sec: f64,
    /// One block list per channel sequence.
    channels: Vec<Vec<BlockRef>>,
}

#[derive(Clone, Debug)]
struct WaveTrackData {
    name: String,
    channel: Option<i64>,
    linked: bool,
    mute: bool,
    solo: bool,
    gain_linear: f64,
    pan: f64,
    rate: Option<u32>,
    clips: Vec<ClipData>,
}

impl WaveTrackData {
    fn rate_or(&self, fallback: u32) -> u32 {
        self.rate.filter(|r| *r > 0).unwrap_or(fallback)
    }
}

#[derive(Default)]
struct ProjectDoc {
    name: Option<String>,
    rate: u32,
    wave_tracks: Vec<WaveTrackData>,
    markers: Vec<Marker>,
}

struct XmlTag {
    name: String,
    attrs: HashMap<String, String>,
    closing: bool,
    #[allow(dead_code)]
    self_closing: bool,
}

/// Minimal XML tag scanner: enough for Audacity's project document.
/// Handles declarations, comments, quoted attributes, and entities.
fn scan_xml(xml: &str) -> Vec<XmlTag> {
    let bytes = xml.as_bytes();
    let mut tags = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if xml[i..].starts_with("<!--") {
            match xml[i..].find("-->") {
                Some(end) => i += end + 3,
                None => break,
            }
            continue;
        }
        // Find the closing '>' respecting quoted attribute values.
        let mut j = i + 1;
        let mut in_quotes = false;
        while j < bytes.len() {
            match bytes[j] {
                b'"' => in_quotes = !in_quotes,
                b'>' if !in_quotes => break,
                _ => {}
            }
            j += 1;
        }
        if j >= bytes.len() {
            break;
        }
        let inner = xml[i + 1..j].trim();
        i = j + 1;
        if inner.starts_with('?') || inner.starts_with('!') {
            continue;
        }
        let (closing, inner) = match inner.strip_prefix('/') {
            Some(rest) => (true, rest.trim()),
            None => (false, inner),
        };
        let (self_closing, inner) = match inner.strip_suffix('/') {
            Some(rest) if !closing => (true, rest.trim()),
            _ => (false, inner),
        };
        let mut parts = inner.splitn(2, char::is_whitespace);
        let name = parts.next().unwrap_or("").to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        let attrs = parts.next().map(parse_attrs).unwrap_or_default();
        tags.push(XmlTag {
            name,
            attrs,
            closing,
            self_closing,
        });
    }
    tags
}

fn parse_attrs(text: &str) -> HashMap<String, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut attrs = HashMap::new();
    let mut i = 0;
    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        let start = i;
        while i < chars.len() && chars[i] != '=' && !chars[i].is_whitespace() {
            i += 1;
        }
        if start == i {
            break;
        }
        let name: String = chars[start..i]
            .iter()
            .collect::<String>()
            .to_ascii_lowercase();
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < chars.len() && chars[i] == '=' {
            i += 1;
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            if i < chars.len() && (chars[i] == '"' || chars[i] == '\'') {
                let quote = chars[i];
                i += 1;
                while i < chars.len() && chars[i] != quote {
                    value.push(chars[i]);
                    i += 1;
                }
                i += 1; // closing quote
            } else {
                while i < chars.len() && !chars[i].is_whitespace() {
                    value.push(chars[i]);
                    i += 1;
                }
            }
        }
        attrs.insert(name, decode_entities(&value));
    }
    attrs
}

fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        let Some(end) = tail.find(';') else {
            out.push_str(tail);
            return out;
        };
        let entity = &tail[1..end];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                if let Ok(n) = u32::from_str_radix(&entity[2..], 16) {
                    if let Some(c) = char::from_u32(n) {
                        out.push(c);
                    }
                }
            }
            _ if entity.starts_with('#') => {
                if let Ok(n) = entity[1..].parse::<u32>() {
                    if let Some(c) = char::from_u32(n) {
                        out.push(c);
                    }
                }
            }
            _ => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    out
}

fn attr_f64(attrs: &HashMap<String, String>, names: &[&str]) -> Option<f64> {
    names
        .iter()
        .find_map(|n| attrs.get(*n))
        .and_then(|v| v.parse::<f64>().ok())
}

fn attr_bool(attrs: &HashMap<String, String>, name: &str) -> bool {
    matches!(
        attrs.get(name).map(|v| v.as_str()),
        Some("1") | Some("true") | Some("on")
    )
}

fn parse_project_xml(xml: &str, report: &mut Aup3ImportReport) -> ProjectDoc {
    let mut doc = ProjectDoc {
        rate: 44_100,
        ..Default::default()
    };
    let mut current_track: Option<WaveTrackData> = None;
    let mut current_clip: Option<ClipData> = None;
    let mut in_label_track = false;
    let mut pending_block_start: Option<usize> = None;

    for tag in scan_xml(xml) {
        match (tag.name.as_str(), tag.closing) {
            ("project", false) => {
                if let Some(rate) = attr_f64(&tag.attrs, &["rate"]) {
                    if rate > 0.0 {
                        doc.rate = rate.round() as u32;
                    }
                }
                doc.name = tag.attrs.get("projname").cloned().filter(|n| !n.is_empty());
            }
            ("tag", false) => {
                // <tags><tag name="title" value="..."/></tags>
                if doc.name.is_none()
                    && tag
                        .attrs
                        .get("name")
                        .is_some_and(|n| n.eq_ignore_ascii_case("title"))
                {
                    doc.name = tag.attrs.get("value").cloned();
                }
            }
            ("wavetrack", false) => {
                current_track = Some(WaveTrackData {
                    name: tag
                        .attrs
                        .get("name")
                        .cloned()
                        .unwrap_or_else(|| "Audio Track".to_string()),
                    channel: attr_f64(&tag.attrs, &["channel"]).map(|v| v as i64),
                    linked: attr_bool(&tag.attrs, "linked"),
                    mute: attr_bool(&tag.attrs, "mute"),
                    solo: attr_bool(&tag.attrs, "solo"),
                    gain_linear: attr_f64(&tag.attrs, &["gain"]).unwrap_or(1.0),
                    pan: attr_f64(&tag.attrs, &["pan"]).unwrap_or(0.0),
                    rate: attr_f64(&tag.attrs, &["rate"]).map(|v| v.round() as u32),
                    clips: Vec::new(),
                });
            }
            ("wavetrack", true) => {
                if let Some(mut track) = current_track.take() {
                    if let Some(clip) = current_clip.take() {
                        track.clips.push(clip);
                    }
                    doc.wave_tracks.push(track);
                }
            }
            ("waveclip", false) => {
                if let (Some(track), Some(clip)) = (&mut current_track, current_clip.take()) {
                    track.clips.push(clip);
                }
                current_clip = Some(ClipData {
                    offset_sec: attr_f64(&tag.attrs, &["offset"]).unwrap_or(0.0),
                    trim_left_sec: attr_f64(&tag.attrs, &["trimleft"]).unwrap_or(0.0),
                    trim_right_sec: attr_f64(&tag.attrs, &["trimright"]).unwrap_or(0.0),
                    channels: Vec::new(),
                });
            }
            ("waveclip", true) => {
                if let (Some(track), Some(clip)) = (&mut current_track, current_clip.take()) {
                    track.clips.push(clip);
                }
            }
            ("sequence", false) => {
                // One sequence per channel within a clip. A sequence
                // directly under a wavetrack (very old files) gets an
                // implicit clip at offset 0.
                if current_clip.is_none() && current_track.is_some() {
                    current_clip = Some(ClipData::default());
                }
                if let Some(clip) = &mut current_clip {
                    clip.channels.push(Vec::new());
                }
            }
            ("waveblock", false) => {
                pending_block_start = attr_f64(&tag.attrs, &["start"]).map(|v| v.max(0.0) as usize);
            }
            ("simpleblockfile", false) => {
                let len = attr_f64(&tag.attrs, &["len"]).unwrap_or(0.0).max(0.0) as usize;
                let id = attr_f64(&tag.attrs, &["blockid", "id"]).map(|v| v as i64);
                if let (Some(clip), Some(id)) = (&mut current_clip, id) {
                    push_block(
                        clip,
                        BlockRef::Block { id, len },
                        pending_block_start.take(),
                    );
                }
            }
            ("silentblockfile", false) => {
                let len = attr_f64(&tag.attrs, &["len"]).unwrap_or(0.0).max(0.0) as usize;
                if let Some(clip) = &mut current_clip {
                    push_block(clip, BlockRef::Silence { len }, pending_block_start.take());
                }
            }
            ("pcmaliasblockfile", false) => {
                let len = attr_f64(&tag.attrs, &["len"]).unwrap_or(0.0).max(0.0) as usize;
                report.warnings.push(
                    "Aliased external audio block imported as silence \
                     (pcmaliasblockfile is not supported)"
                        .to_string(),
                );
                if let Some(clip) = &mut current_clip {
                    push_block(clip, BlockRef::Silence { len }, pending_block_start.take());
                }
            }
            ("labeltrack", false) => {
                in_label_track = true;
                report.label_tracks += 1;
            }
            ("labeltrack", true) => in_label_track = false,
            ("label", false) if in_label_track => {
                let t = attr_f64(&tag.attrs, &["t"]).unwrap_or(0.0);
                let title = tag
                    .attrs
                    .get("title")
                    .cloned()
                    .unwrap_or_else(|| "Label".to_string());
                doc.markers.push(Marker {
                    time_sec: t,
                    label: title,
                });
            }
            ("notetrack" | "timetrack", false) => {
                report
                    .warnings
                    .push(format!("Skipped unsupported {} track", tag.name));
            }
            _ => {}
        }
    }
    doc.markers
        .sort_by(|a, b| a.time_sec.partial_cmp(&b.time_sec).unwrap());
    doc
}

fn push_block(clip: &mut ClipData, block: BlockRef, declared_start: Option<usize>) {
    if clip.channels.is_empty() {
        clip.channels.push(Vec::new());
    }
    let channel = clip.channels.last_mut().unwrap();
    if let Some(start) = declared_start {
        let current: usize = channel
            .iter()
            .map(|b| match b {
                BlockRef::Block { len, .. } => *len,
                BlockRef::Silence { len } => *len,
            })
            .sum();
        if start > current {
            channel.push(BlockRef::Silence {
                len: start - current,
            });
        }
    }
    channel.push(block);
}

/// Assemble one wave track's clips into channels plus a timeline offset.
/// Clip offsets/trims are baked in relative to the earliest audible clip.
fn assemble_track(
    wt: &WaveTrackData,
    project_rate: u32,
    blocks: &mut BlockStore,
    report: &mut Aup3ImportReport,
) -> (Vec<Vec<f32>>, usize) {
    let rate = wt.rate_or(project_rate) as f64;
    let channel_count = wt
        .clips
        .iter()
        .map(|c| c.channels.len())
        .max()
        .unwrap_or(1)
        .max(1);

    // Decode each clip/channel sequence once.
    struct DecodedClip {
        audible_start_sec: f64,
        channels: Vec<Vec<f32>>,
    }
    let mut decoded = Vec::new();
    for clip in &wt.clips {
        let trim_left = (clip.trim_left_sec.max(0.0) * rate).round() as usize;
        let trim_right = (clip.trim_right_sec.max(0.0) * rate).round() as usize;
        let mut channels = Vec::new();
        for seq in &clip.channels {
            let mut samples = Vec::new();
            for block in seq {
                match block {
                    BlockRef::Block { id, len } => samples.extend(blocks.block(*id, *len, report)),
                    BlockRef::Silence { len } => samples.resize(samples.len() + len, 0.0),
                }
            }
            let end = samples.len().saturating_sub(trim_right);
            let start = trim_left.min(end);
            channels.push(samples[start..end].to_vec());
        }
        decoded.push(DecodedClip {
            audible_start_sec: clip.offset_sec + clip.trim_left_sec.max(0.0),
            channels,
        });
    }

    let min_start = decoded
        .iter()
        .map(|c| c.audible_start_sec)
        .fold(f64::INFINITY, f64::min);
    let min_start = if min_start.is_finite() {
        min_start
    } else {
        0.0
    };
    if min_start < 0.0 {
        report.warnings.push(format!(
            "Track '{}' starts before time zero; shifted to zero",
            wt.name
        ));
    }
    let total_frames = decoded
        .iter()
        .map(|c| {
            let len = c.channels.iter().map(|ch| ch.len()).max().unwrap_or(0);
            ((c.audible_start_sec - min_start) * rate).round() as usize + len
        })
        .max()
        .unwrap_or(0);

    let mut channels = vec![vec![0.0f32; total_frames]; channel_count];
    for clip in &decoded {
        let at = ((clip.audible_start_sec - min_start) * rate)
            .round()
            .max(0.0) as usize;
        for (index, samples) in clip.channels.iter().enumerate() {
            if let Some(out) = channels.get_mut(index) {
                for (i, s) in samples.iter().enumerate() {
                    if at + i < out.len() {
                        out[at + i] = *s;
                    }
                }
            }
        }
    }
    let offset_frames = if min_start > 0.0 {
        (min_start * rate).round() as usize
    } else {
        0
    };
    (channels, offset_frames)
}

// ---------------------------------------------------------------------------
// Plug-in discovery
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginFormat {
    Clap,
    Vst3,
    Lv2,
    Ladspa,
    Vst2,
}

impl PluginFormat {
    pub fn label(&self) -> &'static str {
        match self {
            PluginFormat::Clap => "CLAP",
            PluginFormat::Vst3 => "VST3",
            PluginFormat::Lv2 => "LV2",
            PluginFormat::Ladspa => "LADSPA",
            PluginFormat::Vst2 => "VST2",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PluginParameter {
    pub name: String,
    pub symbol: Option<String>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub default: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PluginInfo {
    pub name: String,
    pub path: PathBuf,
    pub format: PluginFormat,
    pub vendor: Option<String>,
    /// Control parameters, when parseable from metadata (LV2 `.ttl`).
    pub parameters: Vec<PluginParameter>,
}

/// Standard plug-in search directories for this platform, honouring the
/// usual `*_PATH` environment overrides.
pub fn plugin_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_env = |var: &str| {
        if let Ok(value) = std::env::var(var) {
            let sep = if cfg!(windows) { ';' } else { ':' };
            for part in value.split(sep).filter(|p| !p.is_empty()) {
                dirs.push(PathBuf::from(part));
            }
        }
    };
    push_env("CLAP_PATH");
    push_env("VST3_PATH");
    push_env("LV2_PATH");
    push_env("LADSPA_PATH");
    push_env("VST_PATH");

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let home = std::env::var_os("HOME").map(PathBuf::from);
    #[cfg(target_os = "linux")]
    {
        if let Some(home) = &home {
            for sub in [".clap", ".vst3", ".lv2", ".ladspa", ".vst"] {
                dirs.push(home.join(sub));
            }
        }
        for base in ["/usr/lib", "/usr/local/lib", "/usr/lib64"] {
            for sub in ["clap", "vst3", "lv2", "ladspa", "vst"] {
                dirs.push(PathBuf::from(base).join(sub));
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = &home {
            for sub in [
                "Library/Audio/Plug-Ins/CLAP",
                "Library/Audio/Plug-Ins/VST3",
                "Library/Audio/Plug-Ins/VST",
            ] {
                dirs.push(home.join(sub));
            }
        }
        for base in [
            "/Library/Audio/Plug-Ins/CLAP",
            "/Library/Audio/Plug-Ins/VST3",
            "/Library/Audio/Plug-Ins/VST",
            "/usr/local/lib/lv2",
            "/usr/local/lib/ladspa",
        ] {
            dirs.push(PathBuf::from(base));
        }
    }
    #[cfg(windows)]
    {
        for var in ["CommonProgramFiles", "ProgramFiles"] {
            if let Ok(base) = std::env::var(var) {
                for sub in ["CLAP", "VST3", "VSTPlugins", "Steinberg\\VSTPlugins"] {
                    dirs.push(PathBuf::from(&base).join(sub));
                }
            }
        }
    }
    dirs
}

/// Scan the standard plug-in folders. See module docs: discovery only,
/// no hosting.
pub fn scan_plugins() -> Vec<PluginInfo> {
    scan_plugins_in(&plugin_search_dirs())
}

/// Scan explicit roots (used by tests and custom locations). Bundles
/// (`.vst3`/`.lv2`/`.clap` directories) are reported, not descended into.
/// Plain `.so` files are classified by their parent folder name
/// (`.../vst/...` → VST2, otherwise LADSPA) since the extension alone is
/// ambiguous on Linux.
pub fn scan_plugins_in(roots: &[PathBuf]) -> Vec<PluginInfo> {
    let mut found: Vec<PluginInfo> = Vec::new();
    for root in roots {
        scan_dir(root, 0, &mut found);
    }
    found.sort_by_key(|a| a.name.to_lowercase());
    found.dedup_by(|a, b| a.path == b.path);
    found
}

fn scan_dir(dir: &Path, depth: usize, found: &mut Vec<PluginInfo>) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let is_dir = path.is_dir();
        match ext.as_str() {
            "clap" => found.push(plugin_info(&path, PluginFormat::Clap)),
            "vst3" => found.push(plugin_info(&path, PluginFormat::Vst3)),
            "lv2" if is_dir => found.push(plugin_info(&path, PluginFormat::Lv2)),
            "vst" if is_dir => found.push(plugin_info(&path, PluginFormat::Vst2)),
            "so" | "dll" | "dylib" if !is_dir => {
                let parent = path
                    .parent()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                let format = if ext == "dll" || parent.contains("vst") {
                    PluginFormat::Vst2
                } else {
                    PluginFormat::Ladspa
                };
                found.push(plugin_info(&path, format));
            }
            _ if is_dir => scan_dir(&path, depth + 1, found),
            _ => {}
        }
    }
}

fn plugin_info(path: &Path, format: PluginFormat) -> PluginInfo {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Unknown".to_string());
    let mut info = PluginInfo {
        name: stem,
        path: path.to_path_buf(),
        format,
        vendor: None,
        parameters: Vec::new(),
    };
    match format {
        PluginFormat::Lv2 => parse_lv2_bundle(path, &mut info),
        PluginFormat::Vst3 => parse_vst3_bundle(path, &mut info),
        _ => {}
    }
    info
}

/// Extract `key "value"` (Turtle) or `key = "value"` style strings.
fn ttl_string(text: &str, keys: &[&str]) -> Option<String> {
    for key in keys {
        let mut search = text;
        while let Some(pos) = search.find(key) {
            let rest = &search[pos + key.len()..];
            if let Some(quote) = rest.find('"') {
                // Only accept if nothing but whitespace separates key and
                // the opening quote (avoids matching a later statement).
                if rest[..quote].trim().is_empty() {
                    let value = &rest[quote + 1..];
                    if let Some(end) = value.find('"') {
                        return Some(value[..end].to_string());
                    }
                }
            }
            search = &search[pos + key.len()..];
        }
    }
    None
}

fn ttl_number(text: &str, key: &str) -> Option<f64> {
    let pos = text.find(key)?;
    let rest = text[pos + key.len()..].trim_start();
    let token: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E'))
        .collect();
    token.parse::<f64>().ok()
}

fn parse_lv2_bundle(path: &Path, info: &mut PluginInfo) {
    let mut ttl = String::new();
    if let Ok(entries) = std::fs::read_dir(path) {
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("ttl")))
            .collect();
        files.sort();
        // manifest.ttl first (it may only point at the real file via
        // rdfs:seeAlso, which we also read since we read every .ttl).
        files.sort_by_key(|p| {
            !p.file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("manifest.ttl"))
        });
        for file in files {
            if let Ok(text) = std::fs::read_to_string(&file) {
                ttl.push_str(&text);
                ttl.push('\n');
                if ttl.len() > 1_000_000 {
                    break;
                }
            }
        }
    }
    if ttl.is_empty() {
        return;
    }
    if let Some(name) = ttl_string(&ttl, &["doap:name", "lv2:name"]) {
        info.name = name;
    }
    info.vendor = ttl_string(&ttl, &["foaf:name"]);
    // Control ports: each `lv2:ControlPort` block runs to the next `]`.
    let mut rest = ttl.as_str();
    while let Some(pos) = rest.find("lv2:ControlPort") {
        let block = &rest[pos..];
        let end = block.find(']').unwrap_or(block.len());
        let block = &block[..end];
        let name = ttl_string(block, &["lv2:name"])
            .or_else(|| ttl_string(block, &["lv2:symbol"]))
            .unwrap_or_else(|| "Control".to_string());
        info.parameters.push(PluginParameter {
            name,
            symbol: ttl_string(block, &["lv2:symbol"]),
            min: ttl_number(block, "lv2:minimum"),
            max: ttl_number(block, "lv2:maximum"),
            default: ttl_number(block, "lv2:default"),
        });
        rest = &rest[pos + "lv2:ControlPort".len()..];
    }
}

fn parse_vst3_bundle(path: &Path, info: &mut PluginInfo) {
    // moduleinfo.json lives at Contents/moduleinfo.json or the bundle root.
    let candidates = [
        path.join("Contents").join("moduleinfo.json"),
        path.join("moduleinfo.json"),
    ];
    for candidate in candidates {
        if let Ok(text) = std::fs::read_to_string(&candidate) {
            if let Some(name) = json_string_field(&text, "Name") {
                info.name = name;
            }
            info.vendor = json_string_field(&text, "Vendor");
            return;
        }
    }
}

/// Scan `"Field": "value"` out of JSON text (first occurrence).
fn json_string_field(text: &str, field: &str) -> Option<String> {
    let needle = format!("\"{field}\"");
    let pos = text.find(&needle)?;
    let rest = &text[pos + needle.len()..];
    let colon = rest.find(':')?;
    let rest = rest[colon + 1..].trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut value = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(next) = chars.next() {
                    value.push(next);
                }
            }
            '"' => return Some(value),
            c => value.push(c),
        }
    }
    None
}

/// Parameters for display in a plug-in UI (parsed metadata only).
pub fn plugin_parameters(info: &PluginInfo) -> &[PluginParameter] {
    &info.parameters
}

/// Offline processing through a third-party plug-in.
///
/// **Not implemented, honestly:** this always returns
/// [`CompatError::NotImplemented`] explaining why, per format. Hosting
/// native plug-in code safely requires a sandboxed host process and the
/// format SDKs; faking it would silently produce wrong audio.
pub fn process_plugin_offline(
    info: &PluginInfo,
    _channels: &mut [Vec<f32>],
    _sample_rate: u32,
) -> CompatResult<()> {
    let reason = match info.format {
        PluginFormat::Clap => {
            "CLAP hosting requires dlopen-ing the plug-in and implementing \
             the CLAP host API in a sandboxed process"
        }
        PluginFormat::Vst3 => {
            "VST3 hosting requires loading the bundle's module and \
             implementing the VST3 host interfaces (Steinberg SDK) in a \
             sandboxed process"
        }
        PluginFormat::Lv2 => {
            "LV2 hosting requires an LV2 host implementation (lilv/suil \
             style) and its RDF feature negotiation"
        }
        PluginFormat::Ladspa => {
            "LADSPA hosting requires dlopen-ing the shared library and \
             calling its descriptor functions in a sandboxed process"
        }
        PluginFormat::Vst2 => {
            "VST2 hosting requires dlopen-ing the plug-in and implementing \
             the VST2 host callback interface in a sandboxed process"
        }
    };
    Err(CompatError::NotImplemented(format!(
        "{} plug-in '{}' was discovered at {} but cannot process audio yet: \
         {reason}. Use the built-in effects, or process in another host \
         and import the result.",
        info.format.label(),
        info.name,
        info.path.display()
    )))
}

// ---------------------------------------------------------------------------
// Update check
// ---------------------------------------------------------------------------

/// GitHub API endpoint for the latest ruAudacity release.
pub const UPDATE_API_URL: &str = "https://api.github.com/repos/AunuCore/ruAudacity/releases/latest";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateStatus {
    UpToDate {
        current: String,
        latest: String,
    },
    UpdateAvailable {
        current: String,
        latest: String,
        release_url: Option<String>,
    },
}

/// Check GitHub for a newer ruAudacity release via `curl --max-time 5`.
/// Never hangs; returns [`CompatError::Offline`] without curl/network.
pub fn check_for_updates() -> CompatResult<UpdateStatus> {
    check_for_updates_at(UPDATE_API_URL, crate::VERSION)
}

fn check_for_updates_at(url: &str, current: &str) -> CompatResult<UpdateStatus> {
    let output = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "5",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "User-Agent: ruAudacity",
            url,
        ])
        .output()
        .map_err(|e| {
            CompatError::Offline(format!(
                "Cannot run curl for the update check ({e}); \
                 check {url} manually"
            ))
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(CompatError::Offline(format!(
            "Update check failed (curl {}): {}",
            output.status,
            stderr.trim()
        )));
    }
    let body = String::from_utf8_lossy(&output.stdout);
    update_status_from_release_json(&body, current)
}

/// Parse a GitHub "latest release" JSON body into an [`UpdateStatus`].
pub fn update_status_from_release_json(
    json: &str,
    current_version: &str,
) -> CompatResult<UpdateStatus> {
    let tag = json_string_field(json, "tag_name").ok_or_else(|| {
        CompatError::Offline("Update check response had no tag_name (no releases yet?)".to_string())
    })?;
    let latest = tag.trim_start_matches('v').to_string();
    if compare_semver(&latest, current_version) == std::cmp::Ordering::Greater {
        Ok(UpdateStatus::UpdateAvailable {
            current: current_version.to_string(),
            latest,
            release_url: json_string_field(json, "html_url"),
        })
    } else {
        Ok(UpdateStatus::UpToDate {
            current: current_version.to_string(),
            latest,
        })
    }
}

/// Compare two semver-ish strings (`1.2.3`, optional leading `v`,
/// optional `-prerelease`; a prerelease sorts before its release).
pub fn compare_semver(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let parse = |s: &str| -> (Vec<u64>, bool) {
        let s = s.trim().trim_start_matches('v');
        let (core, prerelease) = match s.split_once('-') {
            Some((core, _)) => (core, true),
            None => (s, false),
        };
        let core = core.split('+').next().unwrap_or(core);
        let parts = core
            .split('.')
            .map(|p| {
                p.chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse::<u64>()
                    .unwrap_or(0)
            })
            .collect();
        (parts, prerelease)
    };
    let (a_parts, a_pre) = parse(a);
    let (b_parts, b_pre) = parse(b);
    for i in 0..a_parts.len().max(b_parts.len()) {
        let ord = a_parts
            .get(i)
            .copied()
            .unwrap_or(0)
            .cmp(&b_parts.get(i).copied().unwrap_or(0));
        if ord != Ordering::Equal {
            return ord;
        }
    }
    match (a_pre, b_pre) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        _ => Ordering::Equal,
    }
}

// ---------------------------------------------------------------------------
// Sample data export
// ---------------------------------------------------------------------------

/// Format selection samples as text, Audacity "Sample Data Export" style:
/// a small header, then one tab-separated row per frame with the time in
/// seconds and one column per channel.
pub fn format_sample_data(channels: &[Vec<f32>], sample_rate: u32, range: FrameRange) -> String {
    let frames = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    let start = range.0.min(frames);
    let end = range.1.min(frames).max(start);
    let mut out = String::new();
    out.push_str("Sample Data Export\n");
    out.push_str(&format!("Sample rate: {sample_rate} Hz\n"));
    out.push_str(&format!("Channels: {}\n\n", channels.len()));
    out.push_str("Time (s)");
    for i in 0..channels.len() {
        out.push_str(&format!("\tChannel {}", i + 1));
    }
    out.push('\n');
    for frame in start..end {
        let time = if sample_rate == 0 {
            0.0
        } else {
            frame as f64 / sample_rate as f64
        };
        out.push_str(&format!("{time:.6}"));
        for channel in channels {
            let value = channel.get(frame).copied().unwrap_or(0.0);
            out.push_str(&format!("\t{value:.6}"));
        }
        out.push('\n');
    }
    out
}

/// Write [`format_sample_data`] output to a text file.
pub fn export_sample_data(
    channels: &[Vec<f32>],
    sample_rate: u32,
    range: FrameRange,
    path: &Path,
) -> CompatResult<()> {
    std::fs::write(path, format_sample_data(channels, sample_rate, range))
        .map_err(|e| CompatError::Io(format!("Cannot write {}: {e}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    fn temp_path(name: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, AtomicOrdering::SeqCst);
        std::env::temp_dir().join(format!(
            "ruaudacity-compat-test-{}-{n}-{name}",
            std::process::id()
        ))
    }

    /// Build a synthetic .aup3 matching the schema in the module docs:
    /// linked stereo pair (float left, int16 right) + mono track with a
    /// packed-int24 block and a silent block + a label track.
    fn write_synthetic_aup3(path: &Path) {
        let _ = std::fs::remove_file(path);
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE project (id INTEGER PRIMARY KEY, doc BLOB);
             CREATE TABLE autosave (id INTEGER PRIMARY KEY, doc BLOB);
             CREATE TABLE sampleblocks (
                 blockid INTEGER PRIMARY KEY,
                 sampleformat INTEGER,
                 summin REAL, summax REAL, sumrms REAL,
                 summary256 BLOB, summary64k BLOB, samples BLOB);",
        )
        .unwrap();

        // Block 1: float32 left channel, 4 frames.
        let left: Vec<u8> = [0.5f32, -0.5, 0.25, 1.0]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        // Block 2: int16 right channel, 4 frames.
        let right: Vec<u8> = [16384i16, -16384, 8192, -32768]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        // Block 3: packed int24 mono, 3 frames: 0.5, -1.0, 0.
        let mut mono = Vec::new();
        for v in [0x400000i32, -0x800000, 0] {
            mono.extend_from_slice(&v.to_le_bytes()[..3]);
        }
        for (id, format, samples) in [
            (1i64, 0x0004_000fi64, left),
            (2, 0x0002_0001, right),
            (3, 0x0003_0001, mono),
        ] {
            conn.execute(
                "INSERT INTO sampleblocks \
                 (blockid, sampleformat, summin, summax, sumrms, \
                  summary256, summary64k, samples) \
                 VALUES (?1, ?2, -1.0, 1.0, 0.5, X'', X'', ?3)",
                rusqlite::params![id, format, samples],
            )
            .unwrap();
        }

        let doc = r#"<?xml version="1.0" standalone="no" ?>
<!DOCTYPE project PUBLIC "-//audacityproject-1.3.0//DTD//EN" "http://audacity.sourceforge.net/xml/audacityproject-1.3.0.dtd" >
<project xmlns="http://audacity.sourceforge.net/xml/" projname="Synthetic &amp; Test" version="1.3.0" audacityversion="3.6.0" rate="8000.0">
  <tags><tag name="title" value="Ignored Title"/></tags>
  <wavetrack name="Stereo" channel="0" linked="1" mute="0" solo="0" rate="8000" gain="0.5" pan="-0.5">
    <waveclip offset="0.0" name="Stereo">
      <sequence maxsamples="262144" sampleformat="262159" numsamples="4">
        <waveblock start="0"><simpleblockfile len="4" blockid="1"/></waveblock>
      </sequence>
    </waveclip>
  </wavetrack>
  <wavetrack name="Stereo" channel="1" linked="0" mute="0" solo="0" rate="8000" gain="0.5" pan="-0.5">
    <waveclip offset="0.0" name="Stereo">
      <sequence maxsamples="262144" sampleformat="131073" numsamples="4">
        <waveblock start="0"><simpleblockfile len="4" blockid="2"/></waveblock>
      </sequence>
    </waveclip>
  </wavetrack>
  <wavetrack name="Mono" channel="2" linked="0" mute="1" solo="0" rate="8000" gain="1.0" pan="0.0">
    <waveclip offset="0.001" name="Mono">
      <sequence maxsamples="262144" sampleformat="196609" numsamples="5">
        <waveblock start="0"><simpleblockfile len="3" blockid="3"/></waveblock>
        <waveblock start="3"><silentblockfile len="2"/></waveblock>
      </sequence>
    </waveclip>
  </wavetrack>
  <labeltrack name="Label Track" numlabels="2">
    <label t="0.0005" t1="0.0005" title="Intro"/>
    <label t="0.002" t1="0.002" title="Verse"/>
  </labeltrack>
</project>"#;
        conn.execute(
            "INSERT INTO project (id, doc) VALUES (1, ?1)",
            rusqlite::params![doc.as_bytes()],
        )
        .unwrap();
    }

    #[test]
    fn imports_synthetic_aup3() {
        let path = temp_path("synthetic.aup3");
        write_synthetic_aup3(&path);
        let (project, report) = import_aup3_with_report(&path).unwrap();
        assert!(!report.used_autosave);
        assert_eq!(report.blocks_decoded, 3);
        assert_eq!(report.blocks_missing, 0);
        assert_eq!(project.name, "Synthetic & Test");
        assert_eq!(project.sample_rate, 8000);
        // Linked pair merged + mono = 2 tracks.
        assert_eq!(project.tracks.len(), 2);

        let stereo = &project.tracks[0];
        assert_eq!(stereo.name, "Stereo");
        assert_eq!(stereo.channel_count(), 2);
        assert_eq!(stereo.channels[0], vec![0.5, -0.5, 0.25, 1.0]);
        assert_eq!(stereo.channels[1], vec![0.5, -0.5, 0.25, -1.0]);
        assert!((stereo.gain_db - (-6.0206)).abs() < 0.001);
        assert_eq!(stereo.pan, -0.5);

        let mono = &project.tracks[1];
        assert_eq!(mono.channel_count(), 1);
        assert_eq!(mono.offset_frames, 8); // 0.001 s at 8 kHz
        assert_eq!(mono.channels[0], vec![0.5, -1.0, 0.0, 0.0, 0.0]);
        assert!(mono.mute);

        assert_eq!(project.markers.len(), 2);
        assert_eq!(project.markers[0].label, "Intro");
        assert_eq!(project.markers[1].label, "Verse");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn aup3_autosave_fallback_and_missing_block() {
        let path = temp_path("autosave.aup3");
        let _ = std::fs::remove_file(&path);
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE autosave (id INTEGER PRIMARY KEY, doc BLOB);
             CREATE TABLE sampleblocks (blockid INTEGER PRIMARY KEY,
                 sampleformat INTEGER, samples BLOB);",
        )
        .unwrap();
        let doc = r#"<project projname="Recovered" rate="44100">
          <wavetrack name="A" channel="2" linked="0" rate="44100" gain="1" pan="0">
            <waveclip offset="0"><sequence numsamples="2">
              <waveblock start="0"><simpleblockfile len="2" blockid="99"/></waveblock>
            </sequence></waveclip>
          </wavetrack></project>"#;
        conn.execute(
            "INSERT INTO autosave (id, doc) VALUES (1, ?1)",
            rusqlite::params![doc.as_bytes()],
        )
        .unwrap();
        drop(conn);
        let (project, report) = import_aup3_with_report(&path).unwrap();
        assert!(report.used_autosave);
        assert_eq!(report.blocks_missing, 1);
        assert_eq!(project.tracks[0].channels[0], vec![0.0, 0.0]);
        assert!(!report.warnings.is_empty());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn aup4_rejects_non_sqlite_and_tries_sqlite() {
        let path = temp_path("fake.aup4");
        std::fs::write(&path, b"PK\x03\x04 not really a zip").unwrap();
        match import_aup4(&path) {
            Err(CompatError::Unsupported(msg)) => assert!(msg.contains("ZIP")),
            other => panic!("expected Unsupported, got {other:?}"),
        }
        // A SQLite file with the aup3 schema imports through the aup4 path.
        write_synthetic_aup3(&path);
        let project = import_aup4(&path).unwrap();
        assert_eq!(project.tracks.len(), 2);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn scans_plugin_folders() {
        let root = temp_path("plugins");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("clap")).unwrap();
        std::fs::create_dir_all(root.join("ladspa")).unwrap();
        std::fs::create_dir_all(root.join("vst")).unwrap();
        std::fs::write(root.join("clap").join("MySynth.clap"), b"").unwrap();
        std::fs::write(root.join("ladspa").join("amp.so"), b"").unwrap();
        std::fs::write(root.join("vst").join("oldverb.so"), b"").unwrap();

        let vst3 = root.join("vst3").join("FancyVerb.vst3").join("Contents");
        std::fs::create_dir_all(&vst3).unwrap();
        std::fs::write(
            vst3.join("moduleinfo.json"),
            r#"{"Name": "Fancy Verb", "Vendor": "ACME Audio"}"#,
        )
        .unwrap();

        let lv2 = root.join("lv2").join("gain.lv2");
        std::fs::create_dir_all(&lv2).unwrap();
        std::fs::write(
            lv2.join("manifest.ttl"),
            "<http://example.org/gain> a lv2:Plugin ; rdfs:seeAlso <gain.ttl> .",
        )
        .unwrap();
        std::fs::write(
            lv2.join("gain.ttl"),
            r#"<http://example.org/gain> a lv2:Plugin ;
                doap:name "Simple Gain" ;
                doap:maintainer [ foaf:name "Example Dev" ] ;
                lv2:port [
                    a lv2:ControlPort , lv2:InputPort ;
                    lv2:symbol "gain" ;
                    lv2:name "Gain (dB)" ;
                    lv2:default 0.0 ;
                    lv2:minimum -24.0 ;
                    lv2:maximum 24.0
                ] ."#,
        )
        .unwrap();

        let plugins = scan_plugins_in(std::slice::from_ref(&root));
        assert_eq!(plugins.len(), 5, "{plugins:?}");
        let by_format = |f: PluginFormat| plugins.iter().find(|p| p.format == f).unwrap().clone();
        assert_eq!(by_format(PluginFormat::Clap).name, "MySynth");
        assert_eq!(by_format(PluginFormat::Ladspa).name, "amp");
        assert_eq!(by_format(PluginFormat::Vst2).name, "oldverb");
        let vst3 = by_format(PluginFormat::Vst3);
        assert_eq!(vst3.name, "Fancy Verb");
        assert_eq!(vst3.vendor.as_deref(), Some("ACME Audio"));
        let lv2 = by_format(PluginFormat::Lv2);
        assert_eq!(lv2.name, "Simple Gain");
        assert_eq!(lv2.vendor.as_deref(), Some("Example Dev"));
        assert_eq!(lv2.parameters.len(), 1);
        assert_eq!(lv2.parameters[0].symbol.as_deref(), Some("gain"));
        assert_eq!(lv2.parameters[0].min, Some(-24.0));
        assert_eq!(lv2.parameters[0].max, Some(24.0));
        assert_eq!(lv2.parameters[0].default, Some(0.0));

        // Hosting is honestly not implemented.
        let mut channels = vec![vec![0.5f32; 4]];
        match process_plugin_offline(&lv2, &mut channels, 44_100) {
            Err(CompatError::NotImplemented(msg)) => {
                assert!(msg.contains("LV2"), "{msg}");
                assert_eq!(channels[0], vec![0.5; 4], "audio must be untouched");
            }
            other => panic!("expected NotImplemented, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn update_check_parsing_and_semver() {
        use std::cmp::Ordering;
        assert_eq!(compare_semver("1.0.0", "1.0.0"), Ordering::Equal);
        assert_eq!(compare_semver("v1.2.0", "1.1.9"), Ordering::Greater);
        assert_eq!(compare_semver("1.0.0-beta", "1.0.0"), Ordering::Less);
        assert_eq!(compare_semver("2", "1.9.9"), Ordering::Greater);

        let json = r#"{"tag_name": "v1.1.0", "html_url": "https://example.org/r"}"#;
        match update_status_from_release_json(json, "1.0.0").unwrap() {
            UpdateStatus::UpdateAvailable {
                latest,
                release_url,
                ..
            } => {
                assert_eq!(latest, "1.1.0");
                assert_eq!(release_url.as_deref(), Some("https://example.org/r"));
            }
            other => panic!("expected update, got {other:?}"),
        }
        let json = r#"{"tag_name": "v1.0.0"}"#;
        assert!(matches!(
            update_status_from_release_json(json, "1.0.0").unwrap(),
            UpdateStatus::UpToDate { .. }
        ));
        assert!(update_status_from_release_json("{}", "1.0.0").is_err());
    }

    #[test]
    fn sample_data_export_format() {
        let channels = vec![vec![0.5, -0.25], vec![1.0, 0.0]];
        let text = format_sample_data(&channels, 4, (0, 2));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "Sample Data Export");
        assert!(lines.contains(&"Time (s)\tChannel 1\tChannel 2"));
        assert!(lines.contains(&"0.000000\t0.500000\t1.000000"));
        assert!(lines.contains(&"0.250000\t-0.250000\t0.000000"));

        let path = temp_path("samples.txt");
        export_sample_data(&channels, 4, (1, 2), &path).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("0.250000"));
        assert!(!written.contains("0.000000\t0.500000"));
        let _ = std::fs::remove_file(&path);
    }
}
