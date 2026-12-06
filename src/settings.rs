//! The settings a stick carries for the players and mixer: what rekordbox
//! calls "My Settings" (`MYSETTING.DAT`, `MYSETTING2.DAT`, `DJMMYSETTING.DAT`)
//! and the stick's display settings (`DEVSETTING.DAT`): locks, waveform
//! colour and position, fader curves, auto cue, quantize, and so on.
//!
//! Each file is a 104-byte header (`len_strings`, brand, software, version as
//! 32-byte fields, `len_data`), a fixed-size body, a CRC-16/XMODEM and two
//! zero bytes. The CRC covers the body, except in `DJMMYSETTING.DAT`, where it
//! covers the header too. Field offsets and values follow pyrekordbox (MIT)
//! and rekordcrate's documentation of the format.
//!
//! [`write`] starts from rekordbox's own files (so the stick gets the
//! preferences you set in rekordbox) or from the players' factory defaults,
//! changes the values asked for, and writes all four; baken then checks and
//! copies them to the stick.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// One of the four settings files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum File {
    MySetting,
    MySetting2,
    DjmMySetting,
    DevSetting,
}

impl File {
    pub const ALL: [File; 4] = [File::MySetting, File::MySetting2, File::DjmMySetting, File::DevSetting];

    pub fn name(self) -> &'static str {
        match self {
            File::MySetting => "MYSETTING.DAT",
            File::MySetting2 => "MYSETTING2.DAT",
            File::DjmMySetting => "DJMMYSETTING.DAT",
            File::DevSetting => "DEVSETTING.DAT",
        }
    }

    fn body_len(self) -> usize {
        match self {
            File::DjmMySetting => 52,
            File::DevSetting => 32,
            _ => 40,
        }
    }

    fn brand(self) -> &'static str {
        match self {
            File::DjmMySetting => "PioneerDJ",
            File::DevSetting => "PIONEER DJ",
            _ => "PIONEER",
        }
    }

    fn version(self) -> &'static str {
        match self {
            File::DjmMySetting => "1.000",
            File::DevSetting => "7.2.11",
            _ => "0.001",
        }
    }

    /// The body before any setting is applied: fixed leading bytes and the
    /// constant bytes between fields, as rekordbox writes them.
    fn blank_body(self) -> Vec<u8> {
        let mut b = vec![0u8; self.body_len()];
        match self {
            File::MySetting => {
                b[..8].copy_from_slice(&[0x78, 0x56, 0x34, 0x12, 0x02, 0x00, 0x00, 0x00]);
                b[13] = 0x01;
                b[17..20].copy_from_slice(&[0x01, 0x01, 0x01]);
            }
            File::MySetting2 => b[11] = 0x81,
            File::DjmMySetting => {
                b[..12].copy_from_slice(&[0x78, 0x56, 0x34, 0x12, 0x01, 0x00, 0x00, 0x00, 0x20, 0x00, 0x00, 0x00])
            }
            File::DevSetting => {
                b[..9].copy_from_slice(&[0x78, 0x56, 0x34, 0x12, 0x01, 0x00, 0x00, 0x00, 0x01]);
                b[11] = 0x01;
            }
        }
        b
    }
}

/// Where a setting shows up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Group {
    Player,
    Display,
    Mixer,
}

/// One setting: its key, the file and body offset it lives at, and its values
/// as `(key, label, byte)`.
#[derive(Debug, Clone, Serialize)]
pub struct Setting {
    pub key: &'static str,
    pub label: &'static str,
    pub group: Group,
    #[serde(skip)]
    pub file: File,
    #[serde(skip)]
    pub offset: usize,
    pub values: &'static [(&'static str, &'static str, u8)],
    /// The players' factory default.
    pub default: &'static str,
}

impl Setting {
    pub fn value_keys(&self) -> Vec<&'static str> {
        self.values.iter().map(|v| v.0).collect()
    }

    fn byte(&self, value: &str) -> Option<u8> {
        let v = value.trim().to_ascii_lowercase().replace(['_', ' '], "-");
        self.values.iter().find(|(k, l, _)| *k == v || l.eq_ignore_ascii_case(value.trim())).map(|x| x.2)
    }

    fn key_of(&self, byte: u8) -> Option<&'static str> {
        self.values.iter().find(|v| v.2 == byte).map(|v| v.0)
    }
}

