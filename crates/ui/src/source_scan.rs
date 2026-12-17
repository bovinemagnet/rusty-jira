//! Reading the crate's own source for tests that check it, such as for hard-coded key names.

/// The production part of a source file's `text`: everything before its test module, with
/// Windows line endings read as Unix ones, since a Windows checkout has CRLF endings (#181).
pub(crate) fn production_source(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    let production = text.split("#[cfg(test)]\nmod tests").next().unwrap_or("");
    production
        .split("#[cfg(test)]\npub(crate) mod tests")
        .next()
        .unwrap_or("")
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_test_module_is_left_out_whatever_the_line_endings() {
        for ending in ["\n", "\r\n"] {
            for module in ["mod tests", "pub(crate) mod tests"] {
                let text = ["fn shown() {}", "#[cfg(test)]", module, "fn hidden() {}"].join(ending);
                let production = production_source(&text);
                assert!(production.contains("shown"), "{ending:?} {module}");
                assert!(!production.contains("hidden"), "{ending:?} {module}");
            }
        }
    }
}
