//! Playlists → a rekordbox-compatible USB stick for CDJs/XDJs: `export.pdb`
//! (and the newer OneLibrary `exportLibrary.db`), the `PIONEER/USBANLZ`
//! analysis tree with beat grids, waveforms and cues, artwork, and the audio
//! in `Contents/`.
//!
//! The device format is written by `baken-export` (MIT, github.com/M-Igashi/
//! baken), which reproduces rekordbox's own export byte for byte where it can.
//! Its input is a rekordbox `collection.xml`, so this module builds that XML
//! for just the chosen playlists:
//!
//! - **Tracks and hot cues come from rekordbox's `master.db`** when the file is
//!   in rekordbox (read through a decrypted temp copy, never written). Hot cue
//!   numbering in `djmdCue.Kind` is 1-3 = A-C and 5-9 = D-H, 4 is the Active
//!   Loop (a memory loop), 0 = memory cue; an `OutMsec` > 0 makes it a loop.
//! - **The beat grid comes from rekordbox's own analysis file** for the track
//!   (`djmdContent.AnalysisDataPath`, its `PQTZ`). baken copies that analysis to
//!   the stick only when the XML's first `TEMPO` matches it, so the TEMPO list
//!   is read from the very same file.
//! - Tracks rekordbox never analysed get a grid and waveforms generated from
//!   the audio, without cues.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use baken_core::{CancelToken, Progress};
use serde::{Deserialize, Serialize};

use crate::rekordbox::{self, norm_path, Library, RbCue, RbTrack, COLOR_RGB};

/// One track to export. Only `path` is required: for files rekordbox knows,
/// its own tags win; the rest is the fallback for files it doesn't.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExportTrack {
    pub path: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub genre: String,
    pub key: String,
    pub bpm: f64,
    pub year: String,
    /// Seconds.
    pub duration: f64,
    /// 0-5 stars.
    pub rating: u8,
    pub comment: String,
}