const OFF_ON: &[(&str, &str, u8)] = &[("off", "Off", 0x80), ("on", "On", 0x81)];
const UNLOCK_LOCK: &[(&str, &str, u8)] = &[("unlock", "Unlock", 0x80), ("lock", "Lock", 0x81)];
const OFF_DARK_BRIGHT: &[(&str, &str, u8)] =
    &[("off", "Off", 0x80), ("dark", "1 (Dark)", 0x81), ("bright", "2 (Bright)", 0x82)];
const ONE_TO_FIVE: &[(&str, &str, u8)] =
    &[("1", "1", 0x81), ("2", "2", 0x82), ("3", "3", 0x83), ("4", "4", 0x84), ("5", "5", 0x85)];

use File::*;
use Group::*;

/// Every setting rb-exp can write.
pub const SETTINGS: &[Setting] = &[
    // -- Players: MYSETTING.DAT --
    Setting {
        key: "eject-lock",
        label: "Eject/Load lock",
        group: Player,
        file: MySetting,
        offset: 21,
        values: UNLOCK_LOCK,
        default: "unlock",
    },
    Setting {
        key: "needle-lock",
        label: "Needle lock",
        group: Player,
        file: MySetting,
        offset: 29,
        values: UNLOCK_LOCK,
        default: "lock",
    },
    Setting {
        key: "quantize",
        label: "Quantize",
        group: Player,
        file: MySetting,
        offset: 10,
        values: OFF_ON,
        default: "on",
    },
    Setting {
        key: "quantize-beat-value",
        label: "Quantize beat value",
        group: Player,
        file: MySetting,
        offset: 24,
        values: &[
            ("1", "1 Beat", 0x80),
            ("1/2", "1/2 Beat", 0x81),
            ("1/4", "1/4 Beat", 0x82),
            ("1/8", "1/8 Beat", 0x83),
        ],
        default: "1",
    },
    Setting { key: "sync", label: "Sync", group: Player, file: MySetting, offset: 22, values: OFF_ON, default: "off" },
    Setting {
        key: "auto-cue",
        label: "Auto cue",
        group: Player,
        file: MySetting,
        offset: 34,
        values: OFF_ON,
        default: "on",
    },
    Setting {
        key: "auto-cue-level",
        label: "Auto cue level",
        group: Player,
        file: MySetting,
        offset: 11,
        values: &[
            ("-36db", "-36dB", 0x80),
            ("-42db", "-42dB", 0x81),
            ("-48db", "-48dB", 0x82),
            ("-54db", "-54dB", 0x83),
            ("-60db", "-60dB", 0x84),
            ("-66db", "-66dB", 0x85),
            ("-72db", "-72dB", 0x86),
            ("-78db", "-78dB", 0x87),
            ("memory", "Memory", 0x88),
        ],
        default: "memory",
    },
    Setting {
        key: "hot-cue-autoload",
        label: "Hot cue auto load",
        group: Player,
        file: MySetting,
        offset: 25,
        values: &[("off", "Off", 0x80), ("on", "On", 0x81), ("rekordbox", "rekordbox SETTING", 0x82)],
        default: "on",
    },
    Setting {
        key: "hot-cue-color",
        label: "Hot cue colour",
        group: Player,
        file: MySetting,
        offset: 26,
        values: OFF_ON,
        default: "off",
    },
    Setting {
        key: "play-mode",
        label: "Play mode",
        group: Player,
        file: MySetting,
        offset: 23,
        values: &[("continue", "Continue", 0x80), ("single", "Single", 0x81)],
        default: "single",
    },
    Setting {
        key: "time-mode",
        label: "Time display",
        group: Player,
        file: MySetting,
        offset: 32,
        values: &[("elapsed", "Elapsed", 0x80), ("remain", "Remain", 0x81)],
        default: "remain",
    },
    Setting {
        key: "jog-mode",
        label: "Jog mode",
        group: Player,
        file: MySetting,
        offset: 33,
        values: &[("cdj", "CDJ", 0x80), ("vinyl", "Vinyl", 0x81)],
        default: "vinyl",
    },
    Setting {
        key: "master-tempo",
        label: "Master tempo",
        group: Player,
        file: MySetting,
        offset: 35,
        values: OFF_ON,
        default: "off",
    },
    Setting {
        key: "tempo-range",
        label: "Tempo range",
        group: Player,
        file: MySetting,
        offset: 36,
        values: &[("6", "±6%", 0x80), ("10", "±10%", 0x81), ("16", "±16%", 0x82), ("wide", "Wide", 0x83)],
        default: "10",
    },
    Setting {
        key: "phase-meter",
        label: "Phase meter",
        group: Display,
        file: MySetting,
        offset: 37,
        values: &[("type1", "Type 1", 0x80), ("type2", "Type 2", 0x81)],
        default: "type1",
    },
    Setting {
        key: "on-air-display",
        label: "On air display",
        group: Display,
        file: MySetting,
        offset: 8,
        values: OFF_ON,
        default: "on",
    },
    Setting {
        key: "lcd-brightness",
        label: "LCD brightness",
        group: Display,
        file: MySetting,
        offset: 9,
        values: ONE_TO_FIVE,
        default: "3",
    },
    Setting {
        key: "jog-ring-brightness",
        label: "Jog ring brightness",
        group: Display,
        file: MySetting,
        offset: 14,
        values: OFF_DARK_BRIGHT,
        default: "bright",
    },
    Setting {
        key: "jog-ring-indicator",
        label: "Jog ring indicator",
        group: Display,
        file: MySetting,
        offset: 15,
        values: OFF_ON,
        default: "on",
    },
    Setting {
        key: "slip-flashing",
        label: "Slip flashing",
        group: Display,
        file: MySetting,
        offset: 16,
        values: OFF_ON,
        default: "on",
    },
    Setting {
        key: "disc-slot-illumination",
        label: "Disc slot illumination",
        group: Display,
        file: MySetting,
        offset: 20,
        values: OFF_DARK_BRIGHT,
        default: "bright",
    },
    Setting {
        key: "language",
        label: "Language",
        group: Display,
        file: MySetting,
        offset: 12,
        values: &[
            ("english", "English", 0x81),
            ("french", "Français", 0x82),
            ("german", "Deutsch", 0x83),
            ("italian", "Italiano", 0x84),
            ("dutch", "Nederlands", 0x85),
            ("spanish", "Español", 0x86),
            ("russian", "Русский", 0x87),
            ("korean", "한국어", 0x88),
            ("chinese-simplified", "简体中文", 0x89),
            ("chinese-traditional", "繁體中文", 0x8a),
            ("japanese", "日本語", 0x8b),
            ("portuguese", "Português", 0x8c),
            ("swedish", "Svenska", 0x8d),
            ("czech", "Čeština", 0x8e),
            ("hungarian", "Magyar", 0x8f),
            ("danish", "Dansk", 0x90),
            ("greek", "Ελληνικά", 0x91),
            ("turkish", "Türkçe", 0x92),
        ],
        default: "english",
    },
    // -- Players: MYSETTING2.DAT --
    Setting {
        key: "vinyl-speed-adjust",
        label: "Vinyl speed adjust",
        group: Player,
        file: MySetting2,
        offset: 0,
        values: &[("touch-release", "Touch & Release", 0x80), ("touch", "Touch", 0x81), ("release", "Release", 0x82)],
        default: "touch",
    },
    Setting {
        key: "beat-jump-beat-value",
        label: "Beat jump beat value",
        group: Player,
        file: MySetting2,
        offset: 12,
        values: &[
            ("1/2", "1/2 Beat", 0x80),
            ("1", "1 Beat", 0x81),
            ("2", "2 Beat", 0x82),
            ("4", "4 Beat", 0x83),
            ("8", "8 Beat", 0x84),
            ("16", "16 Beat", 0x85),
            ("32", "32 Beat", 0x86),
            ("64", "64 Beat", 0x87),
        ],
        default: "16",
    },
    Setting {
        key: "jog-display-mode",
        label: "Jog display mode",
        group: Display,
        file: MySetting2,
        offset: 1,
        values: &[
            ("auto", "Auto", 0x80),
            ("info", "Info", 0x81),
            ("simple", "Simple", 0x82),
            ("artwork", "Artwork", 0x83),
        ],
        default: "auto",
    },
    Setting {
        key: "pad-brightness",
        label: "Pad/button brightness",
        group: Display,
        file: MySetting2,
        offset: 2,
        values: &[("1", "1", 0x81), ("2", "2", 0x82), ("3", "3", 0x83), ("4", "4", 0x84)],
        default: "3",
    },
    Setting {
        key: "jog-lcd-brightness",
        label: "Jog LCD brightness",
        group: Display,
        file: MySetting2,
        offset: 3,
        values: ONE_TO_FIVE,
        default: "3",
    },
    Setting {
        key: "waveform-divisions",
        label: "Waveform divisions",
        group: Display,
        file: MySetting2,
        offset: 4,
        values: &[("time-scale", "Time Scale", 0x80), ("phrase", "Phrase", 0x81)],
        default: "phrase",
    },
    Setting {
        key: "waveform",
        label: "Waveform / phase meter",
        group: Display,
        file: MySetting2,
        offset: 10,
        values: &[("waveform", "Waveform", 0x80), ("phase-meter", "Phase Meter", 0x81)],
        default: "waveform",
    },
    // -- Stick display: DEVSETTING.DAT --
    Setting {
        key: "waveform-color",
        label: "Waveform colour",
        group: Display,
        file: DevSetting,
        offset: 10,
        values: &[("blue", "Blue", 0x01), ("rgb", "RGB", 0x03), ("3band", "3Band", 0x04)],
        default: "blue",
    },
    Setting {
        key: "waveform-position",
        label: "Waveform current position",
        group: Display,
        file: DevSetting,
        offset: 13,
        values: &[("center", "Center", 0x01), ("left", "Left", 0x02)],
        default: "center",
    },
    Setting {
        key: "overview-waveform",
        label: "Overview waveform",
        group: Display,
        file: DevSetting,
        offset: 9,
        values: &[("half", "Half Waveform", 0x01), ("full", "Full Waveform", 0x02)],
        default: "half",
    },
    Setting {
        key: "key-display",
        label: "Key display format",
        group: Display,
        file: DevSetting,
        offset: 12,
        values: &[("classic", "Classic", 0x01), ("alphanumeric", "Alphanumeric", 0x02)],
        default: "classic",
    },
    // -- Mixer: DJMMYSETTING.DAT --
    Setting {
        key: "channel-fader-curve",
        label: "Channel fader curve",
        group: Mixer,
        file: DjmMySetting,
        offset: 12,
        values: &[("steep-top", "Steep Top", 0x80), ("linear", "Linear", 0x81), ("steep-bottom", "Steep Bottom", 0x82)],
        default: "linear",
    },
    Setting {
        key: "crossfader-curve",
        label: "Crossfader curve",
        group: Mixer,
        file: DjmMySetting,
        offset: 13,
        values: &[
            ("constant-power", "Constant Power", 0x80),
            ("slow-cut", "Slow Cut", 0x81),
            ("fast-cut", "Fast Cut", 0x82),
        ],
        default: "fast-cut",
    },
    Setting {
        key: "long-fader-curve",
        label: "Channel fader curve (long fader)",
        group: Mixer,
        file: DjmMySetting,
        offset: 24,
        values: &[("exponential", "Exponential", 0x80), ("smooth", "Smooth", 0x81), ("linear", "Linear", 0x82)],
        default: "exponential",
    },
    Setting {
        key: "headphones-pre-eq",
        label: "Headphones cue",
        group: Mixer,
        file: DjmMySetting,
        offset: 14,
        values: &[("post-eq", "Post EQ", 0x80), ("pre-eq", "Pre EQ", 0x81)],
        default: "post-eq",
    },
    Setting {
        key: "headphones-mono-split",
        label: "Headphones mono split",
        group: Mixer,
        file: DjmMySetting,
        offset: 15,
        values: &[("stereo", "Stereo", 0x80), ("mono-split", "Mono Split", 0x81)],
        default: "stereo",
    },
    Setting {
        key: "beat-fx-quantize",
        label: "Beat FX quantize",
        group: Mixer,
        file: DjmMySetting,
        offset: 16,
        values: OFF_ON,
        default: "on",
    },
    Setting {
        key: "mic-low-cut",
        label: "Mic low cut",
        group: Mixer,
        file: DjmMySetting,
        offset: 17,
        values: OFF_ON,
        default: "on",
    },
    Setting {
        key: "talk-over-mode",
        label: "Talk over mode",
        group: Mixer,
        file: DjmMySetting,
        offset: 18,
        values: &[("advanced", "Advanced", 0x80), ("normal", "Normal", 0x81)],
        default: "advanced",
    },
    Setting {
        key: "talk-over-level",
        label: "Talk over level",
        group: Mixer,
        file: DjmMySetting,
        offset: 19,
        values: &[("-24db", "-24dB", 0x80), ("-18db", "-18dB", 0x81), ("-12db", "-12dB", 0x82), ("-6db", "-6dB", 0x83)],
        default: "-18db",
    },
    Setting {
        key: "midi-channel",
        label: "MIDI channel",
        group: Mixer,
        file: DjmMySetting,
        offset: 20,
        values: &[
            ("1", "1", 0x80),
            ("2", "2", 0x81),
            ("3", "3", 0x82),
            ("4", "4", 0x83),
            ("5", "5", 0x84),
            ("6", "6", 0x85),
            ("7", "7", 0x86),
            ("8", "8", 0x87),
            ("9", "9", 0x88),
            ("10", "10", 0x89),
            ("11", "11", 0x8a),
            ("12", "12", 0x8b),
            ("13", "13", 0x8c),
            ("14", "14", 0x8d),
            ("15", "15", 0x8e),
            ("16", "16", 0x8f),
        ],
        default: "1",
    },
    Setting {
        key: "midi-button-type",
        label: "MIDI button type",
        group: Mixer,
        file: DjmMySetting,
        offset: 21,
        values: &[("toggle", "Toggle", 0x80), ("trigger", "Trigger", 0x81)],
        default: "toggle",
    },
    Setting {
        key: "mixer-display-brightness",
        label: "Mixer display brightness",
        group: Mixer,
        file: DjmMySetting,
        offset: 22,
        values: &[
            ("white", "White", 0x80),
            ("1", "1", 0x81),
            ("2", "2", 0x82),
            ("3", "3", 0x83),
            ("4", "4", 0x84),
            ("5", "5", 0x85),
        ],
        default: "5",
    },
    Setting {
        key: "mixer-indicator-brightness",
        label: "Mixer indicator brightness",
        group: Mixer,
        file: DjmMySetting,
        offset: 23,
        values: &[("1", "1", 0x80), ("2", "2", 0x81), ("3", "3", 0x82)],
        default: "3",
    },
];

