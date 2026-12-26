# rb-exp

**Export playlists to a rekordbox-compatible USB stick for CDJs and XDJs from the command line, without opening rekordbox.**

rb-exp keeps what you prepared in rekordbox: **hot cues A–H, memory cues, loops, the Active Loop, hot cue and memory cue colours, cue names, beat grids (including manual grid edits), waveforms, track colours, ratings and artwork**, and your **smart playlists**, written as the tracks their rules match today. Tracks rekordbox has never seen still work: rb-exp generates their beat grid and waveforms from the audio.

It works like yt-dlp: one small CLI that does one job well, plus a Rust library (MIT) you can build your own tools on.

```text
$ rb-exp export E:\ --playlist "Gigs/Friday"
[52/52] Fisher - Losing It.mp3
Exported 1 playlist(s), 52 track(s)
  in rekordbox: 52  with rekordbox analysis: 52  generated: 0  hot cues: 187
  copied: 52  already there: 0  artwork: 52  pruned: 0
```

## What ends up on the stick

- `PIONEER/rekordbox/export.pdb`: the database every CDJ/XDJ reads
- `PIONEER/rekordbox/exportLibrary.db`: OneLibrary, for CDJ-3000X, XDJ-AZ and OPUS-QUAD
- `PIONEER/USBANLZ/…`: beat grids, waveforms and cues (`.DAT`, `.EXT`, `.2EX`)
- `PIONEER/Artwork/…` and the audio in `Contents/`

Running the same command again only copies what changed.

## Install

