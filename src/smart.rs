//! Smart playlists. rekordbox stores only their rules (`djmdPlaylist.SmartList`,
//! an XML `NODE` of `CONDITION`s) and works out the tracks whenever it shows
//! one, so an export has to do the same: evaluate the rules over the library
//! and write the result as an ordinary playlist, as rekordbox's own export does.
//!
//! Property names, operator numbers and columns follow pyrekordbox's
//! `smartlist.py` (MIT). Checked on a real rekordbox 7 library: `genre` with
//! "is" (1), "contains" (8) and "does not contain" (9), and `myTag` with
//! "contains", all under "match all". The numeric and date properties follow
//! pyrekordbox's reading but no real list using them has been seen, so
//! [`SmartList::unverified`] names them for a warning.

use std::collections::{HashMap, HashSet};

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use rusqlite::Connection;

/// One rule: `PropertyName`, `Operator`, `ValueUnit`, `ValueLeft`, `ValueRight`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Condition {
    pub property: String,
    pub operator: u8,
    pub unit: String,
    pub left: String,
    pub right: String,
}

/// A parsed `SmartList`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmartList {
    /// "Match all" (`LogicalOperator` 1) rather than "match any" (2).
    pub all: bool,
    pub conditions: Vec<Condition>,
}

const EQUAL: u8 = 1;
const NOT_EQUAL: u8 = 2;
const GREATER: u8 = 3;
const LESS: u8 = 4;
const IN_RANGE: u8 = 5;
const IN_LAST: u8 = 6;
const NOT_IN_LAST: u8 = 7;
const CONTAINS: u8 = 8;
const NOT_CONTAINS: u8 = 9;
const STARTS_WITH: u8 = 10;
const ENDS_WITH: u8 = 11;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    Number,
    Date,
    MyTag,
}

/// What a property is compared as, and whether a real list has confirmed it.
fn kind(property: &str) -> Option<(Kind, bool)> {
    Some(match property {
        "genre" => (Kind::Text, true),
        "artist" | "album" | "albumArtist" | "originalArtist" | "comments" | "producer" | "fileName" | "key"
        | "label" | "remixedBy" | "name" => (Kind::Text, true),
        "myTag" => (Kind::MyTag, true),
        "bpm" | "rating" | "year" | "counter" | "duration" | "grouping" => (Kind::Number, false),
        "stockDate" | "dateCreated" | "dateReleased" => (Kind::Date, false),
        // `mixName`: pyrekordbox doesn't know its column either.
        _ => return None,
    })
}

impl SmartList {
    /// Parse a `djmdPlaylist.SmartList` value.
    pub fn parse(xml: &str) -> Result<Self, String> {
        let mut reader = Reader::from_str(xml);
        let mut list: Option<SmartList> = None;
        loop {
            let ev = reader.read_event().map_err(|e| format!("unreadable rules ({e})"))?;
            match ev {
                Event::Start(ref e) | Event::Empty(ref e) => {
                    match e.name().as_ref() {
                        "NODE" if list.is_none() => {
                            list = Some(SmartList { all: attr(e, "LogicalOperator")? != "2", conditions: Vec::new() });
                        }
                        // rekordbox 7 writes one flat NODE; a nested group would
                        // need its own logic, so refuse rather than guess.
                        "NODE" => return Err("nested rule groups aren't supported yet".into()),
                        "CONDITION" => {
                            let l = list.as_mut().ok_or("a rule outside the rule list")?;
                            l.conditions.push(Condition {
                                property: attr(e, "PropertyName")?,
                                operator: attr(e, "Operator")?.trim().parse().unwrap_or(0),
                                unit: attr(e, "ValueUnit")?,
                                left: attr(e, "ValueLeft")?,
                                right: attr(e, "ValueRight")?,
                            });
                        }
                        _ => {}
                    }
                }
                Event::Eof => break,
                _ => {}
            }
        }
        let list = list.ok_or("no rules")?;
        for c in &list.conditions {
            let Some((k, _)) = kind(&c.property) else {
                return Err(format!("the \"{}\" rule isn't supported yet", c.property));
            };
            let ok = match k {
                Kind::Text => {
                    matches!(c.operator, EQUAL | NOT_EQUAL | CONTAINS | NOT_CONTAINS | STARTS_WITH | ENDS_WITH)
                }
                Kind::MyTag => matches!(c.operator, CONTAINS | NOT_CONTAINS),
                Kind::Number => matches!(c.operator, EQUAL | NOT_EQUAL | GREATER | LESS | IN_RANGE),
                Kind::Date => {
                    matches!(c.operator, EQUAL | NOT_EQUAL | GREATER | LESS | IN_RANGE | IN_LAST | NOT_IN_LAST)
                }
            };
            if !ok {
                return Err(format!("operator {} on \"{}\" isn't supported", c.operator, c.property));
            }
        }
        Ok(list)
    }