/// The setting called `key` (case, `_` and spaces don't matter).
pub fn find(key: &str) -> Option<&'static Setting> {
    let k = key.trim().to_ascii_lowercase().replace(['_', ' '], "-");
    SETTINGS.iter().find(|s| s.key == k)
}

/// What to write: values by setting key (e.g. `"waveform-color": "rgb"`), on
/// top of rekordbox's own settings or the players' factory defaults.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerSettings {
    /// Start from the players' factory defaults instead of rekordbox's own My
    /// Settings (its Preferences > DJ System).
    #[serde(default)]
    pub factory_defaults: bool,
    #[serde(default)]
    pub values: BTreeMap<String, String>,
}

impl PlayerSettings {
    /// Every value must name a known setting and one of its values.
    pub fn check(&self) -> Result<(), String> {
        for (k, v) in &self.values {
            let s = find(k).ok_or_else(|| format!("Unknown setting \"{k}\" (see `rb-exp settings`)"))?;
            if s.byte(v).is_none() {
                return Err(format!("\"{v}\" isn't a value of {k}; use one of: {}", s.value_keys().join(", ")));
            }
        }
        Ok(())
    }
}

/// CRC-16/XMODEM (poly 0x1021, init 0).
fn crc16_xmodem(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
        }
    }
    crc
}

