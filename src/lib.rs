//! # rb-exp
//!
//! Export playlists to a rekordbox-compatible USB stick for Pioneer DJ /
//! AlphaTheta CDJs and XDJs, keeping rekordbox's own hot cues, memory cues,
//! loops, beat grids and waveforms.
//!
//! ```no_run
//! use rb_exp::{export, CancelToken, ExportPlaylist, ExportRequest, ExportTrack};
//!
//! let friday = ExportPlaylist {
//!     name: "Friday".into(),
//!     folders: vec!["Gigs".into()],
//!     tracks: vec![ExportTrack::from_path("C:/Music/track.mp3")],
//! };
//! let req = ExportRequest::new("E:\\", vec![friday]);
//! println!("{:#?}", export::preview(&req)?);
//! let summary = export::run(&req, &(), &CancelToken::new())?;
//! # Ok::<(), String>(())
//! ```
//!
//! - [`export`]: the request, the collection XML and the export itself.
//! - [`rekordbox`]: read-only access to rekordbox 6/7's encrypted `master.db`
//!   (tracks, cues, playlists).
//! - [`settings`]: the players' and mixer's My Settings and the browse menus.
//! - [`smart`]: smart playlists, worked out from their rules.
//! - [`sqlcipher`]: the pure-Rust SQLCipher 4 decryptor underneath.
//! - [`tags`] (feature `tags`): playlists from M3U files and folders.
//!
//! The device format itself is written by
//! [baken-export](https://github.com/M-Igashi/baken).
//!
//! Not affiliated with AlphaTheta / Pioneer DJ. rekordbox is their trademark.

pub mod drive;
pub mod export;
pub mod rekordbox;
pub mod settings;
pub mod smart;
pub mod sqlcipher;
#[cfg(feature = "tags")]
pub mod tags;

pub use baken_core::{CancelToken, Progress};
pub use export::{ExportPlaylist, ExportRequest, ExportSummary, ExportTrack, SkippedTrack};
