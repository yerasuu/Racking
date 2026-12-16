//! The user install's shell startup files after the rename (decision #135): an owner who set
//! `export RACK_CONFIG="$HOME/.config/rack/rack.conf"` in `~/.bashrc` gets `crew: RACK_CONFIG is
//! deprecated` on every command, and loses the setting when the old names stop being read. `crew
//! install --user` (its own step: `--dry-run` shows it, `--verify` reports it) and `crew guide
//! --refresh` (after `crew update`, at every daemon start) rename the old variables there.
//!
//! What is rewritten: in `~/.bashrc`, `~/.bash_profile`, `~/.profile`, `~/.zshrc`, `~/.zshenv`,
//! `~/.config/fish/config.fish` and `~/.config/fish/conf.d/*.fish`, only a line that is exactly
//! `export RACK_X=VALUE` or `RACK_X=VALUE` (fish: `set -gx RACK_X VALUE`, `set -x`, `set -xg`),
//! at the top level of the file, where `RACK_X` is one of `crew::legacy::VARS`. The name becomes its
//! `CREW_*` one; a `RACK_CONFIG` whose value is the old config file (`$HOME`, `${HOME}`, `~` or
//! the home's own path, then `/.config/rack/rack.conf`, quoted or not) gets the new one
//! (`/.config/crew/crew.conf`), but only once that file is there to read; every other value stays
//! byte for byte, and so does every other line (line ends, a missing last newline). Any other line
//! that names an old variable (inside a block, a function, a quoted string or a here-document, a
//! continued line, `unset`, `env RACK_X=...`, a command substitution, a value that names another
//! old variable) is never edited: it is reported by file and line number. Values are never
//! printed, since they may hold a token.
//!
//! How: only a regular file of this user with one link, at most 1 MiB of UTF-8 (a link, a larger
//! file or another user's is reported when it names an old variable, and left alone), kept as it
//! was once beside it (`FILE.before-crew`, never overwritten), and written through a temporary file
//! in the same directory with its mode and group, synced and renamed over it.

use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crew::client::{CrewError, Result};
use crew::layout::{CREW_CONF, Install, Layout};
use crew::{legacy, platform};

use super::files;

/// The suffix of the one-time copy of a file as it was.
pub(crate) const BACKUP_SUFFIX: &str = crew::renamed::BACKUP_SUFFIX;
/// Larger startup files are left alone.
const MAX_LEN: u64 = 1 << 20;
/// The POSIX shells' startup files, under the home directory.
const POSIX_FILES: [&str; 5] = [".bashrc", ".bash_profile", ".profile", ".zshrc", ".zshenv"];

/// Which language a startup file is written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shell {
    Posix,
    Fish,
}

impl Shell {
    fn of(path: &Path) -> Self {
        if path.extension().is_some_and(|e| e == "fish") {
            Self::Fish
        } else {
            Self::Posix
        }
    }
}

/// The fish configuration directory under the home directory.
fn fish_dir(home: &Path) -> PathBuf {
    home.join(".config").join("fish")
}

/// The startup files to look at, in a stable order; those that do not exist are among them.
pub(crate) fn candidates(home: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = POSIX_FILES.iter().map(|name| home.join(name)).collect();
    let fish = fish_dir(home);
    files.push(fish.join("config.fish"));
    let mut conf_d: Vec<PathBuf> = fs::read_dir(fish.join("conf.d"))
        .map(|dir| {
            dir.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|e| e == "fish"))
                .collect()
        })
        .unwrap_or_default();
    conf_d.sort();
    files.extend(conf_d);
    files
}

/// The new config file a `RACK_CONFIG` naming the old one is pointed at.
fn new_conf(home: &Path) -> PathBuf {
    home.join(".config").join("crew").join(CREW_CONF)
}

fn readable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file()) && File::open(path).is_ok()
}

/// What one line that names an old variable is.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    /// Rewritten.
    Renamed,
    /// Left for the owner to change.
    ByHand,
    /// A `RACK_CONFIG` naming the old file, whose new one is not there yet.
    NoNewConf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Finding {
    /// From 1.
    line: usize,
    var: &'static str,
    kind: Kind,
}

/// A file's text with its recognised lines rewritten, and what every line naming an old variable
/// is.
#[derive(Debug, PartialEq, Eq)]
struct Planned {
    text: String,
    findings: Vec<Finding>,
}

impl Planned {
    fn renamed(&self) -> usize {
        self.findings.iter().filter(|f| f.kind == Kind::Renamed).count()
    }
}

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// The old variables `bytes` names as whole words, in the order of `legacy::VARS`.
fn named(bytes: &[u8]) -> Vec<&'static str> {
    legacy::VARS
        .iter()
        .copied()
        .filter(|var| {
            let v = var.as_bytes();
            bytes.windows(v.len()).enumerate().any(|(at, w)| {
                w == v
                    && (at == 0 || !is_name_byte(bytes[at - 1]))
                    && bytes.get(at + v.len()).is_none_or(|&b| !is_name_byte(b))
            })
        })
        .collect()
}