impl ExportTrack {
    pub fn from_path(path: impl Into<String>) -> Self {
        ExportTrack { path: path.into(), ..Default::default() }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportPlaylist {
    pub name: String,
    /// Folder names above it, outermost first (empty = at the top).
    #[serde(default)]
    pub folders: Vec<String>,
    pub tracks: Vec<ExportTrack>,
}

/// What to export and where. Deserialises from the same JSON the CLI's
/// `--request` takes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportRequest {
    /// Drive root ("E:\\", "/Volumes/STICK") or a folder.
    pub device: String,
    pub playlists: Vec<ExportPlaylist>,
    /// Copy cover art to the stick.
    #[serde(default = "yes")]
    pub artwork: bool,
    /// Also write OneLibrary (`exportLibrary.db`) for CDJ-3000X / XDJ-AZ / OPUS-QUAD.
    #[serde(default = "yes")]
    pub one_library: bool,
    /// Generate grids and waveforms for tracks rekordbox never analysed;
    /// without it they are skipped.
    #[serde(default = "yes")]
    pub generate_analysis: bool,
    /// Delete audio/analysis on the stick this export doesn't reference.
    /// Refused unless the device is a removable drive.
    #[serde(default)]
    pub prune: bool,
    /// Read hot cues, grids and tags from rekordbox's library.
    #[serde(default = "yes")]
    pub use_rekordbox: bool,
    /// A `master.db` other than rekordbox's default one.
    #[serde(default)]
    pub rekordbox_db: Option<PathBuf>,
    /// Put every track on the stick as a 320 kbps MP3, for older players that
    /// can't play FLAC, ALAC or high-resolution files. Needs ffmpeg.
    #[serde(default)]
    pub mp3: bool,
    /// The ffmpeg to use for `mp3` (ffprobe is looked for beside it); default: `PATH`.
    #[serde(default)]
    pub ffmpeg: Option<PathBuf>,
    /// Write the players' and mixer's settings (locks, waveform colour, fader
    /// curves...). `None` leaves the stick's own settings alone.
    #[serde(default)]
    pub settings: Option<crate::settings::PlayerSettings>,
    /// The categories and sort keys the players' browse menus show.
    #[serde(default)]
    pub browse: Option<crate::settings::BrowseMenus>,
}

impl ExportRequest {
    pub fn new(device: impl Into<String>, playlists: Vec<ExportPlaylist>) -> Self {
        ExportRequest {
            device: device.into(),
            playlists,
            artwork: true,
            one_library: true,
            generate_analysis: true,
            prune: false,
            use_rekordbox: true,
            rekordbox_db: None,
            mp3: false,
            ffmpeg: None,
            settings: None,
            browse: None,
        }
    }
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SkippedTrack {
    pub name: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ExportSummary {
    pub playlists: usize,
    pub tracks: usize,
    /// Tracks whose rekordbox analysis (grid, cues, waveforms) goes to the stick.
    pub with_rekordbox_analysis: usize,
    /// Tracks that get a generated grid/waveform (not in rekordbox, or never analysed).
    pub generated: usize,
    /// Tracks found in rekordbox's library.
    pub in_rekordbox: usize,
    pub hot_cues: usize,
    pub skipped: Vec<SkippedTrack>,
    /// After a real export.
    pub copied: usize,
    /// Tracks converted to MP3 (with `mp3`).
    pub transcoded: usize,
    pub kept: usize,
    pub artwork: usize,
    pub pruned: usize,
    pub cancelled: bool,
    pub failures: Vec<SkippedTrack>,
    pub warnings: Vec<String>,
    /// Bytes the export adds to the stick (new audio, analysis, databases).
    pub space_needed: u64,
    /// Free bytes on the stick, when they could be read.
    pub space_available: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
struct TempoPoint {
    start_secs: f64,
    bpm: f64,
    beat_in_bar: u16,
}

/// Grid changes from a `PQTZ` section (whole section incl. its 12-byte
/// header): a point at the first beat and wherever the tempo changes.
fn tempos_from_pqtz(bytes: &[u8]) -> Vec<TempoPoint> {
    if bytes.len() < 0x18 {
        return Vec::new();
    }
    let beats = u32::from_be_bytes(bytes[0x14..0x18].try_into().unwrap()) as usize;
    let mut out: Vec<TempoPoint> = Vec::new();
    for i in 0..beats {
        let at = 0x18 + i * 8;
        let Some(b) = bytes.get(at..at + 8) else { break };
        let beat = u16::from_be_bytes([b[0], b[1]]);
        let tempo = u16::from_be_bytes([b[2], b[3]]);
        let time = u32::from_be_bytes([b[4], b[5], b[6], b[7]]);
        if out.last().is_some_and(|p| (p.bpm * 100.0).round() as u16 == tempo) {
            continue;
        }
        out.push(TempoPoint { start_secs: time as f64 / 1000.0, bpm: tempo as f64 / 100.0, beat_in_bar: beat });
    }
    out
}

fn tempos_for(share: Option<&Path>, analysis: &str) -> Vec<TempoPoint> {
    let (Some(share), false) = (share, analysis.trim().is_empty()) else {
        return Vec::new();
    };
    let dat = share.join(analysis.trim_start_matches(['/', '\\']));
    let Ok(data) = std::fs::read(&dat) else { return Vec::new() };
    let Ok(file) = baken_export::anlz::section::AnlzFile::parse(&data) else { return Vec::new() };
    file.find(b"PQTZ").map(|s| tempos_from_pqtz(&s.bytes)).unwrap_or_default()
}

/// The XML colour of rekordbox's hot cue menu entry nearest to `index`
/// (`djmdCue.ColorTableIndex`, 0 = none). The codes and colours are
/// baken-export's table of rekordbox's 16 hot cue colours (MIT); libraries
/// also hold in-between indexes, which take the nearest.
fn hot_cue_rgb(index: i64) -> Option<(u8, u8, u8)> {
    const MENU: [(i64, (u8, u8, u8)); 16] = [
        (0x01, (48, 90, 255)),
        (0x05, (80, 180, 255)),
        (0x09, (0, 224, 255)),
        (0x0e, (31, 163, 146)),
        (0x12, (16, 177, 118)),
        (0x16, (40, 226, 20)),
        (0x1a, (165, 225, 22)),
        (0x1e, (180, 190, 4)),
        (0x20, (195, 175, 4)),
        (0x26, (224, 100, 27)),
        (0x2a, (230, 40, 40)),
        (0x2d, (255, 18, 123)),
        (0x31, (222, 68, 207)),
        (0x38, (180, 50, 255)),
        (0x3c, (170, 114, 255)),
        (0x3e, (100, 115, 255)),
    ];
    if index <= 0 {
        return None;
    }
    MENU.iter().min_by_key(|(code, _)| (code - index).abs()).map(|(_, rgb)| *rgb)
}

/// `djmdCue.Kind` → XML `Num`: hot cue A-P = 0-15, memory cue or the Active
/// Loop (kind 4) = -1, else None. baken 4.15 drops I-P (`Num` 8-15) until
/// M-Igashi/baken#421 lands; they are passed on so they appear when it does.
fn hot_cue_num(kind: i64) -> Option<i32> {
    match kind {
        0 | 4 => Some(-1),
        1..=3 => Some(kind as i32 - 1),
        5..=17 => Some(kind as i32 - 2),
        _ => None,
    }
}

/// baken's names for rekordbox's eight memory cue colours, in `djmdCue.Color` order.
const MEMORY_CUE_COLOURS: [&str; 8] = ["pink", "red", "orange", "yellow", "green", "aqua", "blue", "purple"];

/// The XML `Name` for a cue. rekordbox's XML has no field for the Active Loop
/// or a memory cue's colour, so baken reads them from markers at the start of
/// the name (`[active] [red] Drop`), as rekordbox can't.
fn cue_name(c: &RbCue, num: i32, is_loop: bool) -> String {
    let mut name = String::new();
    if num < 0 {
        // The Active Loop is rekordbox's `Kind` 4; `ActiveLoop` marks it too.
        if is_loop && (c.kind == 4 || c.active) {
            name.push_str("[active] ");
        }
        if let Some(colour) = usize::try_from(c.color).ok().and_then(|i| MEMORY_CUE_COLOURS.get(i)) {
            name.push_str(&format!("[{colour}] "));
        }
    }
    name.push_str(&c.comment);
    name
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            c if (c as u32) < 0x20 && c != '\t' => o.push(' '),
            c => o.push(c),
        }
    }
    o
}

fn kind_for(path: &str) -> &'static str {
    match Path::new(path).extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("mp3") => "MP3 File",
        Some("m4a" | "aac" | "mp4") => "M4A File",
        Some("flac") => "FLAC File",
        Some("wav") => "WAV File",
        Some("aif" | "aiff") => "AIFF File",
        _ => "MP3 File",
    }
}

