//! Read-only access to rekordbox 6/7's `master.db` (SQLCipher 4).
//!
//! The file is never opened in place: it is decrypted page by page into a
//! temp SQLite file ([`crate::sqlcipher`], HMAC-verified), read with plain
//! rusqlite, and the temp file is deleted. Nothing here ever writes to
//! rekordbox's database.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, Row};
use serde::Serialize;

use crate::sqlcipher::{decrypt_database, REKORDBOX_PASSPHRASE};

/// rekordbox's own folder (`%APPDATA%\Pioneer\rekordbox`, `~/Library/Pioneer/rekordbox`).
fn rekordbox_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let p = std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("Pioneer").join("rekordbox"));
    #[cfg(target_os = "macos")]
    let p = std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library").join("Pioneer").join("rekordbox"));
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let p: Option<PathBuf> = None;
    p
}

/// `master.db` where rekordbox keeps it, if it exists on this computer.
pub fn default_db_path() -> Option<PathBuf> {
    rekordbox_dir().map(|d| d.join("master.db")).filter(|p| p.is_file())
}

/// rekordbox's local analysis cache, which `djmdContent.AnalysisDataPath` is relative to.
pub fn share_dir() -> Option<PathBuf> {
    rekordbox_dir().map(|d| d.join("share"))
}

/// Deletes the decrypted copy when dropped, so a failed read can't leave a
/// whole library as an unencrypted file in the temp folder.
struct TempDb(PathBuf);
impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn temp_name() -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    std::env::temp_dir().join(format!("rb-exp-{}-{nanos}.db", std::process::id()))
}

/// Runs `f` on a read-only, decrypted copy of `db` (deleted afterwards).
pub fn with_plain_db<T>(db: &Path, f: impl FnOnce(&Connection) -> Result<T, String>) -> Result<T, String> {
    let tmp = TempDb(temp_name());
    decrypt_database(db, &tmp.0, REKORDBOX_PASSPHRASE).map_err(|e| {
        format!("Couldn't read rekordbox's library ({e}). If rekordbox is open, close it and try again.")
    })?;
    let conn = Connection::open_with_flags(&tmp.0, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| e.to_string())?;
    let out = f(&conn);
    drop(conn);
    out
}

/// rekordbox's eight track colours (`djmdContent.ColorID` 1-8, in the order its
/// colour picker shows them) as the RGB values its rekordbox.xml format uses.
/// `djmdColor` only carries the user's *names* for them, not the RGB, so the
/// table is fixed here. 0 = no colour.
pub const COLOR_RGB: [&str; 8] =
    ["#ff007f", "#ff0000", "#ffa500", "#ffff00", "#00ff00", "#25fde9", "#0000ff", "#660099"];

/// What `master.db` knows about one file.
#[derive(Debug, Clone, Default)]
pub struct RbTrack {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub genre: String,
    pub key: String,
    pub composer: String,
    pub label: String,
    pub remixer: String,
    /// BPM x 100; 0 = not analysed.
    pub bpm_x100: i64,
    /// Seconds.
    pub length: i64,
    pub bitrate: i64,
    pub sample_rate: i64,
    pub year: i64,
    /// 0-5 stars.
    pub rating: i64,
    pub comment: String,
    /// `djmdContent.ColorID`, 1-8 index into [`COLOR_RGB`].
    pub color_id: String,
    /// `djmdContent.AnalysisDataPath`, relative to [`share_dir`].
    pub analysis: String,
    pub cues: Vec<RbCue>,
}

/// One `djmdCue` row.
#[derive(Debug, Clone)]
pub struct RbCue {
    /// 0 = memory cue, 1-3 = hot cue A-C, 4 = the memory loop set as the
    /// track's Active Loop, 5-9 = hot cue D-H, 10-17 = hot cue I-P.
    pub kind: i64,
    pub in_ms: i64,
    /// > `in_ms` makes it a loop; -1 or 0 = none.
    pub out_ms: i64,
    /// `ColorTableIndex`, the hot cue colour; 0 = none.
    pub color_index: i64,
    /// `Color`, a memory cue's colour: 0-7 = pink, red, orange, yellow, green,
    /// aqua, blue, purple; -1 or 255 = none.
    pub color: i64,
    /// `ActiveLoop` is set.
    pub active: bool,
    pub comment: String,
}

struct RbCueRow {
    content: String,
    cue: RbCue,
}

/// Every track in the library, keyed by [`norm_path`] of its file.
pub type Library = HashMap<String, RbTrack>;

/// The key [`Library`] uses: forward slashes, lower case.
pub fn norm_path(p: &str) -> String {
    p.replace('\\', "/").to_lowercase()
}

