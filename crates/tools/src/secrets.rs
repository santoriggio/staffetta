//! Keeping passwords and keys away from models.
//!
//! This catches the usual forms. It cannot recognise a password that looks
//! like any other text.

use std::borrow::Cow;
use std::path::Path;
use std::sync::LazyLock;

use regex::{Captures, Regex};

const REMOVED: &str = "[removed]";

/// Files that are nothing but passwords, in forms of their own.
const PRIVATE: [&str; 4] = [".netrc", "_netrc", ".pgpass", ".htpasswd"];

/// Where a name such as `password` is followed by the real thing. In source
/// code it is usually followed by an expression.
const SETTINGS: [&str; 11] = [
    "json",
    "jsonc",
    "yaml",
    "yml",
    "toml",
    "ini",
    "cfg",
    "conf",
    "properties",
    "tfvars",
    "npmrc",
];

/// Keys that can be told by their shape.
static KEYS: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?x)
        \b(?:
            (?:AKIA|ASIA)[0-9A-Z]{16}
          | gh[pousr]_[A-Za-z0-9]{36,}
          | github_pat_[A-Za-z0-9_]{50,}
          | glpat-[A-Za-z0-9_-]{20,}
          | (?:sk|rk)_live_[A-Za-z0-9]{16,}
          | sk-[A-Za-z0-9_-]{20,}
          | xox[abeprs]-[A-Za-z0-9-]{10,}
          | AIza[0-9A-Za-z_-]{35}
          | npm_[A-Za-z0-9]{36}
          | eyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}
        )",
    )
});

static KEY_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?s)(-----BEGIN [A-Z ]*PRIVATE KEY-----)(.*?)(-----END [A-Z ]*PRIVATE KEY-----|\z)")
});

static URL_PASSWORD: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(://[^/\s:@]+:)([^/\s@{}$<>]{3,})(@)"));

static SETTING: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r#"(?xim)
        ( ["']? [\w./:-]*
          (?: password | passwd | passphrase | secret | token | credential
            | api[_-]?key | private[_-]?key | access[_-]?key | secret[_-]?key )
          ["']? [\t\x20]* [:=] [\t\x20]* )
        ( "[^"\n]+" | '[^'\n]+' | [^\s"',{}\[\]]+ )"#,
    )
});

static VARIABLE: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?m)^([\t ]*(?:export[\t ]+)?[\w.-]+[\t ]*=)[^\r\n]+"));

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("the pattern is valid")
}

pub fn is_private(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| PRIVATE.iter().any(|private| name == *private))
}

/// Hides what looks like a secret, keeping the number of lines.
pub fn remove(path: &Path, text: &str) -> String {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    let extension = name.rsplit('.').next().unwrap_or_default();
    let mut text = Cow::Borrowed(text);
    if is_environment(&name) {
        // Any variable can be a secret, and the names are what is useful.
        replace(&mut text, &VARIABLE, |found| {
            format!("{}{REMOVED}", &found[1])
        });
    } else if SETTINGS.contains(&extension) {
        replace(&mut text, &SETTING, |found| {
            let value = found[2].trim_matches(['"', '\'']);
            if is_harmless(value) {
                return found[0].to_owned();
            }
            format!("{}{}", &found[1], found[2].replace(value, REMOVED))
        });
    }
    replace(&mut text, &KEY_BLOCK, |found| {
        let lines = "\n".repeat(found[2].matches('\n').count());
        format!("{}{REMOVED}{lines}{}", &found[1], &found[3])
    });
    replace(&mut text, &URL_PASSWORD, |found| {
        format!("{}{REMOVED}{}", &found[1], &found[3])
    });
    replace(&mut text, &KEYS, |found| {
        // Names such as `sk-loading-indicator` have no digits.
        if found[0].contains(|c: char| c.is_ascii_digit()) {
            REMOVED.to_owned()
        } else {
            found[0].to_owned()
        }
    });
    text.into_owned()
}

fn replace(text: &mut Cow<'_, str>, pattern: &Regex, with: impl Fn(&Captures<'_>) -> String) {
    if let Cow::Owned(new) = pattern.replace_all(text, |found: &Captures<'_>| with(found)) {
        *text = Cow::Owned(new);
    }
}

/// `.env` and its variants, except the examples that are meant to be shared.
fn is_environment(name: &str) -> bool {
    let shared = ["example", "sample", "template", "dist"];
    (name == ".env" || name.starts_with(".env.") || name.ends_with(".env"))
        && !shared.iter().any(|word| name.contains(word))
}

/// A reference to a secret, or something too plain to be one.
fn is_harmless(value: &str) -> bool {
    value.is_empty()
        || value.starts_with(['$', '<', '%', '^', '~'])
        || value.starts_with("{{")
        || matches!(value, "true" | "false" | "null" | "none")
        || value.parse::<f64>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn removed(name: &str, text: &str) -> String {
        remove(Path::new(name), text)
    }

    #[test]
    fn environment_files_keep_only_names() {
        let text = "# db\nHOST=localhost\nexport KEY = \"a b\"\nEMPTY=\n";
        let expected = "# db\nHOST=[removed]\nexport KEY =[removed]\nEMPTY=\n";
        assert_eq!(removed(".env", text), expected);
        assert_eq!(removed(".env.local", text), expected);
        assert_eq!(removed(".env.example", text), text);
    }

    #[test]
    fn settings_lose_secrets_but_not_the_rest() {
        assert_eq!(
            removed("a.json", r#"{"db_password": "hunter2!", "port": 1}"#),
            r#"{"db_password": "[removed]", "port": 1}"#
        );
        assert_eq!(
            removed("a.yml", "api_key: abc\nuser: me\n"),
            "api_key: [removed]\nuser: me\n"
        );
        for harmless in [
            "token: ${TOKEN}",
            "secret: null",
            r#""js-tokens": "4.0.0""#,
            "password:\n  length: 8",
        ] {
            assert_eq!(removed("a.yml", harmless), harmless);
        }
    }

    #[test]
    fn source_code_is_left_alone() {
        let code = "let token = next_token();\nlet class = \"sk-loading-indicator-large\";\n";
        assert_eq!(removed("a.rs", code), code);
    }

    #[test]
    fn keys_are_found_anywhere() {
        // Joined here so that no scanner takes them for real ones.
        let github = ["ghp_", &"a1".repeat(18)].concat();
        let model = ["sk-", &"a1".repeat(12)].concat();
        for key in [github, model] {
            assert_eq!(
                removed("a.rs", &format!("f(\"{key}\")")),
                "f(\"[removed]\")"
            );
        }
        assert_eq!(
            removed("a.rs", "postgres://me:hunter2@host/db"),
            "postgres://me:[removed]@host/db"
        );
    }

    #[test]
    fn key_blocks_keep_their_lines() {
        let block = |inside: &str| {
            [
                "-----BEGIN PRIVATE",
                " KEY-----",
                inside,
                "-----END PRIVATE",
                " KEY-----\nafter",
            ]
            .concat()
        };
        let expected = block("[removed]\n\n\n");
        assert_eq!(removed("key.pem", &block("\nabc\ndef\n")), expected);
    }
}