fn or<'a>(a: &'a str, b: &'a str) -> &'a str {
    if a.trim().is_empty() {
        b
    } else {
        a
    }
}

/// The rekordbox `collection.xml` baken reads, built for just this request.
#[derive(Debug, Clone)]
pub struct CollectionXml {
    pub xml: String,
    /// Tracks found in `lib`.
    pub in_rekordbox: usize,
    pub hot_cues: usize,
}

/// Builds the collection XML for `req`, taking tags, cues and grids from `lib`
/// (rekordbox's library, or empty) and analysis files from `share`.
pub fn build_xml(req: &ExportRequest, lib: &Library, share: Option<&Path>) -> CollectionXml {
    let mut ids: HashMap<String, usize> = HashMap::new();
    let mut tracks: Vec<String> = Vec::new();
    let mut in_rb = 0;
    let mut hot = 0;
    for pl in &req.playlists {
        for t in &pl.tracks {
            let key = norm_path(&t.path);
            if ids.contains_key(&key) {
                continue;
            }
            let id = ids.len() + 1;
            ids.insert(key.clone(), id);
            let r = lib.get(&key);
            if r.is_some() {
                in_rb += 1;
            }
            let d = RbTrack::default();
            let r_ = r.unwrap_or(&d);
            let size = std::fs::metadata(&t.path).map(|m| m.len()).unwrap_or(0);
            let bpm = if r_.bpm_x100 > 0 { r_.bpm_x100 as f64 / 100.0 } else { t.bpm };
            let length = if r_.length > 0 { r_.length } else { t.duration.round() as i64 };
            let year = if r_.year > 0 { r_.year.to_string() } else { t.year.chars().take(4).collect() };
            let stars = if r.is_some() { r_.rating.clamp(0, 5) } else { i64::from(t.rating.min(5)) };
            let colour = r_
                .color_id
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=8).contains(n))
                .map(|n| format!(" Colour=\"0x{}\"", COLOR_RGB[n - 1].trim_start_matches('#').to_uppercase()))
                .unwrap_or_default();
            let mut x = format!(
                "    <TRACK TrackID=\"{id}\" Name=\"{}\" Artist=\"{}\" Composer=\"{}\" Album=\"{}\" Genre=\"{}\" Kind=\"{}\" Size=\"{size}\" TotalTime=\"{length}\" Year=\"{}\" AverageBpm=\"{bpm:.2}\" BitRate=\"{}\" SampleRate=\"{}\" Comments=\"{}\" Rating=\"{}\" Location=\"{}\" Remixer=\"{}\" Tonality=\"{}\" Label=\"{}\"{colour}>\n",
                esc(or(&r_.title, &t.title)),
                esc(or(&r_.artist, &t.artist)),
                esc(&r_.composer),
                esc(or(&r_.album, &t.album)),
                esc(or(&r_.genre, &t.genre)),
                kind_for(&t.path),
                esc(&year),
                r_.bitrate.max(0),
                if r_.sample_rate > 0 { r_.sample_rate } else { 44100 },
                esc(or(&r_.comment, &t.comment)),
                stars * 51,
                esc(&baken_core::cdjsafe::encode_location(Path::new(&t.path))),
                esc(&r_.remixer),
                esc(or(&r_.key, &t.key)),
                esc(&r_.label),
            );
            for tp in tempos_for(share, &r_.analysis) {
                x.push_str(&format!(
                    "      <TEMPO Inizio=\"{:.3}\" Bpm=\"{:.2}\" Metro=\"4/4\" Battito=\"{}\"/>\n",
                    tp.start_secs,
                    tp.bpm,
                    tp.beat_in_bar.max(1)
                ));
            }
            for c in &r_.cues {
                let Some(num) = hot_cue_num(c.kind) else { continue };
                if num >= 0 {
                    hot += 1;
                }
                let is_loop = c.out_ms > c.in_ms && c.out_ms > 0;
                let mut m = format!(
                    "      <POSITION_MARK Name=\"{}\" Type=\"{}\" Start=\"{:.3}\"",
                    esc(&cue_name(c, num, is_loop)),
                    if is_loop { 4 } else { 0 },
                    c.in_ms as f64 / 1000.0
                );
                if is_loop {
                    m.push_str(&format!(" End=\"{:.3}\"", c.out_ms as f64 / 1000.0));
                }
                m.push_str(&format!(" Num=\"{num}\""));
                if num >= 0 {
                    let (r, g, b) = hot_cue_rgb(c.color_index).unwrap_or((40, 226, 20));
                    m.push_str(&format!(" Red=\"{r}\" Green=\"{g}\" Blue=\"{b}\""));
                }
                m.push_str("/>\n");
                x.push_str(&m);
            }
            x.push_str("    </TRACK>\n");
            tracks.push(x);
        }
    }

    // Playlist tree: folders in first-seen order, playlists inside.
    #[derive(Default)]
    struct Folder {
        children: Vec<(String, Node)>,
    }
    enum Node {
        Folder(Folder),
        List(Vec<usize>),
    }
    let mut root = Folder::default();
    for pl in &req.playlists {
        let mut at = &mut root;
        for f in &pl.folders {
            let pos = at.children.iter().position(|(n, c)| n == f && matches!(c, Node::Folder(_)));
            let i = match pos {
                Some(i) => i,
                None => {
                    at.children.push((f.clone(), Node::Folder(Folder::default())));
                    at.children.len() - 1
                }
            };
            at = match &mut at.children[i].1 {
                Node::Folder(f) => f,
                Node::List(_) => unreachable!(),
            };
        }
        let mut seen = HashSet::new();
        let members: Vec<usize> = pl
            .tracks
            .iter()
            .filter_map(|t| ids.get(&norm_path(&t.path)).copied())
            .filter(|id| seen.insert(*id))
            .collect();
        at.children.push((pl.name.clone(), Node::List(members)));
    }
    fn write_folder(out: &mut String, name: &str, f: &Folder, depth: usize) {
        let pad = "  ".repeat(depth);
        out.push_str(&format!("{pad}<NODE Type=\"0\" Name=\"{}\" Count=\"{}\">\n", esc(name), f.children.len()));
        for (n, c) in &f.children {
            match c {
                Node::Folder(sub) => write_folder(out, n, sub, depth + 1),
                Node::List(ids) => {
                    let p2 = "  ".repeat(depth + 1);
                    out.push_str(&format!(
                        "{p2}<NODE Name=\"{}\" Type=\"1\" KeyType=\"0\" Entries=\"{}\">\n",
                        esc(n),
                        ids.len()
                    ));
                    for id in ids {
                        out.push_str(&format!("{p2}  <TRACK Key=\"{id}\"/>\n"));
                    }
                    out.push_str(&format!("{p2}</NODE>\n"));
                }
            }
        }
        out.push_str(&format!("{pad}</NODE>\n"));
    }
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<DJ_PLAYLISTS Version=\"1.0.0\">\n");
    xml.push_str("  <PRODUCT Name=\"rekordbox\" Version=\"7.0.0\" Company=\"AlphaTheta\"/>\n");
    xml.push_str(&format!("  <COLLECTION Entries=\"{}\">\n", tracks.len()));
    for t in &tracks {
        xml.push_str(t);
    }
    xml.push_str("  </COLLECTION>\n  <PLAYLISTS>\n");
    write_folder(&mut xml, "ROOT", &root, 2);
    xml.push_str("  </PLAYLISTS>\n</DJ_PLAYLISTS>\n");
    CollectionXml { xml, in_rekordbox: in_rb, hot_cues: hot }
}

