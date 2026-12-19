//! Embeds the app icon in the Windows executable as resource 1, where GPUI looks for the
//! window's icon and Explorer for the file's, and gives the Windows main thread the stack it
//! has on macOS and Linux.
use std::{env, error::Error, fs, path::Path};

/// The main thread's stack reserve on Windows: 8 MiB, as macOS and Linux give it, in place of
/// Windows' 1 MiB, which a debug build's drawing outgrows (#153, ADR-015).
const MAIN_THREAD_STACK: u64 = 8 * 1024 * 1024;

fn main() -> Result<(), Box<dyn Error>> {
    let manifest = env::var("CARGO_MANIFEST_DIR")?;
    let icon = Path::new(&manifest).join("../../packaging/icons/rusty-jira.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return Ok(());
    }
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/STACK:{MAIN_THREAD_STACK}");
    }
    let rc = Path::new(&env::var("OUT_DIR")?).join("rusty-jira.rc");
    let icon = icon.display().to_string().replace('\\', "/");
    fs::write(&rc, format!("1 ICON \"{icon}\"\n"))?;
    embed_resource::compile(&rc, embed_resource::NONE).manifest_optional()?;
    Ok(())
}