/// A column as text, whatever type this rekordbox version stores it as.
pub(crate) fn text(r: &Row, i: usize) -> rusqlite::Result<String> {
    Ok(match r.get_ref(i)? {
        rusqlite::types::ValueRef::Null => String::new(),
        rusqlite::types::ValueRef::Integer(n) => n.to_string(),
        rusqlite::types::ValueRef::Real(f) => f.to_string(),
        rusqlite::types::ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
        rusqlite::types::ValueRef::Blob(_) => String::new(),
    })
}

fn num(r: &Row, i: usize) -> rusqlite::Result<i64> {
    Ok(text(r, i)?.trim().parse::<f64>().map(|f| f as i64).unwrap_or(0))
}

/// Tracks and their cues.
pub fn read_library(conn: &Connection) -> Result<Library, String> {
    let e = |e: rusqlite::Error| format!("rekordbox library: {e}");
    let mut by_id: HashMap<String, RbTrack> = HashMap::new();
    let mut path_of: HashMap<String, String> = HashMap::new();
    {
        let mut st = conn
            .prepare(
                "SELECT c.ID, c.FolderPath, c.Title, a.Name, al.Name, g.Name, k.ScaleName,
                        co.Name, l.Name, rm.Name, c.BPM, c.Length, c.BitRate, c.SampleRate,
                        c.ReleaseYear, c.Rating, c.Commnt, c.ColorID, c.AnalysisDataPath
                 FROM djmdContent c
                 LEFT JOIN djmdArtist a ON a.ID = c.ArtistID
                 LEFT JOIN djmdAlbum al ON al.ID = c.AlbumID
                 LEFT JOIN djmdGenre g ON g.ID = c.GenreID
                 LEFT JOIN djmdKey k ON k.ID = c.KeyID
                 LEFT JOIN djmdArtist co ON co.ID = c.ComposerID
                 LEFT JOIN djmdLabel l ON l.ID = c.LabelID
                 LEFT JOIN djmdArtist rm ON rm.ID = c.RemixerID
                 WHERE COALESCE(c.rb_local_deleted, 0) = 0",
            )
            .map_err(e)?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    text(r, 0)?,
                    text(r, 1)?,
                    RbTrack {
                        title: text(r, 2)?,
                        artist: text(r, 3)?,
                        album: text(r, 4)?,
                        genre: text(r, 5)?,
                        key: text(r, 6)?,
                        composer: text(r, 7)?,
                        label: text(r, 8)?,
                        remixer: text(r, 9)?,
                        bpm_x100: num(r, 10)?,
                        length: num(r, 11)?,
                        bitrate: num(r, 12)?,
                        sample_rate: num(r, 13)?,
                        year: num(r, 14)?,
                        rating: num(r, 15)?,
                        comment: text(r, 16)?,
                        color_id: text(r, 17)?,
                        analysis: text(r, 18)?,
                        cues: Vec::new(),
                    },
                ))
            })
            .map_err(e)?;
        for row in rows {
            let (id, path, t) = row.map_err(e)?;
            path_of.insert(id.clone(), norm_path(&path));
            by_id.insert(id, t);
        }
    }
    {
        let mut st = conn
            .prepare(
                "SELECT ContentID, Kind, InMsec, OutMsec, ColorTableIndex, Comment, Color, ActiveLoop FROM djmdCue
                 WHERE COALESCE(rb_local_deleted, 0) = 0 ORDER BY ContentID, InMsec",
            )
            .map_err(e)?;
        let rows = st
            .query_map([], |r| {
                // NULL is "none" here, not 0 (which is a real end time / pink).
                let or_none = |i: usize| -> rusqlite::Result<i64> {
                    if r.get_ref(i)? == rusqlite::types::ValueRef::Null {
                        Ok(-1)
                    } else {
                        num(r, i)
                    }
                };
                Ok(RbCueRow {
                    content: text(r, 0)?,
                    cue: RbCue {
                        kind: num(r, 1)?,
                        in_ms: num(r, 2)?,
                        out_ms: or_none(3)?,
                        color_index: num(r, 4)?,
                        comment: text(r, 5)?,
                        color: or_none(6)?,
                        active: num(r, 7)? != 0,
                    },
                })
            })
            .map_err(e)?;
        for row in rows {
            let RbCueRow { content, cue } = row.map_err(e)?;
            if let Some(t) = by_id.get_mut(&content) {
                t.cues.push(cue);
            }
        }
    }
    Ok(by_id.into_iter().filter_map(|(id, t)| path_of.get(&id).map(|p| (p.clone(), t))).collect())
}

