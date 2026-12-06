//! Playlists from outside rekordbox: M3U/M3U8 files and plain audio files,
//! with tags read from the files (for tracks rekordbox doesn't know).

use std::path::{Path, PathBuf};

use lofty::file::{AudioFile, TaggedFileExt};
use lofty::tag::ItemKey;

use crate::export::{ExportPlaylist, ExportTrack};

/// File extensions the players can play.
pub const AUDIO_EXTENSIONS: [&str; 8] = ["mp3", "m4a", "aac", "mp4", "flac", "wav", "aif", "aiff"];

pub fn is_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| AUDIO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// An [`ExportTrack`] for `path` with whatever tags the file has. Never fails:
/// an unreadable file still exports, titled after its file name.
pub fn track_from_file(path: &Path) -> ExportTrack {
    let mut t = ExportTrack::from_path(path.to_string_lossy());
    if let Ok(f) = lofty::read_from_path(path) {
        t.duration = f.properties().duration().as_secs_f64();
        if let Some(tag) = f.primary_tag().or_else(|| f.first_tag()) {
            let get = |k: ItemKey| tag.get_string(&k).map(str::to_string).unwrap_or_default();
            t.title = get(ItemKey::TrackTitle);
            t.artist = get(ItemKey::TrackArtist);
            t.album = get(ItemKey::AlbumTitle);
            t.genre = get(ItemKey::Genre);
            t.key = get(ItemKey::InitialKey);
            t.comment = get(ItemKey::Comment);
            t.year = Some(get(ItemKey::Year)).filter(|y| !y.is_empty()).unwrap_or_else(|| get(ItemKey::RecordingDate));
            let bpm = Some(get(ItemKey::Bpm)).filter(|b| !b.is_empty()).unwrap_or_else(|| get(ItemKey::IntegerBpm));
            t.bpm = bpm.trim().parse().unwrap_or(0.0);
        }
    }
    if t.title.trim().is_empty() {
        t.title = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    }
    t
}

/// The file an M3U line points at: absolute, `file://` URL, or relative to the playlist.
fn resolve(line: &str, base: &Path) -> PathBuf {
    let mut s = line.trim().to_string();
    if let Some(rest) = s.strip_prefix("file://") {
        s = rest.strip_prefix('/').filter(|r| r.as_bytes().get(1) == Some(&b':')).unwrap_or(rest).to_string();
        s = percent_decode(&s);
    }
    let p = PathBuf::from(&s);
    if p.is_absolute() {
        p
    } else {
        base.join(p)
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Paths listed in an M3U/M3U8 file, in order (comments and blank lines skipped).
pub fn m3u_paths(path: &Path) -> Result<Vec<PathBuf>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
    let text = String::from_utf8_lossy(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes)).into_owned();
    let base = path.parent().unwrap_or(Path::new("."));
    Ok(text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(|l| resolve(l, base)).collect())
}

/// A playlist named after the M3U file, with tags read from each track.
pub fn playlist_from_m3u(path: &Path) -> Result<ExportPlaylist, String> {
    let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Playlist".into());
    let tracks = m3u_paths(path)?.iter().map(|p| track_from_file(p)).collect();
    Ok(ExportPlaylist { name, folders: Vec::new(), tracks })
}

/// A playlist named after the folder, with every audio file in it (sorted by name).
pub fn playlist_from_dir(dir: &Path, recursive: bool) -> Result<ExportPlaylist, String> {
    fn collect(dir: &Path, recursive: bool, out: &mut Vec<PathBuf>) -> Result<(), String> {
        let rd = std::fs::read_dir(dir).map_err(|e| format!("Couldn't read {}: {e}", dir.display()))?;
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                if recursive {
                    collect(&p, true, out)?;
                }
            } else if is_audio(&p) {
                out.push(p);
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    collect(dir, recursive, &mut files)?;
    files.sort();
    let name = dir.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Folder".into());
    Ok(ExportPlaylist { name, folders: Vec::new(), tracks: files.iter().map(|p| track_from_file(p)).collect() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m3u_lines_resolve_relative_absolute_and_urls() {
        let dir = std::env::temp_dir().join(format!("rb-exp-m3u-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m3u = dir.join("Friday.m3u8");
        #[cfg(windows)]
        let abs = "C:\\Music\\b.mp3";
        #[cfg(not(windows))]
        let abs = "/music/b.mp3";
        #[cfg(windows)]
        let url = "file:///C:/Music/My%20Song.flac";
        #[cfg(not(windows))]
        let url = "file:///music/My%20Song.flac";
        std::fs::write(&m3u, format!("\u{feff}#EXTM3U\n#EXTINF:200,A - B\nsub/a.mp3\n\n{abs}\n{url}\n")).unwrap();
        let paths = m3u_paths(&m3u).unwrap();
        assert_eq!(paths[0], dir.join("sub/a.mp3"));
        assert_eq!(paths[1], PathBuf::from(abs));
        assert!(paths[2].to_string_lossy().ends_with("My Song.flac"));
        assert!(paths[2].is_absolute());
        let pl = playlist_from_m3u(&m3u).unwrap();
        assert_eq!(pl.name, "Friday");
        assert_eq!(pl.tracks[0].title, "a");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
