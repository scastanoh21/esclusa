//! Typed, local display aliases and optional operator-assigned nicknames.
//!
//! Aliases are derived from full 64-character lowercase hexadecimal digests.
//! They are display helpers only and never identity keys. Nicknames are read
//! from the optional private `aliases.json` file inside a local state
//! directory using [`crate::changes::read`]; this module never writes files and
//! fails closed when the file is missing, malformed or unsafe.

use std::collections::HashSet;
use std::fmt;
use std::path::Path;

use ratatui::text::Span;
use serde::Deserialize;
use serde::de::{self, MapAccess, Visitor};

const ID_LEN: usize = 64;
const MIN_PREFIX: usize = 6;
const MAX_LABEL_CELLS: usize = 16;
const MAX_LABEL_CHARS: usize = 64;
const MAX_ALIASES_BYTES: usize = 1_048_576;

fn valid_id(value: &str) -> bool {
    value.len() == ID_LEN
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn normalized_kind(kind: char) -> Option<char> {
    if kind.is_ascii_alphabetic() {
        Some(kind.to_ascii_uppercase())
    } else {
        None
    }
}

fn unavailable(kind: char) -> String {
    match normalized_kind(kind) {
        Some(kind) => format!("{kind}-unknown"),
        None => "?-unknown".to_string(),
    }
}

/// Build a short typed display alias such as `S-abcdef` for a digest.
///
/// The prefix starts at six hexadecimal characters and extends until it is
/// distinct from every peer digest. Exact self entries in `peers` are ignored
/// so callers may pass the complete known-id set. Invalid identifiers, invalid
/// peers or a collision that would require returning the complete digest fail
/// closed without echoing any part of the raw identifier.
pub(crate) fn short(kind: char, id: &str, peers: &[&str]) -> String {
    let Some(typed) = normalized_kind(kind) else {
        return unavailable(kind);
    };
    if !valid_id(id) || !peers.iter().all(|peer| valid_id(peer)) {
        return unavailable(typed);
    }

    let bytes = id.as_bytes();
    for length in MIN_PREFIX..ID_LEN {
        let prefix = &bytes[..length];
        let collides = peers
            .iter()
            .any(|peer| *peer != id && &peer.as_bytes()[..length] == prefix);
        if !collides {
            return format!("{typed}-{}", &id[..length]);
        }
    }
    unavailable(typed)
}

fn valid_alias_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    bytes.len() == ID_LEN + 2
        && bytes[0].is_ascii_uppercase()
        && bytes[1] == b'-'
        && bytes[2..]
            .iter()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_format_char(ch: char) -> bool {
    let code = ch as u32;
    matches!(
        code,
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

fn sanitized_label(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.starts_with(' ') || raw.ends_with(' ') {
        return None;
    }
    if raw.contains('/') || raw.contains('\\') || raw.starts_with('~') {
        return None;
    }
    if matches!(raw, "." | "..") {
        return None;
    }
    if raw
        .chars()
        .any(|ch| ch.is_control() || is_format_char(ch) || (ch.is_whitespace() && ch != ' '))
    {
        return None;
    }

    let mut label = String::new();
    for (count, ch) in raw.chars().enumerate() {
        if count >= MAX_LABEL_CHARS {
            break;
        }
        label.push(ch);
        if Span::raw(label.as_str()).width() > MAX_LABEL_CELLS {
            let _ = label.pop();
            break;
        }
    }
    (!label.is_empty()).then_some(label)
}

struct AliasEntries(Vec<(String, String)>);

impl<'de> Deserialize<'de> for AliasEntries {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct EntriesVisitor;

        impl<'de> Visitor<'de> for EntriesVisitor {
            type Value = AliasEntries;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object mapping typed aliases to labels")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut seen = HashSet::new();
                let mut entries = Vec::new();
                while let Some(key) = map.next_key::<String>()? {
                    if !seen.insert(key.clone()) {
                        return Err(de::Error::custom("duplicate alias key"));
                    }
                    let value = map.next_value::<String>()?;
                    entries.push((key, value));
                }
                Ok(AliasEntries(entries))
            }
        }

        deserializer.deserialize_map(EntriesVisitor)
    }
}

/// Look up an optional local nickname for a typed digest.
///
/// Reads `<dir>/aliases.json` through [`crate::changes::read`]. The file must
/// be a regular private file containing a JSON object whose keys are
/// `"<KIND>-<64 lowercase hex>"` and whose values are safe labels. Missing
/// files, symlinks, malformed JSON, duplicate keys, invalid entries and unsafe
/// labels all return `None`. Labels are capped at 16 display cells measured by
/// [`Span::width`]. The raw identifier is never returned.
pub(crate) fn nickname(dir: &Path, kind: char, id: &str) -> Option<String> {
    let kind = normalized_kind(kind)?;
    if !valid_id(id) {
        return None;
    }
    let target_key = format!("{kind}-{id}");

    nicknames(dir)?.remove(&target_key)
}

pub(crate) fn nicknames(dir: &Path) -> Option<std::collections::BTreeMap<String, String>> {
    let path = dir.join("aliases.json");
    if path.symlink_metadata().ok()?.len() > MAX_ALIASES_BYTES as u64 {
        return None;
    }
    let node = crate::changes::read(&path).ok()?;
    let crate::changes::Node::File(bytes) = node else {
        return None;
    };
    if bytes.len() > MAX_ALIASES_BYTES {
        return None;
    }
    let AliasEntries(entries) = serde_json::from_slice::<AliasEntries>(&bytes).ok()?;

    let mut labels = std::collections::BTreeMap::new();
    for (key, value) in entries {
        if !valid_alias_key(&key) {
            return None;
        }
        let label = sanitized_label(&value)?;
        if !value.contains(&key[2..]) && !label.contains(&key[2..]) {
            labels.insert(key, label);
        }
    }
    Some(labels)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::Path;

    use ratatui::text::Span;
    use tempfile::tempdir;

    use super::*;

    fn make_id(prefix: &str, fill: char) -> String {
        format!("{prefix}{}", fill.to_string().repeat(ID_LEN - prefix.len()))
    }

    fn write_map(dir: &Path, entries: &[(&str, &str)]) {
        let mut map = serde_json::Map::new();
        for (key, value) in entries {
            map.insert(
                key.to_string(),
                serde_json::Value::String(value.to_string()),
            );
        }
        let encoded = serde_json::to_vec(&map).unwrap();
        fs::write(dir.join("aliases.json"), encoded).unwrap();
    }

    #[test]
    fn short_extends_colliding_prefixes_and_is_typed() {
        let base = "abcdef";
        let a = format!("{base}{}", "0".repeat(ID_LEN - base.len()));
        let b = format!("{base}{}", "1".repeat(ID_LEN - base.len()));
        let c = format!("{base}{}", "2".repeat(ID_LEN - base.len()));

        assert_eq!(short('S', &a, &[]), format!("S-{base}"));
        assert_eq!(short('T', &a, &[b.as_str()]), format!("T-{base}0"));
        assert_eq!(
            short('W', &a, &[b.as_str(), c.as_str()]),
            format!("W-{base}0")
        );
        assert_eq!(short('s', &a, &[b.as_str()]), format!("S-{base}0"));
        // An exact self entry in the peer list is not a distinct peer.
        assert_eq!(
            short('S', &a, &[a.as_str(), b.as_str()]),
            format!("S-{base}0")
        );

        let first = format!("{base}0000{}", "0".repeat(ID_LEN - base.len() - 4));
        let second = format!("{base}0001{}", "1".repeat(ID_LEN - base.len() - 4));
        assert_eq!(
            short('S', &first, &[second.as_str()]),
            format!("S-{}", &first[..10])
        );
    }

    #[test]
    fn short_never_returns_raw_or_invalid_ids() {
        let prefix = "a".repeat(ID_LEN - 1);
        let near_a = format!("{prefix}0");
        let near_b = format!("{prefix}1");
        assert_eq!(short('S', &near_a, &[near_b.as_str()]), "S-unknown");
        assert!(!short('S', &near_a, &[near_b.as_str()]).contains(&near_a));

        let valid = make_id("", 'b');
        let uppercase_peer = "A".repeat(ID_LEN);
        let invalid_ids = [
            String::new(),
            "abc".to_string(),
            "A".repeat(ID_LEN),
            "g".repeat(ID_LEN),
        ];
        for invalid in &invalid_ids {
            let alias = short('S', invalid.as_str(), &[]);
            assert_eq!(alias, "S-unknown");
            if !invalid.is_empty() {
                assert!(!alias.contains(invalid.as_str()));
            }
        }
        assert_eq!(short('S', &valid, &["short"]), "S-unknown");
        assert_eq!(short('S', &valid, &[uppercase_peer.as_str()]), "S-unknown");

        let escaped = short('\u{1b}', &valid, &[]);
        assert_eq!(escaped, "?-unknown");
        assert!(!escaped.contains('\u{1b}'));
    }

    #[test]
    fn nickname_reads_safe_unicode_labels_and_caps_display_cells() {
        let dir = tempdir().unwrap();
        let id = make_id("", 'a');
        let key = format!("S-{id}");

        write_map(dir.path(), &[(key.as_str(), "Café 東京")]);
        let label = nickname(dir.path(), 'S', &id).unwrap();
        assert_eq!(label, "Café 東京");
        assert!(Span::raw(label.as_str()).width() <= MAX_LABEL_CELLS);

        // Lowercase kinds normalize to the typed uppercase key.
        assert_eq!(
            nickname(dir.path(), 's', &id),
            Some("Café 東京".to_string())
        );

        let long_cjk = "東京".repeat(12);
        write_map(dir.path(), &[(key.as_str(), long_cjk.as_str())]);
        let label = nickname(dir.path(), 'S', &id).unwrap();
        assert_eq!(label, "東京東京東京東京");
        assert_eq!(Span::raw(label.as_str()).width(), MAX_LABEL_CELLS);

        let long_emoji = "😀".repeat(20);
        write_map(dir.path(), &[(key.as_str(), long_emoji.as_str())]);
        let label = nickname(dir.path(), 'S', &id).unwrap();
        assert!(!label.is_empty());
        assert!(Span::raw(label.as_str()).width() <= MAX_LABEL_CELLS);

        write_map(dir.path(), &[(key.as_str(), "work-1_é☕")]);
        assert_eq!(
            nickname(dir.path(), 'S', &id),
            Some("work-1_é☕".to_string())
        );
    }

    #[test]
    fn nickname_rejects_missing_malformed_and_unsafe_labels() {
        let dir = tempdir().unwrap();
        let id = make_id("", 'a');
        let key = format!("S-{id}");

        assert_eq!(nickname(dir.path(), 'S', &id), None);
        assert!(!dir.path().join("aliases.json").exists());

        fs::write(dir.path().join("aliases.json"), b"{not json").unwrap();
        assert_eq!(nickname(dir.path(), 'S', &id), None);
        fs::write(dir.path().join("aliases.json"), b"[]").unwrap();
        assert_eq!(nickname(dir.path(), 'S', &id), None);
        fs::write(
            dir.path().join("aliases.json"),
            format!("{{\"{key}\": 42}}").as_bytes(),
        )
        .unwrap();
        assert_eq!(nickname(dir.path(), 'S', &id), None);
        fs::write(
            dir.path().join("aliases.json"),
            format!("{{\"{key}\":\"one\",\"{key}\":\"two\"}}").as_bytes(),
        )
        .unwrap();
        assert_eq!(nickname(dir.path(), 'S', &id), None);

        let bad_keys = [
            format!("s-{id}"),
            format!("S-{}", id.to_uppercase()),
            format!("S-{}", &id[..ID_LEN - 1]),
            format!("S-{}0", id),
            id.clone(),
        ];
        for bad_key in &bad_keys {
            write_map(dir.path(), &[(bad_key.as_str(), "good")]);
            assert_eq!(nickname(dir.path(), 'S', &id), None, "key {bad_key}");
        }
        write_map(dir.path(), &[(key.as_str(), "good"), ("S-short", "other")]);
        assert_eq!(nickname(dir.path(), 'S', &id), None);

        let bad_labels = [
            "",
            "   ",
            " leading",
            "trailing ",
            "line\nbreak",
            "tab\tlabel",
            "\u{1b}[31mred",
            "right\u{202e}left",
            "zero\u{200d}join",
            "bom\u{feff}mark",
            "line\u{2028}sep",
            "a/b",
            "a\\b",
            "/etc/passwd",
            "../secret",
            "..",
            ".",
            "~",
            "~/secret",
            "\u{0000}",
        ];
        for bad in bad_labels {
            write_map(dir.path(), &[(key.as_str(), bad)]);
            assert_eq!(nickname(dir.path(), 'S', &id), None, "label {bad:?}");
        }

        write_map(dir.path(), &[(key.as_str(), id.as_str())]);
        assert_eq!(nickname(dir.path(), 'S', &id), None);
        let other_key = format!("T-{}", make_id("", 'b'));
        write_map(
            dir.path(),
            &[(key.as_str(), "good"), (other_key.as_str(), "bad/label")],
        );
        assert_eq!(nickname(dir.path(), 'S', &id), None);

        write_map(dir.path(), &[(key.as_str(), "good")]);
        assert_eq!(nickname(dir.path(), 'S', "short"), None);
        assert_eq!(nickname(dir.path(), 'S', &id.to_uppercase()), None);
        assert_eq!(nickname(dir.path(), '\u{1b}', &id), None);
    }

    #[test]
    fn nickname_fails_closed_on_symlinks_and_writable_directories() {
        let id = make_id("", 'a');
        let key = format!("S-{id}");

        let outside = tempdir().unwrap();
        write_map(outside.path(), &[(key.as_str(), "outside")]);

        let dir = tempdir().unwrap();
        symlink(
            outside.path().join("aliases.json"),
            dir.path().join("aliases.json"),
        )
        .unwrap();
        assert_eq!(nickname(dir.path(), 'S', &id), None);

        let broken = tempdir().unwrap();
        symlink("missing-target", broken.path().join("aliases.json")).unwrap();
        assert_eq!(nickname(broken.path(), 'S', &id), None);

        let link_parent = tempdir().unwrap();
        symlink(outside.path(), link_parent.path().join("profile")).unwrap();
        assert_eq!(
            nickname(&link_parent.path().join("profile"), 'S', &id),
            None
        );

        let writable = tempdir().unwrap();
        write_map(writable.path(), &[(key.as_str(), "writable")]);
        fs::set_permissions(writable.path(), fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(nickname(writable.path(), 'S', &id), None);
        fs::set_permissions(writable.path(), fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn nickname_does_not_modify_the_file() {
        let dir = tempdir().unwrap();
        let id = make_id("", 'a');
        let key = format!("S-{id}");
        write_map(dir.path(), &[(key.as_str(), "stable")]);
        let path = dir.path().join("aliases.json");
        let before = fs::read(&path).unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();

        assert_eq!(nickname(dir.path(), 'S', &id), Some("stable".to_string()));
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
    }
}
