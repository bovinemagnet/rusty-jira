//! The cache database as files on disk (#35): telling a plaintext cache, left by a release
//! before the cache was encrypted, from an encrypted one, converting a plaintext cache to an
//! encrypted one, and overwriting and removing a cache's files.
//!
//! None of these take the data-directory lock: the caller holds it, as a [`crate::DataDirLock`],
//! while it uses them.

use crate::{DatabaseKey, apply_key, checkpoint_and_truncate_wal, create_private_file};
use rusqlite::{Connection, OpenFlags, params};
use rusty_jira_domain::{AccountId, JiraError, SiteId, TenantKey};
use std::collections::BTreeMap;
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
    let unreadable = |e: std::io::Error| JiraError::Storage(format!("read the cache file: {e}"));
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(CacheFileState::Missing),
        Err(e) => return Err(unreadable(e)),
    };
    let mut header = Vec::with_capacity(PLAINTEXT_HEADER.len());
    file.take(PLAINTEXT_HEADER.len() as u64)
        .read_to_end(&mut header)
        .map_err(unreadable)?;
    Ok(if header.is_empty() {
        CacheFileState::Missing
    } else if header[..] == PLAINTEXT_HEADER[..] {
        CacheFileState::Plaintext
    } else {
        CacheFileState::Other
    })
}

/// Converts the plaintext cache at `path` to one encrypted with `key`, keeping everything in
/// it, then overwrites the plaintext files with zeros and removes them.
///
/// The encrypted copy is written to `<path>.encrypting` (0600 on Unix), replacing any left by
/// an interrupted conversion, after every change still in the plaintext WAL is checkpointed
/// into the main file. It must pass SQLite's integrity check and hold as many rows as the
/// plaintext in every table, the per-tenant search indexes included, before the plaintext is
/// overwritten and removed and the copy renamed to `path`.
///
/// A failure before the plaintext is overwritten removes the copy and leaves the plaintext
/// as it was. A failure after that keeps the copy, which is then the only good one, for
/// [`recover_interrupted_conversion`] to finish the job.
///
/// The caller holds the data-directory lock, and no storage has the cache open.
pub fn convert_plaintext_cache(path: &Path, key: &DatabaseKey) -> Result<(), JiraError> {
    convert_with(path, key, replace_plaintext)
}

/// [`convert_plaintext_cache`], with `replace` overwriting the plaintext and putting the
/// verified copy in its place, so that tests can make that step fail.
fn convert_with(
    path: &Path,
    key: &DatabaseKey,
    replace: fn(&Path, &Path) -> Result<(), JiraError>,
) -> Result<(), JiraError> {
    let encrypting = beside(path, ENCRYPTING_SUFFIX);
    remove_encrypting(&encrypting)?;
    if let Err(e) = export_encrypted(path, &encrypting, key) {
        // The conversion's own error is the one to report.
        let _ = remove_encrypting(&encrypting);
        return Err(e);
    }
    // From here the copy is verified, and once the plaintext is touched it is the only good
    // copy, so it is kept whatever happens.
    replace(path, &encrypting)
}