/// What the lines before a line leave open, so that a line inside a block, a string, a
/// here-document or a continued command is never taken for a top-level assignment. A guess on the
/// careful side: whatever it cannot place keeps a line from being rewritten, never the reverse.
#[derive(Default)]
struct Context {
    depth: usize,
    quote: Option<char>,
    heredoc: Option<(String, bool)>,
    continued: bool,
}

impl Context {
    fn top_level(&self) -> bool {
        self.depth == 0 && self.quote.is_none() && self.heredoc.is_none() && !self.continued
    }

    /// Moves past `line` (its content, without the line end).
    fn advance(&mut self, line: &str, shell: Shell) {
        if let Some((word, strip_tabs)) = &self.heredoc {
            let end = if *strip_tabs {
                line.trim_start_matches('\t')
            } else {
                line
            };
            if end == word {
                self.heredoc = None;
            }
            return;
        }
        let bytes = line.as_bytes();
        // The line with every quoted byte as `x` and the comment cut off: what the shell parses.
        let mut code = Vec::with_capacity(bytes.len());
        let mut quote = self.quote;
        let mut continued = false;
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            match quote {
                Some('\'') => {
                    // Fish's single quotes take `\'` and `\\`.
                    if shell == Shell::Fish && b == b'\\' && i + 1 < bytes.len() {
                        code.extend(*b"xx");
                        i += 2;
                        continue;
                    }
                    if b == b'\'' {
                        quote = None;
                    }
                    code.push(b'x');
                }
                Some(_) => {
                    if b == b'\\' && i + 1 < bytes.len() {
                        code.extend(*b"xx");
                        i += 2;
                        continue;
                    }
                    if b == b'"' {
                        quote = None;
                    }
                    code.push(b'x');
                }
                None => match b {
                    b'\\' if i + 1 == bytes.len() => {
                        continued = true;
                        code.push(b' ');
                    }
                    b'\\' => {
                        code.extend(*b"xx");
                        i += 2;
                        continue;
                    }
                    b'\'' | b'"' => {
                        quote = Some(char::from(b));
                        code.push(b'x');
                    }
                    b'#' if code
                        .last()
                        .is_none_or(|c: &u8| c.is_ascii_whitespace() || b";&|(".contains(c)) =>
                    {
                        break;
                    }
                    _ => code.push(b),
                },
            }
            i += 1;
        }
        // A line end inside a string ends nothing; the shell continues the string.
        self.quote = quote;
        self.continued = continued;
        let code = String::from_utf8_lossy(&code).into_owned();
        if shell == Shell::Posix
            && let Some(heredoc) = heredoc_at(line, &code)
        {
            self.heredoc = Some(heredoc);
        }
        let mut prev = "";
        for token in code.split(|c: char| c.is_whitespace() || ";&|()".contains(c)) {
            if token.is_empty() {
                continue;
            }
            // Fish's `else if` goes on the block its `if` opened.
            let else_if = shell == Shell::Fish && prev == "else" && token == "if";
            prev = token;
            if else_if {
                continue;
            }
            let delta: isize = match (shell, token) {
                (Shell::Posix, "if" | "case" | "do" | "{")
                | (Shell::Fish, "if" | "function" | "for" | "while" | "switch" | "begin") => 1,
                (Shell::Posix, "fi" | "esac" | "done" | "}") | (Shell::Fish, "end") => -1,
                _ => 0,
            };
            self.depth = self.depth.saturating_add_signed(delta);
        }
    }
}

/// The here-document a line opens (`<<WORD`, `<<-'WORD'`...): its end word and whether tabs
/// before it are stripped. `code` is `line` with quoted bytes masked, the same length.
fn heredoc_at(line: &str, code: &str) -> Option<(String, bool)> {
    let at = code.find("<<")?;
    if code[at + 2..].starts_with('<') {
        return None;
    }
    let mut rest = &line[at + 2..];
    let strip_tabs = rest.starts_with('-');
    if strip_tabs {
        rest = &rest[1..];
    }
    let rest = rest.trim_start().trim_start_matches(['\'', '"', '\\']);
    let word: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    (!word.is_empty()).then_some((word, strip_tabs))
}