    /// Properties this list uses whose encoding no real list has confirmed.
    pub fn unverified(&self) -> Vec<&str> {
        let mut v: Vec<&str> = self
            .conditions
            .iter()
            .filter(|c| kind(&c.property).is_some_and(|(_, checked)| !checked))
            .map(|c| c.property.as_str())
            .collect();
        v.dedup();
        v
    }

    /// Does `t` belong in the list? `today` is days since 1970-01-01.
    pub fn matches(&self, t: &Track, today: i64) -> bool {
        if self.conditions.is_empty() {
            return false;
        }
        let one = |c: &Condition| condition_matches(c, t, today);
        if self.all {
            self.conditions.iter().all(one)
        } else {
            self.conditions.iter().any(one)
        }
    }
}

fn attr(e: &BytesStart, name: &str) -> Result<String, String> {
    for a in e.attributes() {
        let a = a.map_err(|e| e.to_string())?;
        if a.key.as_ref() == name {
            #[allow(deprecated)]
            return Ok(a.unescape_value().map_err(|e| e.to_string())?.into_owned());
        }
    }
    Ok(String::new())
}

/// The fields a rule can look at, for one track.
#[derive(Debug, Clone, Default)]
pub struct Track {
    pub id: String,
    pub path: String,
    pub text: HashMap<&'static str, String>,
    pub numbers: HashMap<&'static str, f64>,
    /// `YYYY-MM-DD`, as days since 1970-01-01.
    pub dates: HashMap<&'static str, i64>,
    pub my_tags: HashSet<u64>,
}

fn fold(s: &str) -> String {
    s.trim().to_lowercase()
}

fn condition_matches(c: &Condition, t: &Track, today: i64) -> bool {
    let Some((k, _)) = kind(&c.property) else { return false };
    match k {
        Kind::Text => {
            let hay = fold(t.text.get(c.property.as_str()).map(String::as_str).unwrap_or(""));
            let needle = fold(&c.left);
            match c.operator {
                EQUAL => hay == needle,
                NOT_EQUAL => hay != needle,
                // An empty needle would match everything; rekordbox can't save one.
                CONTAINS => !needle.is_empty() && hay.contains(&needle),
                NOT_CONTAINS => needle.is_empty() || !hay.contains(&needle),
                STARTS_WITH => hay.starts_with(&needle),
                ENDS_WITH => hay.ends_with(&needle),
                _ => false,
            }
        }
        Kind::MyTag => {
            // The tag ID is written as a signed 32-bit number: -1498211681 is
            // djmdMyTag.ID 2796755615. Checked on a real library.
            let Ok(id) = c.left.trim().parse::<i64>() else { return false };
            let id = if id < 0 { (id + (1 << 32)) as u64 } else { id as u64 };
            let has = t.my_tags.contains(&id);
            if c.operator == CONTAINS {
                has
            } else {
                !has
            }
        }
        Kind::Number => {
            let v = t.numbers.get(c.property.as_str()).copied().unwrap_or(0.0);
            let (Ok(a), b) = (c.left.trim().parse::<f64>(), c.right.trim().parse::<f64>()) else { return false };
            match c.operator {
                EQUAL => (v - a).abs() < 0.005,
                NOT_EQUAL => (v - a).abs() >= 0.005,
                GREATER => v > a,
                LESS => v < a,
                IN_RANGE => b.is_ok_and(|b| v >= a.min(b) && v <= a.max(b)),
                _ => false,
            }
        }
        Kind::Date => {
            let Some(&d) = t.dates.get(c.property.as_str()) else {
                // A track without the date matches only "isn't" and "not in the last".
                return matches!(c.operator, NOT_EQUAL | NOT_IN_LAST);
            };
            match c.operator {
                IN_LAST | NOT_IN_LAST => {
                    let Ok(n) = c.left.trim().parse::<i64>() else { return false };
                    let days = if c.unit == "month" { n * 30 } else { n };
                    let inside = d > today - days;
                    if c.operator == IN_LAST {
                        inside
                    } else {
                        !inside
                    }
                }
                _ => {
                    let Some(a) = days_of(&c.left) else { return false };
                    match c.operator {
                        EQUAL => d == a,
                        NOT_EQUAL => d != a,
                        GREATER => d > a,
                        LESS => d < a,
                        IN_RANGE => days_of(&c.right).is_some_and(|b| d >= a.min(b) && d <= a.max(b)),
                        _ => false,
                    }
                }
            }
        }
    }
}