/// Reads rekordbox's library for `req`, or explains in `warnings` why not.
pub fn load_library(req: &ExportRequest, warnings: &mut Vec<String>) -> Library {
    if !req.use_rekordbox {
        return Library::new();
    }
    let db = req.rekordbox_db.clone().filter(|p| p.is_file()).or_else(rekordbox::default_db_path);
    match db {
        Some(db) => match rekordbox::with_plain_db(&db, rekordbox::read_library) {
            Ok(m) => m,
            Err(e) => {
                warnings.push(format!("{e} Exporting without rekordbox's cues and grids."));
                Library::new()
            }
        },
        None => {
            warnings.push("rekordbox's library wasn't found on this computer, so hot cues can't be included.".into());
            Library::new()
        }
    }
}

struct TempFile(PathBuf);
impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp_path(what: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    std::env::temp_dir().join(format!("rb-exp-{}-{nanos}-{what}", std::process::id()))
}

/// A checked request, ready for baken: its XML lives as long as this does.
pub struct Prepared {
    _xml_file: TempFile,
    _settings_dir: Option<TempDir>,
    _browse_file: Option<TempFile>,
    pub options: baken_export::Options,
    pub xml: CollectionXml,
    pub warnings: Vec<String>,
}

fn check_device(req: &ExportRequest) -> Result<PathBuf, String> {
    let dev = PathBuf::from(req.device.trim());
    if !dev.is_dir() {
        return Err(format!("{} is not a drive or folder that exists", dev.display()));
    }
    // Pruning deletes files: only ever on a removable stick, never a disk.
    if req.prune && !crate::drive::is_removable(&dev) {
        return Err("Removing old tracks from the stick (prune) only works on a removable USB drive".into());
    }
    Ok(dev)
}

