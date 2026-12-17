//! The key that encrypts the cache database with SQLCipher (#35, ADR-004).

use rusty_jira_domain::JiraError;
use std::fmt;
use zeroize::Zeroizing;

/// How many bytes a [`DatabaseKey`] holds.
const KEY_BYTES: usize = 32;

/// The lower-case hexadecimal digits, by value.
const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// The raw key SQLCipher encrypts the cache database with: 32 random bytes, applied as a raw
/// key so that SQLCipher skips its passphrase derivation on each connection.
///
/// Its memory is zeroed when it is dropped. `Debug` never shows it, and it has no `Display`,
/// so it cannot reach a log or an error message by formatting.
#[derive(Clone)]
pub struct DatabaseKey(Zeroizing<[u8; KEY_BYTES]>);

impl DatabaseKey {
    /// A new key: 32 bytes from the operating system's random number generator.
    pub fn generate() -> Result<Self, JiraError> {
        let mut bytes = Zeroizing::new([0_u8; KEY_BYTES]);
        getrandom::fill(bytes.as_mut_slice())
            .map_err(|e| JiraError::Storage(format!("generate the cache key: {e}")))?;
        Ok(Self(bytes))
    }

    /// The key written as `hex`, which must be exactly 64 hexadecimal digits, in either case.
    /// Anything else is `None`.
    pub fn from_hex(hex: &str) -> Option<Self> {
        let digits = hex.as_bytes();
        if digits.len() != KEY_BYTES * 2 {
            return None;
        }
        let (pairs, _) = digits.as_chunks::<2>();
        let mut bytes = Zeroizing::new([0_u8; KEY_BYTES]);
        for (byte, [high, low]) in bytes.iter_mut().zip(pairs) {
            *byte = (hex_value(*high)? << 4) | hex_value(*low)?;
        }
        Some(Self(bytes))
    }

    /// The key as 64 lower-case hexadecimal digits, in memory that is zeroed when dropped.
    pub fn to_hex(&self) -> Zeroizing<String> {
        let mut hex = Zeroizing::new(String::with_capacity(KEY_BYTES * 2));
        for byte in self.0.iter() {
            hex.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
            hex.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
        }
        hex
    }

    /// The statement that applies the key to a connection, as its first statement:
    /// `PRAGMA key = "x'<64 hex digits>'";`. It holds the key, so it must never reach an error
    /// message or a log.
    pub(crate) fn pragma(&self) -> Zeroizing<String> {
        let hex = self.to_hex();
        let mut pragma = Zeroizing::new(String::with_capacity(KEY_BYTES * 2 + 20));
        pragma.push_str("PRAGMA key = \"x'");
        pragma.push_str(&hex);
        pragma.push_str("'\";");
        pragma
    }

    /// The key as SQLCipher reads a raw key, `x'<64 hex digits>'`, for binding as the value of
    /// an `ATTACH … KEY` statement. It holds the key, so it must never reach an error message
    /// or a log.
    pub(crate) fn raw_key_value(&self) -> Zeroizing<String> {
        let hex = self.to_hex();
        let mut value = Zeroizing::new(String::with_capacity(KEY_BYTES * 2 + 3));
        value.push_str("x'");
        value.push_str(&hex);
        value.push('\'');
        value
    }
}

impl fmt::Debug for DatabaseKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DatabaseKey([REDACTED])")
    }
}

/// The value of one hexadecimal digit, in either case.
fn hex_value(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        b'A'..=b'F' => Some(digit - b'A' + 10),
        _ => None,
    }
}

/// A fixed key for tests, so that a test can open the same encrypted file more than once.
#[cfg(any(test, feature = "test-support"))]
pub fn test_database_key() -> DatabaseKey {
    DatabaseKey(Zeroizing::new([0x5a; KEY_BYTES]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_keys_are_32_random_bytes() {
        let first = DatabaseKey::generate().expect("a key");
        let second = DatabaseKey::generate().expect("another key");
        assert_ne!(first.to_hex().as_str(), second.to_hex().as_str());
        let hex = first.to_hex();
        assert_eq!(hex.len(), 64);
        assert!(
            hex.chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
            "lower-case hex digits only"
        );
    }

    #[test]
    fn a_key_round_trips_through_hex() {
        let key = DatabaseKey::generate().expect("a key");
        let hex = key.to_hex();
        let back = DatabaseKey::from_hex(&hex).expect("its own hex");
        assert_eq!(back.to_hex().as_str(), hex.as_str());
        let upper = DatabaseKey::from_hex(&hex.to_ascii_uppercase()).expect("upper case");
        assert_eq!(upper.to_hex().as_str(), hex.as_str());
    }

    #[test]
    fn from_hex_rejects_anything_but_64_hex_digits() {
        let valid = "0123456789abcdef".repeat(4);
        assert!(DatabaseKey::from_hex(&valid).is_some());
        for bad in [
            valid[..63].to_owned(),
            format!("{valid}0"),
            format!("g{}", &valid[1..]),
            String::new(),
            // Accepted by `u8::from_str_radix`, but not a hex digit.
            format!("+f{}", &valid[2..]),
            // 64 bytes, but not 64 characters.
            format!("é{}", &valid[2..]),
        ] {
            assert!(DatabaseKey::from_hex(&bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn debug_output_never_shows_the_key() {
        let key = DatabaseKey::generate().expect("a key");
        let debug = format!("{key:?}");
        assert_eq!(debug, "DatabaseKey([REDACTED])");
        assert!(!debug.contains(key.to_hex().as_str()));
    }
}