/// The byte length of the value at the start of `s`: one quoted string or one bare word, with no
/// command substitution, escape or anything a shell would expand into more than one word.
fn value_len(s: &str, shell: Shell) -> Option<usize> {
    let bad = |inner: &str| inner.contains("$(") || inner.contains('`') || inner.contains('\\');
    match s.chars().next() {
        Some(q @ ('\'' | '"')) => {
            let end = s[1..].find(q)? + 1;
            (!bad(&s[1..end])).then_some(end + 1)
        }
        _ => {
            let end = s.find(char::is_whitespace).unwrap_or(s.len());
            let word = &s[..end];
            // Fish expands braces and wildcards in a bare word, into more than one word.
            let ok = !bad(word)
                && !word.contains(['\'', '"', ';', '&', '|', '<', '>', '(', ')'])
                && (shell == Shell::Posix || (!word.is_empty() && !word.contains(['{', '}', '*', '?'])));
            ok.then_some(end)
        }
    }
}

/// Whether what follows a value ends the command: nothing, or blanks and a comment.
fn tail_ok(tail: &str) -> bool {
    let trimmed = tail.trim_start();
    trimmed.is_empty() || (trimmed.len() < tail.len() && trimmed.starts_with('#'))
}

/// An assignment the migration rewrites: the byte ranges of its name and value in the line.
struct Assignment {
    var: &'static str,
    name: (usize, usize),
    value: (usize, usize),
}

fn skip_blanks(s: &str, at: usize) -> Option<usize> {
    let n = s[at..].len() - s[at..].trim_start_matches([' ', '\t']).len();
    (n > 0).then_some(at + n)
}

/// The line as one of the shapes the migration rewrites, or `None`.
fn assignment(line: &str, shell: Shell) -> Option<Assignment> {
    let var_at = |at: usize, end: usize| legacy::VARS.iter().copied().find(|v| *v == &line[at..end]);
    let name_end = |at: usize| at + line[at..].bytes().take_while(|b| is_name_byte(*b)).count();
    let (name, value_at) = match shell {
        Shell::Posix => {
            let start = match line.strip_prefix("export") {
                Some(_) => skip_blanks(line, "export".len())?,
                None => 0,
            };
            let end = name_end(start);
            if !line[end..].starts_with('=') {
                return None;
            }
            ((start, end), end + 1)
        }
        Shell::Fish => {
            line.strip_prefix("set")?;
            let flag_at = skip_blanks(line, "set".len())?;
            let flag_end = flag_at + line[flag_at..].find([' ', '\t'])?;
            if !matches!(&line[flag_at..flag_end], "-gx" | "-xg" | "-x") {
                return None;
            }
            let start = skip_blanks(line, flag_end)?;
            let end = name_end(start);
            ((start, end), skip_blanks(line, end)?)
        }
    };
    let var = var_at(name.0, name.1)?;
    let len = value_len(&line[value_at..], shell)?;
    let value = (value_at, value_at + len);
    if !tail_ok(&line[value.1..]) || !named(&line.as_bytes()[value.0..value.1]).is_empty() {
        return None;
    }
    Some(Assignment { var, name, value })
}

/// The value with the old config file's path replaced by the new one, when it is that path.
fn conf_value(value: &str, home: &Path) -> Option<String> {
    let quoted = value.len() >= 2 && (value.starts_with('\'') || value.starts_with('"'));
    let (open, inner, close) = if quoted {
        (&value[..1], &value[1..value.len() - 1], &value[value.len() - 1..])
    } else {
        ("", value, "")
    };
    let old = format!("/.config/{}/{}", legacy::CONFIG_DIR, legacy::CONF);
    let new = format!("/.config/crew/{CREW_CONF}");
    let home = home.to_str()?;
    ["$HOME", "${HOME}", "~", home]
        .into_iter()
        .find(|prefix| inner.strip_prefix(prefix) == Some(old.as_str()))
        .map(|prefix| format!("{open}{prefix}{new}{close}"))
}