/// A playlist in rekordbox's tree.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RbPlaylist {
    pub id: String,
    pub name: String,
    /// Folder names above it, outermost first.
    pub folders: Vec<String>,
    /// A smart playlist: rekordbox stores only its rules, so `tracks` is what
    /// they match in the library now (see [`crate::smart`]).
    pub smart: bool,
    /// Why a smart playlist's rules couldn't be worked out (`tracks` is then
    /// empty), or a caution about rules no real library has confirmed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub smart_note: Option<String>,
    /// True when `smart_note` explains an empty `tracks` rather than cautions.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub smart_failed: bool,
    /// File paths, in playlist order.
    pub tracks: Vec<String>,
}

impl RbPlaylist {
    /// `Folder/Sub/Name`.
    pub fn path(&self) -> String {
        let mut p = self.folders.join("/");
        if !p.is_empty() {
            p.push('/');
        }
        p.push_str(&self.name);
        p
    }
}

/// Every playlist (folders flattened into [`RbPlaylist::folders`]), in the order
/// rekordbox's sidebar shows them.
pub fn read_playlists(conn: &Connection) -> Result<Vec<RbPlaylist>, String> {
    let e = |e: rusqlite::Error| format!("rekordbox playlists: {e}");

    let mut members: HashMap<String, Vec<String>> = HashMap::new();
    {
        let mut st = conn
            .prepare(
                "SELECT sp.PlaylistID, c.FolderPath FROM djmdSongPlaylist sp
                 JOIN djmdContent c ON c.ID = sp.ContentID
                 WHERE COALESCE(sp.rb_local_deleted, 0) = 0 AND COALESCE(c.rb_local_deleted, 0) = 0
                 ORDER BY sp.PlaylistID, sp.TrackNo",
            )
            .map_err(e)?;
        let rows = st.query_map([], |r| Ok((text(r, 0)?, text(r, 1)?))).map_err(e)?;
        for row in rows {
            let (p, path) = row.map_err(e)?;
            if !path.is_empty() {
                members.entry(p).or_default().push(path);
            }
        }
    }

    struct Node {
        id: String,
        name: String,
        attr: i64,
        seq: i64,
        rules: String,
    }
    let mut children: HashMap<String, Vec<Node>> = HashMap::new();
    {
        let mut st = conn
            .prepare(
                "SELECT ID, Seq, Name, Attribute, ParentID, SmartList FROM djmdPlaylist
                 WHERE COALESCE(rb_local_deleted, 0) = 0",
            )
            .map_err(e)?;
        let rows = st
            .query_map([], |r| Ok((text(r, 0)?, num(r, 1)?, text(r, 2)?, num(r, 3)?, text(r, 4)?, text(r, 5)?)))
            .map_err(e)?;
        for row in rows {
            let (id, seq, name, attr, parent, rules) = row.map_err(e)?;
            let parent = if parent.is_empty() || parent == "root" { String::new() } else { parent };
            children.entry(parent).or_default().push(Node { id, name, attr, seq, rules });
        }
    }
    for list in children.values_mut() {
        list.sort_by_key(|n| n.seq);
    }

    let mut out = Vec::new();
    let mut rules: HashMap<String, String> = HashMap::new();
    // Depth-first from the root; `path` guards against a corrupt parent cycle.
    fn walk(
        parent: &str,
        folders: &mut Vec<String>,
        path: &mut Vec<String>,
        children: &HashMap<String, Vec<Node>>,
        members: &mut HashMap<String, Vec<String>>,
        rules: &mut HashMap<String, String>,
        out: &mut Vec<RbPlaylist>,
    ) {
        let Some(list) = children.get(parent) else { return };
        for n in list {
            if path.contains(&n.id) {
                continue;
            }
            if n.attr == 1 {
                folders.push(n.name.clone());
                path.push(n.id.clone());
                walk(&n.id, folders, path, children, members, rules, out);
                path.pop();
                folders.pop();
            } else {
                if n.attr == 4 {
                    rules.insert(n.id.clone(), n.rules.clone());
                }
                out.push(RbPlaylist {
                    id: n.id.clone(),
                    name: n.name.clone(),
                    folders: folders.clone(),
                    smart: n.attr == 4,
                    smart_note: None,
                    smart_failed: false,
                    tracks: members.remove(&n.id).unwrap_or_default(),
                });
            }
        }
    }
    walk("", &mut Vec::new(), &mut Vec::new(), &children, &mut members, &mut rules, &mut out);
    if out.iter().any(|p| p.smart) {
        fill_smart(conn, &mut out, &rules)?;
    }
    Ok(out)
}

