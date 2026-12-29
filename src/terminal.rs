//! The terminal bar's text handling: finding the word being completed, and
//! putting file names into a shell command so they stay plain names.

use crate::*;

/// The word at the end of a command line, as the shell would read it.
struct LastWord {
    /// Byte offset where the word starts in the input.
    start: usize,
    /// Its text with quotes and backslashes resolved.
    value: String,
    /// It starts with an unquoted `~`.
    tilde: bool,
    /// It holds `$…` or a backquote, which only the shell can expand.
    expands: bool,
    /// An unquoted backquote before it is still open. The shell reads what is
    /// inside twice, so a name escaped once isn't safe there.
    in_backquotes: bool,
}

fn last_word(input: &str) -> LastWord {
    let word_at = |start, in_backquotes| LastWord { start, value: String::new(), tilde: false, expands: false, in_backquotes };
    let mut w = word_at(0, false);
    let mut quote: Option<char> = None;
    let mut chars = input.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match quote {
            Some('\'') if c != '\'' => w.value.push(c),
            Some(q) if c == q => quote = None,
            Some(_) if c == '\\' => match chars.next_if(|(_, n)| matches!(n, '"' | '\\' | '$' | '`')) {
                Some((_, n)) => w.value.push(n),
                None => w.value.push(c),
            },
            Some(_) => {
                w.in_backquotes ^= c == '`';
                w.expands |= matches!(c, '$' | '`');
                w.value.push(c);
            }
            None => match c {
                '\'' | '"' => quote = Some(c),
                '\\' => w.value.extend(chars.next().map(|(_, n)| n)),
                ' ' | '\t' | ';' | '|' | '&' | '(' | ')' | '<' | '>' => {
                    w = word_at(i + c.len_utf8(), w.in_backquotes);
                }
                _ => {
                    w.in_backquotes ^= c == '`';
                    w.tilde |= c == '~' && i == w.start;
                    w.expands |= matches!(c, '$' | '`');
                    w.value.push(c);
                }
            },
        }
    }
    w
}

/// `text` with everything the shell could act on escaped by a backslash.
/// (Control characters can't be: names holding one are never completed.)
pub(crate) fn shell_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if !(c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | ',' | ':' | '@' | '%')) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A command as typed, without the space around it. A trailing `\ ` is part of
/// a name and stays.
pub(crate) fn trim_command(input: &str) -> &str {
    let start = input.trim_start();
    let end = start.trim_end();
    let backslashes = end.len() - end.trim_end_matches('\\').len();
    if backslashes % 2 == 1 {
        let next = start[end.len()..].chars().next().map_or(0, char::len_utf8);
        return &start[..end.len() + next];
    }
    end
}

/// The folder `cd arg` means: with quotes and backslashes read as the shell
/// would, else exactly as typed (so `cd Old Documents` works unquoted too).
pub(crate) fn term_cd_target(cwd: &Path, arg: &str) -> PathBuf {
    let word = last_word(arg);
    if word.start == 0 && !word.value.is_empty() {
        let dir = normalize_path(&word_dir(cwd, &word.value, word.tilde));
        if dir.is_dir() {
            return dir;
        }
    }
    resolve_dir(cwd, arg)
}

/// `text` as a folder below `cwd`; `~` is the home folder only when `tilde`.
fn word_dir(cwd: &Path, text: &str, tilde: bool) -> PathBuf {
    if text.starts_with('~') && !tilde {
        return cwd.join(text);
    }
    // `resolve_dir` trims, but a space at the end can be part of the name.
    match text.strip_prefix("~/") {
        Some(rest) => home_dir().join(rest),
        None if text == "~" => home_dir(),
        None => cwd.join(text),
    }
}

/// What Tab does to a command line.
pub(crate) struct Completion {
    /// The new command line, if anything could be filled in.
    pub(crate) input: Option<String>,
    /// The candidates to list when there are several.
    pub(crate) options: Vec<String>,
}

/// Complete the last word of `input` against the folder it points into (and
/// common commands when it's the first word). `None`: nothing matches.
pub(crate) fn complete_command(input: &str, cwd: &Path) -> Option<Completion> {
    let word = last_word(input);
    if word.expands || word.in_backquotes {
        return None;
    }
    let is_command = input[..word.start].trim().is_empty();
    let (base, partial) = match word.value.rfind('/') {
        Some(i) => (&word.value[..=i], &word.value[i + 1..]),
        None => ("", word.value.as_str()),
    };
    let dir = if base.is_empty() { cwd.to_path_buf() } else { word_dir(cwd, base, word.tilde) };
    let wanted = partial.to_lowercase();
    let mut cands: Vec<(String, bool)> = list_dir_names(&dir)
        .into_iter()
        .filter(|(n, _)| n.to_lowercase().starts_with(&wanted) && !n.chars().any(char::is_control))
        .collect();
    if is_command && base.is_empty() {
        for c in ["cd", "ls", "clear", "mkdir", "rm", "cp", "mv", "open", "cat", "grep", "git"] {
            if c.starts_with(partial) {
                cands.push((c.to_string(), false));
            }
        }
    }
    let line = |name: &str, suffix: &str| {
        let text = format!("{base}{name}");
        let text = match text.strip_prefix('~') {
            Some(rest) if word.tilde => format!("~{}", shell_escape(rest)),
            _ if text.starts_with('-') => format!("./{}", shell_escape(&text)), // a name, not an option
            _ => shell_escape(&text),
        };
        format!("{}{text}{suffix}", &input[..word.start])
    };
    match cands.as_slice() {
        [] => None,
        [(name, is_dir)] => Some(Completion {
            input: Some(line(name, if *is_dir { "/" } else { "" })),
            options: Vec::new(),
        }),
        _ => {
            let common = longest_common_prefix(cands.iter().map(|(n, _)| n.as_str()));
            Some(Completion {
                input: (common.len() > partial.len()).then(|| line(&common, "")),
                options: cands.iter().take(40).map(|(n, _)| n.clone()).collect(),
            })
        }
    }
}
