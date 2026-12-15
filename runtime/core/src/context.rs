//! The context-first policy: one versioned text and the managed section that carries it in a
//! host's instruction file. Nothing here knows about a provider.

use crate::Result;

/// Raise when `context_policy.md` changes, so installed copies are recognised as stale.
pub const VERSION: u32 = 1;
pub const POLICY: &str = include_str!("context_policy.md");
const OPEN: &str = "<!-- autorouter:context-policy ";
const CLOSE: &str = "<!-- /autorouter:context-policy -->";

pub fn section() -> String {
    format!("{OPEN}v{VERSION} -->\n## Context-first framework\n\n{POLICY}{CLOSE}\n")
}

/// The byte range of the one managed section, if any. Damaged markers are an error: guessing
/// where a section ends could delete the user's own instructions.
fn span(text: &str) -> Result<Option<(usize, usize)>> {
    let starts: Vec<usize> = text.match_indices(OPEN).map(|m| m.0).collect();
    let ends: Vec<usize> = text.match_indices(CLOSE).map(|m| m.0).collect();
    match (starts.as_slice(), ends.as_slice()) {
        ([], []) => Ok(None),
        ([start], [end]) if start < end => {
            let mut stop = end + CLOSE.len();
            if text[stop..].starts_with('\n') {
                stop += 1;
            }
            Ok(Some((*start, stop)))
        }
        _ => Err("The context-policy markers are damaged; repair the file by hand".into()),
    }
}

/// Whether the file carries exactly the current policy.
pub fn current(text: &str) -> bool {
    matches!(span(text), Ok(Some((a, b))) if text[a..b].trim_end() == section().trim_end())
}

pub fn present(text: &str) -> bool {
    text.contains(OPEN)
}

/// The text with the current section in place of any older one, else appended.
pub fn upsert(text: &str) -> Result<String> {
    Ok(match span(text)? {
        Some((a, b)) => format!("{}{}{}", &text[..a], section(), &text[b..]),
        None if text.is_empty() => section(),
        None => format!("{}\n\n{}", text.trim_end_matches('\n'), section()),
    })
}

/// The text without the managed section and the blank line that introduced it.
pub fn remove(text: &str) -> Result<String> {
    Ok(match span(text)? {
        None => text.to_owned(),
        Some((a, b)) => {
            let before = text[..a].trim_end_matches('\n');
            let gap = if before.is_empty() { "" } else { "\n" };
            format!("{before}{gap}{}", &text[b..])
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_section_is_installed_once_and_removed_cleanly() {
        let user = "# Mine\n- keep this\n";
        let once = upsert(user).unwrap();
        assert_eq!(once, upsert(&once).unwrap());
        assert!(current(&once) && !current(user));
        assert_eq!(remove(&once).unwrap(), user);
        let stale = once.replace("v1 -->", "v0 -->");
        assert!(present(&stale) && !current(&stale));
        assert_eq!(upsert(&stale).unwrap(), once);
        assert!(upsert(&once.replace(CLOSE, "")).is_err());
        assert_eq!(remove(&upsert("").unwrap()).unwrap(), "");
    }
}