/// Work out each smart playlist's tracks from its rules.
fn fill_smart(conn: &Connection, out: &mut [RbPlaylist], rules: &HashMap<String, String>) -> Result<(), String> {
    let tracks = crate::smart::read_tracks(conn)?;
    let today = crate::smart::today();
    for p in out.iter_mut().filter(|p| p.smart) {
        match crate::smart::SmartList::parse(rules.get(&p.id).map(String::as_str).unwrap_or("")) {
            Ok(list) => {
                p.tracks = tracks.iter().filter(|t| list.matches(t, today)).map(|t| t.path.clone()).collect();
                let unverified = list.unverified();
                if !unverified.is_empty() {
                    p.smart_note = Some(format!(
                        "its {} rule{} haven't been checked against rekordbox yet; compare its {} tracks with rekordbox's count",
                        unverified.join(", "),
                        if unverified.len() == 1 { "" } else { "s" },
                        p.tracks.len()
                    ));
                }
            }
            Err(why) => {
                p.smart_note = Some(why);
                p.smart_failed = true;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            r#"CREATE TABLE djmdPlaylist(ID TEXT, Seq INTEGER, Name TEXT, Attribute INTEGER, ParentID TEXT, SmartList TEXT, rb_local_deleted INTEGER);
             CREATE TABLE djmdSongPlaylist(PlaylistID TEXT, ContentID TEXT, TrackNo INTEGER, rb_local_deleted INTEGER);
             CREATE TABLE djmdContent(ID TEXT, FolderPath TEXT, Title TEXT, FileNameL TEXT, Commnt TEXT, ArtistID TEXT,
                 AlbumID TEXT, OrgArtistID TEXT, ComposerID TEXT, GenreID TEXT, KeyID TEXT, LabelID TEXT, RemixerID TEXT,
                 BPM INTEGER, Rating INTEGER, ReleaseYear INTEGER, DJPlayCount INTEGER, Length INTEGER, ColorID INTEGER,
                 StockDate TEXT, created_at TEXT, ReleaseDate TEXT, rb_local_deleted INTEGER);
             CREATE TABLE djmdArtist(ID TEXT, Name TEXT);
             CREATE TABLE djmdAlbum(ID TEXT, Name TEXT, AlbumArtistID TEXT);
             CREATE TABLE djmdGenre(ID TEXT, Name TEXT);
             CREATE TABLE djmdKey(ID TEXT, ScaleName TEXT);
             CREATE TABLE djmdLabel(ID TEXT, Name TEXT);
             CREATE TABLE djmdSongMyTag(ContentID TEXT, MyTagID TEXT, rb_local_deleted INTEGER);
             INSERT INTO djmdPlaylist VALUES ('10', 2, 'Sets', 1, 'root', NULL, 0), ('11', 1, 'Warm-up', 0, '10', NULL, 0),
                 ('12', 1, 'Loose', 0, 'root', NULL, 0),
                 ('13', 2, 'Smart', 4, '10', '<NODE Id="13" LogicalOperator="1" AutomaticUpdate="0"><CONDITION PropertyName="genre" Operator="1" ValueUnit="" ValueLeft="house" ValueRight=""/></NODE>', 0),
                 ('14', 3, 'Gone', 0, 'root', NULL, 1),
                 ('15', 3, 'Mixed', 4, '10', '<NODE Id="15" LogicalOperator="1" AutomaticUpdate="0"><CONDITION PropertyName="mixName" Operator="1" ValueUnit="" ValueLeft="x" ValueRight=""/></NODE>', 0);
             INSERT INTO djmdGenre VALUES ('g1', 'House'), ('g2', 'Techno');
             INSERT INTO djmdContent(ID, FolderPath, GenreID, rb_local_deleted) VALUES ('1', 'C:/a.mp3', 'g1', 0),
                 ('2', 'C:/b.mp3', 'g2', 0), ('3', 'C:/c.mp3', 'g1', 1);
             INSERT INTO djmdSongPlaylist VALUES ('11', '2', 1, 0), ('11', '1', 2, 0), ('11', '3', 3, 0);"#,
        )
        .unwrap();
        c
    }

    #[test]
    fn playlists_come_in_sidebar_order_with_folders() {
        let pls = read_playlists(&fixture()).unwrap();
        let paths: Vec<String> = pls.iter().map(|p| p.path()).collect();
        assert_eq!(paths, vec!["Loose", "Sets/Warm-up", "Sets/Smart", "Sets/Mixed"]);
        assert_eq!(pls[1].tracks, vec!["C:/b.mp3", "C:/a.mp3"]);
        // A smart list holds what its rules match now (not the deleted track).
        assert!(pls[2].smart && !pls[2].smart_failed);
        assert_eq!(pls[2].tracks, vec!["C:/a.mp3"]);
        // One it can't work out says why and stays empty.
        assert!(pls[3].smart_failed && pls[3].tracks.is_empty());
        assert!(pls[3].smart_note.as_deref().unwrap().contains("mixName"));
    }
}
