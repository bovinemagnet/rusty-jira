//! The cache database as files on disk (#35): telling a plaintext cache, left by a release
//! before the cache was encrypted, from an encrypted one, converting a plaintext cache to an
//! encrypted one, and overwriting and removing a cache's files.
//!
//! None of these take the data-directory lock: the caller holds it, as a [`crate::DataDirLock`],
//! while it uses them.

use crate::{CIPHER_COMPATIBILITY, DatabaseKey, apply_key, create_private_file};
use rusqlite::{Connection, ErrorCode, OpenFlags, params};
use rusty_jira_domain::{AccountId, JiraError, SiteId, TenantKey};
use std::collections::BTreeMap;
use std::fmt;
use std::io::{ErrorKind, Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

/// The first 16 bytes of every plain SQLite database file.
const PLAINTEXT_HEADER: &[u8; 16] = b"SQLite format 3\0";

/// Appended to the cache's file name for the encrypted copy a conversion writes.
const ENCRYPTING_SUFFIX: &str = ".encrypting";

/// What [`inspect_cache_file`] found at the cache's path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheFileState {
    /// No file, or an empty one: a new encrypted cache can be created there.
    Missing,
    /// A plain SQLite database, as releases before the cache was encrypted wrote it: convert
    /// it with [`convert_plaintext_cache`].
    Plaintext,
    /// Anything else, normally an encrypted cache: open it with the key.
    Other,
}

/// Looks at the first bytes of the cache file at `path`, without opening it as a database.
/// A missing or empty file is [`CacheFileState::Missing`], one that starts with SQLite's
/// header is [`CacheFileState::Plaintext`], and anything else is [`CacheFileState::Other`].
/// A file that cannot be read, such as a directory, is a storage error.
pub fn inspect_cache_file(path: &Path) -> Result<CacheFileState, JiraError> {
    let Some(header) = read_header(path)? else {
        return Ok(CacheFileState::Missing);
    };
    Ok(if header.is_empty() {
        CacheFileState::Missing
    } else if header[..] == PLAINTEXT_HEADER[..] {
        CacheFileState::Plaintext
    } else {
        CacheFileState::Other
    })
}

/// The first bytes of the file at `path`, as many as SQLite's header holds or fewer if the
/// file is shorter, or `None` if there is no file.
fn read_header(path: &Path) -> Result<Option<Vec<u8>>, JiraError> {
    let unreadable = |e: std::io::Error| JiraError::Storage(format!("read the cache file: {e}"));
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(unreadable(e)),
    };
    let mut header = Vec::with_capacity(PLAINTEXT_HEADER.len());
    file.take(PLAINTEXT_HEADER.len() as u64)
        .read_to_end(&mut header)
        .map_err(unreadable)?;
    Ok(Some(header))
}

/// Why [`convert_plaintext_cache`] did not convert a plaintext cache. Each kind says what the
/// caller may do with the files afterwards: only a plaintext proven bad may be reset.
#[derive(Debug)]
pub enum ConversionError {
    /// The plaintext cache itself is bad: reading it failed with `SQLITE_CORRUPT` or
    /// `SQLITE_NOTADB`, or the encrypted copy, fully written, failed its integrity check or
    /// did not hold as many rows as the plaintext. It can never be converted. The plaintext
    /// is as it was; the copy is removed if it can be, and resetting the cache removes any
    /// left.
    PlaintextBad(JiraError),
    /// Anything else, such as a full disk, an I/O or permission error, a busy file or a cache
    /// path that is not valid UTF-8. No byte of the plaintext was overwritten, so it is
    /// intact, and nothing may be removed: a later start tries again. A verified copy may be
    /// left beside it, which [`recover_interrupted_conversion`] then discards.
    Environmental(JiraError),
    /// Overwriting the plaintext had begun, so the verified copy beside it is the only good
    /// one. It is kept for [`recover_interrupted_conversion`] to put in place.
    CopyIsOnlyGood(JiraError),
}

impl ConversionError {
    /// The error underneath, whichever kind this is.
    pub fn into_error(self) -> JiraError {
        match self {
            Self::PlaintextBad(e) | Self::Environmental(e) | Self::CopyIsOnlyGood(e) => e,
        }
    }
}

impl fmt::Display for ConversionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PlaintextBad(e) | Self::Environmental(e) | Self::CopyIsOnlyGood(e) => {
                write!(f, "{e}")
            }
        }
    }
}

/// The failure of a statement that reads the plaintext cache: only `SQLITE_CORRUPT` and
/// `SQLITE_NOTADB` prove the plaintext bad; anything else, such as a busy or locked file, a
/// full disk or an I/O error, is environmental.
fn reading_plaintext(what: &str, e: &rusqlite::Error) -> ConversionError {
    let error = JiraError::Storage(format!("{what}: {e}"));
    match e.sqlite_error_code() {
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => {
            ConversionError::PlaintextBad(error)
        }
        _ => ConversionError::Environmental(error),
    }
}

/// A failure that says nothing about the plaintext cache, so that it is left as it was.
fn environmental(what: &str, e: impl fmt::Display) -> ConversionError {
    ConversionError::Environmental(JiraError::Storage(format!("{what}: {e}")))
}

/// Converts the plaintext cache at `path` to one encrypted with `key`, keeping everything in
/// it, then overwrites the plaintext files with zeros and removes them.
///
/// Anything but a plaintext cache at `path` is refused before any file is touched, since a
/// `<path>.encrypting` beside a missing or encrypted cache may be the only good copy.
///
/// The encrypted copy is written to `<path>.encrypting` (0600 on Unix), replacing any left by
/// an interrupted conversion, after every change still in the plaintext WAL is checkpointed
/// into the main file. It must pass SQLite's integrity check and hold as many rows as the
/// plaintext in every table, the per-tenant search indexes included, before the plaintext is
/// overwritten and removed and the copy renamed to `path`.
///
/// The [`ConversionError`] says what a failure leaves: a failed export removes the copy and
/// leaves the plaintext as it was; a failure after the copy was verified but before the
/// plaintext's first byte is overwritten leaves both; a failure after that keeps the copy,
/// which is then the only good one, for [`recover_interrupted_conversion`] to finish the job.
///
/// The caller holds the data-directory lock, and no storage has the cache open.
pub fn convert_plaintext_cache(path: &Path, key: &DatabaseKey) -> Result<(), ConversionError> {
    convert_with(path, key, replace_plaintext)
}