fn field(s: &str) -> [u8; 32] {
    let mut f = [0u8; 32];
    f[..s.len()].copy_from_slice(s.as_bytes());
    f
}

/// A whole file from a header and body: the header as `header` has it (or a
/// rekordbox one), the checksum recomputed.
fn assemble(file: File, header: Option<&[u8]>, body: &[u8]) -> Vec<u8> {
    let mut out = match header {
        Some(h) => h[..104].to_vec(),
        None => {
            let mut h = Vec::with_capacity(104);
            h.extend_from_slice(&0x60u32.to_le_bytes());
            h.extend_from_slice(&field(file.brand()));
            h.extend_from_slice(&field("rekordbox"));
            h.extend_from_slice(&field(file.version()));
            h.extend_from_slice(&(file.body_len() as u32).to_le_bytes());
            h
        }
    };
    out.extend_from_slice(body);
    let crc = if file == File::DjmMySetting { crc16_xmodem(&out) } else { crc16_xmodem(body) };
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&[0, 0]);
    out
}

/// rekordbox's own copy of `file`, if it is there and whole.
fn read_existing(dir: &Path, file: File) -> Option<Vec<u8>> {
    let b = std::fs::read(dir.join(file.name())).ok()?;
    (b.len() == 104 + file.body_len() + 4 && baken_export::settings::validate(&dir.join(file.name())).is_ok())
        .then_some(b)
}

