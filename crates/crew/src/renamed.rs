//! Paths from before the rename (decision #135) inside the owner's files. Moving `/etc/rack`,
//! `/var/lib/rack` and `/var/lib/rack-update` (or copying `~/.config/rack`) leaves every absolute
//! path the owner wrote into `policy.toml` or that `mode.json` holds pointing at the old place: a
//! workdir under `/var/lib/rack/home` stops being a directory and the policy stops validating. The
//! installers rewrite them, `rack` to `crew` in the renamed directory's name, and nothing else.
//!
//! Only string values change: never a comment, a key or a table header, and inside a value only
//! the renamed directory's name, so every other byte stays (quotes, escapes, spacing, line ends).
//! A path matches on whole names: `/var/lib/rack` and `/var/lib/rack/home`, never `/var/lib/racket`
//! or `/srv/var/lib/rack`. `crew.conf` holds no path (server, token, switches) and
//! `environments.toml` none either (names, host names, machine ids), so neither is rewritten.

use std::path::Path;

use crate::legacy;

/// The old name, which is what changes in a matched path.
const OLD: &str = "rack";
const NEW: &str = "crew";
/// The one-time copy of a rewritten file as it was, beside it.
pub const BACKUP_SUFFIX: &str = ".before-crew";

/// One renamed directory as a path in a file names it: `head` (the path up to it, its last
/// separator included) then `last` (its old name, which starts with `rack`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rename {
    head: String,
    last: &'static str,
    /// Matches only where a path starts: at the start of the value, or after a character no path
    /// name holds (`HOME=/var/lib/rack`, `a:/etc/rack`). An unanchored one matches anywhere, which
    /// only one whose head starts with a separator may be (`/home/me/.config/rack`).
    anchored: bool,
    /// `/` and `\` match each other (Windows paths).
    any_sep: bool,
    /// ASCII letters compare without case (Windows file systems).
    fold: bool,
}

impl Rename {
    fn plain(head: String, last: &'static str) -> Self {
        Self {
            head,
            last,
            anchored: true,
            any_sep: false,
            fold: false,
        }
    }
}

/// The system install's directories (`/var/lib/rack-update`, `/var/lib/rack`, `/etc/rack`); with
/// `stage`, a `--root` prefix, also the same paths under it, since on a staged root the policy's
/// paths are checked as written.
#[must_use]
pub fn system(stage: Option<&Path>) -> Vec<Rename> {
    let dirs = [
        legacy::system::ROOT_UPDATE_DIR,
        legacy::system::STATE_DIR,
        legacy::system::POLICY_DIR,
    ];
    let mut renames = Vec::with_capacity(dirs.len() * 2);
    for dir in dirs {
        let Some((head, last)) = dir.rsplit_once('/') else {
            continue;
        };
        renames.push(Rename::plain(format!("{head}/"), last));
        if let Some(stage) = stage {
            let stage = stage.display().to_string();
            renames.push(Rename::plain(format!("{}{head}/", stage.trim_end_matches('/')), last));
        }
    }
    renames
}

/// The user install's config directory: any `/.config/rack` (`~/.config/rack` too), any
/// `\AppData\Roaming\rack`, and `old`, the old directory beside this install's, wherever it is.
#[must_use]
pub fn user(old: Option<&Path>) -> Vec<Rename> {
    let mut renames = vec![
        Rename {
            head: "/.config/".to_owned(),
            last: legacy::CONFIG_DIR,
            anchored: false,
            any_sep: false,
            fold: false,
        },
        Rename {
            head: r"\AppData\Roaming\".to_owned(),
            last: legacy::CONFIG_DIR,
            anchored: false,
            any_sep: true,
            fold: true,
        },
    ];
    if let Some(parent) = old
        .filter(|o| o.file_name().is_some_and(|n| n == legacy::CONFIG_DIR))
        .and_then(Path::parent)
    {
        let mut head = parent.display().to_string();
        if !head.ends_with(['/', '\\']) {
            head.push(std::path::MAIN_SEPARATOR);
        }
        renames.push(Rename {
            head,
            last: legacy::CONFIG_DIR,
            anchored: true,
            any_sep: crate::platform::WINDOWS_PATHS,
            fold: crate::platform::WINDOWS_PATHS || crate::platform::FOLDS_CASE,
        });
    }
    renames
}