/// Checks the request, reads rekordbox and writes the XML baken needs.
pub fn prepare(req: &ExportRequest) -> Result<Prepared, String> {
    if req.playlists.iter().all(|p| p.tracks.is_empty()) {
        return Err("The chosen playlists have no tracks".into());
    }
    let device = check_device(req)?;
    if req.mp3 {
        check_ffmpeg(req.ffmpeg.as_deref())?;
    }
    let mut warnings = Vec::new();
    let lib = load_library(req, &mut warnings);
    let share = rekordbox::share_dir();
    let xml = build_xml(req, &lib, share.as_deref());
    let path = temp_path("collection.xml");
    std::fs::write(&path, &xml.xml).map_err(|e| format!("Could not write the export list: {e}"))?;
    let xml_file = TempFile(path.clone());
    let settings_dir = match &req.settings {
        Some(s) => {
            let dir = TempDir(temp_path("settings"));
            std::fs::create_dir_all(&dir.0).map_err(|e| format!("Could not prepare the settings: {e}"))?;
            warnings.extend(crate::settings::write(s, &dir.0)?);
            Some(dir)
        }
        None => None,
    };
    let browse_file = match req.browse.as_ref().filter(|b| !b.is_empty()) {
        Some(b) => {
            let f = TempFile(temp_path("browse.json"));
            std::fs::write(&f.0, b.to_json()?).map_err(|e| format!("Could not prepare the browse menus: {e}"))?;
            Some(f)
        }
        None => None,
    };
    let options = baken_export::Options {
        xml: path.clone(),
        device,
        playlists: Vec::new(),
        anlz_roots: Vec::new(),
        settings_dir: settings_dir.as_ref().map(|d| d.0.clone()),
        // Without settings asked for, leave the stick's own My Settings alone.
        no_settings: settings_dir.is_none(),
        device_name: None,
        cdjsafe: req.mp3,
        generate_analysis: req.generate_analysis,
        prune: req.prune,
        onelibrary: req.one_library,
        artwork: req.artwork,
        my_tags: None,
        browse: browse_file.as_ref().map(|f| f.0.clone()),
    };
    Ok(Prepared { _xml_file: xml_file, _settings_dir: settings_dir, _browse_file: browse_file, options, xml, warnings })
}

