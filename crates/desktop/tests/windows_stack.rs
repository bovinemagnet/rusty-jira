//! The Windows executable reserves the main thread's stack that macOS and Linux give it (#153).
//!
//! GPUI draws on the main thread, and in a debug build drawing needs more than the 1 MiB
//! Windows reserves by default. The reserve is written into the executable's PE header by the
//! linker, so this test reads it back from the built binary.

/// The main thread's stack on macOS and Linux, and so the reserve the Windows build asks for.
const MAIN_THREAD_STACK: u64 = 8 * 1024 * 1024;

/// `SizeOfStackReserve` from a PE32+ (64-bit) executable's optional header, or `None` when
/// `image` is not one.
fn stack_reserve(image: &[u8]) -> Option<u64> {
    let u16_at = |at: usize| Some(u16::from_le_bytes(image.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(image.get(at..at + 4)?.try_into().ok()?));
    let u64_at = |at: usize| Some(u64::from_le_bytes(image.get(at..at + 8)?.try_into().ok()?));

    if image.get(..2)? != b"MZ" {
        return None;
    }
    let pe = usize::try_from(u32_at(0x3C)?).ok()?;
    if image.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    // The optional header follows the 4-byte signature and the 20-byte COFF header.
    let optional = pe + 24;
    const PE32_PLUS: u16 = 0x20B;
    if u16_at(optional)? != PE32_PLUS {
        return None;
    }
    u64_at(optional + 72)
}

/// A minimal PE32+ header whose stack reserve is `reserve`, for testing the reader.
fn synthetic_image(reserve: u64) -> Vec<u8> {
    let pe = 0x80;
    let optional = pe + 24;
    let mut image = vec![0u8; optional + 80];
    image[..2].copy_from_slice(b"MZ");
    image[0x3C..0x40].copy_from_slice(&(pe as u32).to_le_bytes());
    image[pe..pe + 4].copy_from_slice(b"PE\0\0");
    image[optional..optional + 2].copy_from_slice(&0x20Bu16.to_le_bytes());
    image[optional + 72..optional + 80].copy_from_slice(&reserve.to_le_bytes());
    image
}

#[test]
fn the_reader_finds_a_pe32_plus_stack_reserve() {
    assert_eq!(stack_reserve(&synthetic_image(0x10_0000)), Some(0x10_0000));
    assert_eq!(
        stack_reserve(&synthetic_image(MAIN_THREAD_STACK)),
        Some(MAIN_THREAD_STACK)
    );
}

#[test]
fn the_reader_refuses_what_is_not_a_pe32_plus_image() {
    assert_eq!(stack_reserve(b""), None);
    assert_eq!(stack_reserve(b"\x7fELF and the rest"), None);

    let mut truncated = synthetic_image(MAIN_THREAD_STACK);
    truncated.truncate(truncated.len() - 1);
    assert_eq!(stack_reserve(&truncated), None);

    let mut pe32 = synthetic_image(MAIN_THREAD_STACK);
    pe32[0x80 + 24..0x80 + 26].copy_from_slice(&0x10Bu16.to_le_bytes());
    assert_eq!(stack_reserve(&pe32), None);
}

#[cfg(windows)]
#[test]
fn the_windows_executable_reserves_a_main_thread_stack_like_macos_and_linux() {
    let exe = env!("CARGO_BIN_EXE_rusty-jira");
    let image = std::fs::read(exe).expect("the built executable can be read");
    assert_eq!(
        stack_reserve(&image),
        Some(MAIN_THREAD_STACK),
        "{exe} does not reserve {MAIN_THREAD_STACK} bytes for its main thread"
    );
}