/// A text with its paths rewritten, and how many.
#[derive(Debug, PartialEq, Eq)]
pub struct Rewritten {
    pub text: String,
    pub count: usize,
}

/// One character of a string value as written, and what it stands for: `None` for an escape that
/// is no path character (`\n`, `\u0041`...), which never matches.
struct Unit {
    start: usize,
    end: usize,
    ch: Option<char>,
}

fn units(raw: &str, escapes: bool) -> Vec<Unit> {
    let mut out = Vec::with_capacity(raw.len());
    let mut chars = raw.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if escapes && c == '\\' {
            let (end, ch) = match chars.peek().copied() {
                Some((at, n)) => {
                    chars.next();
                    // `\/` is JSON's; TOML has no such escape, so it never appears there.
                    let ch = match n {
                        '\\' => Some('\\'),
                        '/' => Some('/'),
                        _ => None,
                    };
                    (at + n.len_utf8(), ch)
                }
                None => (start + 1, None),
            };
            out.push(Unit { start, end, ch });
        } else {
            out.push(Unit {
                start,
                end: start + c.len_utf8(),
                ch: Some(c),
            });
        }
    }
    out
}

fn name_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '.' | '_' | '-')
}

fn is_sep(c: char) -> bool {
    c == '/' || c == '\\'
}

fn same(want: char, got: char, r: &Rename) -> bool {
    (r.any_sep && is_sep(want) && is_sep(got)) || want == got || (r.fold && want.eq_ignore_ascii_case(&got))
}

/// Where `r` matches at unit `i`: the index of the unit where `last` starts, and the units it took.
fn match_at(u: &[Unit], i: usize, r: &Rename) -> Option<(usize, usize)> {
    if r.anchored && i > 0 && u[i - 1].ch.is_some_and(|c| name_char(c) || is_sep(c) || c == '~') {
        return None;
    }
    let mut j = i;
    for want in r.head.chars() {
        if !same(want, u.get(j)?.ch?, r) {
            return None;
        }
        j += 1;
    }
    let last_at = j;
    for want in r.last.chars() {
        let got = u.get(j)?.ch?;
        if !(want == got || (r.fold && want.eq_ignore_ascii_case(&got))) {
            return None;
        }
        j += 1;
    }
    // A whole name: `/var/lib/rack` and `/var/lib/rack/home`, never `/var/lib/racket`.
    if u.get(j).and_then(|n| n.ch).is_some_and(name_char) {
        return None;
    }
    Some((last_at, j - i))
}

/// The raw text of one string value (`escapes` for a basic TOML or a JSON string), rewritten.
fn rewrite_raw(raw: &str, escapes: bool, renames: &[Rename]) -> Option<(String, usize)> {
    let u = units(raw, escapes);
    let (mut out, mut copied, mut count, mut i) = (String::new(), 0, 0, 0);
    while i < u.len() {
        match renames.iter().find_map(|r| match_at(&u, i, r)) {
            Some((last_at, took)) => {
                // `last` starts with the old name in plain letters: one unit each.
                let (from, to) = (u[last_at].start, u[last_at + OLD.len() - 1].end);
                out.push_str(&raw[copied..from]);
                out.push_str(NEW);
                copied = to;
                count += 1;
                i += took;
            }
            None => i += 1,
        }
    }
    (count > 0).then(|| {
        out.push_str(&raw[copied..]);
        (out, count)
    })
}

/// A plain string (a path as a program holds it, no escapes), rewritten; `None` when nothing in
/// it is from before the rename.
#[must_use]
pub fn value(text: &str, renames: &[Rename]) -> Option<String> {
    rewrite_raw(text, false, renames).map(|(t, _)| t)
}

/// The folder the daemon's record of trusted instructions (`layout::CHILD_TRUST_FILE`) names, when
/// that folder is from before the rename. Read only: the record is never rewritten, since pinning
/// the instruction files is the owner's act (and in a system install the worker's, never root's).
#[must_use]
pub fn stale_trust(record: &Path, renames: &[Rename]) -> Option<String> {
    if !std::fs::symlink_metadata(record).ok()?.is_file() {
        return None;
    }
    let doc: serde_json::Value = serde_json::from_slice(&std::fs::read(record).ok()?).ok()?;
    let workdir = doc.get("workdir")?.as_str()?;
    value(workdir, renames).map(|_| workdir.to_owned())
}

