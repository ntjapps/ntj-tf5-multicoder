//! Names of folders and files.

/// Longer names would push a take's files towards the path limit of Windows.
const MAX_UNITS: usize = 60;

/// Turns what a user typed into one path component that Windows accepts, at most 60 UTF-16 units. Never empty.
pub fn safe_file_name(name: &str) -> String {
    let mut out = String::new();
    let mut units = 0;
    for c in name.trim().chars() {
        let c = if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c };
        units += c.len_utf16();
        // One unit is left for the underscore of a reserved name.
        if units >= MAX_UNITS {
            break;
        }
        out.push(c);
    }
    out.truncate(out.trim_end_matches([' ', '.']).len());
    if out.is_empty() {
        out.push('_');
    } else if is_reserved(&out) {
        out.insert(0, '_');
    }
    out
}

/// Device names that Windows claims in every folder, with or without an extension.
fn is_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return true;
    }
    let Some(number) = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT")) else { return false };
    let mut chars = number.chars();
    matches!((chars.next(), chars.next()), (Some('0'..='9' | '¹' | '²' | '³'), None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forbidden_characters_and_ends_are_replaced() {
        assert_eq!(safe_file_name("Lead <Vox>: 1/2|?*\"\\"), "Lead _Vox__ 1_2_____");
        assert_eq!(safe_file_name("tab\there\n."), "tab_here_");
        assert_eq!(safe_file_name("  Kick in... "), "Kick in");
        assert_eq!(safe_file_name(".hidden"), ".hidden");
        for empty in ["", "   ", ".", "..", ". . ."] {
            assert_eq!(safe_file_name(empty), "_", "{empty:?}");
        }
    }

    #[test]
    fn reserved_device_names_are_prefixed() {
        for name in ["CON", "con", "Nul.txt", "AUX .wav", "COM1", "lpt9", "COM²", "CONIN$", "PRN."] {
            assert!(safe_file_name(name).starts_with('_'), "{name:?}");
        }
        for name in ["CONSOLE", "COM", "COM10", "Aux 1", "Lpt one"] {
            assert_eq!(safe_file_name(name), name);
        }
        // Cutting the name must not uncover a reserved one.
        assert_eq!(safe_file_name(&format!("CON{}x", " ".repeat(80))), "_CON");
    }

    #[test]
    fn long_names_are_cut_at_a_character() {
        assert_eq!(safe_file_name(&"a".repeat(300)).len(), MAX_UNITS - 1);
        let emoji = safe_file_name(&"🎤".repeat(100));
        assert_eq!(emoji.encode_utf16().count(), 58);
        assert!(emoji.chars().all(|c| c == '🎤'));
    }
}
