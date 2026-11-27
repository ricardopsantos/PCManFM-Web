//! Name rules: the secrets denylist, the Redact-secrets names, and the media kind of a file name. Same globs and
//! regular expressions as the Python server (`DEFAULT_DENY_GLOBS`, `HIDDEN_SECRET_RE`, `SECRET_NAME_RE`, `MEDIA_EXT`).

use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

use regex::Regex;

pub const DEFAULT_DENY_GLOBS: &[&str] = &[
    // credential folders
    ".ssh", ".gnupg", ".aws", ".kube", ".docker", "keyrings", "vaultwarden", "cloudflared", ".vnc", ".xauthority",
    // env and config secrets
    ".env", ".env.*", "*.env", ".netrc", ".pgpass", ".my.cnf", ".htpasswd", ".git-credentials", ".npmrc", ".pypirc",
    "credentials", "credentials.*", ".credentials.json", "auth.json", "secrets.json", "secrets.yml", "secrets.yaml",
    "users_database.yml", "rclone.conf", "*.ovpn", "*.token", "kuma.db*",
    // keys
    "id_rsa*", "id_dsa*", "id_ecdsa*", "id_ed25519*", "*.pem", "*.key", "*.p12", "*.pfx", "*.jks", "*.keystore", "*.kdbx",
    // shell and tool histories
    "*_history", ".lesshst", ".viminfo", ".claude.json",
    // tool and browser secret stores that match no pattern above
    "hosts.yml", "cookies", "cookies.sqlite", "login data", "login data-journal", "web data", "logins.json", "key3.db",
    "key4.db", "cert9.db",
    // app configuration that carries its secrets inline
    "app.ini", "config.php", "wp-config.php", "configuration.yml",
];

static HIDDEN_SECRET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(\.ssh|id_(rsa|dsa|ecdsa|ed25519)(\..*)?|.*\.(pem|key|ppk|p12|pfx|kdbx))$").unwrap()
});
static SECRET_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)^(\.env(\..*)?|.*\.env|.*(token|secret|credential|passw).*)$").unwrap());

/// fnmatch.translate(): `*`, `?` and `[...]` (with `!` for negation); everything else literal; the whole name.
pub fn glob_to_regex(glob: &str) -> String {
    let chars: Vec<char> = glob.chars().collect();
    let mut out = String::from("(?s:");
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        match c {
            '*' => out.push_str(".*"),
            '?' => out.push('.'),
            '[' => {
                let mut j = i;
                if j < chars.len() && chars[j] == '!' {
                    j += 1;
                }
                if j < chars.len() && chars[j] == ']' {
                    j += 1;
                }
                while j < chars.len() && chars[j] != ']' {
                    j += 1;
                }
                if j >= chars.len() {
                    out.push_str("\\[");
                } else {
                    let mut set: String = chars[i..j].iter().collect::<String>().replace('\\', "\\\\");
                    i = j + 1;
                    if let Some(rest) = set.strip_prefix('!') {
                        set = format!("^{rest}");
                    } else if set.starts_with('^') {
                        set = format!("\\{set}");
                    }
                    out.push('[');
                    out.push_str(&set);
                    out.push(']');
                }
            }
            c => out.push_str(&regex::escape(&c.to_string())),
        }
    }
    out.push(')');
    out
}

#[derive(Debug)]
pub struct DenyList {
    re: Option<Regex>,
}

impl DenyList {
    pub fn from_globs<S: AsRef<str>>(globs: &[S]) -> DenyList {
        if globs.is_empty() {
            return DenyList { re: None };
        }
        let alt: Vec<String> = globs.iter().map(|g| glob_to_regex(g.as_ref())).collect();
        // Case-blind in the expression: lowercasing every name first allocated once per entry of every listing.
        let re = regex::RegexBuilder::new(&format!("^(?:{})$", alt.join("|"))).case_insensitive(true).build().expect("deny globs");
        DenyList { re: Some(re) }
    }

    pub fn from_env() -> DenyList {
        let env = std::env::var("PCMANFM_DENY_GLOBS").ok();
        let disabled = std::env::var("PCMANFM_DENY_DISABLED").as_deref() == Ok("1");
        match env {
            // A blank variable alone must not switch the denylist off: that takes two deliberate signals.
            None => Self::from_globs(DEFAULT_DENY_GLOBS),
            Some(v) if v.trim().is_empty() && !disabled => Self::from_globs(DEFAULT_DENY_GLOBS),
            Some(v) => {
                let globs: Vec<String> =
                    v.split(',').map(|g| g.trim().to_lowercase()).filter(|g| !g.is_empty()).collect();
                Self::from_globs(&globs)
            }
        }
    }

    pub fn matches(&self, name: &str) -> bool {
        self.re.as_ref().is_some_and(|re| re.is_match(name))
    }
}

/// The Redact-secrets switch, kept in `state/redact.json` (`{"on": bool}`), on unless the file says otherwise.
pub struct Redact {
    path: PathBuf,
    /// (mtime, length) of the file last read, and its answer. Off and on again within one tick of a coarse clock
    /// kept the mtime, and the switch read as off until the next change: `true` and `false` differ in length.
    cache: Mutex<(Option<(SystemTime, u64)>, bool)>,
}

