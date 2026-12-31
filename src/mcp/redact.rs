//! What never leaves the MCP server: the OBS password, an OBS host that is not this PC, the alert address, the paths of
//! the take folders, web and e-mail addresses and the names of user folders.

const HIDDEN: &str = "[hidden]";

/// `exact` are values from the settings file and from the command line.
pub fn redact(text: &str, exact: &[String]) -> String {
    let out = hide_exact(text, exact);
    let out = hide_urls(&out);
    let out = hide_mail(&out);
    hide_user_folders(&out)
}

/// Every occurrence of every value of 3 bytes or more, ignoring ASCII case; overlaps are merged.
fn hide_exact(text: &str, exact: &[String]) -> String {
    let lower = text.to_ascii_lowercase();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for value in exact.iter().filter(|v| v.len() >= 3) {
        let value = value.to_ascii_lowercase();
        let mut from = 0;
        while let Some(found) = lower[from..].find(&value) {
            let start = from + found;
            spans.push((start, start + value.len()));
            // The next character, so that overlapping matches are found too.
            from = start + lower[start..].chars().next().map_or(1, char::len_utf8);
        }
    }
    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in spans {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (start, end) in merged {
        out.push_str(&text[done..start]);
        out.push_str(HIDDEN);
        done = end;
    }
    out.push_str(&text[done..]);
    out
}

/// Every `scheme://...` up to a space, a quote or a closing bracket.
fn hide_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (at, mark) in text.match_indices("://") {
        if at < done {
            continue;
        }
        let scheme = text[done..at]
            .bytes()
            .rev()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'))
            .count();
        let rest = &text[at + mark.len()..];
        let length = rest.find(|c: char| c.is_whitespace() || "\"'<>)".contains(c)).unwrap_or(rest.len());
        out.push_str(&text[done..at - scheme]);
        out.push_str("[url]");
        done = at + mark.len() + length;
    }
    out.push_str(&text[done..]);
    out
}

fn hide_mail(text: &str) -> String {
    let local = |c: char| c.is_alphanumeric() || "._%+-".contains(c);
    let domain = |c: char| c.is_alphanumeric() || ".-".contains(c);
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (at, _) in text.match_indices('@') {
        if at < done {
            continue;
        }
        let before = &text[done..at];
        let start = done + before.trim_end_matches(local).len();
        let after = &text[at + 1..];
        let host = &after[..after.find(|c| !domain(c)).unwrap_or(after.len())];
        let host = host.trim_end_matches(['.', '-']);
        if start == at || !host.contains('.') {
            continue;
        }
        out.push_str(&text[done..start]);
        out.push_str("[email]");
        done = at + 1 + host.len();
    }
    out.push_str(&text[done..]);
    out
}

/// The name in `C:\Users\name\...`, `/Users/name/...` and `/home/name/...`.
fn hide_user_folders(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    let mut starts: Vec<usize> = ["\\users\\", "/users/", "/home/"]
        .iter()
        .flat_map(|mark| lower.match_indices(mark).map(move |(i, _)| i + mark.len()))
        .collect();
    starts.sort_unstable();
    for start in starts {
        if start < done {
            continue;
        }
        // `{:?}` doubles the backslashes: the name begins after all of them.
        let start = text.len() - text[start..].trim_start_matches(['\\', '/']).len();
        let name = &text[start..];
        let length = name.find(['\\', '/', '"']).unwrap_or(name.len());
        out.push_str(&text[done..start]);
        out.push_str("[user]");
        done = start + length;
    }
    out.push_str(&text[done..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_values_are_hidden_in_any_case_and_where_they_overlap() {
        let exact = ["invented-secret", "abcdef", "defghi", "ab"].map(str::to_owned);
        assert_eq!(redact("a INVENTED-Secret b", &exact), "a [hidden] b");
        assert_eq!(redact("x abcdefghi y", &exact), "x [hidden] y");
        // Too short to be searched for: it would take half of every word.
        assert_eq!(redact("about", &exact), "about");
    }

    #[test]
    fn web_and_mail_addresses_and_user_folders_go() {
        for (given, shown) in [
            ("sent to https://ntfy.invented.example/topic, refused", "sent to [url] refused"),
            ("(ws://10.0.0.5:4455) failed", "([url]) failed"),
            ("ask anna.example+x@invented.example.", "ask [email]."),
            (r"D: C:\Users\Anna Example\Music\takes", r"D: C:\Users\[user]\Music\takes"),
            ("/home/anna/takes and /Users/anna", "/home/[user]/takes and /Users/[user]"),
            (r"C:\\Users\\Anna\\x", r"C:\\Users\\[user]\\x"),
            ("/home//anna/takes", "/home//[user]/takes"),
        ] {
            assert_eq!(redact(given, &[]), shown, "{given:?}");
        }
        for kept in ["Vox @ FOH", "[0:00:01.000] 01 CH 01.mp3 failed: disk full", "a@b"] {
            assert_eq!(redact(kept, &[]), kept);
        }
    }
}