/// The players' factory defaults for one file.
fn factory_body(file: File) -> Vec<u8> {
    let mut body = file.blank_body();
    for s in SETTINGS.iter().filter(|s| s.file == file) {
        body[s.offset] = s.byte(s.default).expect("default is one of the values");
    }
    body
}

/// Where rekordbox keeps the My Settings it puts on sticks, if it does.
pub fn rekordbox_dir() -> Option<PathBuf> {
    baken_export::settings::locate(None).ok()
}

/// The current value of every setting in rekordbox's own files (its
/// preferences), or `None` where rekordbox isn't installed.
pub fn rekordbox_values() -> Option<BTreeMap<&'static str, &'static str>> {
    let dir = rekordbox_dir()?;
    let mut out = BTreeMap::new();
    for file in File::ALL {
        let Some(b) = read_existing(&dir, file) else { continue };
        for s in SETTINGS.iter().filter(|s| s.file == file) {
            if let Some(v) = s.key_of(b[104 + s.offset]) {
                out.insert(s.key, v);
            }
        }
    }
    Some(out)
}

/// Writes the four settings files (and rekordbox's `djprofile.nxs`, when
/// starting from rekordbox's) into `out`. Returns notes for the summary.
pub fn write(settings: &PlayerSettings, out: &Path) -> Result<Vec<String>, String> {
    settings.check()?;
    let mut notes = Vec::new();
    let base = if settings.factory_defaults { None } else { rekordbox_dir() };
    if !settings.factory_defaults && base.is_none() {
        notes.push(
            "rekordbox's My Settings weren't found, so the players' factory defaults are the starting point".into(),
        );
    }
    for file in File::ALL {
        let existing = base.as_deref().and_then(|d| read_existing(d, file));
        let (header, mut body) = match &existing {
            Some(b) => (Some(&b[..104]), b[104..104 + file.body_len()].to_vec()),
            None => (None, factory_body(file)),
        };
        for (k, v) in &settings.values {
            let s = find(k).expect("checked");
            if s.file == file {
                body[s.offset] = s.byte(v).expect("checked");
            }
        }
        let bytes = assemble(file, header, &body);
        std::fs::write(out.join(file.name()), bytes).map_err(|e| format!("Couldn't write {}: {e}", file.name()))?;
    }
    if let Some(dir) = &base {
        let profile = dir.join("djprofile.nxs");
        if profile.is_file() {
            let _ = std::fs::copy(&profile, out.join("djprofile.nxs"));
        }
    }
    Ok(notes)
}

