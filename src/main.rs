//! `rb-exp`: playlists → a rekordbox-compatible USB stick, from the command line.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use rb_exp::rekordbox::{self, RbPlaylist};
use rb_exp::{export, tags, CancelToken, ExportPlaylist, ExportRequest, ExportSummary, ExportTrack, Progress};

#[derive(Parser)]
#[command(
    name = "rb-exp",
    version,
    about = "Export playlists to a rekordbox-compatible USB stick for CDJs/XDJs",
    long_about = "Export playlists to a rekordbox-compatible USB stick for CDJs/XDJs, keeping rekordbox's \
                  own hot cues, loops, beat grids and waveforms. Reads rekordbox's library read-only; \
                  tracks it doesn't know get a grid and waveform generated from the audio.\n\n\
                  Not affiliated with AlphaTheta / Pioneer DJ."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)] // parsed once
enum Command {
    /// List rekordbox's playlists (Folder/Name and track count).
    List {
        /// A master.db other than rekordbox's own.
        #[arg(long)]
        db: Option<PathBuf>,
        /// Print JSON instead of a tree.
        #[arg(long)]
        json: bool,
    },
    /// Export playlists to a USB stick (or any folder).
    Export(ExportArgs),
    /// List the player, display and mixer settings an export can write
    /// (--set KEY=VALUE), the browse menu names (--categories, --sort), and
    /// what rekordbox has them set to now.
    Settings {
        /// Print JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Args)]
struct ExportArgs {
    /// Drive root ("E:\", "/Volumes/STICK") or a folder.
    device: PathBuf,

    /// A rekordbox playlist, by name or "Folder/Sub/Name". Repeatable.
    #[arg(short, long = "playlist", value_name = "NAME")]
    playlists: Vec<String>,
    /// Every playlist inside a rekordbox folder ("Folder" or "Folder/Sub"). Repeatable.
    #[arg(short, long = "folder", value_name = "FOLDER")]
    folders: Vec<String>,
    /// Every rekordbox playlist.
    #[arg(long)]
    all: bool,
    /// An M3U/M3U8 file, exported as a playlist named after it. Repeatable.
    #[arg(long = "m3u", value_name = "FILE")]
    m3us: Vec<PathBuf>,
    /// A folder of audio files, exported as a playlist named after it. Repeatable.
    #[arg(long = "dir", value_name = "DIR")]
    dirs: Vec<PathBuf>,
    /// With --dir: include subfolders.
    #[arg(short, long)]
    recursive: bool,
    /// A JSON export request (see README); other playlist options add to it.
    #[arg(long, value_name = "FILE")]
    request: Option<PathBuf>,
    /// Put every exported playlist inside this folder on the stick.
    #[arg(long, value_name = "FOLDER")]
    into: Option<String>,

    /// Don't copy cover art.
    #[arg(long)]
    no_artwork: bool,
    /// Don't write OneLibrary (exportLibrary.db, for CDJ-3000X / XDJ-AZ / OPUS-QUAD).
    #[arg(long)]
    no_onelibrary: bool,
    /// Skip tracks rekordbox never analysed instead of generating their grid and waveform.
    #[arg(long)]
    no_generate: bool,
    /// Delete audio and analysis on the stick that this export doesn't use (removable drives only).
    #[arg(long)]
    prune: bool,
    /// Put every track on the stick as a 320 kbps MP3, for older players that can't
    /// play FLAC, ALAC or high-resolution files. Needs ffmpeg.
    #[arg(long)]
    mp3: bool,
    /// The ffmpeg to use with --mp3 (default: the one on PATH).
    #[arg(long, value_name = "FILE")]
    ffmpeg: Option<PathBuf>,
    /// Write the players' and mixer's settings, as set in rekordbox's preferences.
    #[arg(long)]
    settings: bool,
    /// Change one setting, e.g. --set waveform-color=rgb --set eject-lock=lock
    /// (implies --settings; see `rb-exp settings`). Repeatable.
    #[arg(long = "set", value_name = "KEY=VALUE")]
    set: Vec<String>,
    /// With --settings/--set: start from the players' factory defaults instead of rekordbox's.
    #[arg(long)]
    factory_defaults: bool,
    /// The categories the players' browse menu lists, in order, e.g. "Artist,Album,BPM,Key,Playlist".
    #[arg(long, value_name = "LIST", value_delimiter = ',')]
    categories: Option<Vec<String>>,
    /// The keys the players offer for sorting, in order, e.g. "Default,Alphabet,BPM,Key".
    #[arg(long, value_name = "LIST", value_delimiter = ',')]
    sort: Option<Vec<String>>,
    /// Ignore rekordbox's library (no hot cues or rekordbox grids).
    #[arg(long)]
    no_rekordbox: bool,
    /// A master.db other than rekordbox's own.
    #[arg(long)]
    db: Option<PathBuf>,

    /// Check everything and say what would happen; write nothing to the device.
    #[arg(short = 'n', long)]
    dry_run: bool,
    /// Also save the collection.xml handed to the exporter here.
    #[arg(long, value_name = "FILE")]
    save_xml: Option<PathBuf>,
    /// Machine-readable output: one JSON object per line (progress, then summary).
    #[arg(long)]
    json: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let json = matches!(
        &cli.command,
        Command::List { json: true, .. }
            | Command::Export(ExportArgs { json: true, .. })
            | Command::Settings { json: true }
    );
    let res = match cli.command {
        Command::List { db, json } => list(db, json),
        Command::Export(a) => run_export(a),
        Command::Settings { json } => show_settings(json),
    };
    match res {
        Ok(code) => code,
        Err(e) => {
            if json {
                println!("{}", serde_json::json!({ "event": "error", "message": e }));
            } else {
                eprintln!("error: {e}");
            }
            ExitCode::FAILURE
        }
    }
}

fn db_path(db: Option<PathBuf>) -> Result<PathBuf, String> {
    match db {
        Some(p) if p.is_file() => Ok(p),
        Some(p) => Err(format!("{} doesn't exist", p.display())),
        None => rekordbox::default_db_path()
            .ok_or_else(|| "rekordbox's library (master.db) wasn't found on this computer; pass --db".to_string()),
    }
}

fn read_playlists(db: Option<PathBuf>) -> Result<Vec<RbPlaylist>, String> {
    rekordbox::with_plain_db(&db_path(db)?, rekordbox::read_playlists)
}

fn list(db: Option<PathBuf>, json: bool) -> Result<ExitCode, String> {
    let pls = read_playlists(db)?;
    if json {
        let rows: Vec<_> = pls
            .iter()
            .map(|p| serde_json::json!({ "path": p.path(), "name": p.name, "folders": p.folders, "smart": p.smart, "smartNote": p.smart_note, "tracks": p.tracks.len() }))
            .collect();
        println!("{}", serde_json::to_string_pretty(&rows).unwrap());
        return Ok(ExitCode::SUCCESS);
    }
    let mut shown: Vec<String> = Vec::new();
    for p in &pls {
        // Print each folder heading once, the first time a playlist inside it appears.
        for depth in 0..p.folders.len() {
            let path = p.folders[..=depth].join("/");
            if !shown.contains(&path) {
                println!("{}{}/", "  ".repeat(depth), p.folders[depth]);
                shown.push(path);
            }
        }
        let note = match (p.smart, p.smart_failed) {
            (true, true) => format!("smart, can't export: {}", p.smart_note.as_deref().unwrap_or("")),
            (true, false) => format!("{}, smart", p.tracks.len()),
            _ => p.tracks.len().to_string(),
        };
        println!("{}{}  ({note})", "  ".repeat(p.folders.len()), p.name);
    }
    Ok(ExitCode::SUCCESS)
}

fn same(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// The rekordbox playlists the arguments ask for, in sidebar order, each once.
fn pick<'a>(pls: &'a [RbPlaylist], a: &ExportArgs, warnings: &mut Vec<String>) -> Result<Vec<&'a RbPlaylist>, String> {
    let mut want: Vec<usize> = Vec::new();
    for q in &a.playlists {
        let q = q.trim().trim_matches('/');
        let by_path: Vec<usize> = (0..pls.len()).filter(|&i| same(&pls[i].path(), q)).collect();
        let hits =
            if by_path.is_empty() { (0..pls.len()).filter(|&i| same(&pls[i].name, q)).collect() } else { by_path };
        match hits.len() {
            0 => return Err(format!("No rekordbox playlist called \"{q}\" (see `rb-exp list`)")),
            1 => want.push(hits[0]),
            _ => {
                let names: Vec<String> = hits.iter().map(|&i| format!("  {}", pls[i].path())).collect();
                return Err(format!("\"{q}\" matches several playlists; give the full path:\n{}", names.join("\n")));
            }
        }
    }
    for f in &a.folders {
        let parts: Vec<&str> = f.split('/').map(str::trim).filter(|s| !s.is_empty()).collect();
        let hits: Vec<usize> = (0..pls.len())
            .filter(|&i| {
                pls[i].folders.len() >= parts.len() && parts.iter().zip(&pls[i].folders).all(|(a, b)| same(a, b))
            })
            .collect();
        if hits.is_empty() {
            return Err(format!("No rekordbox folder \"{f}\" with playlists in it (see `rb-exp list`)"));
        }
        want.extend(hits);
    }
    if a.all {
        want.extend(0..pls.len());
    }
    want.sort_unstable();
    want.dedup();
    let mut out = Vec::new();
    for i in want {
        let p = &pls[i];
        if p.smart_failed {
            let why = p.smart_note.as_deref().unwrap_or("");
            warnings.push(format!("Skipped smart playlist \"{}\": {why}", p.path()));
        } else if p.tracks.is_empty() {
            let what = if p.smart { "smart playlist (its rules match no tracks)" } else { "playlist" };
            warnings.push(format!("Skipped empty {what} \"{}\"", p.path()));
        } else {
            if let (true, Some(note)) = (p.smart, &p.smart_note) {
                warnings.push(format!("Smart playlist \"{}\": {note}", p.path()));
            }
            out.push(p);
        }
    }
    Ok(out)
}

fn build_request(a: &ExportArgs, warnings: &mut Vec<String>) -> Result<ExportRequest, String> {
    let mut req = match &a.request {
        Some(f) => {
            let text = std::fs::read_to_string(f).map_err(|e| format!("Couldn't read {}: {e}", f.display()))?;
            let mut r: ExportRequest = serde_json::from_str(&text)
                .map_err(|e| format!("{} isn't a valid export request: {e}", f.display()))?;
            r.device = a.device.to_string_lossy().into_owned();
            r
        }
        None => ExportRequest::new(a.device.to_string_lossy(), Vec::new()),
    };
    if !a.playlists.is_empty() || !a.folders.is_empty() || a.all {
        let pls = read_playlists(a.db.clone())?;
        for p in pick(&pls, a, warnings)? {
            req.playlists.push(ExportPlaylist {
                name: p.name.clone(),
                folders: p.folders.clone(),
                tracks: p.tracks.iter().map(ExportTrack::from_path).collect(),
            });
        }
    }
    for m in &a.m3us {
        req.playlists.push(tags::playlist_from_m3u(m)?);
    }
    for d in &a.dirs {
        req.playlists.push(tags::playlist_from_dir(d, a.recursive)?);
    }
    if req.playlists.is_empty() {
        return Err("Nothing to export: pass --playlist, --folder, --all, --m3u, --dir or --request".into());
    }
    for pl in &mut req.playlists {
        let missing = pl.tracks.iter().filter(|t| !Path::new(&t.path).is_file()).count();
        if missing > 0 {
            warnings.push(format!("\"{}\": {missing} track file(s) not found", pl.name));
        }
        if let Some(into) = &a.into {
            pl.folders.insert(0, into.clone());
        }
    }
    req.artwork &= !a.no_artwork;
    req.one_library &= !a.no_onelibrary;
    req.generate_analysis &= !a.no_generate;
    req.prune |= a.prune;
    req.use_rekordbox &= !a.no_rekordbox;
    req.mp3 |= a.mp3;
    if a.ffmpeg.is_some() {
        req.ffmpeg = a.ffmpeg.clone();
    }
    if a.settings || !a.set.is_empty() || a.factory_defaults {
        let s = req.settings.get_or_insert_with(Default::default);
        s.factory_defaults |= a.factory_defaults;
        for kv in &a.set {
            let (k, v) = kv.split_once('=').ok_or_else(|| format!("--set {kv}: write it as KEY=VALUE"))?;
            s.values.insert(k.trim().to_string(), v.trim().to_string());
        }
        s.check()?;
    }
    if a.categories.is_some() || a.sort.is_some() {
        let b = req.browse.get_or_insert_with(Default::default);
        if a.categories.is_some() {
            b.categories = a.categories.clone();
        }
        if a.sort.is_some() {
            b.sort = a.sort.clone();
        }
        b.to_json()?;
    }
    if a.db.is_some() {
        req.rekordbox_db = a.db.clone();
    }
    Ok(req)
}

struct Reporter {
    json: bool,
}

impl Progress for Reporter {
    fn on_file_done(&self, done: usize, total: usize, file: &Path) {
        let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if self.json {
            println!("{}", serde_json::json!({ "event": "progress", "done": done, "total": total, "file": name }));
        } else {
            let mut err = std::io::stderr().lock();
            let _ = write!(err, "\r\x1b[2K[{done}/{total}] {name}");
            if done == total {
                let _ = writeln!(err);
            }
            let _ = err.flush();
        }
    }
}

fn run_export(a: ExportArgs) -> Result<ExitCode, String> {
    let mut warnings = Vec::new();
    let req = build_request(&a, &mut warnings)?;

    if let Some(out) = &a.save_xml {
        let mut w = Vec::new();
        let lib = export::load_library(&req, &mut w);
        let xml = export::build_xml(&req, &lib, rekordbox::share_dir().as_deref());
        std::fs::write(out, xml.xml).map_err(|e| format!("Couldn't write {}: {e}", out.display()))?;
    }

    let mut summary = if a.dry_run {
        export::preview(&req)?
    } else {
        let token = CancelToken::new();
        let t = token.clone();
        let _ = ctrlc::set_handler(move || t.cancel());
        export::run(&req, &Reporter { json: a.json }, &token)?
    };
    warnings.append(&mut summary.warnings);
    summary.warnings = warnings;

    if a.json {
        let mut v = serde_json::to_value(&summary).unwrap();
        v["event"] = "summary".into();
        v["dryRun"] = a.dry_run.into();
        println!("{v}");
    } else {
        print_summary(&summary, a.dry_run);
    }
    Ok(if summary.cancelled {
        ExitCode::from(130)
    } else if !summary.failures.is_empty() {
        ExitCode::from(3)
    } else {
        ExitCode::SUCCESS
    })
}

fn show_settings(json: bool) -> Result<ExitCode, String> {
    use rb_exp::settings::{browse_names, rekordbox_values, Group, SETTINGS};
    let current = rekordbox_values();
    let (categories, sorts) = browse_names();
    if json {
        let rows: Vec<_> = SETTINGS
            .iter()
            .map(|s| {
                serde_json::json!({
                    "key": s.key, "label": s.label, "group": s.group, "default": s.default,
                    "rekordbox": current.as_ref().and_then(|c| c.get(s.key)),
                    "values": s.values.iter().map(|v| serde_json::json!({ "value": v.0, "label": v.1 })).collect::<Vec<_>>(),
                })
            })
            .collect();
        let out = serde_json::json!({ "settings": rows, "categories": categories, "sort": sorts });
        println!("{}", serde_json::to_string_pretty(&out).unwrap());
        return Ok(ExitCode::SUCCESS);
    }
    for (group, title) in [(Group::Player, "Player"), (Group::Display, "Display"), (Group::Mixer, "Mixer")] {
        println!("{title}:");
        for s in SETTINGS.iter().filter(|s| s.group == group) {
            let now =
                current.as_ref().and_then(|c| c.get(s.key)).map(|v| format!("  [rekordbox: {v}]")).unwrap_or_default();
            println!("  {:<28} {}  (default {}){now}", s.key, s.value_keys().join(" | "), s.default);
        }
        println!();
    }
    println!("Browse categories (--categories): {}", categories.join(", "));
    println!("Sort keys (--sort): {}", sorts.join(", "));
    if current.is_none() {
        println!(
            "
rekordbox's own settings weren't found on this computer; exports start from the factory defaults."
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn print_summary(s: &ExportSummary, dry_run: bool) {
    for w in &s.warnings {
        eprintln!("warning: {w}");
    }
    let verb = if dry_run { "Would export" } else { "Exported" };
    println!("{verb} {} playlist(s), {} track(s)", s.playlists, s.tracks);
    println!(
        "  in rekordbox: {}  with rekordbox analysis: {}  generated: {}  hot cues: {}",
        s.in_rekordbox, s.with_rekordbox_analysis, s.generated, s.hot_cues
    );
    let free = s.space_available.map(|f| format!(", {} free", rb_exp::drive::human_size(f))).unwrap_or_default();
    println!("  space needed: {}{free}", rb_exp::drive::human_size(s.space_needed));
    if !dry_run {
        println!(
            "  copied: {}  converted to MP3: {}  already there: {}  artwork: {}  pruned: {}",
            s.copied, s.transcoded, s.kept, s.artwork, s.pruned
        );
    }
    for k in &s.skipped {
        println!("  skipped {}: {}", k.name, k.reason);
    }
    for f in &s.failures {
        println!("  FAILED {}: {}", f.name, f.reason);
    }
    if s.cancelled {
        println!("Cancelled before finishing; run the same command again to complete the stick.");
    }
}