/// Points baken at `ffmpeg` (and the ffprobe beside it) and checks it runs.
fn check_ffmpeg(ffmpeg: Option<&Path>) -> Result<(), String> {
    if let Some(ff) = ffmpeg {
        let probe_name = if cfg!(windows) { "ffprobe.exe" } else { "ffprobe" };
        let probe = ff.with_file_name(probe_name);
        let ffprobe = if probe.is_file() { probe } else { PathBuf::from(probe_name) };
        baken_core::set_tools(baken_core::Tools { ffmpeg: ff.to_path_buf(), ffprobe });
    }
    baken_core::check_ffmpeg().map_err(|e| format!("MP3 mode needs ffmpeg ({e}). Install it, or give its path."))
}

/// baken's plan, plus the free-space check it skips on Windows: a stick that
/// fills up halfway leaves a half-written library.
fn plan_checked(p: &Prepared) -> Result<baken_export::Plan, String> {
    let plan = baken_export::plan(&p.options).map_err(|e| e.to_string())?;
    if plan.space_available.is_none() {
        if let Some(free) = crate::drive::free_space(&p.options.device) {
            if plan.space_needed > free {
                return Err(format!(
                    "Not enough space on {}: the export needs {} more and {} is free",
                    p.options.device.display(),
                    crate::drive::human_size(plan.space_needed),
                    crate::drive::human_size(free)
                ));
            }
        }
    }
    Ok(plan)
}

fn summarize(plan: &baken_export::Plan, p: &Prepared) -> ExportSummary {
    ExportSummary {
        playlists: plan.selected.len(),
        tracks: plan.tracks.len(),
        with_rekordbox_analysis: plan.tracks.iter().filter(|t| t.anlz.is_some()).count(),
        generated: plan.tracks.iter().filter(|t| t.anlz.is_none()).count(),
        in_rekordbox: p.xml.in_rekordbox,
        hot_cues: p.xml.hot_cues,
        skipped: plan
            .skipped
            .iter()
            .map(|s| SkippedTrack { name: s.name.clone(), reason: s.reason.to_string() })
            .collect(),
        warnings: p
            .warnings
            .iter()
            .cloned()
            .chain(plan.settings_kept.iter().map(|k| {
                format!(
                    "{} on the stick was saved by a {} ({}), so it was kept instead of the chosen settings",
                    k.file,
                    k.model.trim(),
                    k.version.trim()
                )
            }))
            .collect(),
        space_needed: plan.space_needed,
        space_available: plan.space_available.or_else(|| crate::drive::free_space(&p.options.device)),
        ..Default::default()
    }
}

/// Checks everything and reports what the export would do; writes nothing to the device.
pub fn preview(req: &ExportRequest) -> Result<ExportSummary, String> {
    let p = prepare(req)?;
    let plan = plan_checked(&p)?;
    Ok(summarize(&plan, &p))
}