/// The browse menus a player shows: which categories it lists and which keys
/// it sorts by, in this order. `None` keeps what the stick has (or
/// rekordbox's defaults).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowseMenus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub categories: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<Vec<String>>,
}

impl BrowseMenus {
    pub fn is_empty(&self) -> bool {
        self.categories.is_none() && self.sort.is_none()
    }

    /// The JSON file baken reads; `Err` if a name isn't one a player knows.
    pub fn to_json(&self) -> Result<String, String> {
        let json = serde_json_lite(self);
        baken_export::browse::Browse::parse(&json).map_err(|e| format!("Browse menus: {e:#}"))?;
        Ok(json)
    }
}

/// Every category a player can list, and every key it can sort by.
pub fn browse_names() -> (Vec<&'static str>, Vec<&'static str>) {
    (baken_export::browse::categories(), baken_export::browse::sorts())
}

/// `{"categories": [...], "sort": [...]}` without pulling serde_json into the library.
fn serde_json_lite(b: &BrowseMenus) -> String {
    let list = |v: &[String]| {
        let items: Vec<String> =
            v.iter().map(|s| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))).collect();
        format!("[{}]", items.join(", "))
    };
    let mut parts = Vec::new();
    if let Some(c) = &b.categories {
        parts.push(format!("\"categories\": {}", list(c)));
    }
    if let Some(s) = &b.sort {
        parts.push(format!("\"sort\": {}", list(s)));
    }
    format!("{{{}}}", parts.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rb-exp-settings-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn every_setting_fits_its_file_and_has_its_default() {
        for s in SETTINGS {
            assert!(s.offset < s.file.body_len(), "{}", s.key);
            assert!(s.byte(s.default).is_some(), "{} default", s.key);
            let fixed = s.file.blank_body();
            assert_eq!(fixed[s.offset], 0, "{} sits on a fixed byte", s.key);
        }
        let mut keys: Vec<_> = SETTINGS.iter().map(|s| s.key).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), SETTINGS.len(), "duplicate keys");
    }

    #[test]
    fn factory_files_pass_bakens_checks_and_carry_the_choices() {
        let dir = scratch("factory");
        let mut values = BTreeMap::new();
        values.insert("waveform-color".into(), "rgb".into());
        values.insert("eject_lock".into(), "Lock".into());
        values.insert("crossfader-curve".into(), "constant-power".into());
        values.insert("quantize-beat-value".into(), "1/4".into());
        write(&PlayerSettings { factory_defaults: true, values }, &dir).unwrap();
        for f in File::ALL {
            baken_export::settings::validate(&dir.join(f.name())).unwrap_or_else(|e| panic!("{}: {e:#}", f.name()));
        }
        let dev = std::fs::read(dir.join("DEVSETTING.DAT")).unwrap();
        assert_eq!(dev.len(), 140);
        assert_eq!(&dev[104..113], &[0x78, 0x56, 0x34, 0x12, 0x01, 0x00, 0x00, 0x00, 0x01]);
        assert_eq!(dev[104 + 10], 0x03);
        let my = std::fs::read(dir.join("MYSETTING.DAT")).unwrap();
        assert_eq!((my[104 + 21], my[104 + 24], my[104 + 29]), (0x81, 0x82, 0x81));
        let djm = std::fs::read(dir.join("DJMMYSETTING.DAT")).unwrap();
        assert_eq!(djm[104 + 13], 0x80);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bad_keys_and_values_are_refused_with_the_choices() {
        let mut values = BTreeMap::new();
        values.insert("waveform-color".into(), "purple".into());
        let e = PlayerSettings { factory_defaults: true, values }.check().unwrap_err();
        assert!(e.contains("blue, rgb, 3band"), "{e}");
        let mut values = BTreeMap::new();
        values.insert("nope".into(), "on".into());
        assert!(PlayerSettings { factory_defaults: true, values }.check().is_err());
    }

    #[test]
    fn browse_menus_become_bakens_json() {
        let b = BrowseMenus {
            categories: Some(vec!["Artist".into(), "BPM".into(), "playlist".into()]),
            sort: Some(vec!["default".into(), "bpm".into()]),
        };
        let parsed = baken_export::browse::Browse::parse(&b.to_json().unwrap()).unwrap();
        assert_eq!(parsed.categories().unwrap().len(), 3);
        assert!(BrowseMenus { categories: Some(vec!["Nope".into()]), sort: None }.to_json().is_err());
    }

    /// rekordbox's own files on this computer survive a no-change rewrite byte
    /// for byte (skips where rekordbox isn't installed).
    #[test]
    fn rekordbox_files_round_trip() {
        let Some(src) = rekordbox_dir() else { return };
        let dir = scratch("rb");
        write(&PlayerSettings::default(), &dir).unwrap();
        for f in File::ALL {
            if let Some(orig) = read_existing(&src, f) {
                assert_eq!(std::fs::read(dir.join(f.name())).unwrap(), orig, "{}", f.name());
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