/// Overwrites and removes the plaintext cache at `path` and its companions, then renames the
/// verified copy at `encrypting` to `path`.
///
/// The copy and its directory entry are synced to disk before the plaintext is touched, so
/// that after a power cut the copy is there whenever any of the plaintext is gone.
fn replace_plaintext(path: &Path, encrypting: &Path) -> Result<(), JiraError> {
    std::fs::OpenOptions::new()
        .write(true)
        .open(encrypting)
        .and_then(|copy| copy.sync_all())
        .map_err(|e| JiraError::Storage(format!("sync the encrypted cache: {e}")))?;
    sync_dir_of(path)?;
    remove_cache_files(path)?;
    std::fs::rename(encrypting, path)
        .map_err(|e| JiraError::Storage(format!("replace the plaintext cache: {e}")))?;
    sync_dir_of(path)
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
        std::fs::File::open(dir)
            .and_then(|dir| dir.sync_all())
            .map_err(|e| JiraError::Storage(format!("sync the cache directory: {e}")))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Finishes or discards a conversion that [`convert_plaintext_cache`] did not complete, as
/// found from the files beside the cache at `path`. Returns whether it finished one.
///
/// - With no `<path>.encrypting`, there is nothing to do.
/// - Beside a plaintext cache, the copy may be unfinished, and the plaintext is intact, so
///   the copy is removed and the plaintext converted again later.
/// - Beside a missing cache, or one that is no longer plaintext because it was being
///   overwritten, the copy was verified: the plaintext is only ever overwritten after that.
///   What is left of the plaintext is overwritten and removed, and the copy renamed to
///   `path`.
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
    if inspect_cache_file(path)? == CacheFileState::Plaintext {
        remove_encrypting(&encrypting)?;
        return Ok(false);
    }
    replace_plaintext(path, &encrypting)?;
    Ok(true)
}