/// [`convert_plaintext_cache`], with `replace` overwriting the plaintext and putting the
/// verified copy in its place, so that tests can make that step fail.
fn convert_with(
    path: &Path,
    key: &DatabaseKey,
    replace: fn(&Path, &Path) -> Result<(), ConversionError>,
) -> Result<(), ConversionError> {
    match inspect_cache_file(path).map_err(ConversionError::Environmental)? {
        CacheFileState::Plaintext => {}
        CacheFileState::Missing | CacheFileState::Other => {
            return Err(ConversionError::Environmental(JiraError::Storage(
                "only a plaintext cache can be converted".to_owned(),
            )));
        }
    }
    let encrypting = beside(path, ENCRYPTING_SUFFIX);
    remove_encrypting(&encrypting).map_err(ConversionError::Environmental)?;
    if let Err(e) = export_encrypted(path, &encrypting, key) {
        // The conversion's own error is the one to report.
        let _ = remove_encrypting(&encrypting);
        return Err(e);
    }
    replace(path, &encrypting)
}

/// Overwrites and removes the plaintext cache at `path` and its companions, then renames the
/// verified copy at `encrypting` to `path`.
///
/// The copy and its directory entry are synced to disk, and the plaintext opened for writing,
/// before any of the plaintext is touched, so that after a power cut the copy is there
/// whenever any of the plaintext is gone. A failure until then is
/// [`ConversionError::Environmental`], with both files left as they were; a failure from the
/// first write on is [`ConversionError::CopyIsOnlyGood`].
fn replace_plaintext(path: &Path, encrypting: &Path) -> Result<(), ConversionError> {
    std::fs::OpenOptions::new()
        .write(true)
        .open(encrypting)
        .and_then(|copy| copy.sync_all())
        .map_err(|e| environmental("sync the encrypted cache", e))?;
    sync_dir_of(path).map_err(ConversionError::Environmental)?;
    let plaintext = open_for_overwrite(path).map_err(ConversionError::Environmental)?;
    // From here the plaintext is being overwritten, and the copy is the only good one.
    let only_good = ConversionError::CopyIsOnlyGood;
    if let Some(file) = plaintext {
        zero_and_remove(file, path).map_err(only_good)?;
    }
    for suffix in ["-wal", "-shm"] {
        overwrite_and_remove(&beside(path, suffix)).map_err(only_good)?;
    }
    std::fs::rename(encrypting, path).map_err(|e| {
        only_good(JiraError::Storage(format!(
            "replace the plaintext cache: {e}"
        )))
    })?;
    sync_dir_of(path).map_err(only_good)
}

