//! SQLCipher 4 page decryption in pure Rust.
//!
//! Rekordbox 6/7 keep `master.db` as a SQLCipher 4 database (default
//! parameters). Linking SQLCipher itself would mean building OpenSSL (needs
//! Perl on Windows) and a second SQLite build next to the plain one, so instead
//! we decrypt a *copy* of the file page by page into
//! an ordinary SQLite file and open that with the rusqlite we already have.
//!
//! Format (SQLCipher 4 defaults): page size 4096; key = PBKDF2-HMAC-SHA512
//! (256,000 iterations) of the passphrase with the first 16 bytes of the file
//! as salt; every page ends with a 16-byte IV and a 64-byte HMAC-SHA512
//! (reserve = 80); page content is AES-256-CBC without padding. The HMAC key
//! is PBKDF2-HMAC-SHA512 (2 iterations) of the page key with the salt XOR 0x3a,
//! and covers the encrypted bytes + IV + the little-endian page number. Page 1
//! has the salt in place of the 16-byte "SQLite format 3" header, and its
//! encrypted region starts at offset 16.
//!
//! Every HMAC is verified, so a wrong key, a torn copy (Rekordbox writing
//! while we copy) or a different SQLCipher version is an error, never silent
//! garbage.

use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use aes::cipher::{block_padding::NoPadding, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use hmac::{Hmac, Mac};
use sha2::Sha512;

type Aes256CbcDec = cbc::Decryptor<aes::Aes256>;
type Aes256CbcEnc = cbc::Encryptor<aes::Aes256>;

pub const PAGE_SIZE: usize = 4096;
const SALT_LEN: usize = 16;
const IV_LEN: usize = 16;
const HMAC_LEN: usize = 64;
const RESERVE: usize = IV_LEN + HMAC_LEN;
const KDF_ITER: u32 = 256_000;
const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";
/// SQLite's write-ahead-log file: a 32-byte header, then frames of a 24-byte header and one page.
const WAL_HEADER_LEN: usize = 32;
const WAL_FRAME_LEN: usize = 24 + PAGE_SIZE;
const WAL_MAGICS: [u32; 2] = [0x377f_0682, 0x377f_0683];

/// The key every Rekordbox 6/7 install uses. It is a published constant (the
/// MIT-licensed `pyrekordbox` project documents it) and is the same on every
/// machine, so it protects nothing on the user's own disk; it just has to be
/// supplied as the SQLCipher passphrase.
pub const REKORDBOX_PASSPHRASE: &str = "402fd482c38817c35ffa8ffb8c7d93143b749e7d315df7a81732a1ff43608497";

pub struct Keys {
    enc: [u8; 32],
    mac: [u8; 32],
}

pub fn derive_keys(passphrase: &[u8], salt: &[u8]) -> Keys {
    let mut enc = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha512>(passphrase, salt, KDF_ITER, &mut enc);
    let mac_salt: Vec<u8> = salt.iter().map(|b| b ^ 0x3a).collect();
    let mut mac = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha512>(&enc, &mac_salt, 2, &mut mac);
    Keys { enc, mac }
}

fn page_hmac(keys: &Keys, authed: &[u8], pgno: u32) -> [u8; HMAC_LEN] {
    let mut m = <Hmac<Sha512> as Mac>::new_from_slice(&keys.mac).expect("hmac accepts any key length");
    m.update(authed);
    m.update(&pgno.to_le_bytes());
    let out = m.finalize().into_bytes();
    let mut a = [0u8; HMAC_LEN];
    a.copy_from_slice(&out);
    a
}

/// Decrypts one page into `out` (same length as `page`); `pgno` is 1-based.
fn decrypt_page(keys: &Keys, page: &[u8], pgno: u32, out: &mut [u8]) -> Result<(), String> {
    let start = if pgno == 1 { SALT_LEN } else { 0 };
    let enc_end = PAGE_SIZE - RESERVE;
    let iv = &page[enc_end..enc_end + IV_LEN];
    let stored = &page[enc_end + IV_LEN..];
    let expect = page_hmac(keys, &page[start..enc_end + IV_LEN], pgno);
    // Local file, no oracle to protect: a plain slice compare is fine.
    if stored != expect {
        return Err(format!(
            "page {pgno} failed its integrity check (wrong key, a torn copy, or an unsupported SQLCipher version)"
        ));
    }
    let mut buf = page[start..enc_end].to_vec();
    Aes256CbcDec::new_from_slices(&keys.enc, iv)
        .map_err(|e| e.to_string())?
        .decrypt_padded_mut::<NoPadding>(&mut buf)
        .map_err(|e| e.to_string())?;
    out.fill(0);
    if pgno == 1 {
        out[..SALT_LEN].copy_from_slice(SQLITE_MAGIC);
    }
    out[start..enc_end].copy_from_slice(&buf);
    Ok(())
}

/// What [`decrypt_database_with_wal`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DecryptSummary {
    /// Pages in the plain file that was written (after any WAL growth).
    pub pages: u32,
    /// Committed WAL transactions that were applied on top of the main file.
    pub wal_transactions: u32,
    /// Frames in those transactions.
    pub wal_frames: u32,
}