/// What the owner must do about such a record: `command` pins the instructions again.
#[must_use]
pub fn trust_todo(workdir: &str, renames: &[Rename], command: &str) -> String {
    let now = value(workdir, renames).unwrap_or_else(|| workdir.to_owned());
    format!(
        "the daemon's claude child stays held (instructions_changed): the instruction files were trusted for \
         {workdir}, the worker folder is now {now}; read them, then run {command} (crew never re-pins them for you)"
    )
}

/// `text` as a file of that name holds it: JSON for `.json`, else TOML.
#[must_use]
pub fn file_text(path: &Path, text: &str, renames: &[Rename]) -> Rewritten {
    if path.extension().is_some_and(|e| e == "json") {
        json(text, renames)
    } else {
        toml(text, renames)
    }
}

/// Collects the rewritten string bodies into the text.
struct Out<'a> {
    text: &'a str,
    out: String,
    copied: usize,
    count: usize,
}

impl<'a> Out<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            out: String::new(),
            copied: 0,
            count: 0,
        }
    }

    fn body(&mut self, start: usize, end: usize, escapes: bool, renames: &[Rename]) {
        if let Some((new, n)) = rewrite_raw(&self.text[start..end], escapes, renames) {
            self.out.push_str(&self.text[self.copied..start]);
            self.out.push_str(&new);
            self.copied = end;
            self.count += n;
        }
    }

    fn finish(mut self) -> Rewritten {
        if self.count == 0 {
            return Rewritten {
                text: self.text.to_owned(),
                count: 0,
            };
        }
        self.out.push_str(&self.text[self.copied..]);
        Rewritten {
            text: self.out,
            count: self.count,
        }
    }
}

/// The byte after an escape that starts at `at` (a `\`), whatever character it escapes.
fn after_escape(text: &str, at: usize) -> usize {
    let next = text.get(at + 1..).and_then(|t| t.chars().next());
    at + 1 + next.map_or(0, char::len_utf8)
}