/// Plans the rewrite of a startup file's text. `conf_ok` says whether the new config file is there.
fn plan_text(text: &str, shell: Shell, home: &Path, conf_ok: &mut dyn FnMut() -> bool) -> Planned {
    let mut out = String::with_capacity(text.len() + 64);
    let mut findings = Vec::new();
    let mut ctx = Context::default();
    for (n, raw) in text.split_inclusive('\n').enumerate() {
        let body = raw.strip_suffix('\n').unwrap_or(raw);
        let content = body.strip_suffix('\r').unwrap_or(body);
        let ending = &raw[content.len()..];
        let vars = named(content.as_bytes());
        let top = ctx.top_level();
        let comment = ctx.quote.is_none() && ctx.heredoc.is_none() && content.trim_start().starts_with('#');
        ctx.advance(content, shell);
        if vars.is_empty() || comment {
            out.push_str(raw);
            continue;
        }
        let line = n + 1;
        let found = top.then(|| assignment(content, shell)).flatten();
        let Some(a) = found.filter(|a| vars == [a.var]) else {
            findings.extend(vars.into_iter().map(|var| Finding {
                line,
                var,
                kind: Kind::ByHand,
            }));
            out.push_str(raw);
            continue;
        };
        let value = &content[a.value.0..a.value.1];
        let new_value = if a.var == legacy::CONFIG_VAR {
            match conf_value(value, home) {
                Some(v) if conf_ok() => v,
                Some(_) => {
                    findings.push(Finding {
                        line,
                        var: a.var,
                        kind: Kind::NoNewConf,
                    });
                    out.push_str(raw);
                    continue;
                }
                None => value.to_owned(),
            }
        } else {
            value.to_owned()
        };
        let Some(new_name) = legacy::new_name(a.var) else {
            out.push_str(raw);
            continue;
        };
        out.push_str(&content[..a.name.0]);
        out.push_str(&new_name);
        out.push_str(&content[a.name.1..a.value.0]);
        out.push_str(&new_value);
        out.push_str(&content[a.value.1..]);
        out.push_str(ending);
        findings.push(Finding {
            line,
            var: a.var,
            kind: Kind::Renamed,
        });
    }
    Planned { text: out, findings }
}

/// What a look at one startup file found.
enum Scanned {
    /// Missing, or naming no old variable.
    Nothing,
    /// Left alone, and why (only said of a file that names an old variable, or cannot be read).
    Skipped(String),
    Text {
        original: String,
        planned: Planned,
        meta: Box<Metadata>,
    },
}

/// Reads at most `MAX_LEN + 1` bytes of `path`.
fn read_bounded(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(MAX_LEN + 1).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn scan(path: &Path, home: &Path, uid: Option<u32>) -> Scanned {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Scanned::Nothing,
        Err(e) => return Scanned::Skipped(format!("cannot read it: {e}")),
    };
    let names_old = |path: &Path| read_bounded(path).is_ok_and(|b| !named(&b).is_empty());
    if meta.file_type().is_symlink() {
        // Followed only to tell whether it matters; a link (a dotfiles manager's) is never replaced.
        return if fs::metadata(path).is_ok_and(|m| m.is_file()) && names_old(path) {
            Scanned::Skipped("a link; crew rewrites only regular files".to_owned())
        } else {
            Scanned::Nothing
        };
    }
    if !meta.is_file() {
        return Scanned::Skipped("not a regular file".to_owned());
    }
    let bytes = match read_bounded(path) {
        Ok(b) => b,
        Err(e) => return Scanned::Skipped(format!("cannot read it: {e}")),
    };
    if named(&bytes).is_empty() {
        return Scanned::Nothing;
    }
    if bytes.len() as u64 > MAX_LEN {
        return Scanned::Skipped("larger than 1 MiB".to_owned());
    }
    if let (Some(owner), Some(me)) = (platform::file_uid(&meta), uid)
        && owner != me
    {
        return Scanned::Skipped("owned by another user".to_owned());
    }
    if platform::hard_link_id(&meta).is_some() {
        return Scanned::Skipped("it has other hard links, which a rewrite would split".to_owned());
    }
    let Ok(original) = String::from_utf8(bytes) else {
        return Scanned::Skipped("not UTF-8 text".to_owned());
    };
    let conf = new_conf(home);
    let mut conf_ok = None;
    let planned = plan_text(&original, Shell::of(path), home, &mut || {
        *conf_ok.get_or_insert_with(|| readable_file(&conf))
    });
    if planned.findings.is_empty() {
        return Scanned::Nothing;
    }
    Scanned::Text {
        original,
        planned,
        meta: Box::new(meta),
    }
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(BACKUP_SUFFIX);
    PathBuf::from(name)
}

/// The lines the owner must see about a scanned file: what is left to change by hand.
fn todo_lines(path: &Path, scanned: &Scanned, home: &Path) -> Vec<String> {
    let at = path.display();
    match scanned {
        Scanned::Nothing => Vec::new(),
        Scanned::Skipped(why) => vec![format!(
            "{at}: left alone ({why}); rename the old RACK_* variables in it to CREW_* by hand"
        )],
        Scanned::Text { planned, .. } => planned
            .findings
            .iter()
            .filter_map(|f| {
                let new = legacy::new_name(f.var).unwrap_or_default();
                match f.kind {
                    Kind::Renamed => None,
                    Kind::ByHand => Some(format!(
                        "{at}:{}: {} is set in a way crew does not rewrite; rename it to {new} by hand",
                        f.line, f.var
                    )),
                    Kind::NoNewConf => Some(format!(
                        "{at}:{}: {} names the old config file, but {} is not a readable file yet, so the line is \
                         left as it is; once it is there, run crew install --user (or fix the line by hand)",
                        f.line,
                        f.var,
                        new_conf(home).display()
                    )),
                }
            })
            .collect(),
    }
}

