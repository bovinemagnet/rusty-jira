//! The cache's cipher settings are pinned to SQLCipher 4's (`cipher_compatibility = 4`), so
//! a file is written and read the same way whatever SQLCipher's defaults are (#35).
//!
//! The test changes SQLCipher's process-wide default compatibility, so it has a test binary of
//! its own and runs as one test: no other test may open a database while the default is
//! changed.

// In a test module, so that clippy treats its helpers as test code.
#[cfg(test)]
mod pinned {
    use rusqlite::Connection;
    use rusty_jira_storage::{DatabaseKey, SqliteStorage, convert_plaintext_cache};
    use std::path::Path;

    /// Sets SQLCipher's process-wide default compatibility, which every key applied afterwards
    /// starts from.
    fn set_default_compatibility(version: u8) {
        Connection::open_in_memory()
            .expect("a connection")
            .execute_batch(&format!("PRAGMA cipher_default_compatibility = {version};"))
            .expect("set the default compatibility");
    }

    /// A connection to the file at `path` with `key` and the settings of compatibility
    /// `version` applied explicitly, as the first statements.
    fn open_with_compatibility(path: &Path, key: &DatabaseKey, version: u8) -> Connection {
        let conn = Connection::open(path).expect("a connection");
        conn.execute_batch(&format!(
            "PRAGMA key = \"x'{}'\"; PRAGMA cipher_compatibility = {version};",
            key.to_hex().as_str()
        ))
        .expect("apply the key and settings");
        conn
    }

    fn schema_readable(conn: &Connection) -> bool {
        conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
            r.get::<_, i64>(0)
        })
        .is_ok()
    }

    fn pragma_text(conn: &Connection, pragma: &str) -> String {
        conn.query_row(&format!("PRAGMA {pragma}"), [], |r| r.get(0))
            .unwrap_or_else(|e| panic!("PRAGMA {pragma}: {e}"))
    }

    /// The file at `path` was written with SQLCipher 4's settings, and only those read it.
    fn assert_written_with_sqlcipher_4_settings(path: &Path, key: &DatabaseKey) {
        let conn = open_with_compatibility(path, key, 4);
        assert!(
            schema_readable(&conn),
            "{} reads with SQLCipher 4's settings",
            path.display()
        );
        assert_eq!(pragma_text(&conn, "cipher_page_size"), "4096");
        assert_eq!(pragma_text(&conn, "cipher_hmac_algorithm"), "HMAC_SHA512");
        assert_eq!(
            pragma_text(&conn, "cipher_kdf_algorithm"),
            "PBKDF2_HMAC_SHA512"
        );
        drop(conn);
        assert!(
            !schema_readable(&open_with_compatibility(path, key, 3)),
            "{} does not read with SQLCipher 3's settings",
            path.display()
        );
    }

    #[test]
    fn the_cache_is_written_and_read_with_sqlcipher_4_settings_whatever_the_default() {
        let dir = tempfile::tempdir().expect("tempdir");
        let key = DatabaseKey::generate().expect("a key");
        let created = dir.path().join("created").join("cache.db");
        let converted = dir.path().join("converted").join("cache.db");
        std::fs::create_dir_all(converted.parent().expect("a parent")).expect("a directory");
        {
            let plain = Connection::open(&converted).expect("a plaintext cache");
            plain
                .execute_batch(
                    "CREATE TABLE kept (value TEXT); INSERT INTO kept VALUES ('a'), ('b');",
                )
                .expect("seed the plaintext cache");
        }

        // 1024-byte pages and SHA1 HMACs, which a file written with SQLCipher 4's settings does
        // not read with.
        set_default_compatibility(3);
        drop(SqliteStorage::open_file(&created, &key).expect("create an encrypted cache"));
        convert_plaintext_cache(&converted, &key).expect("convert the plaintext cache");
        // Read back with the same default still in force.
        drop(SqliteStorage::open_file(&created, &key).expect("reopen the created cache"));
        drop(SqliteStorage::open_file(&converted, &key).expect("open the converted cache"));
        set_default_compatibility(4);

        assert_written_with_sqlcipher_4_settings(&created, &key);
        assert_written_with_sqlcipher_4_settings(&converted, &key);
        let rows: i64 = open_with_compatibility(&converted, &key, 4)
            .query_row("SELECT count(*) FROM kept", [], |r| r.get(0))
            .expect("count the kept rows");
        assert_eq!(rows, 2, "the conversion kept every row");
    }
}