/// Decrypts `src` (read-only) into a plain SQLite file at `dst`, applying the
/// committed frames of `<src>-wal` when that file exists (see
/// [`decrypt_database_with_wal`]). Returns the number of pages written. The WAL
/// flag in the header is reset because the copy has no `-wal` beside it.
pub fn decrypt_database(src: &Path, dst: &Path, passphrase: &str) -> Result<u32, String> {
    let mut wal = src.as_os_str().to_owned();
    wal.push("-wal");
    let wal = PathBuf::from(wal);
    let wal = wal.is_file().then_some(wal);
    decrypt_database_with_wal(src, wal.as_deref(), dst, passphrase).map(|s| s.pages)
}

/// Like [`decrypt_database`], with the write-ahead log named explicitly (`None`
/// ignores any `-wal`, which is what the main file alone gives).
///
/// The log is replayed the way SQLite does: frames count while they carry the
/// log header's salts, a transaction counts once a frame with a non-zero
/// database size ("commit frame") ends it, and everything after the last commit
/// frame is dropped, as is an incomplete frame at the end of the file. Every
/// frame is checked against its HMAC like a page of the main file. A damaged
/// frame after the last commit is treated as an uncommitted tail (rekordbox may
/// be writing right now); a damaged frame that a later commit depends on is an
/// error, never silent garbage.
///
/// Not checked: the checksums SQLite keeps in the WAL headers. The per-page HMAC
/// covers the page contents and its number; the salts and the commit size in the
/// frame header are not authenticated, which is fine for a local file.
pub fn decrypt_database_with_wal(
    src: &Path,
    wal: Option<&Path>,
    dst: &Path,
    passphrase: &str,
) -> Result<DecryptSummary, String> {
    let f = File::open(src).map_err(|e| format!("Couldn't open {}: {e}", src.display()))?;
    let len = f.metadata().map_err(|e| e.to_string())?.len() as usize;
    if len < PAGE_SIZE || !len.is_multiple_of(PAGE_SIZE) {
        return Err("Not a SQLCipher 4 database (size isn't a whole number of 4096-byte pages)".into());
    }
    let mut r = BufReader::with_capacity(1 << 20, f);
    let mut page = vec![0u8; PAGE_SIZE];
    r.read_exact(&mut page).map_err(|e| e.to_string())?;
    if &page[..16] == SQLITE_MAGIC {
        return Err("This database isn't encrypted".into());
    }
    let keys = derive_keys(passphrase.as_bytes(), &page[..SALT_LEN]);

    let out_file = File::create(dst).map_err(|e| format!("Couldn't create {}: {e}", dst.display()))?;
    let mut w = BufWriter::with_capacity(1 << 20, out_file);
    let mut out = vec![0u8; PAGE_SIZE];
    let pages = (len / PAGE_SIZE) as u32;
    for pgno in 1..=pages {
        if pgno > 1 {
            r.read_exact(&mut page).map_err(|e| e.to_string())?;
        }
        decrypt_page(&keys, &page, pgno, &mut out)?;
        if pgno == 1 {
            // 18/19 = write/read format version; 2 means WAL, which would make
            // SQLite look for a -wal file that doesn't exist.
            out[18] = 1;
            out[19] = 1;
        }
        w.write_all(&out).map_err(|e| e.to_string())?;
    }
    w.flush().map_err(|e| e.to_string())?;
    drop(w);

    let mut summary = DecryptSummary { pages, ..DecryptSummary::default() };
    if let Some(wal) = wal {
        let bytes = std::fs::read(wal).map_err(|e| format!("Couldn't read {}: {e}", wal.display()))?;
        replay_wal(&keys, &bytes, dst, &mut summary)?;
    }
    Ok(summary)
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// Applies the committed transactions of the encrypted log `wal` to the plain
/// database at `dst`.
fn replay_wal(keys: &Keys, wal: &[u8], dst: &Path, summary: &mut DecryptSummary) -> Result<(), String> {
    if wal.len() < WAL_HEADER_LEN {
        return Ok(()); // empty, or only the start of a header: nothing committed
    }
    if !WAL_MAGICS.contains(&be32(&wal[0..4])) {
        return Err("The -wal file isn't a SQLite write-ahead log".into());
    }
    if be32(&wal[8..12]) as usize != PAGE_SIZE {
        return Err("The -wal file doesn't use 4096-byte pages".into());
    }
    let salts = &wal[16..24];
    // as_chunks leaves out an incomplete frame at the end.
    let frames: Vec<&[u8; WAL_FRAME_LEN]> =
        wal[WAL_HEADER_LEN..].as_chunks::<WAL_FRAME_LEN>().0.iter().take_while(|f| &f[8..16] == salts).collect();

    let mut file: Option<File> = None;
    let mut pending: Vec<(u32, Vec<u8>)> = Vec::new();
    let mut out = vec![0u8; PAGE_SIZE];
    for (i, frame) in frames.iter().enumerate() {
        let pgno = be32(&frame[0..4]);
        let db_size = be32(&frame[4..8]);
        let decrypted = if pgno == 0 {
            Err("it names page 0".to_string())
        } else {
            decrypt_page(keys, &frame[24..], pgno, &mut out)
        };
        if let Err(e) = decrypted {
            if frames[i + 1..].iter().any(|f| be32(&f[4..8]) != 0) {
                return Err(format!("WAL frame {} is damaged ({e}) and a later transaction depends on it", i + 1));
            }
            break; // uncommitted tail, possibly being written right now
        }
        pending.push((pgno, out.clone()));
        if db_size == 0 {
            continue;
        }
        let f = match file.as_mut() {
            Some(f) => f,
            None => file.insert(
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(dst)
                    .map_err(|e| format!("Couldn't reopen {}: {e}", dst.display()))?,
            ),
        };
        for (pgno, page) in pending.drain(..) {
            if pgno > db_size {
                continue; // beyond the database's size at this commit
            }
            f.seek(SeekFrom::Start((pgno as u64 - 1) * PAGE_SIZE as u64)).map_err(|e| e.to_string())?;
            f.write_all(&page).map_err(|e| e.to_string())?;
            summary.wal_frames += 1;
        }
        f.set_len(db_size as u64 * PAGE_SIZE as u64).map_err(|e| e.to_string())?;
        summary.wal_transactions += 1;
        summary.pages = db_size;
    }
    if let Some(f) = file.as_mut() {
        // A page 1 from the log carries the WAL format flags.
        f.seek(SeekFrom::Start(18)).map_err(|e| e.to_string())?;
        f.write_all(&[1, 1]).map_err(|e| e.to_string())?;
        f.flush().map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// A fresh random 16-byte SQLCipher salt (only for databases that have none;
/// re-encrypting an existing file should reuse its original salt).
pub fn random_salt() -> [u8; SALT_LEN] {
    let mut s = [0u8; SALT_LEN];
    getrandom::fill(&mut s).expect("OS random source unavailable");
    s
}

/// Encrypts one plain page (`PAGE_SIZE` bytes, reserve area ignored) into
/// `out`, with a fresh random IV. Page 1 gets `salt` in place of the 16-byte
/// SQLite header. Mirrors `decrypt_page`: HMAC over encrypted bytes + IV + LE
/// page number, starting after the salt on page 1.
fn encrypt_page(keys: &Keys, plain: &[u8], pgno: u32, salt: &[u8; SALT_LEN], out: &mut [u8]) -> Result<(), String> {
    let start = if pgno == 1 { SALT_LEN } else { 0 };
    let enc_end = PAGE_SIZE - RESERVE;
    let mut iv = [0u8; IV_LEN];
    getrandom::fill(&mut iv).map_err(|e| format!("No random source for the page IV: {e}"))?;
    let mut body = plain[start..enc_end].to_vec();
    let n = body.len();
    Aes256CbcEnc::new_from_slices(&keys.enc, &iv)
        .map_err(|e| e.to_string())?
        .encrypt_padded_mut::<NoPadding>(&mut body, n)
        .map_err(|e| e.to_string())?;
    out.fill(0);
    if pgno == 1 {
        out[..SALT_LEN].copy_from_slice(salt);
    }
    out[start..enc_end].copy_from_slice(&body);
    out[enc_end..enc_end + IV_LEN].copy_from_slice(&iv);
    let mac = page_hmac(keys, &out[start..enc_end + IV_LEN], pgno);
    out[enc_end + IV_LEN..].copy_from_slice(&mac);
    Ok(())
}

/// Encrypts a plain SQLite file (as produced by `decrypt_database`: page size
/// 4096 and an 80-byte reserve per page) into a SQLCipher 4 file at `dst`.
/// `plain` is only read. Returns the number of pages written.
///
/// Refuses input whose reserve area isn't 80 zero bytes per page: SQLCipher
/// overwrites that area with IV + HMAC, so anything else would silently lose
/// data. Header bytes 18/19 are copied as given (decrypt resets them to 1; a
/// WAL database would need 2 restored by the caller).
pub fn encrypt_database(plain: &Path, dst: &Path, passphrase: &str, salt: [u8; SALT_LEN]) -> Result<u32, String> {
    let f = File::open(plain).map_err(|e| format!("Couldn't open {}: {e}", plain.display()))?;
    let len = f.metadata().map_err(|e| e.to_string())?.len() as usize;
    if len < PAGE_SIZE || !len.is_multiple_of(PAGE_SIZE) {
        return Err("Not a 4096-byte-page SQLite database".into());
    }
    let mut r = BufReader::with_capacity(1 << 20, f);
    let mut page = vec![0u8; PAGE_SIZE];
    r.read_exact(&mut page).map_err(|e| e.to_string())?;
    if &page[..16] != SQLITE_MAGIC {
        return Err("Input isn't a plain SQLite database".into());
    }
    if u16::from_be_bytes([page[16], page[17]]) as usize != PAGE_SIZE {
        return Err("Input page size isn't 4096".into());
    }
    if page[20] as usize != RESERVE {
        return Err(format!("Input reserves {} bytes per page, expected {RESERVE}", page[20]));
    }
    let keys = derive_keys(passphrase.as_bytes(), &salt);
    let out_file = File::create(dst).map_err(|e| format!("Couldn't create {}: {e}", dst.display()))?;
    let mut w = BufWriter::with_capacity(1 << 20, out_file);
    let mut out = vec![0u8; PAGE_SIZE];
    let pages = (len / PAGE_SIZE) as u32;
    for pgno in 1..=pages {
        if pgno > 1 {
            r.read_exact(&mut page).map_err(|e| e.to_string())?;
        }
        if page[PAGE_SIZE - RESERVE..].iter().any(|&b| b != 0) {
            return Err(format!("Page {pgno} has data in its reserved area; refusing to overwrite it"));
        }
        encrypt_page(&keys, &page, pgno, &salt, &mut out)?;
        w.write_all(&out).map_err(|e| e.to_string())?;
    }
    w.flush().map_err(|e| e.to_string())?;
    Ok(pages)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("rb-exp-sqlcipher-{}-{name}", std::process::id()));
        let _ = std::fs::create_dir_all(&d);
        d
    }

    /// Plain SQLite with an 80-byte reserve per page (what SQLCipher files
    /// look like once decrypted), built with SQLite's own reserve-bytes file
    /// control + VACUUM, so the result opens with the same rows.
    fn make_plain(path: &Path, rows: i64) {
        let c = rusqlite::Connection::open(path).unwrap();
        c.pragma_update(None, "page_size", 4096).unwrap();
        c.execute_batch("CREATE TABLE t(a INTEGER, b TEXT);").unwrap();
        let mut n: std::os::raw::c_int = RESERVE as std::os::raw::c_int;
        // SQLITE_FCNTL_RESERVE_BYTES = 38
        let rc = unsafe {
            rusqlite::ffi::sqlite3_file_control(c.handle(), c"main".as_ptr(), 38, &mut n as *mut _ as *mut _)
        };
        assert_eq!(rc, 0);
        c.execute_batch("VACUUM;").unwrap();
        c.execute_batch(&format!(
            "BEGIN; WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<{rows})
             INSERT INTO t SELECT i, 'row ' || i || ' ' || hex(randomblob(40)) FROM n; COMMIT;"
        ))
        .unwrap();
        let _ = c.close();
        let b = std::fs::read(path).unwrap();
        assert_eq!(b[20] as usize, RESERVE, "reserve not applied");
    }

    fn page_ivs(enc: &[u8]) -> Vec<Vec<u8>> {
        let e = PAGE_SIZE - RESERVE;
        enc.chunks(PAGE_SIZE).map(|p| p[e..e + IV_LEN].to_vec()).collect()
    }

    #[test]
    fn encrypt_then_decrypt_is_byte_identical() {
        let dir = scratch("rt");
        let plain = dir.join("plain.db");
        make_plain(&plain, 2000);
        let bytes = std::fs::read(&plain).unwrap();
        let encp = dir.join("enc.db");
        let pages = encrypt_database(&plain, &encp, "secret", [9u8; 16]).unwrap();
        assert_eq!(pages as usize, bytes.len() / PAGE_SIZE);
        let enc = std::fs::read(&encp).unwrap();
        assert_eq!(enc.len(), bytes.len());
        assert_eq!(&enc[..16], &[9u8; 16], "page 1 starts with the salt");

        let outp = dir.join("out.db");
        decrypt_database(&encp, &outp, "secret").unwrap();
        let got = std::fs::read(&outp).unwrap();
        // Decrypt resets the WAL flag bytes; the plain file is rollback-journal
        // mode so they're already 1.
        assert_eq!(got, bytes);
        let c = rusqlite::Connection::open(&outp).unwrap();
        let n: i64 = c.query_row("SELECT count(*) FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2000);
        let ic: String = c.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
        assert_eq!(ic, "ok");
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ivs_are_random_per_encryption_and_per_page() {
        let dir = scratch("iv");
        let plain = dir.join("plain.db");
        make_plain(&plain, 500);
        let bytes = std::fs::read(&plain).unwrap();
        let (a, b) = (dir.join("a.db"), dir.join("b.db"));
        encrypt_database(&plain, &a, "secret", [3u8; 16]).unwrap();
        encrypt_database(&plain, &b, "secret", [3u8; 16]).unwrap();
        let (ea, eb) = (std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap());
        assert_ne!(ea, eb);
        let (ia, ib) = (page_ivs(&ea), page_ivs(&eb));
        assert!(ia.iter().zip(&ib).all(|(x, y)| x != y), "every page IV differs between runs");
        let uniq: std::collections::HashSet<_> = ia.iter().collect();
        assert_eq!(uniq.len(), ia.len(), "IVs unique within a file");
        for (e, name) in [(&a, "da.db"), (&b, "db.db")] {
            let o = dir.join(name);
            decrypt_database(e, &o, "secret").unwrap();
            assert_eq!(std::fs::read(&o).unwrap(), bytes);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wrong_key_and_flipped_bytes_fail_the_hmac() {
        let dir = scratch("neg");
        let plain = dir.join("plain.db");
        make_plain(&plain, 1500);
        let encp = dir.join("enc.db");
        encrypt_database(&plain, &encp, "secret", [5u8; 16]).unwrap();
        let err = decrypt_database(&encp, &dir.join("bad.db"), "wrong").unwrap_err();
        assert!(err.contains("integrity"), "{err}");
        let enc = std::fs::read(&encp).unwrap();
        // Flip one byte in: page-1 body, a later page body, an IV, an HMAC.
        for off in [100usize, PAGE_SIZE * 2 + 100, PAGE_SIZE * 2 + (PAGE_SIZE - RESERVE) + 3, PAGE_SIZE * 3 - 1] {
            let mut torn = enc.clone();
            torn[off] ^= 1;
            let tp = dir.join("torn.db");
            std::fs::write(&tp, &torn).unwrap();
            let e = decrypt_database(&tp, &dir.join("t2.db"), "secret").unwrap_err();
            assert!(e.contains("integrity"), "offset {off}: {e}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn encrypt_refuses_inputs_it_would_corrupt() {
        let dir = scratch("refuse");
        // A stock SQLite file has no reserve, so its last 80 bytes are data.
        let p = dir.join("stock.db");
        {
            let c = rusqlite::Connection::open(&p).unwrap();
            c.pragma_update(None, "page_size", 4096).unwrap();
            c.execute_batch("CREATE TABLE t(a); INSERT INTO t VALUES (1);").unwrap();
        }
        assert!(encrypt_database(&p, &dir.join("o.db"), "x", [0; 16]).is_err());
        // Non-zero data inside the reserve of a later page.
        let q = dir.join("dirty.db");
        make_plain(&q, 500);
        let mut b = std::fs::read(&q).unwrap();
        b[PAGE_SIZE * 2 - 1] = 7;
        std::fs::write(&q, &b).unwrap();
        let e = encrypt_database(&q, &dir.join("o2.db"), "x", [0; 16]).unwrap_err();
        assert!(e.contains("reserved"), "{e}");
        // Already-encrypted input isn't plain.
        let r = dir.join("r.db");
        make_plain(&r, 10);
        encrypt_database(&r, &dir.join("e.db"), "x", [1; 16]).unwrap();
        assert!(encrypt_database(&dir.join("e.db"), &dir.join("o3.db"), "x", [0; 16]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Round trip on a COPY of this computer's real master.db: decrypt -> encrypt
    /// with the original salt -> decrypt must give identical plain bytes.
    /// Read-only on the live file (std::fs::copy); writes only to a temp dir.
    /// Skips silently where Rekordbox isn't installed (CI).
    #[test]
    fn real_master_db_copy_round_trips() {
        let Some(live) = crate::rekordbox::default_db_path() else {
            eprintln!("no Rekordbox master.db here; skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("rb-exp-real-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let copy = dir.join("master.db");
        std::fs::copy(&live, &copy).unwrap();
        for sfx in ["-wal", "-shm"] {
            let mut side = live.clone().into_os_string();
            side.push(sfx);
            let side = std::path::PathBuf::from(side);
            if side.is_file() {
                let mut dst = copy.clone().into_os_string();
                dst.push(sfx);
                std::fs::copy(&side, std::path::PathBuf::from(dst)).unwrap();
            }
        }
        let mut salt = [0u8; SALT_LEN];
        salt.copy_from_slice(&std::fs::read(&copy).unwrap()[..SALT_LEN]);

        let plain1 = dir.join("plain1.db");
        let pages = decrypt_database(&copy, &plain1, REKORDBOX_PASSPHRASE).unwrap();
        let enc2 = dir.join("re-encrypted.db");
        assert_eq!(encrypt_database(&plain1, &enc2, REKORDBOX_PASSPHRASE, salt).unwrap(), pages);
        let plain2 = dir.join("plain2.db");
        decrypt_database(&enc2, &plain2, REKORDBOX_PASSPHRASE).unwrap();
        let (a, b) = (std::fs::read(&plain1).unwrap(), std::fs::read(&plain2).unwrap());
        assert!(a == b, "re-decrypted plain bytes differ");
        assert_ne!(std::fs::read(&copy).unwrap(), std::fs::read(&enc2).unwrap(), "fresh IVs");

        let tracks = |p: &Path| -> (i64, String) {
            let c = rusqlite::Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            let n = c.query_row("SELECT count(*) FROM djmdContent", [], |r| r.get(0)).unwrap();
            let ic = c.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
            (n, ic)
        };
        let (n1, _) = tracks(&plain1);
        let (n2, ic2) = tracks(&plain2);
        eprintln!("real master.db copy: {pages} pages, {n1} tracks -> {n2} after re-encrypt, integrity_check {ic2}");
        assert_eq!(n1, n2);
        assert_eq!(ic2, "ok");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- write-ahead log -------------------------------------------------

    const SALTS: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];

    fn wal_header(salts: [u8; 8]) -> Vec<u8> {
        let mut h = Vec::new();
        h.extend_from_slice(&WAL_MAGICS[0].to_be_bytes());
        h.extend_from_slice(&3_007_000u32.to_be_bytes());
        h.extend_from_slice(&(PAGE_SIZE as u32).to_be_bytes());
        h.extend_from_slice(&0u32.to_be_bytes()); // checkpoint sequence
        h.extend_from_slice(&salts);
        h.extend_from_slice(&[0u8; 8]); // checksum (not checked)
        h
    }

    fn wal_frame(keys: &Keys, db_salt: &[u8; 16], plain: &[u8], pgno: u32, commit: u32, salts: [u8; 8]) -> Vec<u8> {
        let mut enc = vec![0u8; PAGE_SIZE];
        encrypt_page(keys, plain, pgno, db_salt, &mut enc).unwrap();
        let mut f = Vec::new();
        f.extend_from_slice(&pgno.to_be_bytes());
        f.extend_from_slice(&commit.to_be_bytes());
        f.extend_from_slice(&salts);
        f.extend_from_slice(&[0u8; 8]);
        f.extend_from_slice(&enc);
        f
    }

    /// One transaction: a frame for every page of `new` that differs from
    /// `old`; the last carries the commit (the database size in pages) unless
    /// `commit` is false.
    fn txn(keys: &Keys, salt: &[u8; 16], old: &[u8], new: &[u8], commit: bool, salts: [u8; 8]) -> Vec<u8> {
        let pages = (new.len() / PAGE_SIZE) as u32;
        let range = |p: u32| (p as usize - 1) * PAGE_SIZE..p as usize * PAGE_SIZE;
        let changed: Vec<u32> = (1..=pages).filter(|&p| old.get(range(p)) != Some(&new[range(p)])).collect();
        assert!(!changed.is_empty());
        let mut out = Vec::new();
        for (i, &p) in changed.iter().enumerate() {
            let last = commit && i + 1 == changed.len();
            out.extend(wal_frame(keys, salt, &new[range(p)], p, if last { pages } else { 0 }, salts));
        }
        out
    }

    fn add_rows(path: &Path, from: i64, n: i64) {
        let c = rusqlite::Connection::open(path).unwrap();
        c.execute_batch(&format!(
            "BEGIN; WITH RECURSIVE n(i) AS (SELECT {from} UNION ALL SELECT i+1 FROM n WHERE i<{})
             INSERT INTO t SELECT i, 'row ' || i || ' ' || hex(randomblob(40)) FROM n; COMMIT;",
            from + n - 1
        ))
        .unwrap();
        let _ = c.close();
        assert_eq!(std::fs::read(path).unwrap()[20] as usize, RESERVE);
    }

    struct Fx {
        dir: PathBuf,
        salt: [u8; 16],
        keys: Keys,
        v1: Vec<u8>,
        v2: Vec<u8>,
        v3: Vec<u8>,
        enc: PathBuf,
    }

    /// An encrypted database holding `v1` (800 rows), plus the plain bytes of
    /// two later versions (`v2` = 300 more rows, `v3` = 300 more again).
    fn fixture(name: &str) -> Fx {
        let dir = scratch(name);
        let p1 = dir.join("v1.db");
        make_plain(&p1, 800);
        let (p2, p3) = (dir.join("v2.db"), dir.join("v3.db"));
        std::fs::copy(&p1, &p2).unwrap();
        add_rows(&p2, 801, 300);
        std::fs::copy(&p2, &p3).unwrap();
        add_rows(&p3, 1101, 300);
        let salt = [0xA5u8; 16];
        let enc = dir.join("lib.db");
        encrypt_database(&p1, &enc, "secret", salt).unwrap();
        let rd = |p: &Path| std::fs::read(p).unwrap();
        Fx { keys: derive_keys(b"secret", &salt), salt, v1: rd(&p1), v2: rd(&p2), v3: rd(&p3), enc, dir }
    }

    /// Writes `wal` beside the database and decrypts through the default path.
    fn decrypt_with_wal(fx: &Fx, wal: &[u8]) -> Result<Vec<u8>, String> {
        let mut w = fx.enc.as_os_str().to_owned();
        w.push("-wal");
        std::fs::write(&w, wal).unwrap();
        let out = fx.dir.join("out.db");
        decrypt_database(&fx.enc, &out, "secret")?;
        Ok(std::fs::read(&out).unwrap())
    }

    fn assert_opens(bytes: &[u8], dir: &Path, rows: i64) {
        let p = dir.join("check.db");
        std::fs::write(&p, bytes).unwrap();
        let c = rusqlite::Connection::open(&p).unwrap();
        assert_eq!(c.query_row("SELECT count(*) FROM t", [], |r| r.get::<_, i64>(0)).unwrap(), rows);
        assert_eq!(c.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0)).unwrap(), "ok");
    }

    #[test]
    fn committed_wal_frames_are_applied_and_the_file_grows() {
        let fx = fixture("wal-basic");
        assert!(fx.v2.len() > fx.v1.len(), "the transaction must add pages");
        let mut wal = wal_header(SALTS);
        wal.extend(txn(&fx.keys, &fx.salt, &fx.v1, &fx.v2, true, SALTS));
        let got = decrypt_with_wal(&fx, &wal).unwrap();
        assert_eq!(got, fx.v2);
        assert_opens(&got, &fx.dir, 1100);
        // Without the log you get the main file as before.
        let out = fx.dir.join("main-only.db");
        let s = decrypt_database_with_wal(&fx.enc, None, &out, "secret").unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), fx.v1);
        assert_eq!(s, DecryptSummary { pages: (fx.v1.len() / PAGE_SIZE) as u32, ..Default::default() });
        // The summary says what was applied.
        let walp = fx.dir.join("explicit.wal");
        std::fs::write(&walp, &wal).unwrap();
        let s = decrypt_database_with_wal(&fx.enc, Some(&walp), &out, "secret").unwrap();
        assert_eq!(s.wal_transactions, 1);
        assert_eq!(s.pages as usize, fx.v2.len() / PAGE_SIZE);
        assert_eq!(s.wal_frames as usize, wal[WAL_HEADER_LEN..].len() / WAL_FRAME_LEN);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn later_transactions_win_and_uncommitted_frames_are_dropped() {
        let fx = fixture("wal-multi");
        let mut wal = wal_header(SALTS);
        wal.extend(txn(&fx.keys, &fx.salt, &fx.v1, &fx.v2, true, SALTS));
        wal.extend(txn(&fx.keys, &fx.salt, &fx.v2, &fx.v3, true, SALTS));
        assert_eq!(decrypt_with_wal(&fx, &wal).unwrap(), fx.v3);

        // The third version without its commit frame is not applied.
        let mut wal = wal_header(SALTS);
        wal.extend(txn(&fx.keys, &fx.salt, &fx.v1, &fx.v2, true, SALTS));
        wal.extend(txn(&fx.keys, &fx.salt, &fx.v2, &fx.v3, false, SALTS));
        let got = decrypt_with_wal(&fx, &wal).unwrap();
        assert_eq!(got, fx.v2);
        assert_opens(&got, &fx.dir, 1100);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn incomplete_trailing_frame_and_stale_frames_are_ignored() {
        let fx = fixture("wal-tail");
        let mut wal = wal_header(SALTS);
        wal.extend(txn(&fx.keys, &fx.salt, &fx.v1, &fx.v2, true, SALTS));
        let committed = wal.clone();

        // Half a frame at the end (rekordbox mid-write).
        let mut torn = committed.clone();
        torn.extend_from_slice(&txn(&fx.keys, &fx.salt, &fx.v2, &fx.v3, true, SALTS)[..2000]);
        assert_eq!(decrypt_with_wal(&fx, &torn).unwrap(), fx.v2);

        // A committed-looking frame from before the last checkpoint carries
        // other salts and must not be replayed.
        let mut stale = committed.clone();
        stale.extend(txn(&fx.keys, &fx.salt, &fx.v2, &fx.v3, true, [9; 8]));
        assert_eq!(decrypt_with_wal(&fx, &stale).unwrap(), fx.v2);

        // Zero padding after the frames, and a log that is only a header.
        let mut padded = committed.clone();
        padded.extend(vec![0u8; WAL_FRAME_LEN * 2]);
        assert_eq!(decrypt_with_wal(&fx, &padded).unwrap(), fx.v2);
        assert_eq!(decrypt_with_wal(&fx, &wal_header(SALTS)).unwrap(), fx.v1);
        assert_eq!(decrypt_with_wal(&fx, &[]).unwrap(), fx.v1);
        assert_eq!(decrypt_with_wal(&fx, &[0u8; 10]).unwrap(), fx.v1);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn damaged_frames_are_an_error_only_when_a_commit_depends_on_them() {
        let fx = fixture("wal-damage");
        let mut wal = wal_header(SALTS);
        wal.extend(txn(&fx.keys, &fx.salt, &fx.v1, &fx.v2, true, SALTS));
        let committed_len = wal.len();

        // A flipped byte inside the committed transaction: error, not garbage.
        let mut bad = wal.clone();
        bad[WAL_HEADER_LEN + 24 + 100] ^= 1;
        let err = decrypt_with_wal(&fx, &bad).unwrap_err();
        assert!(err.contains("damaged") && err.contains("integrity"), "{err}");

        // The same flip in an uncommitted tail is just a tail.
        let mut tail = wal.clone();
        tail.extend(txn(&fx.keys, &fx.salt, &fx.v2, &fx.v3, false, SALTS));
        tail[committed_len + 24 + 100] ^= 1;
        assert_eq!(decrypt_with_wal(&fx, &tail).unwrap(), fx.v2);

        // A wrong key can't read the log either.
        let mut w = fx.enc.as_os_str().to_owned();
        w.push("-wal");
        std::fs::write(&w, &wal).unwrap();
        assert!(decrypt_database(&fx.enc, &fx.dir.join("x.db"), "wrong").is_err());

        // Something that isn't a WAL at all.
        let err = decrypt_with_wal(&fx, &[0xEE; 64]).unwrap_err();
        assert!(err.contains("write-ahead log"), "{err}");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn plain_files_are_refused() {
        let dir = scratch("plain");
        let p = dir.join("p.db");
        let mut b = vec![0u8; PAGE_SIZE];
        b[..16].copy_from_slice(SQLITE_MAGIC);
        std::fs::write(&p, b).unwrap();
        assert!(decrypt_database(&p, &dir.join("o.db"), "x").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