/// What `crew install --user` needs to know: the files with lines to rename, and the lines for
/// the owner.
pub(crate) fn gather(home: &Path) -> (Vec<PathBuf>, Vec<String>) {
    let uid = platform::effective_uid();
    let mut files = Vec::new();
    let mut todo = Vec::new();
    for path in candidates(home) {
        let scanned = scan(&path, home, uid);
        if let Scanned::Text { planned, .. } = &scanned
            && planned.renamed() > 0
        {
            files.push(path.clone());
        }
        todo.extend(todo_lines(&path, &scanned, home));
    }
    (files, todo)
}

/// `--verify` and the executors: what is still to rename in `path`, if anything.
pub(crate) fn pending(path: &Path, home: &Path) -> Option<String> {
    match scan(path, home, platform::effective_uid()) {
        Scanned::Text { planned, .. } if planned.renamed() > 0 => Some(format!(
            "{} old RACK_* variable(s) to rename in {}",
            planned.renamed(),
            path.display()
        )),
        _ => None,
    }
}

/// Rewrites `path`, and says what changed; nothing when there is nothing to rename.
///
/// # Errors
///
/// The file or its backup could not be written; the file is then as it was.
pub(crate) fn rewrite(path: &Path, home: &Path) -> Result<Option<String>> {
    let Scanned::Text {
        original,
        planned,
        meta,
    } = scan(path, home, platform::effective_uid())
    else {
        return Ok(None);
    };
    let renamed = planned.renamed();
    if renamed == 0 {
        return Ok(None);
    }
    write(path, &original, &planned.text, &meta).map_err(|e| {
        CrewError::Local(format!(
            "{}: could not rename the old variables ({e}); the file is as it was",
            path.display()
        ))
    })?;
    let lines: Vec<String> = planned
        .findings
        .iter()
        .filter(|f| f.kind == Kind::Renamed)
        .map(|f| format!("{} ({})", f.line, f.var))
        .collect();
    Ok(Some(format!(
        "{}: renamed {renamed} old variable(s) to their CREW_* names, line {}; the file as it was is {}; new shells \
         read the new names",
        path.display(),
        lines.join(", "),
        backup_path(path).display()
    )))
}