/// Where a string opened at `open` (its first quote) ends: the end of its body and of its closing
/// quotes. An unterminated one ends at the end of the line (single-line) or of the text.
fn string_end(text: &str, open: usize, quote: u8, triple: bool) -> (usize, usize, usize) {
    let b = text.as_bytes();
    let body = open + if triple { 3 } else { 1 };
    let mut j = body;
    while j < b.len() {
        if quote == b'"' && b[j] == b'\\' {
            j = after_escape(text, j);
            continue;
        }
        if triple {
            if b[j] == quote && b.get(j + 1) == Some(&quote) && b.get(j + 2) == Some(&quote) {
                // Up to two more quotes right before the closing three belong to the body.
                let mut run = 3;
                while b.get(j + run) == Some(&quote) {
                    run += 1;
                }
                return (body, j + run - 3, j + run);
            }
        } else if b[j] == quote {
            return (body, j, j + 1);
        } else if b[j] == b'\n' {
            return (body, j, j);
        }
        j += 1;
    }
    (body, b.len(), b.len())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ctx {
    /// The start of a top-level line: a key, or a table header.
    Key,
    /// After `=` on a top-level line, until the line ends.
    Value,
    /// `[table]` or `[[array]]`, until the line ends.
    Header,
    Array,
    InlineKey,
    InlineValue,
}

/// The string values of a TOML text rewritten: basic `"..."` and literal `'...'` strings, their
/// multi-line forms, in arrays and inline tables at any depth; keys, headers and comments as they
/// are. A text TOML would refuse is still scanned the same way, and nothing in it is dropped.
#[must_use]
pub fn toml(text: &str, renames: &[Rename]) -> Rewritten {
    let b = text.as_bytes();
    let mut out = Out::new(text);
    let mut stack = vec![Ctx::Key];
    let mut i = 0;
    while i < b.len() {
        let top = stack.last().copied().unwrap_or(Ctx::Key);
        let in_value = matches!(top, Ctx::Value | Ctx::Array | Ctx::InlineValue);
        match b[i] {
            b'#' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            q @ (b'"' | b'\'') => {
                let triple = b.get(i + 1) == Some(&q) && b.get(i + 2) == Some(&q);
                let (body, end, close) = string_end(text, i, q, triple);
                if in_value {
                    out.body(body, end, q == b'"', renames);
                }
                i = close.max(i + 1);
                continue;
            }
            b'=' => set(&mut stack, top, Ctx::Key, Ctx::Value),
            b'[' if top == Ctx::Key => set(&mut stack, top, Ctx::Key, Ctx::Header),
            b'[' if in_value => stack.push(Ctx::Array),
            b']' if top == Ctx::Array => {
                stack.pop();
            }
            b'{' if in_value => stack.push(Ctx::InlineKey),
            b'}' if matches!(top, Ctx::InlineKey | Ctx::InlineValue) => {
                stack.pop();
            }
            b',' => set(&mut stack, top, Ctx::InlineValue, Ctx::InlineKey),
            b'\n' if matches!(top, Ctx::Value | Ctx::Header) => {
                stack.clear();
                stack.push(Ctx::Key);
            }
            _ => {}
        }
        if top == Ctx::InlineKey && b[i] == b'=' {
            set(&mut stack, top, Ctx::InlineKey, Ctx::InlineValue);
        }
        i += 1;
    }
    out.finish()
}

/// Replaces the top of `stack` with `to` when it is `from`.
fn set(stack: &mut [Ctx], top: Ctx, from: Ctx, to: Ctx) {
    if top == from
        && let Some(last) = stack.last_mut()
    {
        *last = to;
    }
}

/// The string values of a JSON text rewritten; a string followed by `:` is a key and stays.
#[must_use]
pub fn json(text: &str, renames: &[Rename]) -> Rewritten {
    let b = text.as_bytes();
    let mut out = Out::new(text);
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'"' {
            i += 1;
            continue;
        }
        let (body, end, close) = string_end(text, i, b'"', false);
        let next = b[close..].iter().find(|c| !c.is_ascii_whitespace());
        if next != Some(&b':') {
            out.body(body, end, true, renames);
        }
        i = close.max(i + 1);
    }
    out.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sys(text: &str) -> Rewritten {
        toml(text, &system(None))
    }

    #[test]
    fn only_values_change_and_every_other_byte_stays() {
        let text = "# the old /var/lib/rack/home/work, kept in comments\n\
                    version = 1\n\
                    [worker]\n\
                    workdir = '/var/lib/rack/home/work'   # was /var/lib/rack\n\
                    [profiles.\"/etc/rack\"]\n\
                    \"/var/lib/rack\" = \"key, not a value\"\n\
                    write = [\n  \"/var/lib/rack/home\", # a comment /etc/rack\n  '/var/lib/racket',\n  \"/srv/var/lib/rack\",\n]\n\
                    allow_run = [ { cmd = \"/etc/rack/run.sh\", args = [\"--dir=/var/lib/rack-update\", 'HOME=/var/lib/rack'] } ]\n\
                    note = \"\"\"\nmany\n/etc/rack\nlines\"\"\"\n\
                    lit = '''\n/var/lib/rack/x'''\n";
        let got = sys(text);
        assert_eq!(got.count, 7, "{}", got.text);
        let want = text
            .replace(
                "workdir = '/var/lib/rack/home/work'",
                "workdir = '/var/lib/crew/home/work'",
            )
            .replace("\"/var/lib/rack/home\", #", "\"/var/lib/crew/home\", #")
            .replace("\"/etc/rack/run.sh\"", "\"/etc/crew/run.sh\"")
            .replace("--dir=/var/lib/rack-update", "--dir=/var/lib/crew-update")
            .replace("'HOME=/var/lib/rack'", "'HOME=/var/lib/crew'")
            .replace("many\n/etc/rack\n", "many\n/etc/crew\n")
            .replace("'''\n/var/lib/rack/x'''", "'''\n/var/lib/crew/x'''");
        assert_eq!(got.text, want);
        for kept in [
            "# the old /var/lib/rack/home/work",
            "# was /var/lib/rack\n",
            "[profiles.\"/etc/rack\"]",
            "\"/var/lib/rack\" = \"key",
            "# a comment /etc/rack",
            "'/var/lib/racket'",
            "\"/srv/var/lib/rack\"",
        ] {
            assert!(got.text.contains(kept), "{kept}: {}", got.text);
        }
        assert_eq!(sys(&got.text).count, 0, "a second pass changes nothing");
    }

    #[test]
    fn a_path_matches_only_as_whole_names() {
        for (raw, want) in [
            ("/var/lib/rack", Some("/var/lib/crew")),
            ("/var/lib/rack/", Some("/var/lib/crew/")),
            ("/var/lib/rack-update/x", Some("/var/lib/crew-update/x")),
            ("/etc/rack:/var/lib/rack", Some("/etc/crew:/var/lib/crew")),
            ("/var/lib/racket", None),
            ("/var/lib/rack.bak", None),
            ("/var/lib/rack_old", None),
            ("/srv/var/lib/rack", None),
            ("x/etc/rack", None),
            ("~/etc/rack", None),
            ("/etc/racks", None),
            ("/var/lib/Rack", None),
        ] {
            assert_eq!(value(raw, &system(None)).as_deref(), want, "{raw}");
        }
    }

    #[test]
    fn escapes_are_kept_and_never_match() {
        let text = "a = \"/var/lib/rack\\n\\\"/etc/rack\\\"\"\nb = \"\\u002Fetc/rack\"\n";
        let got = sys(text);
        assert_eq!(got.count, 2, "{}", got.text);
        assert_eq!(
            got.text,
            "a = \"/var/lib/crew\\n\\\"/etc/crew\\\"\"\nb = \"\\u002Fetc/rack\"\n"
        );
    }

    #[test]
    fn a_staged_root_also_rewrites_its_own_paths() {
        let stage = Path::new("/tmp/stage/root");
        let r = system(Some(stage));
        assert_eq!(
            value("/tmp/stage/root/var/lib/rack/home/work", &r).as_deref(),
            Some("/tmp/stage/root/var/lib/crew/home/work")
        );
        assert_eq!(value("/var/lib/rack/home", &r).as_deref(), Some("/var/lib/crew/home"));
        assert_eq!(value("/tmp/stage/rootx/var/lib/rack", &r), None);
    }

    #[test]
    fn user_paths_unix_and_windows() {
        let r = user(Some(Path::new("/srv/cfg/rack")));
        let text = "workdir = \"/home/me/work\"\n\
                    read = [\"/home/me/.config/rack/spool\", '~/.config/rack', \"/srv/cfg/rack/x\", \"/srv/cfg/racket\"]\n\
                    win = ['C:\\Users\\me\\AppData\\Roaming\\rack\\spool', \"C:\\\\Users\\\\me\\\\appdata\\\\roaming\\\\rack\", \"C:/Users/me/AppData/Roaming/rack\"]\n\
                    other = \"/home/me/.config/rackety\"\n";
        let got = toml(text, &r);
        assert_eq!(got.count, 6, "{}", got.text);
        assert!(got.text.contains("\"/home/me/.config/crew/spool\""), "{}", got.text);
        assert!(got.text.contains("'~/.config/crew'"), "{}", got.text);
        assert!(got.text.contains("\"/srv/cfg/crew/x\""), "{}", got.text);
        assert!(got.text.contains("\"/srv/cfg/racket\""), "{}", got.text);
        assert!(
            got.text.contains(r"'C:\Users\me\AppData\Roaming\crew\spool'"),
            "{}",
            got.text
        );
        assert!(
            got.text.contains(r#""C:\\Users\\me\\appdata\\roaming\\crew""#),
            "{}",
            got.text
        );
        assert!(
            got.text.contains("\"C:/Users/me/AppData/Roaming/crew\""),
            "{}",
            got.text
        );
        assert!(got.text.contains("rackety"), "{}", got.text);
    }

    #[test]
    fn json_values_change_and_keys_stay() {
        let text = "{\n  \"mode\": \"auto\",\n  \"/var/lib/rack\": 1,\n  \"limits\": [\n    {\"kind\": \"fs-write\", \"values\": [\"/var/lib/rack/home\", \"\\/etc\\/rack\"]}\n  ]\n}\n";
        let got = json(text, &system(None));
        assert_eq!(got.count, 2, "{}", got.text);
        assert_eq!(
            got.text,
            text.replace("\"/var/lib/rack/home\"", "\"/var/lib/crew/home\"")
                .replace("\\/etc\\/rack", "\\/etc\\/crew")
        );
        assert!(file_text(Path::new("mode.json"), text, &system(None)).count == 2);
    }

    #[test]
    fn broken_text_is_scanned_without_loss() {
        for text in [
            "a = \"/etc/rack",
            "a = '''/etc/rack",
            "a = \"\\",
            "a = \"é\\é/etc/rack\"",
            "[[x]]\nb = { c = [ \"/etc/rack\" ",
            "\"",
            "",
        ] {
            let got = sys(text);
            assert_eq!(got.text.replace("/etc/crew", "/etc/rack"), text, "{text}");
        }
    }
}