impl Redact {
    pub fn new(path: PathBuf) -> Redact {
        Redact { path, cache: Mutex::new((None, true)) }
    }

    pub fn on(&self) -> bool {
        let Ok(mtime) = std::fs::metadata(&self.path).and_then(|m| Ok((m.modified()?, m.len()))) else {
            return true;
        };
        let mut c = self.cache.lock().unwrap();
        if c.0 != Some(mtime) {
            c.1 = std::fs::read_to_string(&self.path)
                .ok()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                .map(|v| match v.get("on") {
                    None => true,
                    Some(serde_json::Value::Bool(b)) => *b,
                    Some(serde_json::Value::Null) => false,
                    Some(other) => other.as_f64().map(|n| n != 0.0).unwrap_or(true),
                })
                .unwrap_or(true);
            c.0 = Some(mtime);
        }
        c.1
    }
}

pub fn hidden_secret_name(name: &str) -> bool {
    HIDDEN_SECRET_RE.is_match(name)
}

/// A file whose values are masked (and whose bytes may not leave) while Redact secrets is on.
pub fn is_secret_path(path: &Path) -> bool {
    let p = path.to_string_lossy();
    let base = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    p == "/etc/environment" || p.contains("/.config/") || SECRET_NAME_RE.is_match(&base)
}

const MEDIA_EXT: &[(&str, &str)] = &[
    ("image", "jpg jpeg png gif webp bmp svg ico tif tiff heic heif avif"),
    ("document", "odt ott fodt ods ots fods odp otp fodp docx doc rtf xlsx xlsm xls pptx ppt"),
    ("video", "mp4 mov mkv webm avi m4v mpg mpeg"),
    ("audio", "mp3 flac ogg wav m4a aac opus"),
    ("pdf", "pdf"),
    ("archive", "zip tar gz tgz bz2 xz 7z rar"),
    ("sqlite", "sqlite sqlite3 db"),
    ("text", "txt md log json yml yaml toml ini cfg conf csv tsv xml html htm css js ts py sh bash c h cpp hpp java kt \
              swift go rs rb php pl lua sql service timer env tex rst ino gitignore dockerfile makefile"),
];

pub fn media_kind(name: &str) -> Option<&'static str> {
    // Python: the text after the last dot when that dot is not the first character, else the whole name.
    let key = match name.rfind('.') {
        Some(dot) if dot > 0 => &name[dot + 1..],
        _ => name,
    }
    .to_lowercase();
    MEDIA_EXT.iter().find(|(_, exts)| exts.split_whitespace().any(|e| e == key)).map(|(kind, _)| *kind)
}

/// os.path.splitext() on a bare name: leading dots never start an extension.
pub fn splitext(name: &str) -> (&str, &str) {
    if let Some(dot) = name.rfind('.') {
        if name[..dot].chars().any(|c| c != '.') {
            return (&name[..dot], &name[dot..]);
        }
    }
    (name, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deny_globs_match_like_fnmatch() {
        let d = DenyList::from_globs(DEFAULT_DENY_GLOBS);
        for n in [".ssh", ".SSH", ".env", ".env.local", "prod.env", "id_rsa.pub", "x.pem", "bash_history", "Login Data",
                  "kuma.db-wal", "credentials", "credentials.txt"] {
            assert!(d.matches(n), "{n}");
        }
        for n in ["notes.txt", "env", "pem", "ssh", "credential", "my.cnf"] {
            assert!(!d.matches(n), "{n}");
        }
        assert!(!DenyList::from_globs::<&str>(&[]).matches(".ssh"));
    }

    #[test]
    fn glob_classes() {
        let d = DenyList::from_globs(&["a[bc]d", "x[!y]z"]);
        assert!(d.matches("abd") && d.matches("acd") && !d.matches("aed"));
        assert!(d.matches("xaz") && !d.matches("xyz"));
    }

    #[test]
    fn media_and_splitext() {
        assert_eq!(media_kind("a.JPG"), Some("image"));
        assert_eq!(media_kind("Makefile"), Some("text"));
        assert_eq!(media_kind(".gitignore"), None);
        assert_eq!(media_kind("x.unknown"), None);
        assert_eq!(splitext("IMG_1.MOV"), ("IMG_1", ".MOV"));
        assert_eq!(splitext(".mov"), (".mov", ""));
        assert_eq!(splitext("..mov"), ("..mov", ""));
        assert_eq!(splitext("a.b.c"), ("a.b", ".c"));
    }

    #[test]
    fn secret_names() {
        assert!(hidden_secret_name("id_ed25519") && hidden_secret_name("Backup.PPK") && !hidden_secret_name("notes"));
        assert!(is_secret_path(Path::new("/x/api_token.txt")) && is_secret_path(Path::new("/h/.config/a/b.json")));
        assert!(is_secret_path(Path::new("/etc/environment")) && !is_secret_path(Path::new("/h/notes.txt")));
    }
}
