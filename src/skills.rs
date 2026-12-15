//! Skill install contract shared by Swarm and the box sidecar.
//!
//! Swarm resolves and caps a skill before sending it; the sidecar checks it
//! again before writing, because it writes what it is given. Both sides read
//! the rule and the limits from here so they cannot drift apart.

/// A skill's instructions file inside its folder.
pub const SKILL_BODY_FILE: &str = "SKILL.md";
/// The provenance record Swarm writes beside an installed skill.
pub const SKILL_METADATA_FILE: &str = "dyson-skill.json";

/// Longest skill name, in bytes.
pub const MAX_SKILL_NAME_BYTES: usize = 128;
/// Largest `SKILL.md`.
pub const MAX_SKILL_MD_BYTES: usize = 64 * 1024;
/// Largest `dyson-skill.json`.
pub const MAX_SKILL_METADATA_BYTES: usize = 16 * 1024;
/// Most files in one skill folder, `SKILL.md` included.
pub const MAX_SKILL_BUNDLE_FILES: usize = 512;
/// Largest single file in a skill folder other than `SKILL.md`.
pub const MAX_SKILL_BUNDLE_FILE_BYTES: usize = 1024 * 1024;
/// Largest skill folder in total, `SKILL.md` included.
pub const MAX_SKILL_BUNDLE_TOTAL_BYTES: usize = 8 * 1024 * 1024;

/// A skill name is a folder name: lowercase ASCII letters, digits and
/// hyphens, not starting or ending with a hyphen, at most
/// [`MAX_SKILL_NAME_BYTES`] long.
pub fn is_valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_SKILL_NAME_BYTES
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_names_are_plain_folder_names() {
        for good in ["a", "code-review", "x9", "a-b-c"] {
            assert!(is_valid_skill_name(good), "{good}");
        }
        let long = "a".repeat(MAX_SKILL_NAME_BYTES + 1);
        for bad in [
            "", "-a", "a-", "A", "a_b", "a b", "a/b", "..", ".a", "a.b", "é", "a\0", &long,
        ] {
            assert!(!is_valid_skill_name(bad), "{bad:?}");
        }
        assert!(is_valid_skill_name(&"a".repeat(MAX_SKILL_NAME_BYTES)));
    }
}
