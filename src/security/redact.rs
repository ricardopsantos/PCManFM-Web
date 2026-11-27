//! Redact secrets: the masking of values in secret-bearing files, as the Python edition's `redact_text()` and
//! `redact_window()` (R473) do it. Runs before any byte of such a file leaves the server.

use std::sync::LazyLock;

use regex::Regex;

static SECRET_VALUE_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^(\s*(?:export\s+)?[\w.\-\[\]"' ]+?)(\s*[=:]\s*)(.*)$"#).unwrap());
static PRIVATE_KEY_BLOCK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(-----END [A-Z ]*PRIVATE KEY-----|\z)").unwrap()); // secret-ok
static KEY_BEGIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-----BEGIN [A-Z ]*PRIVATE KEY-----").unwrap()); // secret-ok
static KEY_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-----END [A-Z ]*PRIVATE KEY-----").unwrap());

/// How far into a secret file a window may start: the text before it is read to judge the cut-off line.
pub const SECRET_WINDOW_PREFIX_MAX: u64 = 32 * 1024 * 1024;

const KEEP: &[&str] = &["", "{", "[", "[]", "{}", ",", "|", ">"];

/// Keys stay, values become `********`; private key blocks are hidden whole.
pub fn redact_text(text: &str) -> String {
    let text = PRIVATE_KEY_BLOCK.replace_all(text, "[private key hidden]");
    let mut out: Vec<String> = Vec::new();
    for line in text.split('\n') {
        let m = SECRET_VALUE_LINE.captures(line);
        let v = m.as_ref().map(|c| c[3].trim()).unwrap_or("");
        let comment = ["#", ";", "//"].iter().any(|p| line.trim_start().starts_with(p));
        match &m {
            Some(c) if !comment && !KEEP.contains(&v) => {
                let masked = if v.ends_with(',') && v.starts_with('"') { "\"********\"," } else { "********" };
                out.push(format!("{}{}{}", &c[1], &c[2], masked));
            }
            _ => out.push(line.to_string()),
        }
    }
    out.join("\n")
}

/// True when `text` ends inside a private key block (its last BEGIN has no END after it).
fn inside_key_block(text: &str) -> bool {
    let begin = KEY_BEGIN.find_iter(text).map(|m| m.end() as i64).max().unwrap_or(-1);
    begin >= 0 && begin > KEY_END.find_iter(text).map(|m| m.end() as i64).max().unwrap_or(-1)
}

/// A window that starts mid-file: `prefix` is the file's text before it, so the cut-off first line is judged whole
/// and a window that opens inside a key block is masked from its start.
pub fn redact_window(text: &str, prefix: &str) -> String {
    let head = &prefix[prefix.rfind('\n').map_or(0, |i| i + 1)..];
    let (frag, rest) = match text.find('\n') {
        Some(i) => (&text[..i], Some(&text[i + 1..])),
        None => (text, None),
    };
    let open_after = inside_key_block(&format!("{prefix}{frag}"));
    let whole = format!("{head}{frag}");
    let shown = if !frag.is_empty() && (inside_key_block(prefix) || open_after || redact_text(&whole) != whole) {
        "********"
    } else {
        frag
    };
    let Some(rest) = rest else { return shown.to_string() };
    let rest = if open_after { format!("-----BEGIN PRIVATE KEY-----\n{rest}") } else { rest.to_string() }; // secret-ok
    format!("{shown}\n{}", redact_text(&rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_values_keeps_keys() {
        assert_eq!(redact_text("A=1\n# B=2\nexport TOKEN: abc\nC=\n\"k\": \"v\","), "A=********\n# B=2\nexport TOKEN: ********\nC=\n\"k\": \"********\",");
        assert_eq!(redact_text("x\n-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----\ny"), "x\n[private key hidden]\ny"); // secret-ok
        assert_eq!(redact_text("-----BEGIN PRIVATE KEY-----\nabc"), "[private key hidden]"); // secret-ok
    }

    #[test]
    fn windows_judge_the_cut_line_whole() {
        assert_eq!(redact_window("ersecret\nB=2", "API_KEY=sup"), "********\nB=********");
        assert_eq!(redact_window("plain\nok", "just some"), "plain\nok");
        assert_eq!(redact_window("abc\ndef", "-----BEGIN PRIVATE KEY-----\n"), "********\n[private key hidden]"); // secret-ok
    }
}