/// `YYYY-MM-DD...` → days since 1970-01-01 (proleptic Gregorian).
pub fn days_of(s: &str) -> Option<i64> {
    let s = s.trim();
    let (y, m, d) =
        (s.get(0..4)?.parse::<i64>().ok()?, s.get(5..7)?.parse::<i64>().ok()?, s.get(8..10)?.parse::<i64>().ok()?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Howard Hinnant's days_from_civil.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// Today, as days since 1970-01-01 (UTC).
pub fn today() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| (d.as_secs() / 86_400) as i64)
        .unwrap_or(0)
}

/// Every live track with the fields rules can use, in rekordbox's own
/// (insertion) order, which is the order a smart list's tracks are written in.
pub fn read_tracks(conn: &Connection) -> Result<Vec<Track>, String> {
    let e = |e: rusqlite::Error| format!("rekordbox tracks for smart playlists: {e}");
    let mut tags: HashMap<String, HashSet<u64>> = HashMap::new();
    {
        let mut st = conn
            .prepare("SELECT ContentID, MyTagID FROM djmdSongMyTag WHERE COALESCE(rb_local_deleted, 0) = 0")
            .map_err(e)?;
        let rows =
            st.query_map([], |r| Ok((super::rekordbox::text(r, 0)?, super::rekordbox::text(r, 1)?))).map_err(e)?;
        for row in rows {
            let (c, t) = row.map_err(e)?;
            if let Ok(t) = t.trim().parse::<u64>() {
                tags.entry(c).or_default().insert(t);
            }
        }
    }
    let mut st = conn
        .prepare(
            "SELECT c.ID, c.FolderPath,
                    c.Title, c.FileNameL, c.Commnt, ar.Name, al.Name, aa.Name, oa.Name, co.Name, ge.Name,
                    k.ScaleName, la.Name, re.Name,
                    c.BPM, c.Rating, c.ReleaseYear, c.DJPlayCount, c.Length, c.ColorID,
                    c.StockDate, c.created_at, c.ReleaseDate
             FROM djmdContent c
             LEFT JOIN djmdArtist ar ON ar.ID = c.ArtistID
             LEFT JOIN djmdAlbum al ON al.ID = c.AlbumID
             LEFT JOIN djmdArtist aa ON aa.ID = al.AlbumArtistID
             LEFT JOIN djmdArtist oa ON oa.ID = c.OrgArtistID
             LEFT JOIN djmdArtist co ON co.ID = c.ComposerID
             LEFT JOIN djmdGenre ge ON ge.ID = c.GenreID
             LEFT JOIN djmdKey k ON k.ID = c.KeyID
             LEFT JOIN djmdLabel la ON la.ID = c.LabelID
             LEFT JOIN djmdArtist re ON re.ID = c.RemixerID
             WHERE COALESCE(c.rb_local_deleted, 0) = 0
             ORDER BY c.rowid",
        )
        .map_err(e)?;
    const TEXT: [&str; 12] = [
        "name",
        "fileName",
        "comments",
        "artist",
        "album",
        "albumArtist",
        "originalArtist",
        "producer",
        "genre",
        "key",
        "label",
        "remixedBy",
    ];
    // djmdContent.BPM is hundredths; the rule value is the BPM rekordbox shows.
    const NUMBERS: [(&str, f64); 6] =
        [("bpm", 100.0), ("rating", 1.0), ("year", 1.0), ("counter", 1.0), ("duration", 1.0), ("grouping", 1.0)];
    const DATES: [&str; 3] = ["stockDate", "dateCreated", "dateReleased"];
    let rows = st
        .query_map([], |r| {
            use super::rekordbox::text;
            let id = text(r, 0)?;
            let mut t = Track { path: text(r, 1)?, ..Default::default() };
            for (i, p) in TEXT.iter().enumerate() {
                t.text.insert(p, text(r, 2 + i)?);
            }
            for (i, (p, scale)) in NUMBERS.iter().enumerate() {
                let v = text(r, 14 + i)?.trim().parse::<f64>().unwrap_or(0.0);
                t.numbers.insert(p, v / scale);
            }
            for (i, p) in DATES.iter().enumerate() {
                if let Some(d) = days_of(&text(r, 20 + i)?) {
                    t.dates.insert(p, d);
                }
            }
            t.id = id;
            Ok(t)
        })
        .map_err(e)?;
    let mut out = Vec::new();
    for row in rows {
        let mut t = row.map_err(e)?;
        if t.path.is_empty() {
            continue;
        }
        if let Some(set) = tags.remove(&t.id) {
            t.my_tags = set;
        }
        out.push(t);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(genre: &str, tags: &[u64]) -> Track {
        let mut t = Track { path: format!("C:/{genre}.mp3"), ..Default::default() };
        t.text.insert("genre", genre.into());
        t.my_tags = tags.iter().copied().collect();
        t
    }

    fn list(xml: &str) -> SmartList {
        SmartList::parse(xml).unwrap()
    }

    #[test]
    fn genre_is_matches_the_whole_name_ignoring_case() {
        let l = list(
            r#"<NODE Id="1" LogicalOperator="1" AutomaticUpdate="0"><CONDITION PropertyName="genre" Operator="1" ValueUnit="" ValueLeft="House Deep" ValueRight=""/></NODE>"#,
        );
        assert!(l.matches(&track("house deep", &[]), 0));
        assert!(!l.matches(&track("House Deep Tech", &[]), 0));
        assert!(l.unverified().is_empty());
    }

    #[test]
    fn contains_and_not_contains_combine_under_match_all() {
        // The real "Russian" list: genre contains RU, not Drum And Bass.
        let l = list(
            r#"<NODE Id="-534637076" LogicalOperator="1" AutomaticUpdate="0"><CONDITION PropertyName="genre" Operator="8" ValueUnit="" ValueLeft="RU" ValueRight=""/><CONDITION PropertyName="genre" Operator="9" ValueUnit="" ValueLeft="Drum And Bass" ValueRight=""/></NODE>"#,
        );
        assert!(l.matches(&track("Pop RU", &[]), 0));
        assert!(!l.matches(&track("Drum And Bass RU", &[]), 0));
        assert!(!l.matches(&track("Pop", &[]), 0));
    }

    #[test]
    fn match_any_needs_one_rule() {
        let l = list(
            r#"<NODE Id="1" LogicalOperator="2" AutomaticUpdate="0"><CONDITION PropertyName="genre" Operator="1" ValueUnit="" ValueLeft="Techno" ValueRight=""/><CONDITION PropertyName="genre" Operator="1" ValueUnit="" ValueLeft="House" ValueRight=""/></NODE>"#,
        );
        assert!(l.matches(&track("House", &[]), 0));
        assert!(!l.matches(&track("Pop", &[]), 0));
    }

    #[test]
    fn my_tag_ids_are_signed_32_bit() {
        let l = list(
            r#"<NODE Id="-1410872756" LogicalOperator="1" AutomaticUpdate="0"><CONDITION PropertyName="myTag" Operator="8" ValueUnit="" ValueLeft="-1498211681" ValueRight=""/></NODE>"#,
        );
        assert!(l.matches(&track("Pop", &[2_796_755_615]), 0));
        assert!(!l.matches(&track("Pop", &[427_752_297]), 0));
    }

    #[test]
    fn escaped_values_are_unescaped() {
        let l = list(
            r#"<NODE Id="1" LogicalOperator="1" AutomaticUpdate="0"><CONDITION PropertyName="genre" Operator="1" ValueUnit="" ValueLeft="R&amp;B" ValueRight=""/></NODE>"#,
        );
        assert!(l.matches(&track("R&B", &[]), 0));
    }

    #[test]
    fn numbers_and_dates_work_but_are_flagged() {
        let l = list(
            r#"<NODE Id="1" LogicalOperator="1" AutomaticUpdate="0"><CONDITION PropertyName="bpm" Operator="5" ValueUnit="" ValueLeft="120" ValueRight="128"/><CONDITION PropertyName="stockDate" Operator="6" ValueUnit="day" ValueLeft="30" ValueRight=""/></NODE>"#,
        );
        assert_eq!(l.unverified(), vec!["bpm", "stockDate"]);
        let today = days_of("2026-12-05").unwrap();
        let mut t = track("House", &[]);
        t.numbers.insert("bpm", 124.0);
        t.dates.insert("stockDate", days_of("2026-11-20").unwrap());
        assert!(l.matches(&t, today));
        t.dates.insert("stockDate", days_of("2026-10-01").unwrap());
        assert!(!l.matches(&t, today));
    }

    #[test]
    fn unknown_rules_are_refused_not_guessed() {
        let e = SmartList::parse(
            r#"<NODE Id="1" LogicalOperator="1" AutomaticUpdate="0"><CONDITION PropertyName="mixName" Operator="1" ValueUnit="" ValueLeft="x" ValueRight=""/></NODE>"#,
        );
        assert!(e.unwrap_err().contains("mixName"));
        assert!(SmartList::parse("").is_err());
    }

    #[test]
    fn days_count_from_1970() {
        assert_eq!(days_of("1970-01-01"), Some(0));
        assert_eq!(days_of("2000-03-01"), Some(11_017));
        assert_eq!(days_of("2025-03-08 16:57:15.046 +00:00"), Some(20_155));
        assert_eq!(days_of(""), None);
    }
}
