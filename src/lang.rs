//! The interface in other languages. The English text in the code is the key;
//! each translation is a gettext file in `lang/`. Text a file lacks stays
//! English.
//!
//! `tr("Text")` translates. `trf!("Copied {items}", items = n)` also fills in
//! values. `tn!("Text")` only marks text that is translated later, where it is
//! shown. After changing any, run
//! `cargo test --release update_translations -- --ignored` to bring the files
//! up to date.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

/// Where a correction can be sent.
pub(crate) const HELP_URL: &str = "https://github.com/WizenPainter/shuffle/blob/master/lang/README.md";

pub(crate) struct Language {
    /// Name of its file in `lang/`, and what is saved in the settings.
    pub(crate) code: &'static str,
    /// Its name in the language itself.
    pub(crate) name: &'static str,
    /// Not yet checked by someone who speaks it.
    pub(crate) beta: bool,
    po: &'static str,
}

/// English first; it needs no file.
pub(crate) static LANGUAGES: [Language; 7] = [
    Language { code: "en", name: "English", beta: false, po: "" },
    Language { code: "zh-Hans", name: "简体中文", beta: true, po: include_str!("../lang/zh-Hans.po") },
    Language { code: "es", name: "Español", beta: true, po: include_str!("../lang/es.po") },
    Language { code: "fr", name: "Français", beta: true, po: include_str!("../lang/fr.po") },
    Language { code: "de", name: "Deutsch", beta: true, po: include_str!("../lang/de.po") },
    Language { code: "ja", name: "日本語", beta: true, po: include_str!("../lang/ja.po") },
    Language { code: "pt-BR", name: "Português (Brasil)", beta: true, po: include_str!("../lang/pt-BR.po") },
];

/// Index in `LANGUAGES` of the one shown now.
static CURRENT: AtomicU8 = AtomicU8::new(0);

pub(crate) fn current() -> &'static Language {
    &LANGUAGES[CURRENT.load(Ordering::Relaxed) as usize]
}

/// Show the language with this code, or for `None` (or an unknown one) the
/// Mac's. True if that is a change.
pub(crate) fn set_language(code: Option<&str>) -> bool {
    let ix = code.and_then(|c| LANGUAGES.iter().position(|l| l.code == c)).unwrap_or_else(system_language);
    CURRENT.swap(ix as u8, Ordering::Relaxed) != ix as u8
}

/// The first of the Mac's preferred languages that we have.
fn system_language() -> usize {
    static IX: OnceLock<usize> = OnceLock::new();
    *IX.get_or_init(|| {
        let preferred = objc2_foundation::NSLocale::preferredLanguages();
        preferred.iter().find_map(|l| match_language(&l.to_string())).unwrap_or(0)
    })
}

/// The language for a macOS identifier such as "es-MX", "pt-PT" or "zh-Hans-CN".
pub(crate) fn match_language(id: &str) -> Option<usize> {
    let mut parts = id.split(['-', '_']);
    let base = parts.next()?.to_lowercase();
    // Traditional Chinese readers are better off with their next language.
    if base == "zh" && parts.any(|p| matches!(p, "Hant" | "TW" | "HK" | "MO")) {
        return None;
    }
    LANGUAGES.iter().position(|l| l.code.split('-').next() == Some(base.as_str()))
}

/// `en` in the current language.
pub(crate) fn tr(en: &str) -> &str {
    let ix = CURRENT.load(Ordering::Relaxed) as usize;
    if ix == 0 { en } else { table(ix).get(en).copied().unwrap_or(en) }
}

fn table(ix: usize) -> &'static HashMap<String, &'static str> {
    static TABLES: [OnceLock<HashMap<String, &'static str>>; LANGUAGES.len()] = [const { OnceLock::new() }; LANGUAGES.len()];
    TABLES[ix].get_or_init(|| {
        let done = parse_po(LANGUAGES[ix].po).into_iter().filter(|(id, text)| !id.is_empty() && !text.is_empty());
        done.map(|(id, text)| (id, &*text.leak())).collect()
    })
}

/// The (English, translation) pairs of a gettext file, in order.
pub(crate) fn parse_po(po: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut in_id = false;
    for line in po.lines().map(str::trim) {
        let quoted = if let Some(rest) = line.strip_prefix("msgid ") {
            out.push(Default::default());
            in_id = true;
            rest
        } else if let Some(rest) = line.strip_prefix("msgstr ") {
            in_id = false;
            rest
        } else {
            line
        };
        let text = quoted.trim().strip_prefix('"').and_then(|q| q.strip_suffix('"'));
        if let (Some(text), Some((id, tr))) = (text, out.last_mut()) {
            let into = if in_id { id } else { tr };
            let mut chars = text.chars();
            while let Some(c) = chars.next() {
                into.push(match c {
                    '\\' => match chars.next() {
                        Some('n') => '\n',
                        Some('t') => '\t',
                        Some(c) => c,
                        None => break,
                    },
                    c => c,
                });
            }
        }
    }
    out
}

/// `template` with each `{name}` replaced by its value. One pass, so a value
/// that itself contains "{name}" (a file name may) stays as it is.
pub(crate) fn fill(template: &str, values: &[(&str, String)]) -> String {
    let mut out = String::with_capacity(template.len() + 32);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        rest = &rest[open..];
        let value = rest.find('}').and_then(|end| values.iter().find(|(k, _)| *k == &rest[1..end]).map(|(_, v)| (end, v)));
        match value {
            Some((end, v)) => {
                out.push_str(v);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Translate and fill in values: `trf!("Copied {items}", items = label)`.

macro_rules! trf {
    ($en:literal $(, $name:ident = $value:expr)* $(,)?) => {
        $crate::lang::fill($crate::lang::tr($en), &[$((stringify!($name), $value.to_string())),*])
    };
}

/// Mark text that `tr` translates later (in a constant, or used as an id too).

macro_rules! tn {
    ($en:literal) => {
        $en
    };
}