You need [Rust](https://rustup.rs) 1.91 or newer. Install straight from GitHub:

```sh
cargo install --git https://github.com/SergioAlexo/rb-exp
```

There are no prebuilt binaries yet, and rb-exp isn't on crates.io. Run the same command again to update.

## Usage

```sh
# What's in rekordbox?
rb-exp list

# One playlist, by name or full "Folder/Name" path
rb-exp export E:\ -p "Friday"
rb-exp export E:\ -p "Gigs/2026/Friday"

# A whole rekordbox folder, or everything
rb-exp export E:\ -f "Gigs"
rb-exp export E:\ --all

# No rekordbox at all: an M3U file or a folder of tracks
rb-exp export /Volumes/STICK --m3u ~/sets/warmup.m3u8 --dir ~/Music/Promos --recursive

# Check first, write nothing
rb-exp export E:\ -f "Gigs" --dry-run

# Make the stick match exactly: also delete tracks that are no longer in any exported playlist
rb-exp export E:\ -f "Gigs" --prune

# Older players that can't play FLAC/ALAC/high-res: put everything on the stick as 320 kbps MP3 (needs ffmpeg)
rb-exp export E:\ -f "Gigs" --mp3
```

| Option | |
|---|---|
| `-p, --playlist NAME` | rekordbox playlist by name or `Folder/Name` (repeatable) |
| `-f, --folder FOLDER` | every playlist in a rekordbox folder (repeatable) |
| `--all` | every rekordbox playlist |
| `--m3u FILE` | an M3U/M3U8 playlist (repeatable) |
| `--dir DIR` (`-r`) | a folder of audio files, optionally with subfolders (repeatable) |
| `--request FILE` | a JSON export request (below) |
| `--into FOLDER` | put everything inside this folder on the stick |
| `--no-artwork` | skip cover art |
| `--no-onelibrary` | skip `exportLibrary.db` |
| `--no-generate` | skip tracks rekordbox never analysed instead of analysing them |
| `--prune` | delete unused audio and analysis files from the stick (removable drives only) |
| `--mp3` | convert every track to 320 kbps MP3 on the stick (needs ffmpeg) |
| `--ffmpeg FILE` | the ffmpeg for `--mp3`, if it isn't on `PATH` |
| `--settings` | write the player and mixer settings as set in rekordbox's preferences |
| `--set KEY=VALUE` | change one setting, e.g. `waveform-color=rgb` (implies `--settings`, repeatable) |
| `--factory-defaults` | with `--settings`/`--set`: start from the players' factory defaults |
| `--categories LIST` | the categories the players' browse menu lists, in order |
| `--sort LIST` | the keys the players offer for sorting, in order |
| `--no-rekordbox` | ignore rekordbox's library |
| `--db FILE` | use a different `master.db` |
| `-n, --dry-run` | report what would happen, write nothing |
| `--save-xml FILE` | also save the `collection.xml` that rb-exp generated |
| `--json` | one JSON object per line: `progress` events, then a `summary` |

Exit codes: `0` ok, `1` error, `3` some tracks failed to copy, `130` cancelled with Ctrl-C (run the same command again to finish).

### Player, mixer and browse settings

A stick can carry the settings the players and mixer load from it: locks, waveform colour and position, key notation, quantize, auto cue, tempo range, fader curves, brightness, and more. `rb-exp settings` lists every one, its values, and what rekordbox has it set to now.

```sh
# Take your rekordbox preferences (Preferences > DJ System) to the stick
rb-exp export E:\ -f "Gigs" --settings

# ...with a few changes
rb-exp export E:\ -f "Gigs" --set waveform-color=3band --set eject-lock=lock --set crossfader-curve=constant-power

# What the players' browse menus show, and in what order
rb-exp export E:\ -f "Gigs" --categories "Playlist,Artist,BPM,Key,Search" --sort "Default,BPM,Key"
```

Without `--settings` or `--set`, the stick keeps whatever settings it already has. A settings file that a player saved to the stick is kept rather than replaced, and the summary says so.

### JSON request

For scripts and other apps: pass a list of playlists and paths, and rb-exp fills in everything rekordbox knows about each file.

```json
{
  "device": "E:\\",
  "playlists": [
    { "name": "Friday", "folders": ["Gigs"], "tracks": [{ "path": "D:/Music/track.mp3" }] }
  ],
  "artwork": true,
  "oneLibrary": true,
  "generateAnalysis": true,
  "prune": false,
  "mp3": false,
  "settings": { "values": { "waveform-color": "rgb", "eject-lock": "lock" } },
  "browse": { "categories": ["Playlist", "Artist", "BPM"], "sort": ["Default", "BPM"] }
}
```

Tracks rekordbox doesn't know can also carry `title`, `artist`, `album`, `genre`, `key`, `bpm`, `year`, `duration`, `rating` and `comment`.

## Library

```toml
[dependencies]
rb-exp = { git = "https://github.com/SergioAlexo/rb-exp", default-features = false }   # no CLI dependencies
```

```rust
use rb_exp::{export, rekordbox, CancelToken, ExportPlaylist, ExportRequest, ExportTrack};

// Read rekordbox's playlists (read-only)
let db = rekordbox::default_db_path().unwrap();
let playlists = rekordbox::with_plain_db(&db, rekordbox::read_playlists)?;

// Export one
let pl = &playlists[0];
let req = ExportRequest::new("E:\\", vec![ExportPlaylist {
    name: pl.name.clone(),
    folders: pl.folders.clone(),
    tracks: pl.tracks.iter().map(ExportTrack::from_path).collect(),
}]);
let summary = export::run(&req, &(), &CancelToken::new())?;
```

The library modules:

- `export`: export requests, the generated `collection.xml`, `preview` and `run`, with progress reporting and cancel
- `rekordbox`: read-only access to rekordbox 6/7's encrypted `master.db` (tracks, cues, playlists)
- `settings`: the players' and mixer's My Settings (`MYSETTING.DAT`, `MYSETTING2.DAT`, `DJMMYSETTING.DAT`, `DEVSETTING.DAT`) and the browse menus, with a table of every setting for building your own UI
- `sqlcipher`: a pure-Rust SQLCipher 4 decryptor (no OpenSSL), with every page's HMAC verified
- `tags` (feature `tags`): playlists from M3U files and folders, with tags read from the files

## How it works

1. **rekordbox's library is read, never written.** `master.db` is decrypted page by page into a temporary copy, which is deleted afterwards. If rekordbox is open while it saves, the read can fail its checks; close rekordbox and run again.
2. **Cues come straight from `djmdCue`.** `Kind` 1–3 = A–C and 5–9 = D–H, 0 = memory cue, 4 = the memory loop set as the track's Active Loop, and `OutMsec` > 0 means a loop. Hot cue colours map to the nearest of rekordbox's 16 hot cue colours; memory cue colours (`Color` 0–7) and the Active Loop go through baken's name markers, since rekordbox's XML has no field for them.
3. **Beat grids come from rekordbox's own analysis file.** The tempo list is read from the same `PQTZ` section, so the exporter recognises the analysis as matching and copies it unchanged, instead of re-analysing.
4. **The device files are written by [baken-export](https://github.com/M-Igashi/baken)** (MIT), which reproduces rekordbox's own export byte for byte wherever it can.
5. **Smart playlists are worked out from their rules.** rekordbox stores only the rules (`djmdPlaylist.SmartList`) and evaluates them each time it shows the list, so rb-exp does the same over the library and writes the result as an ordinary playlist, as rekordbox's own export does. Rules on genre, artist, album, title and the other text fields, and on My Tags, are checked against a real library. BPM, rating, year, play count, length, colour and dates follow [pyrekordbox](https://github.com/dylanljones/pyrekordbox)'s reading, and a list that uses them gets a warning to compare its track count with rekordbox's. A rule rb-exp doesn't know is reported and the list is skipped, never guessed.
6. **It checks free space before writing anything**, including on Windows, where baken can't read it itself, so a full stick never ends up half written.

## Limits

- **Each export replaces the stick's playlists.** Playlists from an earlier export disappear from the player's menus, though their audio stays. Export everything you want on the stick in one command.
- Hot cues I–P (rekordbox's 16-cue mode) aren't on the stick yet. rb-exp passes them on, but baken drops them until [M-Igashi/baken#421](https://github.com/M-Igashi/baken/pull/421) is released.
- Smart playlists with nested rule groups, or a rule on Mix Name, are skipped with a message. `rb-exp list` shows which, if any.
- Cues you change on a player are replaced by rekordbox's on the next export.
- Exports are checked against baken's own parser and real rekordbox libraries, not on every player model. Test a stick on your own decks before a gig.

## Credits

- [baken](https://github.com/M-Igashi/baken) by M-Igashi: the device format writer
- [pyrekordbox](https://github.com/dylanljones/pyrekordbox) and [rekordcrate](https://github.com/holzhaus/rekordcrate): their documentation of the My Settings and smart playlist formats
- Extracted from [Music Tag Cleaner](https://github.com/sergioalexo/music-tag-cleaner) (MTC), a music tagging app for DJs

## Disclaimer

Not affiliated with, endorsed by or connected to AlphaTheta Corporation or Pioneer DJ. rekordbox, CDJ and XDJ are their trademarks, used here only to describe compatibility. Test a stick before a gig.

## License

[MIT](LICENSE)