/// Writes the plaintext cache at `path` to `encrypting`, encrypted with `key`, and checks the
/// copy against the plaintext.
fn export_encrypted(path: &Path, encrypting: &Path, key: &DatabaseKey) -> Result<(), JiraError> {
    let plain = open_existing(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    // Temporary tables and indexes stay in memory rather than in plaintext temporary files.
    plain
        .pragma_update(None, "temp_store", "MEMORY")
        .map_err(|e| JiraError::Storage(format!("set temp_store: {e}")))?;
    checkpoint_and_truncate_wal(&plain)?;
    let counts = row_counts(&plain)?;

    create_private_file(encrypting)?;
    let target = encrypting
        .to_str()
        .ok_or_else(|| JiraError::Storage("the cache path is not valid UTF-8".to_owned()))?;
    // The key is bound as a value, so it is never part of the statement's text, and only the
    // error's code is kept, so it cannot reach the message either way.
    plain
        .execute(
            "ATTACH DATABASE ?1 AS encrypted KEY ?2",
            params![target, key.raw_key_value().as_str()],
        )
        .map_err(|e| {
            JiraError::Storage(format!(
                "attach the encrypted cache: {:?}",
                e.sqlite_error_code()
            ))
        })?;
    plain
        .query_row("SELECT sqlcipher_export('encrypted')", [], |_| Ok(()))
        .map_err(|e| JiraError::Storage(format!("export the cache: {e}")))?;
    plain
        .execute_batch("DETACH DATABASE encrypted")
        .map_err(|e| JiraError::Storage(format!("detach the encrypted cache: {e}")))?;
    close(plain)?;

    let copy = open_existing(encrypting, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    // A copy that cannot be read with the key it was just written with is a failed
    // conversion, not an unreadable cache: only the latter may lead to removing a cache.
    apply_key(&copy, key).map_err(|e| match e {
        JiraError::CacheUnreadable => {
            JiraError::Storage("the encrypted cache cannot be read with its key".to_owned())
        }
        other => other,
    })?;
    let integrity: Vec<String> = copy
        .prepare("PRAGMA integrity_check")
        .and_then(|mut stmt| stmt.query_map([], |r| r.get(0))?.collect::<Result<_, _>>())
        .map_err(|e| JiraError::Storage(format!("check the encrypted cache: {e}")))?;
    if integrity != ["ok"] {
        return Err(JiraError::Storage(
            "the encrypted cache failed its integrity check".to_owned(),
        ));
    }
    if row_counts(&copy)? != counts {
        return Err(JiraError::Storage(
            "the encrypted cache does not hold every row of the plaintext one".to_owned(),
        ));
    }
    close(copy)
}

/// The number of rows in each table of `conn`'s main database, by name.
fn row_counts(conn: &Connection) -> Result<BTreeMap<String, i64>, JiraError> {
    let count_err = |e: rusqlite::Error| JiraError::Storage(format!("count the cache's rows: {e}"));
    let names: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .and_then(|mut stmt| stmt.query_map([], |r| r.get(0))?.collect::<Result<_, _>>())
        .map_err(count_err)?;
    let mut counts = BTreeMap::new();
    for name in names {
        let sql = format!("SELECT count(*) FROM \"{}\"", name.replace('"', "\"\""));
        let rows: i64 = conn.query_row(&sql, [], |r| r.get(0)).map_err(count_err)?;
        counts.insert(name, rows);
    }
    Ok(counts)
}

/// The saved sites of the plaintext cache at `path`, read with no key, so that their stored
/// credentials can be purged when the cache cannot be converted. It reads only the two
/// identifying columns, so a site whose other columns are damaged is still listed.
pub fn plaintext_saved_tenants(path: &Path) -> Result<Vec<TenantKey>, JiraError> {
    // Read-write, though it only reads, so that SQLite can recover a WAL left by a crash.
    let conn = open_existing(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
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

/// How many bytes at the start of a file are overwritten and synced before the rest: the
/// first page of a database, which holds its header.
const FIRST_PASS_BYTES: u64 = 4096;

/// The two parts of a file of `len` bytes that [`overwrite_and_remove`] overwrites and syncs
/// in turn: the start, holding SQLite's header, then the rest. A power cut part-way through
/// can then never leave a plaintext header in front of overwritten data, which
/// [`recover_interrupted_conversion`] would take for an intact plaintext cache.
fn zeroing_passes(len: u64) -> [Range<u64>; 2] {
    let first = len.min(FIRST_PASS_BYTES);
    [0..first, first..len]
}

/// Overwrites the file at `path` with zeros, its start first (see [`zeroing_passes`]),
/// syncing after each part, and removes it, if it exists.
fn overwrite_and_remove(path: &Path) -> Result<(), JiraError> {
    let failed = |e: std::io::Error| JiraError::Storage(format!("remove a cache file: {e}"));
    let mut file = match std::fs::OpenOptions::new().write(true).open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(failed(e)),
    };
    let zeros = [0_u8; 64 * 1024];
    let len = file.metadata().map_err(failed)?.len();
    // The passes are contiguous from the start, so each continues where the last stopped.
    for pass in zeroing_passes(len) {
        let mut left = pass.end - pass.start;
        while left > 0 {
            let chunk = usize::try_from(left).map_or(zeros.len(), |left| left.min(zeros.len()));
            file.write_all(&zeros[..chunk]).map_err(failed)?;
            left -= chunk as u64;
        }
        file.sync_all().map_err(failed)?;
    }
    drop(file);
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(failed(e)),
        _ => Ok(()),
    }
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
fn open_existing(path: &Path, flags: OpenFlags) -> Result<Connection, JiraError> {
    Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .map_err(|e| JiraError::Storage(format!("open the cache file: {e}")))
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

        assert!(convert_plaintext_cache(&path, &test_database_key()).is_err());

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
    fn shred_then_fail(path: &Path, _encrypting: &Path) -> Result<(), JiraError> {
        remove_cache_files(path)?;
        Err(JiraError::Storage(
            "simulated failure after shredding".to_owned(),
        ))
    }

    #[tokio::test]
    async fn a_failure_after_shredding_keeps_the_verified_copy() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (path, t) = plaintext_cache_with_a_site(dir.path()).await;

        assert!(convert_with(&path, &test_database_key(), shred_then_fail).is_err());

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
        for len in [0_u64, 10, 16, 4095, 4096, 4097, 1_000_000] {
            let [first, rest] = zeroing_passes(len);
            assert_eq!(first.start, 0, "{len}");
            assert!(
                first.end >= len.min(PLAINTEXT_HEADER.len() as u64),
                "the first pass covers the header: {len}"
            );
            assert_eq!(first.end, rest.start, "{len}");
            assert_eq!(rest.end, len, "together they cover the file: {len}");
        }
    }
}
