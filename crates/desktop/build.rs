//! Embeds the app icon in the Windows executable as resource 1, where GPUI looks for the
//! window's icon and Explorer for the file's.
use std::{env, error::Error, fs, path::Path};

fn main() -> Result<(), Box<dyn Error>> {
    let manifest = env::var("CARGO_MANIFEST_DIR")?;
    let icon = Path::new(&manifest).join("../../packaging/icons/rusty-jira.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return Ok(());
    }
    let rc = Path::new(&env::var("OUT_DIR")?).join("rusty-jira.rc");
    let icon = icon.display().to_string().replace('\\', "/");
    fs::write(&rc, format!("1 ICON \"{icon}\"\n"))?;
    embed_resource::compile(&rc, embed_resource::NONE).manifest_optional()?;
    Ok(())
}