/// Writes the stick. `progress` hears about every file; `cancel` stops it
/// between files (the summary then says `cancelled`).
pub fn run(req: &ExportRequest, progress: &dyn Progress, cancel: &CancelToken) -> Result<ExportSummary, String> {
    let p = prepare(req)?;
    let plan = plan_checked(&p)?;
    let mut summary = summarize(&plan, &p);
    let report = baken_export::export(&plan, progress, cancel).map_err(|e| e.to_string())?;
    summary.copied = report.copied;
    summary.transcoded = report.transcoded;
    summary.kept = report.kept;
    summary.artwork = report.artwork;
    summary.pruned = report.pruned;
    summary.cancelled = report.cancelled;
    summary.failures =
        report.failures.iter().map(|f| SkippedTrack { name: f.name.clone(), reason: f.message.clone() }).collect();
    summary.warnings.extend(report.unfinished.iter().cloned());
    if report.prune_skipped {
        summary
            .warnings
            .push("Old tracks were not removed from the stick, because some tracks failed or are missing".into());
    }
    if let Some(e) = &report.onelibrary_error {
        summary.warnings.push(format!("OneLibrary (CDJ-3000X / XDJ-AZ / OPUS-QUAD) wasn't written: {e}"));
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real export of a small playlist from this computer's rekordbox into a
    /// folder (never a drive), read-only on rekordbox:
    /// `RB_EXP_TEST_DIR=<empty dir> cargo test export_real_playlist -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn export_real_playlist() {
        let Ok(dir) = std::env::var("RB_EXP_TEST_DIR") else { return };
        let db = rekordbox::default_db_path().expect("master.db");
        let pls = rekordbox::with_plain_db(&db, rekordbox::read_playlists).unwrap();
        let pl = pls.iter().find(|p| (4..=12).contains(&p.tracks.len())).expect("a small playlist");
        let tracks = pl.tracks.iter().map(ExportTrack::from_path).collect();
        let req = ExportRequest::new(
            dir,
            vec![ExportPlaylist { name: pl.name.clone(), folders: vec!["rb-exp test".into()], tracks }],
        );
        let summary = run(&req, &(), &CancelToken::new()).unwrap();
        println!("playlist {:?}: {summary:#?}", pl.name);
    }

    #[test]
    fn hot_cue_numbers_follow_rekordbox_kinds() {
        assert_eq!(hot_cue_num(0), Some(-1));
        assert_eq!(hot_cue_num(1), Some(0));
        assert_eq!(hot_cue_num(3), Some(2));
        assert_eq!(hot_cue_num(4), Some(-1));
        assert_eq!(hot_cue_num(10), Some(8));
        assert_eq!(hot_cue_num(17), Some(15));
        assert_eq!(hot_cue_num(18), None);
        assert_eq!(hot_cue_num(5), Some(3));
        assert_eq!(hot_cue_num(9), Some(7));
    }

    #[test]
    fn hot_cue_colours_take_the_nearest_menu_entry() {
        assert_eq!(hot_cue_rgb(0), None);
        assert_eq!(hot_cue_rgb(0x2a), Some((230, 40, 40)));
        assert_eq!(hot_cue_rgb(43), Some((230, 40, 40)));
        assert_eq!(hot_cue_rgb(8), Some((0, 224, 255)));
    }

    #[test]
    fn pqtz_gives_first_beat_and_tempo_changes() {
        let mut b = vec![0u8; 0x18];
        b[0..4].copy_from_slice(b"PQTZ");
        let beats: [(u16, u16, u32); 4] = [(1, 12800, 70), (2, 12800, 539), (3, 12900, 1008), (4, 12900, 1473)];
        b[0x14..0x18].copy_from_slice(&(beats.len() as u32).to_be_bytes());
        for (n, t, ms) in beats {
            b.extend_from_slice(&n.to_be_bytes());
            b.extend_from_slice(&t.to_be_bytes());
            b.extend_from_slice(&ms.to_be_bytes());
        }
        assert_eq!(
            tempos_from_pqtz(&b),
            vec![
                TempoPoint { start_secs: 0.07, bpm: 128.0, beat_in_bar: 1 },
                TempoPoint { start_secs: 1.008, bpm: 129.0, beat_in_bar: 3 },
            ]
        );
    }

    #[test]
    fn request_json_needs_only_device_and_paths() {
        let req: ExportRequest = serde_json::from_str(
            r#"{"device": "E:\\", "playlists": [{"name": "Friday", "tracks": [{"path": "C:/a.mp3"}]}]}"#,
        )
        .unwrap();
        assert!(req.artwork && req.one_library && req.generate_analysis && req.use_rekordbox && !req.prune);
        assert_eq!(req.playlists[0].tracks[0].path, "C:/a.mp3");
    }

    #[test]
    fn xml_parses_back_with_tree_cues_and_grid() {
        let req = ExportRequest::new(
            ".",
            vec![
                ExportPlaylist {
                    name: "Warm-up".into(),
                    folders: vec!["Sets".into()],
                    tracks: vec![ExportTrack {
                        path: "C:/Music/A & B.mp3".into(),
                        title: "Song".into(),
                        artist: "Max Korzh".into(),
                        genre: "RU".into(),
                        key: "Am".into(),
                        bpm: 128.0,
                        year: "2016".into(),
                        duration: 200.0,
                        rating: 4,
                        ..Default::default()
                    }],
                },
                ExportPlaylist { name: "Peak".into(), folders: vec!["Sets".into()], tracks: vec![] },
            ],
        );
        let mut lib = Library::new();
        lib.insert(
            norm_path("C:/Music/A & B.mp3"),
            RbTrack {
                title: "Song".into(),
                rating: 4,
                cues: vec![
                    RbCue {
                        kind: 1,
                        in_ms: 61022,
                        out_ms: -1,
                        color_index: 0x2a,
                        color: -1,
                        active: false,
                        comment: "Drop".into(),
                    },
                    RbCue {
                        kind: 0,
                        in_ms: 70,
                        out_ms: 8581,
                        color_index: 0,
                        color: 1,
                        active: false,
                        comment: String::new(),
                    },
                    RbCue {
                        kind: 4,
                        in_ms: 30000,
                        out_ms: 37500,
                        color_index: 0,
                        color: -1,
                        active: false,
                        comment: "Build".into(),
                    },
                ],
                ..Default::default()
            },
        );
        let out = build_xml(&req, &lib, None);
        assert_eq!((out.in_rekordbox, out.hot_cues), (1, 1));
        let parsed = baken_export::collection::Library::parse(out.xml.as_bytes()).expect("baken reads our XML");
        assert_eq!(parsed.tracks.len(), 1);
        let t = &parsed.tracks[0];
        assert_eq!(t.location.replace('\\', "/"), "C:/Music/A & B.mp3");
        assert_eq!(t.rating, 204);
        assert_eq!(t.cues.len(), 3);
        let hot = t.cues.iter().find(|c| c.num == 0).unwrap();
        assert!((hot.start - 61.022).abs() < 1e-6);
        assert_eq!(hot.rgb, Some((230, 40, 40)));
        // The memory loop keeps its colour (rekordbox `Color` 1 = red, baken's 2nd).
        let lp = t.cues.iter().find(|c| c.num == -1 && c.start < 1.0).unwrap();
        assert_eq!((lp.kind, lp.colour, lp.marked), (4, Some(2), false));
        // Kind 4 becomes the Active Loop, its name without the marker.
        let active = baken_export::collection::active_loop(&t.cues).expect("an active loop");
        assert_eq!((active.start, active.end, active.name.as_str()), (30.0, Some(37.5), "Build"));
        let names: Vec<&str> = parsed.playlists.iter().map(|p| p.path.as_str()).collect();
        assert!(names.iter().any(|p| p.ends_with("Warm-up")), "{names:?}");
        let warm = parsed.playlists.iter().find(|p| p.name == "Warm-up").unwrap();
        assert_eq!(warm.track_ids, vec![1]);
    }

    #[test]
    fn prune_is_refused_off_a_removable_drive() {
        let mut req = ExportRequest::new(
            std::env::temp_dir().to_string_lossy(),
            vec![ExportPlaylist { name: "x".into(), folders: vec![], tracks: vec![ExportTrack::from_path("a.mp3")] }],
        );
        req.prune = true;
        req.use_rekordbox = false;
        assert!(prepare(&req).err().unwrap().contains("removable"));
    }
}