/// Syncs the directory that holds `path`, so that files created, renamed or removed in it
/// stay that way after a power cut.
fn sync_dir_of(path: &Path) -> Result<(), JiraError> {
    // Windows cannot open a directory as a `File`, and NTFS journals its directory changes,
    // so there is nothing to sync there.
    #[cfg(unix)]
    {
        let dir = match path.parent().filter(|p| !p.as_os_str().is_empty()) {
            Some(parent) => parent,
            None => Path::new("."),
        };
        let dir = std::fs::File::open(dir)
            .map_err(|e| JiraError::Storage(format!("open the cache directory: {e}")))?;
        dir_synced(dir.sync_all())?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// The outcome of syncing an open directory. A file system that cannot sync a directory, and
/// says so with `EINVAL` or `ENOTSUP`, counts as synced, as SQLite takes it. A directory that
/// cannot be opened is never forgiven.
#[cfg(unix)]
fn dir_synced(result: std::io::Result<()>) -> Result<(), JiraError> {
    match result {
        Err(e) if !matches!(e.kind(), ErrorKind::InvalidInput | ErrorKind::Unsupported) => {
            Err(JiraError::Storage(format!("sync the cache directory: {e}")))
        }
        _ => Ok(()),
    }
}

/// Finishes or discards a conversion that [`convert_plaintext_cache`] did not complete, as
/// found from the files beside the cache at `path`. Returns whether it finished one.
///
/// - With no `<path>.encrypting`, there is nothing to do.
/// - Beside a missing cache, or one whose first [`FIRST_PASS_BYTES`] are zero, wholly or in
///   part with the rest still the plaintext header's (a power cut can tear that pass), the
///   plaintext was being overwritten, which is only ever done after the copy was verified.
///   What is left of the plaintext is overwritten and removed, and the copy renamed to
///   `path`.
/// - Beside anything else, the copy is not the cache, and is removed: beside a plaintext
///   cache it may be unfinished, and the plaintext is converted again later; beside an
///   encrypted cache, such as one restored from a backup with a stale copy, the cache is
///   left as it is.
///
/// The caller holds the data-directory lock, and no storage has the cache open.
pub fn recover_interrupted_conversion(path: &Path) -> Result<bool, JiraError> {
    let encrypting = beside(path, ENCRYPTING_SUFFIX);
    let leftover = encrypting
        .try_exists()
        .map_err(|e| JiraError::Storage(format!("look for an unfinished encrypted cache: {e}")))?;
    if !leftover {
        return Ok(false);
    }
    if !being_overwritten(path)? {
        remove_encrypting(&encrypting)?;
        return Ok(false);
    }
    replace_plaintext(path, &encrypting).map_err(ConversionError::into_error)?;
    Ok(true)
}

/// Whether the cache at `path` is as overwriting a plaintext cache leaves it: gone, or with
/// its first [`FIRST_PASS_BYTES`] (or all of it, if shorter) zero, the state the first
/// zeroing pass leaves; or, for a whole header, zeroed by part of that pass, each byte zero
/// or still the plaintext header's but not the whole header intact. An encrypted cache
/// starts with a random salt, which this cannot mistake.
fn being_overwritten(path: &Path) -> Result<bool, JiraError> {
    Ok(read_header(path)?.is_none_or(|header| {
        let torn = header.len() == PLAINTEXT_HEADER.len()
            && header.as_slice() != PLAINTEXT_HEADER
            && header
                .iter()
                .zip(PLAINTEXT_HEADER)
                .all(|(byte, plain)| *byte == 0 || byte == plain);
        torn || header.iter().all(|b| *b == 0)
    }))
}

/// Writes the plaintext cache at `path` to `encrypting`, encrypted with `key`, and checks the
/// copy against the plaintext. Only a failure reading the plaintext with `SQLITE_CORRUPT` or
/// `SQLITE_NOTADB`, or a copy that fails its checks, is [`ConversionError::PlaintextBad`].
fn export_encrypted(
    path: &Path,
    encrypting: &Path,
    key: &DatabaseKey,
) -> Result<(), ConversionError> {
    let plain = open_existing(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|e| reading_plaintext("open the plaintext cache", &e))?;
    // Temporary tables and indexes stay in memory rather than in plaintext temporary files.
    plain
        .pragma_update(None, "temp_store", "MEMORY")
        .map_err(|e| reading_plaintext("set temp_store", &e))?;
    // Every committed change still in the WAL goes into the main file, so the export sees it.
    let busy: i64 = plain
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
        .map_err(|e| reading_plaintext("checkpoint the plaintext cache's WAL", &e))?;
    if busy != 0 {
        return Err(environmental(
            "checkpoint the plaintext cache's WAL",
            "the database is busy",
        ));
    }
    let counts = row_counts(&plain)
        .map_err(|e| reading_plaintext("count the plaintext cache's rows", &e))?;

    create_private_file(encrypting).map_err(ConversionError::Environmental)?;
    let target = encrypting
        .to_str()
        .ok_or_else(|| environmental("convert the cache", "its path is not valid UTF-8"))?;
    // The key is bound as a value, so it is never part of the statement's text, and only the
    // error's code is kept, so it cannot reach the message either way.
    plain
        .execute(
            "ATTACH DATABASE ?1 AS encrypted KEY ?2",
            params![target, key.raw_key_value().as_str()],
        )
        .map_err(|e| {
            environmental(
                "attach the encrypted cache",
                format!("{:?}", e.sqlite_error_code()),
            )
        })?;
    // The copy's settings are pinned as every keyed connection's are, after its key and
    // before anything is written to it. Qualified with the schema, the pragma applies to the
    // attached copy alone.
    plain
        .execute_batch(&format!(
            "PRAGMA encrypted.cipher_compatibility = {CIPHER_COMPATIBILITY};"
        ))
        .map_err(|e| environmental("set the encrypted cache's cipher settings", e))?;
    // The export reads the plaintext and writes the copy, so its error cannot say which of
    // the two failed: it is environmental, and never resets the cache. A damaged plaintext
    // shows when its rows are counted above, or in the copy's checks below.
    plain
        .query_row("SELECT sqlcipher_export('encrypted')", [], |_| Ok(()))
        .map_err(|e| environmental("export the cache", e))?;
    plain
        .execute_batch("DETACH DATABASE encrypted")
        .map_err(|e| environmental("detach the encrypted cache", e))?;
    close(plain).map_err(ConversionError::Environmental)?;

    let copy = open_existing(encrypting, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|e| environmental("open the encrypted cache", e))?;
    // A copy that cannot be read with the key it was just written with is a failed
    // conversion, not an unreadable cache: only the latter may lead to removing a cache.
    apply_key(&copy, key).map_err(|e| match e {
        JiraError::CacheUnreadable => environmental(
            "check the encrypted cache",
            "it cannot be read with its key",
        ),
        other => ConversionError::Environmental(other),
    })?;
    let integrity: Vec<String> = copy
        .prepare("PRAGMA integrity_check")
        .and_then(|mut stmt| stmt.query_map([], |r| r.get(0))?.collect::<Result<_, _>>())
        .map_err(|e| environmental("check the encrypted cache", e))?;
    let copy_counts =
        row_counts(&copy).map_err(|e| environmental("count the encrypted cache's rows", e))?;
    check_copy(&integrity, &copy_counts, &counts)?;
    close(copy).map_err(ConversionError::Environmental)
}

/// Whether a fully written copy passed its checks: SQLite's integrity check found nothing,
/// and it holds as many rows as the plaintext in every table. A copy that fails either shows
/// that the plaintext cannot be converted, so it is [`ConversionError::PlaintextBad`].
fn check_copy(
    integrity: &[String],
    copy_counts: &BTreeMap<String, i64>,
    plaintext_counts: &BTreeMap<String, i64>,
) -> Result<(), ConversionError> {
    if integrity != ["ok"] {
        return Err(ConversionError::PlaintextBad(JiraError::Storage(
            "the encrypted cache failed its integrity check".to_owned(),
        )));
    }
    if copy_counts != plaintext_counts {
        return Err(ConversionError::PlaintextBad(JiraError::Storage(
            "the encrypted cache does not hold every row of the plaintext one".to_owned(),
        )));
    }
    Ok(())
}

/// The number of rows in each table of `conn`'s main database, by name.
fn row_counts(conn: &Connection) -> rusqlite::Result<BTreeMap<String, i64>> {
    let names: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .and_then(|mut stmt| stmt.query_map([], |r| r.get(0))?.collect::<Result<_, _>>())?;
    let mut counts = BTreeMap::new();
    for name in names {
        let sql = format!("SELECT count(*) FROM \"{}\"", name.replace('"', "\"\""));
        let rows: i64 = conn.query_row(&sql, [], |r| r.get(0))?;
        counts.insert(name, rows);
    }
    Ok(counts)
}

/// The saved sites of the plaintext cache at `path`, read with no key, so that their stored
/// credentials can be purged when the cache is proven damaged and reset. It reads only the two
/// identifying columns, so a site whose other columns are damaged is still listed.
pub fn plaintext_saved_tenants(path: &Path) -> Result<Vec<TenantKey>, JiraError> {
    // Read-write, though it only reads, so that SQLite can recover a WAL left by a crash.
    let conn = open_existing(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|e| JiraError::Storage(format!("open the cache file: {e}")))?;
    conn.prepare("SELECT account_id, site_id FROM accounts_sites")
        .and_then(|mut stmt| {
            stmt.query_map([], |r| {
                Ok(TenantKey::new(
                    AccountId::new(r.get::<_, String>(0)?),
                    SiteId::new(r.get::<_, String>(1)?),
                ))
            })?
            .collect::<Result<_, _>>()
        })
        .map_err(|e| JiraError::Storage(format!("read the plaintext cache's sites: {e}")))
}

/// Overwrites the cache database at `path` and its `-wal` and `-shm` files with zeros,
/// syncs them to disk, and removes them. A file that does not exist is skipped. On SSDs and
/// copy-on-write file systems the overwrite may not reach the blocks that held the data, so
/// it is best effort.
pub fn remove_cache_files(path: &Path) -> Result<(), JiraError> {
    for file in [
        path.to_path_buf(),
        beside(path, "-wal"),
        beside(path, "-shm"),
    ] {
        overwrite_and_remove(&file)?;
    }
    Ok(())
}

/// How many bytes at the start of a file are overwritten and synced before the rest: SQLite's
/// header, which one sector holds, so a power cut almost always leaves it either intact or
/// all zeros; [`recover_interrupted_conversion`] also accepts one torn part-way.
const FIRST_PASS_BYTES: u64 = PLAINTEXT_HEADER.len() as u64;

/// The two parts of a file of `len` bytes that [`overwrite_and_remove`] overwrites and syncs
/// in turn: the header, then the rest. A power cut part-way through can then never leave a
/// plaintext header in front of overwritten data, and a header of zeros, wholly or in part,
/// is how [`recover_interrupted_conversion`] knows the plaintext was being overwritten.
fn zeroing_passes(len: u64) -> [Range<u64>; 2] {
    let first = len.min(FIRST_PASS_BYTES);
    [0..first, first..len]
}

/// Overwrites the file at `path` with zeros, its start first (see [`zeroing_passes`]),
/// syncing after each part, and removes it, if it exists.
fn overwrite_and_remove(path: &Path) -> Result<(), JiraError> {
    match open_for_overwrite(path)? {
        Some(file) => zero_and_remove(file, path),
        None => Ok(()),
    }
}

/// Opens the file at `path` for overwriting, or `None` if it does not exist. Nothing is
/// written yet.
fn open_for_overwrite(path: &Path) -> Result<Option<std::fs::File>, JiraError> {
    match std::fs::OpenOptions::new().write(true).open(path) {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(remove_failed(e)),
    }
}

/// Overwrites `file`, open at `path`, with zeros, its start first (see [`zeroing_passes`]),
/// syncing after each part, then removes it.
fn zero_and_remove(mut file: std::fs::File, path: &Path) -> Result<(), JiraError> {
    let zeros = [0_u8; 64 * 1024];
    let len = file.metadata().map_err(remove_failed)?.len();
    // The passes are contiguous from the start, so each continues where the last stopped.
    for pass in zeroing_passes(len) {
        let mut left = pass.end - pass.start;
        while left > 0 {
            let chunk = usize::try_from(left).map_or(zeros.len(), |left| left.min(zeros.len()));
            file.write_all(&zeros[..chunk]).map_err(remove_failed)?;
            left -= chunk as u64;
        }
        file.sync_all().map_err(remove_failed)?;
    }
    drop(file);
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(remove_failed(e)),
        _ => Ok(()),
    }
}

/// The error for a cache file that could not be overwritten or removed.
fn remove_failed(e: std::io::Error) -> JiraError {
    JiraError::Storage(format!("remove a cache file: {e}"))
}

/// Removes the encrypted copy at `encrypting` and any journal SQLite left beside it. They
/// are encrypted, so they are not overwritten first. A file that does not exist is skipped.
fn remove_encrypting(encrypting: &Path) -> Result<(), JiraError> {
    for suffix in ["", "-journal", "-wal", "-shm"] {
        match std::fs::remove_file(beside(encrypting, suffix)) {
            Err(e) if e.kind() != ErrorKind::NotFound => {
                return Err(JiraError::Storage(format!(
                    "remove an unfinished encrypted cache: {e}"
                )));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Opens a connection to the existing database file at `path` with `flags`, never creating
/// it.
fn open_existing(path: &Path, flags: OpenFlags) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NO_MUTEX)
}

/// Closes `conn`, reporting a failure, so its files are released before they are removed or
/// renamed.
fn close(conn: Connection) -> Result<(), JiraError> {
    conn.close()
        .map_err(|(_, e)| JiraError::Storage(format!("close the cache file: {e}")))
}

/// `path` with `suffix` appended to its file name, such as `cache.db-wal`.
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository_tests::{assert_sees_only_own_data, seed_tenant, tenant};
    use crate::{DataDirLock, SqliteStorage, open_plaintext_file_for_tests, test_database_key};
    use rusqlite::config::DbConfig;

    /// Whether `bytes` hold `needle`.
    fn holds(bytes: &[u8], needle: &str) -> bool {
        bytes
            .windows(needle.len())
            .any(|window| window == needle.as_bytes())
    }

    #[test]
    fn a_missing_or_empty_file_is_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        assert_eq!(
            inspect_cache_file(&path).expect("inspect"),
            CacheFileState::Missing
        );

        std::fs::File::create(&path).expect("an empty file");
        assert_eq!(
            inspect_cache_file(&path).expect("inspect"),
            CacheFileState::Missing
        );
    }

    #[test]
    fn a_plaintext_cache_is_plaintext() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        drop(open_plaintext_file_for_tests(&path).expect("a plaintext cache"));

        assert_eq!(
            inspect_cache_file(&path).expect("inspect"),
            CacheFileState::Plaintext
        );
    }

    #[test]
    fn an_encrypted_cache_is_other() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        drop(SqliteStorage::open_file(&path, &test_database_key()).expect("an encrypted cache"));

        assert_eq!(
            inspect_cache_file(&path).expect("inspect"),
            CacheFileState::Other
        );
    }

    #[tokio::test]
    async fn converting_keeps_everything() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        let seeded = {
            let storage = open_plaintext_file_for_tests(&path).expect("a plaintext cache");
            seed_tenant(&storage, "acc", "site", "zanzibar").await
        };
        assert!(
            holds(
                &std::fs::read(&path).expect("plaintext bytes"),
                "zanzibar summary"
            ),
            "the plaintext cache holds the summary"
        );

        // The caller holds the data-directory lock while it converts.
        let lock = DataDirLock::acquire(dir.path()).expect("lock");
        convert_plaintext_cache(&path, &test_database_key()).expect("convert");
        drop(lock);

        // Checked before the cache is opened with its key, which makes a WAL of its own.
        for leftover in ["cache.db-wal", "cache.db-shm", "cache.db.encrypting"] {
            assert!(
                !dir.path().join(leftover).exists(),
                "{leftover} is left behind"
            );
        }
        assert_eq!(
            inspect_cache_file(&path).expect("inspect"),
            CacheFileState::Other
        );
        let bytes = std::fs::read(&path).expect("encrypted bytes");
        assert!(!bytes.is_empty());
        assert!(
            !holds(&bytes, "zanzibar"),
            "the converted cache is encrypted"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path)
                .expect("the converted cache")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "made private before it was written");
        }

        let storage = SqliteStorage::open_file(&path, &test_database_key()).expect("open");
        let sites = storage.list_account_sites().await.expect("sites");
        assert_eq!(
            sites.iter().map(|s| s.tenant_key()).collect::<Vec<_>>(),
            vec![seeded.tenant.clone()],
            "the saved site is kept"
        );
        // The issue and its search index, comments, project, sync state, saved view, draft,
        // preferences, recent and favourite issues.
        assert_sees_only_own_data(&storage, &seeded, &[]).await;
    }

    #[tokio::test]
    async fn converting_keeps_changes_still_in_the_wal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        let t = {
            let storage = open_plaintext_file_for_tests(&path).expect("a plaintext cache");
            tenant(&storage, "acc", "site").await
        };
        {
            let conn = Connection::open(&path).expect("connection");
            conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
                .expect("no checkpoint on close");
            conn.pragma_update(None, "wal_autocheckpoint", 0_i64)
                .expect("no automatic checkpoint");
            conn.execute(
                "UPDATE accounts_sites SET display_name = 'Kept in the WAL'",
                [],
            )
            .expect("update");
        }
        let wal = beside(&path, "-wal");
        assert!(
            std::fs::metadata(&wal).expect("the WAL").len() > 0,
            "the change is in the WAL"
        );
        assert!(
            !holds(&std::fs::read(&path).expect("bytes"), "Kept in the WAL"),
            "the change is not yet in the main file"
        );

        convert_plaintext_cache(&path, &test_database_key()).expect("convert");

        let lock = DataDirLock::acquire(dir.path()).expect("lock");
        let storage = SqliteStorage::open_locked(&path, &test_database_key(), &lock).expect("open");
        let sites = storage.list_account_sites().await.expect("sites");
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].tenant_key(), t);
        assert_eq!(sites[0].display_name, "Kept in the WAL");
    }

    #[tokio::test]
    async fn an_interrupted_conversion_is_redone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        let t = {
            let storage = open_plaintext_file_for_tests(&path).expect("a plaintext cache");
            tenant(&storage, "acc", "site").await
        };
        let encrypting = beside(&path, ".encrypting");
        std::fs::write(&encrypting, b"half an export").expect("a leftover");

        convert_plaintext_cache(&path, &test_database_key()).expect("convert");

        assert!(!encrypting.exists());
        let storage = SqliteStorage::open_file(&path, &test_database_key()).expect("open");
        let sites = storage.list_account_sites().await.expect("sites");
        assert_eq!(
            sites.iter().map(|s| s.tenant_key()).collect::<Vec<_>>(),
            vec![t]
        );
    }

    #[test]
    fn a_failed_conversion_leaves_the_plaintext_as_it_was() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        drop(open_plaintext_file_for_tests(&path).expect("a plaintext cache"));
        let before = std::fs::read(&path).expect("plaintext bytes");
        // A directory where the new file should go, which cannot be removed as a file.
        std::fs::create_dir(beside(&path, ".encrypting")).expect("a directory in the way");

        assert!(matches!(
            convert_plaintext_cache(&path, &test_database_key()),
            Err(ConversionError::Environmental(_))
        ));

        assert_eq!(std::fs::read(&path).expect("plaintext bytes"), before);
        assert_eq!(
            inspect_cache_file(&path).expect("inspect"),
            CacheFileState::Plaintext
        );
    }

    #[tokio::test]
    async fn plaintext_saved_tenants_lists_the_saved_sites() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        let expected = {
            let storage = open_plaintext_file_for_tests(&path).expect("a plaintext cache");
            vec![
                tenant(&storage, "acc-a", "site-1").await,
                tenant(&storage, "acc-b", "site-2").await,
            ]
        };
        let _lock = DataDirLock::acquire(dir.path()).expect("lock");

        let mut found = plaintext_saved_tenants(&path).expect("saved tenants");
        found.sort_by(|a, b| {
            (a.account_id.as_str(), a.site_id.as_str())
                .cmp(&(b.account_id.as_str(), b.site_id.as_str()))
        });

        assert_eq!(found, expected);
    }

    #[test]
    fn removing_cache_files_removes_all_three() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        let mut kept = Vec::new();
        for (n, suffix) in ["", "-wal", "-shm"].into_iter().enumerate() {
            let file = beside(&path, suffix);
            std::fs::write(&file, format!("secret {n}").repeat(1000)).expect("write");
            // A second name for the same file shows what removing the first left in it.
            let link = dir.path().join(format!("link-{n}"));
            std::fs::hard_link(&file, &link).expect("hard link");
            kept.push((file, link));
        }

        remove_cache_files(&path).expect("remove");

        for (file, link) in &kept {
            assert!(!file.exists(), "{} is removed", file.display());
            let left = std::fs::read(link).expect("the linked file");
            assert!(!left.is_empty());
            assert!(
                left.iter().all(|b| *b == 0),
                "{} was overwritten with zeros",
                file.display()
            );
        }
        remove_cache_files(&path).expect("missing files are fine");
    }

    #[test]
    fn an_in_memory_storage_keeps_the_data_dir_locked() {
        let dir = tempfile::tempdir().expect("tempdir");
        let data_dir = dir.path().join("rusty-jira");
        let storage =
            SqliteStorage::open_in_memory_holding(&DataDirLock::acquire(&data_dir).expect("lock"))
                .expect("in memory");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&data_dir)
                .expect("the data directory")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }

        assert!(matches!(
            DataDirLock::acquire(&data_dir),
            Err(JiraError::AlreadyRunning { .. })
        ));

        drop(storage);
        DataDirLock::acquire(&data_dir).expect("released with the storage");
    }

    /// A plaintext cache with one saved site at `dir/cache.db`, and that site's tenant.
    async fn plaintext_cache_with_a_site(dir: &Path) -> (PathBuf, TenantKey) {
        let path = dir.join("cache.db");
        let storage = open_plaintext_file_for_tests(&path).expect("a plaintext cache");
        let t = tenant(&storage, "acc", "site").await;
        (path, t)
    }

    /// Opens the cache at `path` with the test key and checks that it holds just `t`'s site.
    async fn assert_holds_the_site(path: &Path, t: &TenantKey) {
        let storage = SqliteStorage::open_file(path, &test_database_key()).expect("open");
        let sites = storage.list_account_sites().await.expect("sites");
        assert_eq!(
            sites.iter().map(|s| s.tenant_key()).collect::<Vec<_>>(),
            vec![t.clone()]
        );
    }

    /// A conversion whose last step overwrites and removes the plaintext, then fails before
    /// the rename, as a full disk or a crash at that point would.
    fn shred_then_fail(path: &Path, _encrypting: &Path) -> Result<(), ConversionError> {
        remove_cache_files(path).map_err(ConversionError::CopyIsOnlyGood)?;
        Err(ConversionError::CopyIsOnlyGood(JiraError::Storage(
            "simulated failure after shredding".to_owned(),
        )))
    }

    #[tokio::test]
    async fn a_failure_after_shredding_keeps_the_verified_copy() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (path, t) = plaintext_cache_with_a_site(dir.path()).await;

        assert!(matches!(
            convert_with(&path, &test_database_key(), shred_then_fail),
            Err(ConversionError::CopyIsOnlyGood(_))
        ));

        assert!(!path.exists(), "the plaintext was shredded");
        assert!(
            beside(&path, ENCRYPTING_SUFFIX).exists(),
            "the only good copy is kept"
        );
        assert!(recover_interrupted_conversion(&path).expect("recover"));
        assert_holds_the_site(&path, &t).await;
    }

    #[tokio::test]
    async fn a_conversion_interrupted_after_shredding_is_recovered() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (path, t) = plaintext_cache_with_a_site(dir.path()).await;
        let encrypting = beside(&path, ENCRYPTING_SUFFIX);
        // A verified copy, as a conversion leaves it just before the rename.
        convert_plaintext_cache(&path, &test_database_key()).expect("convert");
        std::fs::rename(&path, &encrypting).expect("set the copy aside");
        // The plaintext, interrupted while it was being overwritten.
        std::fs::write(&path, vec![0_u8; 8192]).expect("a zero-filled cache");

        assert!(recover_interrupted_conversion(&path).expect("recover"));

        assert!(!encrypting.exists());
        assert_holds_the_site(&path, &t).await;
    }

    #[tokio::test]
    async fn a_conversion_interrupted_after_removing_the_plaintext_is_recovered() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (path, t) = plaintext_cache_with_a_site(dir.path()).await;
        let encrypting = beside(&path, ENCRYPTING_SUFFIX);
        convert_plaintext_cache(&path, &test_database_key()).expect("convert");
        std::fs::rename(&path, &encrypting).expect("set the copy aside");

        assert!(recover_interrupted_conversion(&path).expect("recover"));

        assert!(!encrypting.exists());
        assert_holds_the_site(&path, &t).await;
    }

    #[tokio::test]
    async fn a_partial_encrypting_file_beside_plaintext_is_discarded() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (path, _) = plaintext_cache_with_a_site(dir.path()).await;
        let before = std::fs::read(&path).expect("plaintext bytes");
        let encrypting = beside(&path, ENCRYPTING_SUFFIX);
        std::fs::write(&encrypting, b"half an export").expect("a leftover");

        assert!(!recover_interrupted_conversion(&path).expect("recover"));

        assert!(!encrypting.exists());
        assert_eq!(std::fs::read(&path).expect("plaintext bytes"), before);
    }

    #[tokio::test]
    async fn no_encrypting_file_means_nothing_to_recover() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("nothing-here.db");
        assert!(!recover_interrupted_conversion(&missing).expect("recover"));
        assert!(!missing.exists());

        let (path, _) = plaintext_cache_with_a_site(dir.path()).await;
        let before = std::fs::read(&path).expect("plaintext bytes");
        assert!(!recover_interrupted_conversion(&path).expect("recover"));
        assert_eq!(std::fs::read(&path).expect("plaintext bytes"), before);
    }

    #[test]
    fn a_failed_open_keeps_the_callers_lock() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        drop(open_plaintext_file_for_tests(&path).expect("a plaintext cache"));
        let lock = DataDirLock::acquire(dir.path()).expect("lock");

        assert!(matches!(
            SqliteStorage::open_locked(&path, &test_database_key(), &lock),
            Err(JiraError::CacheUnreadable)
        ));

        assert!(matches!(
            DataDirLock::acquire(dir.path()),
            Err(JiraError::AlreadyRunning { .. })
        ));
        drop(lock);
        DataDirLock::acquire(dir.path()).expect("released by its last holder");
    }

    #[test]
    fn the_header_is_zeroed_and_synced_before_the_rest() {
        // Just the header, which one sector holds, so a power cut almost always leaves it
        // either intact or all zeros (a torn one is recovered too).
        assert_eq!(FIRST_PASS_BYTES, PLAINTEXT_HEADER.len() as u64);
        for len in [0_u64, 10, 16, 17, 4095, 4096, 4097, 1_000_000] {
            let [first, rest] = zeroing_passes(len);
            assert_eq!(first.start, 0, "{len}");
            assert_eq!(
                first.end,
                len.min(PLAINTEXT_HEADER.len() as u64),
                "the first pass is the header: {len}"
            );
            assert_eq!(first.end, rest.start, "{len}");
            assert_eq!(rest.end, len, "together they cover the file: {len}");
        }
    }

    /// A real encrypted cache beside a stale copy, as restoring a backup taken mid-conversion
    /// could leave it, is not a conversion that was overwriting the plaintext: the cache is
    /// left alone and the copy removed (I3).
    #[tokio::test]
    async fn a_stale_copy_beside_an_encrypted_cache_is_discarded() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        let t = {
            let storage =
                SqliteStorage::open_file(&path, &test_database_key()).expect("an encrypted cache");
            tenant(&storage, "acc", "site").await
        };
        let before = std::fs::read(&path).expect("encrypted bytes");
        let encrypting = beside(&path, ENCRYPTING_SUFFIX);
        std::fs::write(&encrypting, b"a stale copy").expect("a stale copy");

        assert!(!recover_interrupted_conversion(&path).expect("recover"));

        assert!(!encrypting.exists(), "the stale copy is removed");
        assert_eq!(
            std::fs::read(&path).expect("encrypted bytes"),
            before,
            "the encrypted cache is left as it was"
        );
        assert_holds_the_site(&path, &t).await;
    }

    /// Recovery finishes a conversion that had zeroed the plaintext's header and nothing
    /// more, the exact state the first pass leaves.
    #[tokio::test]
    async fn a_conversion_interrupted_after_the_header_pass_is_recovered() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (path, t) = plaintext_cache_with_a_site(dir.path()).await;
        let encrypting = beside(&path, ENCRYPTING_SUFFIX);
        let mut plaintext = std::fs::read(&path).expect("plaintext bytes");
        convert_plaintext_cache(&path, &test_database_key()).expect("convert");
        std::fs::rename(&path, &encrypting).expect("set the copy aside");
        plaintext[..PLAINTEXT_HEADER.len()].fill(0);
        std::fs::write(&path, &plaintext).expect("a plaintext with its header zeroed");

        assert!(recover_interrupted_conversion(&path).expect("recover"));

        assert!(!encrypting.exists());
        assert_holds_the_site(&path, &t).await;
    }

    /// A power cut can tear the header pass, leaving some of the header's bytes zeroed and
    /// the rest as they were. That is still a plaintext being overwritten after its copy was
    /// verified, so recovery finishes the conversion rather than discarding the copy.
    #[tokio::test]
    async fn a_conversion_interrupted_part_way_through_the_header_pass_is_recovered() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (path, t) = plaintext_cache_with_a_site(dir.path()).await;
        let encrypting = beside(&path, ENCRYPTING_SUFFIX);
        let mut plaintext = std::fs::read(&path).expect("plaintext bytes");
        convert_plaintext_cache(&path, &test_database_key()).expect("convert");
        std::fs::rename(&path, &encrypting).expect("set the copy aside");
        plaintext[..PLAINTEXT_HEADER.len() / 2].fill(0);
        std::fs::write(&path, &plaintext).expect("a plaintext with half its header zeroed");

        assert!(recover_interrupted_conversion(&path).expect("recover"));

        assert!(!encrypting.exists());
        assert_holds_the_site(&path, &t).await;
    }

    /// A cache shorter than the header can only be torn if it is all zeros: a short file that
    /// starts like the plaintext header is not one the first pass left, so the copy beside it
    /// is discarded and the file left as it was.
    #[test]
    fn a_short_cache_that_starts_like_the_header_is_not_being_overwritten() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        let encrypting = beside(&path, ENCRYPTING_SUFFIX);
        std::fs::write(&path, b"SQLit").expect("a short cache");
        std::fs::write(&encrypting, b"a copy").expect("a copy");

        assert!(!recover_interrupted_conversion(&path).expect("recover"));

        assert!(!encrypting.exists());
        assert_eq!(std::fs::read(&path).expect("the cache"), b"SQLit");
    }

    /// The converter converts only a plaintext cache. Beside a missing cache, a `.encrypting`
    /// file may be the only good copy, so it is refused before any file is touched (M2).
    #[tokio::test]
    async fn the_converter_refuses_a_cache_that_is_not_plaintext() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (path, t) = plaintext_cache_with_a_site(dir.path()).await;
        let encrypting = beside(&path, ENCRYPTING_SUFFIX);
        convert_plaintext_cache(&path, &test_database_key()).expect("convert");
        // A verified copy beside a missing cache, as a conversion interrupted after removing
        // the plaintext leaves it.
        std::fs::rename(&path, &encrypting).expect("set the copy aside");
        let copy = std::fs::read(&encrypting).expect("the copy's bytes");

        assert!(convert_plaintext_cache(&path, &test_database_key()).is_err());

        assert!(!path.exists(), "no cache is made");
        assert_eq!(
            std::fs::read(&encrypting).expect("the copy is kept"),
            copy,
            "the copy is left as it was"
        );
        assert!(recover_interrupted_conversion(&path).expect("recover"));
        assert_holds_the_site(&path, &t).await;

        // An encrypted cache is refused as well, and left as it was.
        let before = std::fs::read(&path).expect("encrypted bytes");
        assert!(convert_plaintext_cache(&path, &test_database_key()).is_err());
        assert_eq!(std::fs::read(&path).expect("encrypted bytes"), before);
    }

    /// Makes the file at `path` read-only, as a permission error would leave it, and returns
    /// a guard that restores its permissions when dropped. `None` when the file can still be
    /// opened for writing, as it can by root, so the test has nothing to show.
    fn read_only(path: &Path) -> Option<RestorePermissions> {
        let permissions = std::fs::metadata(path).expect("metadata").permissions();
        let mut read_only = permissions.clone();
        read_only.set_readonly(true);
        std::fs::set_permissions(path, read_only).expect("make the file read-only");
        let guard = RestorePermissions {
            path: path.to_path_buf(),
            permissions,
        };
        if std::fs::OpenOptions::new().write(true).open(path).is_ok() {
            eprintln!("skipped: {} is still writable", path.display());
            return None;
        }
        Some(guard)
    }

    struct RestorePermissions {
        path: PathBuf,
        permissions: std::fs::Permissions,
    }

    impl Drop for RestorePermissions {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.path, self.permissions.clone());
        }
    }

    /// Switches the cache at `path` out of WAL mode, so that SQLite can still read it once it
    /// is read-only.
    fn without_wal(path: &Path) {
        Connection::open(path)
            .expect("a connection")
            .pragma_update(None, "journal_mode", "DELETE")
            .expect("leave WAL mode");
    }

    /// A plaintext that cannot be opened for overwriting, once its copy is verified, is left
    /// as it was, and so is the copy: nothing was overwritten, so the failure says nothing
    /// about the plaintext (C1, ruling R22).
    #[tokio::test]
    async fn a_plaintext_that_cannot_be_overwritten_is_kept_with_its_verified_copy() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (path, t) = plaintext_cache_with_a_site(dir.path()).await;
        without_wal(&path);
        let before = std::fs::read(&path).expect("plaintext bytes");
        let Some(writable_again) = read_only(&path) else {
            return;
        };

        assert!(matches!(
            convert_plaintext_cache(&path, &test_database_key()),
            Err(ConversionError::Environmental(_))
        ));

        assert_eq!(std::fs::read(&path).expect("plaintext bytes"), before);
        let encrypting = beside(&path, ENCRYPTING_SUFFIX);
        assert!(encrypting.exists(), "the verified copy is kept");
        drop(writable_again);
        // The next start discards the copy beside the intact plaintext and converts again.
        assert!(!recover_interrupted_conversion(&path).expect("recover"));
        assert!(!encrypting.exists());
        convert_plaintext_cache(&path, &test_database_key()).expect("convert");
        assert_holds_the_site(&path, &t).await;
    }

    /// A copy that cannot be synced fails before the plaintext is touched.
    #[tokio::test]
    async fn a_copy_that_cannot_be_synced_leaves_the_plaintext_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (path, _) = plaintext_cache_with_a_site(dir.path()).await;
        let before = std::fs::read(&path).expect("plaintext bytes");

        assert!(matches!(
            replace_plaintext(&path, &beside(&path, ENCRYPTING_SUFFIX)),
            Err(ConversionError::Environmental(_))
        ));

        assert_eq!(std::fs::read(&path).expect("plaintext bytes"), before);
    }

    /// A plaintext with SQLite's header and nothing else of a database is proven bad, and
    /// the converter still leaves it as it was.
    #[test]
    fn a_plaintext_that_is_not_a_database_is_bad() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        let mut bytes = PLAINTEXT_HEADER.to_vec();
        bytes.extend([0xff_u8; 4080]);
        std::fs::write(&path, &bytes).expect("a damaged plaintext");

        assert!(matches!(
            convert_plaintext_cache(&path, &test_database_key()),
            Err(ConversionError::PlaintextBad(_))
        ));

        assert_eq!(std::fs::read(&path).expect("plaintext bytes"), bytes);
        assert!(!beside(&path, ENCRYPTING_SUFFIX).exists());
    }

    /// A plaintext whose tables are damaged is proven bad.
    #[tokio::test]
    async fn a_plaintext_with_damaged_tables_is_bad() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (path, _) = plaintext_cache_with_a_site(dir.path()).await;
        let mut bytes = std::fs::read(&path).expect("plaintext bytes");
        // Every page but the first, which holds the schema.
        bytes[4096..].fill(0xa5);
        std::fs::write(&path, &bytes).expect("a damaged plaintext");

        assert!(matches!(
            convert_plaintext_cache(&path, &test_database_key()),
            Err(ConversionError::PlaintextBad(_))
        ));

        assert_eq!(std::fs::read(&path).expect("plaintext bytes"), bytes);
        assert!(!beside(&path, ENCRYPTING_SUFFIX).exists());
    }

    /// A plaintext another connection is reading cannot be checkpointed: busy, not bad.
    #[tokio::test]
    async fn a_busy_plaintext_is_not_bad() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (path, _) = plaintext_cache_with_a_site(dir.path()).await;
        let writer = Connection::open(&path).expect("connection");
        writer
            .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
            .expect("no checkpoint on close");
        writer
            .pragma_update(None, "wal_autocheckpoint", 0_i64)
            .expect("no automatic checkpoint");
        writer
            .execute("UPDATE accounts_sites SET display_name = 'In the WAL'", [])
            .expect("update");
        let reader = Connection::open(&path).expect("connection");
        reader
            .execute_batch("BEGIN; SELECT count(*) FROM accounts_sites;")
            .expect("a read in progress");

        assert!(matches!(
            convert_plaintext_cache(&path, &test_database_key()),
            Err(ConversionError::Environmental(_))
        ));

        assert_eq!(
            inspect_cache_file(&path).expect("inspect"),
            CacheFileState::Plaintext
        );
        assert!(!beside(&path, ENCRYPTING_SUFFIX).exists());
    }

    /// Only `SQLITE_CORRUPT` and `SQLITE_NOTADB` reading the plaintext prove it bad; a busy or
    /// locked file, a full disk, an I/O or permission error do not.
    #[test]
    fn only_a_corrupt_or_not_a_database_plaintext_is_bad() {
        let failure = |code| rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None);
        for code in [
            rusqlite::ffi::SQLITE_CORRUPT,
            rusqlite::ffi::SQLITE_CORRUPT_VTAB,
            rusqlite::ffi::SQLITE_NOTADB,
        ] {
            assert!(
                matches!(
                    reading_plaintext("read", &failure(code)),
                    ConversionError::PlaintextBad(_)
                ),
                "{code}"
            );
        }
        for code in [
            rusqlite::ffi::SQLITE_BUSY,
            rusqlite::ffi::SQLITE_LOCKED,
            rusqlite::ffi::SQLITE_FULL,
            rusqlite::ffi::SQLITE_IOERR,
            rusqlite::ffi::SQLITE_IOERR_FSYNC,
            rusqlite::ffi::SQLITE_CANTOPEN,
            rusqlite::ffi::SQLITE_PERM,
            rusqlite::ffi::SQLITE_READONLY,
            rusqlite::ffi::SQLITE_NOMEM,
            rusqlite::ffi::SQLITE_ERROR,
        ] {
            assert!(
                matches!(
                    reading_plaintext("read", &failure(code)),
                    ConversionError::Environmental(_)
                ),
                "{code}"
            );
        }
        assert!(matches!(
            reading_plaintext("read", &rusqlite::Error::QueryReturnedNoRows),
            ConversionError::Environmental(_)
        ));
    }

    /// A fully written copy that fails its integrity check, or does not hold every row of
    /// the plaintext, proves the plaintext cannot be converted.
    #[test]
    fn a_copy_that_fails_its_checks_proves_the_plaintext_bad() {
        let counts = BTreeMap::from([("accounts_sites".to_owned(), 2_i64)]);
        let ok = ["ok".to_owned()];
        assert!(check_copy(&ok, &counts, &counts).is_ok());
        assert!(matches!(
            check_copy(&["*** in database main ***".to_owned()], &counts, &counts),
            Err(ConversionError::PlaintextBad(_))
        ));
        let fewer = BTreeMap::from([("accounts_sites".to_owned(), 1_i64)]);
        assert!(matches!(
            check_copy(&ok, &fewer, &counts),
            Err(ConversionError::PlaintextBad(_))
        ));
    }

    /// A file system that cannot sync a directory says so with `EINVAL` or `ENOTSUP`, which
    /// counts as synced; any other failure does not.
    #[cfg(unix)]
    #[test]
    fn a_directory_sync_the_file_system_does_not_support_counts_as_synced() {
        const EINVAL: i32 = 22;
        assert!(dir_synced(Ok(())).is_ok());
        assert!(dir_synced(Err(std::io::Error::from_raw_os_error(EINVAL))).is_ok());
        assert!(dir_synced(Err(std::io::Error::from(ErrorKind::Unsupported))).is_ok());
        // ENOTSUP (and EOPNOTSUPP, which differs from it on macOS) as the OS reports them.
        #[cfg(target_os = "linux")]
        let not_supported: &[i32] = &[95];
        #[cfg(target_os = "macos")]
        let not_supported: &[i32] = &[45, 102];
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let not_supported: &[i32] = &[];
        for errno in not_supported {
            assert!(
                dir_synced(Err(std::io::Error::from_raw_os_error(*errno))).is_ok(),
                "{errno}"
            );
        }
        assert!(matches!(
            dir_synced(Err(std::io::Error::from(ErrorKind::PermissionDenied))),
            Err(JiraError::Storage(_))
        ));
        assert!(dir_synced(Err(std::io::Error::other("an I/O error"))).is_err());
    }
}