/// The backup once, then the new text through a temporary file with the file's mode and group.
fn write(path: &Path, original: &str, text: &str, meta: &Metadata) -> io::Result<()> {
    let mode = platform::file_mode(meta).map_or(0o644, |m| m & 0o7777);
    let backup = backup_path(path);
    if fs::symlink_metadata(&backup).is_err() {
        let tmp = stage(&backup, original.as_bytes(), mode, meta)?;
        // A link never replaces a file there: a backup made meanwhile stands.
        let linked = fs::hard_link(&tmp, &backup);
        let _ = fs::remove_file(&tmp);
        match linked {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    let tmp = stage(path, text.as_bytes(), mode, meta)?;
    // The file read must still be the one there: an editor may have saved it meanwhile.
    let now = fs::symlink_metadata(path);
    let same = now.as_ref().is_ok_and(|now| {
        now.file_type().is_file()
            && platform::file_id(now) == platform::file_id(meta)
            && now.len() == meta.len()
            && now.modified().ok() == meta.modified().ok()
    });
    if !same {
        let _ = fs::remove_file(&tmp);
        return Err(io::Error::other("it changed while crew read it; run the command again"));
    }
    files::commit(&tmp, path)
}

/// A synced temporary file beside `path` with `bytes`, `mode` and the group of `like`.
fn stage(path: &Path, bytes: &[u8], mode: u32, like: &Metadata) -> io::Result<PathBuf> {
    let tmp = files::stage(path, bytes, mode, None)?;
    let result = (|| {
        let made = fs::symlink_metadata(&tmp)?;
        if let (Some(gid), Some(now), Some(uid)) = (
            platform::file_gid(like),
            platform::file_gid(&made),
            platform::file_uid(&made),
        ) && gid != now
        {
            platform::set_owner(&tmp, uid, gid)?;
            // A change of group may clear the set-id bits.
            platform::set_mode(&tmp, mode)?;
        }
        Ok(())
    })();
    match result {
        Ok(()) => Ok(tmp),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// The refresh's half (`crew guide --refresh`, after `crew update`, at daemon start): renames what
/// it can and says, one line per file, what it changed and what is left by hand. Nothing for a
/// system install, for root, or without a home; nothing at all when no startup file names an old
/// variable. A failure is a line too, never an error.
pub(crate) fn refresh(layout: &Layout, home: Option<&Path>) -> Vec<String> {
    refresh_in(layout.install(), home)
}

fn refresh_in(install: Install, home: Option<&Path>) -> Vec<String> {
    if install != Install::User || platform::effective_uid() == Some(0) {
        return Vec::new();
    }
    home.map(run).unwrap_or_default()
}

fn run(home: &Path) -> Vec<String> {
    let uid = platform::effective_uid();
    let mut lines = Vec::new();
    for path in candidates(home) {
        let scanned = scan(&path, home, uid);
        if let Scanned::Text { planned, .. } = &scanned
            && planned.renamed() > 0
        {
            match rewrite(&path, home) {
                Ok(Some(line)) => lines.push(line),
                Ok(None) => {}
                Err(e) => lines.push(e.to_string()),
            }
        }
        lines.extend(todo_lines(&path, &scanned, home));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("crew-shell-env-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("dir");
            Self(fs::canonicalize(&dir).expect("canonical"))
        }

        /// With the new config file `migrate` copies, so a `RACK_CONFIG` is rewritten.
        fn with_conf(name: &str) -> Self {
            let d = Self::new(name);
            let conf = new_conf(&d.0);
            fs::create_dir_all(conf.parent().expect("dir")).expect("dir");
            fs::write(&conf, "url = \"http://127.0.0.1:1\"\n").expect("conf");
            d
        }

        fn write(&self, name: &str, text: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().expect("dir")).expect("dir");
            fs::write(&path, text).expect("write");
            path
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn plan(text: &str, shell: Shell, conf: bool) -> Planned {
        plan_text(text, shell, Path::new("/home/me"), &mut || conf)
    }

    fn kinds(p: &Planned) -> Vec<(usize, &'static str, Kind)> {
        p.findings.iter().map(|f| (f.line, f.var, f.kind.clone())).collect()
    }

    #[test]
    fn the_old_config_path_becomes_the_new_one_in_every_spelling() {
        for (old, new) in [
            (
                "export RACK_CONFIG=\"$HOME/.config/rack/rack.conf\"\n",
                "export CREW_CONFIG=\"$HOME/.config/crew/crew.conf\"\n",
            ),
            (
                "export RACK_CONFIG=$HOME/.config/rack/rack.conf\n",
                "export CREW_CONFIG=$HOME/.config/crew/crew.conf\n",
            ),
            (
                "export RACK_CONFIG='${HOME}/.config/rack/rack.conf'\n",
                "export CREW_CONFIG='${HOME}/.config/crew/crew.conf'\n",
            ),
            (
                "RACK_CONFIG=~/.config/rack/rack.conf\n",
                "CREW_CONFIG=~/.config/crew/crew.conf\n",
            ),
            (
                "export\tRACK_CONFIG=/home/me/.config/rack/rack.conf  # mine\n",
                "export\tCREW_CONFIG=/home/me/.config/crew/crew.conf  # mine\n",
            ),
        ] {
            let p = plan(old, Shell::Posix, true);
            assert_eq!(p.text, new, "{old}");
            assert_eq!(kinds(&p), vec![(1, "RACK_CONFIG", Kind::Renamed)], "{old}");
        }
        let fish = plan("set -gx RACK_CONFIG ~/.config/rack/rack.conf\n", Shell::Fish, true);
        assert_eq!(fish.text, "set -gx CREW_CONFIG ~/.config/crew/crew.conf\n");
        let fish = plan("set -x RACK_URL 'http://h:1'\n", Shell::Fish, true);
        assert_eq!(fish.text, "set -x CREW_URL 'http://h:1'\n");
    }

    #[test]
    fn other_values_stay_byte_for_byte() {
        let text = "export RACK_TOKEN='s3cr3t$x'\nRACK_URL=http://10.0.0.2:7878\nexport RACK_CONFIG=/etc/mine/rack.conf\n\
                    export RACK_POLICY=\n";
        let p = plan(text, Shell::Posix, true);
        assert_eq!(
            p.text,
            "export CREW_TOKEN='s3cr3t$x'\nCREW_URL=http://10.0.0.2:7878\nexport CREW_CONFIG=/etc/mine/rack.conf\n\
             export CREW_POLICY=\n"
        );
        assert_eq!(p.renamed(), 4);
    }

    #[test]
    fn unrecognised_lines_are_reported_and_left_alone() {
        let text = "\
# RACK_URL is set below
if [ -n \"$X\" ]; then
  export RACK_URL=http://a
fi
unset RACK_TOKEN
env RACK_URL=x crew whoami
export RACK_STATE=$(pwd)/s
export RACK_REPO=a RACK_URL=b
export RACK_STATE=$RACK_POLICY
f() {
export RACK_URL=y
}
cat <<'EOF2'
export RACK_URL=z
EOF2
X=\"multi
export RACK_URL=q\"
export RACK_URL=w \\
  more
export RACK_ENV=production
export RACK_URL=ok
";
        let p = plan(text, Shell::Posix, true);
        let expected = text.replace("export RACK_URL=ok", "export CREW_URL=ok");
        assert_eq!(p.text, expected);
        let lines: Vec<(usize, &str)> = p
            .findings
            .iter()
            .filter(|f| f.kind == Kind::ByHand)
            .map(|f| (f.line, f.var))
            .collect();
        assert_eq!(
            lines,
            vec![
                (3, "RACK_URL"),
                (5, "RACK_TOKEN"),
                (6, "RACK_URL"),
                (7, "RACK_STATE"),
                (8, "RACK_URL"),
                (8, "RACK_REPO"),
                (9, "RACK_POLICY"),
                (9, "RACK_STATE"),
                (11, "RACK_URL"),
                (14, "RACK_URL"),
                (17, "RACK_URL"),
                (18, "RACK_URL"),
            ]
        );
        assert_eq!(p.renamed(), 1);
    }

    #[test]
    fn fish_blocks_are_left_alone() {
        let text = "if status is-interactive\n    set -gx RACK_URL a\nelse if true\nend\nset -gx RACK_URL b\n\
                    set -U RACK_TOKEN t\nset -gx RACK_URL (cat f)\n";
        let p = plan(text, Shell::Fish, true);
        assert_eq!(p.text, text.replace("set -gx RACK_URL b", "set -gx CREW_URL b"));
        assert_eq!(
            kinds(&p),
            vec![
                (2, "RACK_URL", Kind::ByHand),
                (5, "RACK_URL", Kind::Renamed),
                (6, "RACK_TOKEN", Kind::ByHand),
                (7, "RACK_URL", Kind::ByHand),
            ]
        );
    }

    #[test]
    fn line_ends_and_a_missing_last_newline_are_kept() {
        let p = plan(
            "a=1\r\nexport RACK_URL=\"x\"\r\nexport RACK_TOKEN=t",
            Shell::Posix,
            true,
        );
        assert_eq!(p.text, "a=1\r\nexport CREW_URL=\"x\"\r\nexport CREW_TOKEN=t");
    }

    #[test]
    fn a_missing_new_config_file_keeps_the_line() {
        let text = "export RACK_CONFIG=\"$HOME/.config/rack/rack.conf\"\nexport RACK_URL=u\n";
        let p = plan(text, Shell::Posix, false);
        assert_eq!(
            p.text,
            "export RACK_CONFIG=\"$HOME/.config/rack/rack.conf\"\nexport CREW_URL=u\n"
        );
        assert_eq!(
            kinds(&p),
            vec![(1, "RACK_CONFIG", Kind::NoNewConf), (2, "RACK_URL", Kind::Renamed)]
        );
    }

    #[test]
    fn a_file_is_rewritten_once_with_a_backup_and_never_a_value_printed() {
        let d = Dir::with_conf("file");
        let old =
            "# mine\nexport RACK_CONFIG=\"$HOME/.config/rack/rack.conf\"\nexport RACK_TOKEN=s3cr3t\nunset RACK_URL\n";
        let rc = d.write(".bashrc", old);
        let fish = d.write(".config/fish/conf.d/crew.fish", "set -gx RACK_URL http://h\n");
        let (files, todo) = gather(&d.0);
        assert_eq!(files, vec![rc.clone(), fish.clone()]);
        assert_eq!(todo.len(), 1, "{todo:?}");
        assert!(
            todo[0].contains(".bashrc:4: RACK_URL is set in a way crew does not rewrite"),
            "{todo:?}"
        );
        assert!(pending(&rc, &d.0).is_some_and(|p| p.starts_with("2 old RACK_* variable(s)")));
        let lines = run(&d.0);
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[0].contains("renamed 2 old variable(s)"), "{lines:?}");
        assert!(lines[0].contains("line 2 (RACK_CONFIG), 3 (RACK_TOKEN)"), "{lines:?}");
        assert!(
            lines.iter().all(|l| !l.contains("s3cr3t") && !l.contains("http://h")),
            "{lines:?}"
        );
        assert_eq!(
            fs::read_to_string(&rc).expect("rc"),
            "# mine\nexport CREW_CONFIG=\"$HOME/.config/crew/crew.conf\"\nexport CREW_TOKEN=s3cr3t\nunset RACK_URL\n"
        );
        assert_eq!(fs::read_to_string(backup_path(&rc)).expect("backup"), old);
        assert_eq!(fs::read_to_string(&fish).expect("fish"), "set -gx CREW_URL http://h\n");
        assert!(pending(&rc, &d.0).is_none());
        // A second run changes nothing; only the line left by hand is said again.
        let again = run(&d.0);
        assert_eq!(again.len(), 1, "{again:?}");
        assert!(again[0].contains(":4: RACK_URL"), "{again:?}");
        // A later rewrite keeps the first backup.
        fs::write(&rc, "export RACK_REPO=r\n").expect("rc");
        assert_eq!(run(&d.0).len(), 1);
        assert_eq!(fs::read_to_string(&rc).expect("rc"), "export CREW_REPO=r\n");
        assert_eq!(fs::read_to_string(backup_path(&rc)).expect("backup"), old);
        // Nothing to do: silent.
        let quiet = Dir::with_conf("quiet");
        quiet.write(".bashrc", "export PATH=$PATH:/x\nexport RACK_ENV=production\n");
        assert!(run(&quiet.0).is_empty());
        assert_eq!(gather(&quiet.0), (Vec::new(), Vec::new()));
    }

    #[test]
    fn a_missing_new_config_file_is_reported_and_the_file_left() {
        let d = Dir::new("noconf");
        let old = "export RACK_CONFIG=~/.config/rack/rack.conf\n";
        let rc = d.write(".zshrc", old);
        let lines = run(&d.0);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].contains(".zshrc:1: RACK_CONFIG names the old config file"),
            "{lines:?}"
        );
        assert_eq!(fs::read_to_string(&rc).expect("rc"), old);
        assert!(!backup_path(&rc).exists());
    }

    #[test]
    fn a_system_install_does_nothing() {
        let d = Dir::with_conf("system");
        let old = "export RACK_URL=u\n";
        let rc = d.write(".profile", old);
        assert!(refresh_in(Install::System, Some(&d.0)).is_empty());
        assert!(refresh_in(Install::Broken, Some(&d.0)).is_empty());
        assert!(refresh_in(Install::User, None).is_empty());
        assert_eq!(fs::read_to_string(&rc).expect("rc"), old);
        let layout = Layout::user_in(&d.0.join(".config/crew"));
        assert_eq!(refresh(&layout, Some(&d.0)).len(), 1);
        assert_eq!(fs::read_to_string(&rc).expect("rc"), "export CREW_URL=u\n");
    }

    #[test]
    fn large_and_non_utf8_files_are_left_alone() {
        let d = Dir::with_conf("large");
        let mut big = "export RACK_URL=u\n".to_owned();
        big.push_str(&"#".repeat(usize::try_from(MAX_LEN).expect("size")));
        let rc = d.write(".bashrc", &big);
        let mut latin = b"export RACK_URL=u\n# caf".to_vec();
        latin.push(0xe9);
        let profile = d.0.join(".profile");
        fs::write(&profile, &latin).expect("latin");
        let lines = run(&d.0);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].contains(".bashrc: left alone (larger than 1 MiB)"),
            "{lines:?}"
        );
        assert!(lines[1].contains(".profile: left alone (not UTF-8 text)"), "{lines:?}");
        assert_eq!(fs::read_to_string(&rc).expect("rc"), big);
        assert_eq!(fs::read(&profile).expect("profile"), latin);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_skipped_and_modes_kept() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let d = Dir::with_conf("unix");
        let real = d.write("dotfiles/bashrc", "export RACK_URL=u\n");
        symlink(&real, d.0.join(".bashrc")).expect("link");
        let zsh = d.write(".zshenv", "export RACK_URL=u\n");
        fs::set_permissions(&zsh, fs::Permissions::from_mode(0o640)).expect("mode");
        let lines = run(&d.0);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].contains(".bashrc: left alone (a link"), "{lines:?}");
        assert!(lines[1].contains(".zshenv: renamed 1"), "{lines:?}");
        assert_eq!(fs::read_to_string(&real).expect("real"), "export RACK_URL=u\n");
        assert!(
            fs::symlink_metadata(d.0.join(".bashrc"))
                .expect("link")
                .file_type()
                .is_symlink()
        );
        let mode = |p: &Path| fs::metadata(p).expect("meta").permissions().mode() & 0o7777;
        assert_eq!(mode(&zsh), 0o640);
        assert_eq!(mode(&backup_path(&zsh)), 0o640);
        // A link to a file that names no old variable is nobody's business.
        fs::write(&real, "export PATH=/x\n").expect("real");
        assert!(run(&d.0).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_hard_linked_file_is_skipped() {
        let d = Dir::with_conf("hardlink");
        let rc = d.write(".bash_profile", "export RACK_URL=u\n");
        fs::hard_link(&rc, d.0.join("other")).expect("link");
        let lines = run(&d.0);
        assert!(lines.len() == 1 && lines[0].contains("hard links"), "{lines:?}");
        assert_eq!(fs::read_to_string(&rc).expect("rc"), "export RACK_URL=u\n");
    }
}
