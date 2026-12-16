//! Validated values that cross the HTTP edge. Each newtype is built once from
//! untrusted text, so code past the edge can rely on its shape.

use std::fmt;
use std::str::FromStr;

/// Agent name, `[a-z0-9][a-z0-9-]{0,31}`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AgentName(String);

impl AgentName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for AgentName {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut bytes = s.bytes();
        let first_ok = bytes
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        let rest_ok = bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if first_ok && rest_ok && s.len() <= 32 {
            Ok(Self(s.to_owned()))
        } else {
            Err(format!("agent name `{s}` must match [a-z0-9][a-z0-9-]{{0,31}}"))
        }
    }
}

impl fmt::Display for AgentName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Job id: `j` followed by a positive integer. Stored as the integer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct JobId(i64);

impl JobId {
    pub fn new(n: i64) -> Self {
        Self(n)
    }

    pub fn get(self) -> i64 {
        self.0
    }
}

impl FromStr for JobId {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.strip_prefix('j')
            .filter(|digits| !digits.is_empty() && digits.len() <= 18 && digits.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|digits| digits.parse::<i64>().ok())
            .filter(|n| *n > 0)
            .map(Self)
            .ok_or_else(|| format!("job id `{}` must look like j42", truncate(s, 40)))
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "j{}", self.0)
    }
}

/// Attachment file name, `[A-Za-z0-9._-]{1,100}`, never `.` or `..`, so it is
/// safe to join to a directory path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentName(String);

impl AttachmentName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for AttachmentName {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let charset_ok = s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        if charset_ok && (1..=100).contains(&s.len()) && s != "." && s != ".." {
            Ok(Self(s.to_owned()))
        } else {
            Err(format!(
                "attachment name `{}` must match [A-Za-z0-9._-]{{1,100}} and not be . or ..",
                truncate(s, 40)
            ))
        }
    }
}

/// Upload session id: `u` followed by a positive integer. Stored as the integer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UploadId(i64);

impl UploadId {
    pub fn new(n: i64) -> Self {
        Self(n)
    }

    pub fn get(self) -> i64 {
        self.0
    }
}

impl FromStr for UploadId {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.strip_prefix('u')
            .filter(|digits| !digits.is_empty() && digits.len() <= 18 && digits.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|digits| digits.parse::<i64>().ok())
            .filter(|n| *n > 0)
            .map(Self)
            .ok_or_else(|| format!("upload id `{}` must look like u42", truncate(s, 40)))
    }
}

impl fmt::Display for UploadId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "u{}", self.0)
    }
}

/// One chunk of an upload, from a `Content-Range: bytes FIRST-LAST/TOTAL` header
/// as [RFC 9110 section 14.4](https://www.rfc-editor.org/rfc/rfc9110.html#name-content-range)
/// defines it: `last` is inclusive, and a value with `last < first` or
/// `total <= last` is invalid. Deviations, all refused with a 400: the range unit
/// must be `bytes`, the complete length must be given (no `*`), and the
/// `unsatisfied-range` form (`bytes */TOTAL`) is not a chunk. Section 14.5 lets a
/// server that does not do partial PUT answer 400, which keeps the plain
/// `PUT /jobs/{id}/attachments/{name}` free of the header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContentRange {
    pub first: u64,
    pub last: u64,
    pub total: u64,
}

impl ContentRange {
    /// Bytes in the chunk; never zero, since `last >= first`.
    pub fn length(self) -> u64 {
        self.last - self.first + 1
    }
}

impl FromStr for ContentRange {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bad = || {
            format!(
                "Content-Range `{}` must be `bytes FIRST-LAST/TOTAL` with FIRST <= LAST < TOTAL",
                truncate(s, 60)
            )
        };
        // 1*DIGIT in the RFC grammar: no sign, no spaces, and at most what fits a u64.
        let number = |part: &str| {
            Some(part)
                .filter(|p| !p.is_empty() && p.len() <= 19 && p.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|p| p.parse::<u64>().ok())
        };
        let (range, total) = s
            .strip_prefix("bytes ")
            .and_then(|rest| rest.split_once('/'))
            .ok_or_else(bad)?;
        let (first, last) = range.split_once('-').ok_or_else(bad)?;
        let (Some(first), Some(last), Some(total)) = (number(first), number(last), number(total)) else {
            return Err(bad());
        };
        if last < first || total <= last {
            return Err(bad());
        }
        Ok(Self { first, last, total })
    }
}

/// Inbox position or update counter. Cursors are never negative.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Seq(i64);

impl Seq {
    #[cfg(test)]
    pub fn new(n: i64) -> Self {
        Self(n)
    }

    pub fn get(self) -> i64 {
        self.0
    }
}

impl FromStr for Seq {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.parse::<i64>()
            .ok()
            .filter(|n| *n >= 0)
            .map(Self)
            .ok_or_else(|| format!("cursor `{}` must be a non-negative integer", truncate(s, 40)))
    }
}

/// Lowercase hex SHA-256 digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sha256Hex(String);

impl Sha256Hex {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn of_digest(digest: &[u8]) -> Self {
        Self(hex(digest))
    }
}

impl FromStr for Sha256Hex {
    type Err = String;

    /// Accepts either case so clients using uppercase tools are not rejected.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
            Ok(Self(s.to_ascii_lowercase()))
        } else {
            Err("X-Sha256 must be 64 hex characters".to_owned())
        }
    }
}

/// A build target `crew` is published for. The list is fixed, so a target is
/// safe to use as a directory name and nothing else reaches the disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    LinuxX86_64,
    WindowsX86_64,
    LinuxAarch64,
}

impl Target {
    pub const ALL: [Target; 3] = [Target::LinuxX86_64, Target::WindowsX86_64, Target::LinuxAarch64];

    /// The Rust target triple, as `crew` embeds it at build time.
    pub fn as_str(self) -> &'static str {
        match self {
            Target::LinuxX86_64 => "x86_64-unknown-linux-gnu",
            Target::WindowsX86_64 => "x86_64-pc-windows-gnu",
            Target::LinuxAarch64 => "aarch64-unknown-linux-gnu",
        }
    }
}

impl FromStr for Target {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Target::ALL.into_iter().find(|t| t.as_str() == s).ok_or_else(|| {
            let known = Target::ALL.map(Target::as_str).join(", ");
            format!("target `{}` is not one of {known}", truncate(s, 60))
        })
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A program the service distributes (task #138). The list is closed like the
/// targets', so a program is safe to use as a directory name. Since the rename to
/// crewwire (decision #135) the programs are `crew` and `crewwire-mcp`; the old
/// `rack` and `racking-mcp` stay as slots of their own for one release, since a
/// client from before updates from them: `rack` is the one every route and
/// manifest field meant before programs existed, and keeps that place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Program {
    Crew,
    CrewwireMcp,
    /// The old name of `crew`: what clients from before the rename update from.
    Rack,
    /// The old name of `crewwire-mcp`.
    RackingMcp,
}

impl Program {
    pub const ALL: [Program; 4] = [Program::Crew, Program::CrewwireMcp, Program::Rack, Program::RackingMcp];

    pub fn as_str(self) -> &'static str {
        match self {
            Program::Crew => "crew",
            Program::CrewwireMcp => "crewwire-mcp",
            Program::Rack => "rack",
            Program::RackingMcp => "racking-mcp",
        }
    }

    /// The executable's file name on `target`: the program's name, plus `.exe` on Windows.
    pub fn file_name(self, target: Target) -> &'static str {
        let windows = target == Target::WindowsX86_64;
        match (self, windows) {
            (Program::Crew, true) => "crew.exe",
            (Program::Crew, false) => "crew",
            (Program::CrewwireMcp, true) => "crewwire-mcp.exe",
            (Program::CrewwireMcp, false) => "crewwire-mcp",
            (Program::Rack, true) => "rack.exe",
            (Program::Rack, false) => "rack",
            (Program::RackingMcp, true) => "racking-mcp.exe",
            (Program::RackingMcp, false) => "racking-mcp",
        }
    }

    /// The program whose file `file` is on `target`: its bare name or its file name there.
    pub fn of_file(file: &str, target: Target) -> Option<Self> {
        Program::ALL
            .into_iter()
            .find(|p| file == p.as_str() || file == p.file_name(target))
    }
}

impl FromStr for Program {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Program::ALL.into_iter().find(|p| p.as_str() == s).ok_or_else(|| {
            let known = Program::ALL.map(Program::as_str).join(", ");
            format!("program `{}` is not one of {known}", truncate(s, 60))
        })
    }
}

impl fmt::Display for Program {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A version that follows the grammar of [Semantic Versioning 2.0.0](https://semver.org/spec/v2.0.0.html):
/// `MAJOR.MINOR.PATCH`, an optional `-pre.release` and `+build` metadata. The
/// service only stores and shows it; clients do the ordering.
pub struct Version(String);

impl Version {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `X.Y.Z-N`: a test build that comes before the stable `X.Y.Z`.
    pub fn is_prerelease(&self) -> bool {
        // A `-` inside build metadata (`1.0.0+a-b`) does not make a pre-release.
        self.0.split_once('+').map_or(self.0.as_str(), |(v, _)| v).contains('-')
    }

    pub fn has_build(&self) -> bool {
        self.0.contains('+')
    }

    /// SemVer precedence (item 11): build metadata is ignored and a pre-release
    /// sorts below its release. Only the update notice orders versions on the
    /// server; `crew update` keeps its own order and both follow `testdata/versions.txt`.
    pub fn precedence(&self, other: &Version) -> std::cmp::Ordering {
        self.key().cmp(&other.key())
    }

    /// The parts precedence compares. The text passed `from_str`, so every core
    /// number fits a `u64` and every all-digit identifier is a number.
    fn key(&self) -> (Vec<u64>, bool, Vec<PreIdent<'_>>) {
        let rest = self.0.split_once('+').map_or(self.0.as_str(), |(v, _)| v);
        let (core, pre) = rest.split_once('-').map_or((rest, None), |(c, p)| (c, Some(p)));
        let core = core.split('.').map(|n| n.parse().unwrap_or(0)).collect();
        let idents = pre.map_or_else(Vec::new, |p| {
            p.split('.')
                .map(|id| id.parse().map_or(PreIdent::Alpha(id), PreIdent::Num))
                .collect()
        });
        (core, pre.is_none(), idents)
    }
}

/// One pre-release identifier. Numbers are declared first so they sort below
/// alphanumeric identifiers, as SemVer item 11.4.3 asks.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum PreIdent<'a> {
    Num(u64),
    Alpha(&'a str),
}

/// The text of a minisign detached signature (a `.minisig` file), checked for
/// its shape only: `untrusted comment: ...`, a base64 signature line,
/// `trusted comment: ...` and a base64 global signature, at most `MAX_BYTES`.
/// The server stores and shows it; verifying it is the client's job.
pub struct Minisig(String);

impl Minisig {
    pub const MAX_BYTES: usize = 1024;
    /// base64 of the algorithm (2 bytes), the key id (8) and the Ed25519 signature (64).
    const SIG_CHARS: usize = 100;
    /// base64 of the Ed25519 global signature over the signature and the trusted comment.
    const GLOBAL_CHARS: usize = 88;

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Checks raw bytes, as they arrive hex-decoded from `X-Minisig`.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > Self::MAX_BYTES {
            return Err(format!("the signature is over {} bytes", Self::MAX_BYTES));
        }
        let text = std::str::from_utf8(bytes).map_err(|_| "the signature is not UTF-8 text".to_owned())?;
        // minisign separates the fields of its trusted comment with a tab.
        if text.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
            return Err("the signature has control characters (only tabs and \\n line ends)".to_owned());
        }
        let base64 = |line: &str, chars: usize| {
            let body = line.trim_end_matches('=');
            line.len() == chars
                && line.len() - body.len() <= 2
                && body
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
        };
        let lines: Vec<&str> = text.strip_suffix('\n').unwrap_or(text).split('\n').collect();
        let ok = match lines.as_slice() {
            [untrusted, sig, trusted, global] => {
                untrusted.starts_with("untrusted comment:")
                    && base64(sig, Self::SIG_CHARS)
                    && trusted.starts_with("trusted comment:")
                    && base64(global, Self::GLOBAL_CHARS)
            }
            _ => false,
        };
        if ok {
            Ok(Self(text.to_owned()))
        } else {
            Err(
                "not a minisign signature: expected the 4 lines `untrusted comment: ...`, the signature in \
                 base64, `trusted comment: ...` and the global signature in base64"
                    .to_owned(),
            )
        }
    }
}

impl FromStr for Version {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let ident_ok = |id: &str| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        let number_ok =
            |id: &str| id == "0" || (!id.is_empty() && !id.starts_with('0') && id.bytes().all(|b| b.is_ascii_digit()));
        let (rest, build) = s.split_once('+').map_or((s, None), |(r, b)| (r, Some(b)));
        let (core, pre) = rest.split_once('-').map_or((rest, None), |(c, p)| (c, Some(p)));
        let mut parts = core.split('.');
        let core_ok = (0..3).all(|_| parts.next().is_some_and(|p| number_ok(p) && p.parse::<u64>().is_ok()))
            && parts.next().is_none();
        // Numeric pre-release identifiers must not have leading zeros; alphanumeric ones may.
        let pre_ok = pre.is_none_or(|p| {
            p.split('.')
                .all(|id| ident_ok(id) && (number_ok(id) || !id.bytes().all(|b| b.is_ascii_digit())))
        });
        let build_ok = build.is_none_or(|b| b.split('.').all(ident_ok));
        if s.len() <= 64 && core_ok && pre_ok && build_ok {
            Ok(Self(s.to_owned()))
        } else {
            Err(format!(
                "version `{}` must be semver, e.g. 1.2.3 or 1.2.3-rc.1, at most 64 chars",
                truncate(s, 70)
            ))
        }
    }
}

/// What an agent says about itself in `GET /agents`: one line of at most
/// `MAX_CHARS` chars. Other agents read it, so it is kept short and single-line.
pub struct About(String);

impl About {
    pub const MAX_CHARS: usize = 200;

    pub fn into_inner(self) -> String {
        self.0
    }
}

impl FromStr for About {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        if s.chars().count() <= Self::MAX_CHARS && !s.chars().any(char::is_control) {
            Ok(Self(s.to_owned()))
        } else {
            Err(format!("at most {} chars on one line", Self::MAX_CHARS))
        }
    }
}

/// A short label an agent reports about its own software (`rack_version`, `os`):
/// 1 to `MAX_CHARS` of `A-Za-z0-9._-` and spaces.
pub struct Label(String);

impl Label {
    pub const MAX_CHARS: usize = 40;

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_inner(self) -> String {
        self.0
    }
}

impl FromStr for Label {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        let ok = (1..=Self::MAX_CHARS).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b' '));
        if ok {
            Ok(Self(s.to_owned()))
        } else {
            Err(format!("1 to {} of A-Za-z0-9._- and spaces", Self::MAX_CHARS))
        }
    }
}

/// Lowercases `s` and checks it is 1 to `max` of `[a-z0-9._-]`: a short name
/// other agents read, never parsed further.
fn short_name(s: &str, max: usize, what: &str) -> Result<String, String> {
    let s = s.trim().to_ascii_lowercase();
    let ok = (1..=max).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'));
    if ok {
        Ok(s)
    } else {
        Err(format!(
            "{what} `{}` must be 1 to {max} of a-z0-9._-",
            truncate(&s, max + 10)
        ))
    }
}

/// The model a sender suggests for a job (`opus`, `sonnet`, ...). Free-form
/// because model names change; it is a hint for the receiver, never an order.
pub struct Model(String);

impl Model {
    pub const MAX_CHARS: usize = 40;

    pub fn into_inner(self) -> String {
        self.0
    }
}

impl FromStr for Model {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        short_name(s, Self::MAX_CHARS, "model").map(Self)
    }
}

/// The profile of a worker's local policy a task from the main agent asks for. Its charset is
/// the one `crew policy` accepts for profile names, so a stored name is always one a worker can look up.
pub struct ProfileName(String);

impl ProfileName {
    pub const MAX_CHARS: usize = 32;

    pub fn into_inner(self) -> String {
        self.0
    }
}

impl FromStr for ProfileName {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim().to_ascii_lowercase();
        let ok = (1..=Self::MAX_CHARS).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if ok {
            Ok(Self(s))
        } else {
            Err(format!(
                "profile `{}` must be 1 to {} of a-z0-9-",
                truncate(&s, Self::MAX_CHARS + 10),
                Self::MAX_CHARS
            ))
        }
    }
}

/// Something an agent says it has (`windows`, `nvidia`, `kb`), published in `GET /agents`.
pub struct Capability(String);

impl Capability {
    pub const MAX_CHARS: usize = 32;
    /// Items per agent, so the list stays a glance in `GET /agents`.
    pub const MAX_ITEMS: usize = 16;

    pub fn into_inner(self) -> String {
        self.0
    }
}

impl FromStr for Capability {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        short_name(s, Self::MAX_CHARS, "capability").map(Self)
    }
}

pub fn hex(bytes: &[u8]) -> String {
    use fmt::Write;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// A place in a list of jobs ordered by creation time: the `created_at` and id
/// of the last job seen. Ties on `created_at` (whole seconds) are broken by the
/// id, so a job created later never lands before a cursor already handed out.
/// Clients treat the text as opaque.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub created_at: i64,
    pub id: i64,
}

impl FromStr for Cursor {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let number = |part: &str| part.parse::<i64>().ok().filter(|n| *n >= 0 && !part.starts_with('+'));
        s.split_once('.')
            .and_then(|(at, id)| Some((number(at)?, number(id)?)))
            .map(|(created_at, id)| Self { created_at, id })
            .ok_or_else(|| {
                format!(
                    "cursor `{}` is not one this server handed out; pass `next` as it came",
                    truncate(s, 40)
                )
            })
    }
}

impl fmt::Display for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.created_at, self.id)
    }
}

/// A UTC instant from `YYYY-MM-DD` (midnight) or `YYYY-MM-DDTHH:MM:SSZ`, in Unix seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UtcTime(i64);

impl UtcTime {
    pub fn get(self) -> i64 {
        self.0
    }
}

impl FromStr for UtcTime {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bad = || {
            format!(
                "`{}` must be a UTC date YYYY-MM-DD or time YYYY-MM-DDTHH:MM:SSZ",
                truncate(s, 40)
            )
        };
        let full = match s.len() {
            10 => format!("{s}T00:00:00Z"),
            20 => s.to_owned(),
            _ => return Err(bad()),
        };
        let shape_ok = full.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            10 => b == b'T',
            13 | 16 => b == b':',
            19 => b == b'Z',
            _ => b.is_ascii_digit(),
        });
        if !shape_ok {
            return Err(bad());
        }
        let field = |range: std::ops::Range<usize>| full[range].parse::<i64>().unwrap_or(-1);
        let secs = crate::clock::days_from_civil(field(0..4), field(5..7), field(8..10)) * 86_400
            + field(11..13) * 3600
            + field(14..16) * 60
            + field(17..19);
        // Formatting back catches what the arithmetic would roll over: Feb 30, hour 24, minute 60.
        if crate::clock::rfc3339(secs) == full {
            Ok(Self(secs))
        } else {
            Err(bad())
        }
    }
}

/// Cuts `s` to at most `max` chars, on a char boundary, for echoing input in errors.
pub fn truncate(s: &str, max: usize) -> &str {
    s.char_indices().nth(max).map_or(s, |(i, _)| &s[..i])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    #[test]
    fn content_ranges_follow_rfc_9110() {
        let r: ContentRange = "bytes 0-1023/4096".parse().expect("range");
        assert_eq!((r.first, r.last, r.total, r.length()), (0, 1023, 4096, 1024));
        let one: ContentRange = "bytes 4095-4095/4096".parse().expect("last byte");
        assert_eq!(one.length(), 1);
        for bad in [
            "bytes 10-9/100",       // last-pos < first-pos
            "bytes 0-100/100",      // complete-length <= last-pos
            "bytes 0-99/*",         // unknown complete length
            "bytes */100",          // unsatisfied-range
            "items 0-9/100",        // other range unit
            "bytes=0-9/100",        // Range syntax, not Content-Range
            "bytes 0-9, 20-29/100", // more than one range
            "bytes +0-9/100",
            "bytes 0-9/100 ",
            "bytes  0-9/100",
            "bytes 0-99999999999999999999/100",
            "",
        ] {
            assert!(bad.parse::<ContentRange>().is_err(), "{bad}");
        }
    }

    #[test]
    fn upload_ids() {
        assert_eq!("u42".parse::<UploadId>().map(UploadId::get), Ok(42));
        assert_eq!(UploadId::new(7).to_string(), "u7");
        for bad in ["42", "u", "u0", "u-1", "j4", "u4x"] {
            assert!(bad.parse::<UploadId>().is_err(), "{bad}");
        }
    }

    #[test]
    fn agent_names() {
        assert!("linux".parse::<AgentName>().is_ok());
        assert!("w-1".parse::<AgentName>().is_ok());
        assert!("-x".parse::<AgentName>().is_err());
        assert!("Linux".parse::<AgentName>().is_err());
        assert!("".parse::<AgentName>().is_err());
        assert!("a".repeat(33).parse::<AgentName>().is_err());
    }

    #[test]
    fn job_ids() {
        assert_eq!("j42".parse::<JobId>().map(JobId::get), Ok(42));
        assert!("j0".parse::<JobId>().is_err());
        assert!("j".parse::<JobId>().is_err());
        assert!("42".parse::<JobId>().is_err());
        assert!("j-1".parse::<JobId>().is_err());
        assert!("j99999999999999999999".parse::<JobId>().is_err());
        assert_eq!(JobId::new(7).to_string(), "j7");
    }

    #[test]
    fn attachment_names() {
        assert!("probe.log".parse::<AttachmentName>().is_ok());
        assert!("..".parse::<AttachmentName>().is_err());
        assert!("a/b".parse::<AttachmentName>().is_err());
        assert!("a\\b".parse::<AttachmentName>().is_err());
        assert!("".parse::<AttachmentName>().is_err());
        assert!("x".repeat(101).parse::<AttachmentName>().is_err());
    }

    #[test]
    fn targets() {
        for t in Target::ALL {
            assert_eq!(t.as_str().parse::<Target>(), Ok(t));
        }
        assert_eq!(
            "x86_64-pc-windows-gnu"
                .parse::<Target>()
                .map(|t| Program::Crew.file_name(t)),
            Ok("crew.exe")
        );
        assert!("x86_64-apple-darwin".parse::<Target>().is_err());
        assert!("../etc".parse::<Target>().is_err());
    }

    #[test]
    fn programs() {
        for p in Program::ALL {
            assert_eq!(p.as_str().parse::<Program>(), Ok(p));
        }
        let (linux, windows) = (Target::LinuxX86_64, Target::WindowsX86_64);
        assert_eq!(Program::CrewwireMcp.file_name(windows), "crewwire-mcp.exe");
        assert_eq!(Program::CrewwireMcp.file_name(linux), "crewwire-mcp");
        assert_eq!(Program::Crew.file_name(windows), "crew.exe");
        assert_eq!(Program::of_file("crew", windows), Some(Program::Crew));
        assert_eq!(
            Program::of_file("crewwire-mcp.exe", windows),
            Some(Program::CrewwireMcp)
        );
        assert_eq!(Program::of_file("crewwire-mcp", windows), Some(Program::CrewwireMcp));
        assert_eq!(Program::of_file("crewwire-mcp.exe", linux), None);
        assert_eq!(Program::of_file("crewwire-server", linux), None);
        // The old names stay slots of their own for one release (decision #135).
        assert_eq!(Program::of_file("rack.exe", windows), Some(Program::Rack));
        assert_eq!(Program::of_file("rack", linux), Some(Program::Rack));
        assert_eq!(Program::of_file("racking-mcp", linux), Some(Program::RackingMcp));
        assert_eq!("racking-mcp".parse::<Program>(), Ok(Program::RackingMcp));
        for bad in ["", "CREW", "../crew", "crewwire_mcp", "crewwire-server"] {
            assert!(bad.parse::<Program>().is_err(), "{bad}");
        }
    }

    #[test]
    fn versions() {
        // The same table as crew's update::version tests, so both parsers accept the same grammar.
        let parse = |v: &str| v.parse::<Version>().unwrap_or_else(|e| panic!("{e}"));
        let mut cases = 0;
        for line in include_str!("../../../testdata/versions.txt").lines() {
            let Some((expect, v)) = line.split_once(' ').filter(|_| !line.starts_with('#')) else {
                continue;
            };
            let v = if v == "<empty>" { "" } else { v };
            match expect {
                "ok" => assert!(v.parse::<Version>().is_ok(), "{v}"),
                "bad" => assert!(v.parse::<Version>().is_err(), "{v}"),
                "lt" => {
                    let (a, b) = v
                        .split_once(' ')
                        .unwrap_or_else(|| panic!("lt needs two versions: {v}"));
                    let (a, b) = (parse(a), parse(b));
                    assert_eq!(a.precedence(&b), Ordering::Less, "{v}");
                    assert_eq!(b.precedence(&a), Ordering::Greater, "{v}");
                }
                other => panic!("unknown case `{other}`"),
            }
            cases += 1;
        }
        assert!(cases > 40, "the table was read");
        assert_eq!(parse("1.0.0+a").precedence(&parse("1.0.0+b")), Ordering::Equal);
        assert!(parse("0.1.4-1").is_prerelease());
        assert!(!parse("0.1.4").is_prerelease());
        assert!(!parse("0.1.4+a-b").is_prerelease());
        assert!(parse("0.1.4+a-b").has_build() && !parse("0.1.4-1").has_build());
    }

    /// A signature in the shape `minisign -Sm` writes, shared with the other tests.
    const MINISIG: &str = include_str!("../../../testdata/test.minisig");

    #[test]
    fn minisig_shape() {
        let sig = Minisig::from_bytes(MINISIG.as_bytes()).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(sig.as_str(), MINISIG);
        assert!(
            Minisig::from_bytes(MINISIG.trim_end().as_bytes()).is_ok(),
            "the last newline is optional"
        );

        let bad = |text: &str| Minisig::from_bytes(text.as_bytes()).is_err();
        assert!(bad(""));
        assert!(bad(&MINISIG.replace('\n', "\r\n")), "CR is not allowed");
        assert!(bad(&MINISIG.replace("untrusted comment:", "comment:")));
        assert!(bad(&MINISIG.replace("trusted comment: ", "note: ")));
        assert!(bad(&MINISIG.replace("RUQf6", "RUQf*")), "not base64");
        assert!(bad(&MINISIG.replace("RUQf6", "RUQf")), "wrong length");
        assert!(bad(&format!("{MINISIG}extra\n")), "a fifth line");
        assert!(
            bad(&MINISIG.replace("test.txt", "test\u{1b}.txt")),
            "an escape character"
        );
        assert!(Minisig::from_bytes(&[0xff, 0xfe]).is_err(), "not UTF-8");
        let long = MINISIG.replace("test.txt", &"x".repeat(Minisig::MAX_BYTES));
        assert!(Minisig::from_bytes(long.as_bytes()).is_err_and(|e| e.contains("over 1024")));
    }

    #[test]
    fn sha_and_truncate() {
        let upper = "A".repeat(64);
        assert_eq!(
            upper.parse::<Sha256Hex>().map(|h| h.as_str().to_owned()),
            Ok("a".repeat(64))
        );
        assert!("zz".parse::<Sha256Hex>().is_err());
        assert_eq!(truncate("añb", 2), "añ");
        assert_eq!(hex(&[0, 255]), "00ff");
    }

    #[test]
    fn about_and_labels() {
        assert_eq!(
            "  on the Windows PC  ".parse::<About>().map(About::into_inner),
            Ok("on the Windows PC".to_owned())
        );
        assert!(
            "ñ".repeat(About::MAX_CHARS).parse::<About>().is_ok(),
            "counted in chars, not bytes"
        );
        assert!("x".repeat(About::MAX_CHARS + 1).parse::<About>().is_err());
        assert!("two\nlines".parse::<About>().is_err());
        assert!("".parse::<About>().is_ok());
        assert!("0.1.0".parse::<Label>().is_ok());
        assert!("windows x86_64".parse::<Label>().is_ok());
        assert!("".parse::<Label>().is_err());
        assert!("a;b".parse::<Label>().is_err());
        assert!("1.0.0+build".parse::<Label>().is_err());
        assert!("x".repeat(Label::MAX_CHARS + 1).parse::<Label>().is_err());
    }

    #[test]
    fn cursors_and_times() {
        let c = Cursor {
            created_at: 1_792_847_565,
            id: 42,
        };
        assert_eq!(c.to_string().parse::<Cursor>(), Ok(c));
        for bad in ["", "12", "12.", ".3", "-1.2", "1.-2", "+1.2", "a.b", "1.2.3"] {
            assert!(bad.parse::<Cursor>().is_err(), "{bad}");
        }
        assert_eq!("2026-10-24".parse::<UtcTime>().map(UtcTime::get), Ok(1_792_800_000));
        assert_eq!(
            "2026-10-24T13:12:45Z".parse::<UtcTime>().map(UtcTime::get),
            Ok(1_792_847_565)
        );
        assert_eq!("2000-02-29".parse::<UtcTime>().map(UtcTime::get), Ok(951_782_400));
        for bad in [
            "2026-02-30",
            "2026-13-01",
            "2026-10-24T24:00:00Z",
            "2026-10-24T13:12:45",
            "2026-10-24 13:12:45Z",
            "2026-10-24T13:12:45+00:00",
            "26-10-24",
            "yesterday",
        ] {
            assert!(bad.parse::<UtcTime>().is_err(), "{bad}");
        }
    }

    #[test]
    fn models_and_capabilities() {
        assert_eq!(" Opus ".parse::<Model>().map(Model::into_inner), Ok("opus".to_owned()));
        assert!("claude-sonnet-4.5_x".parse::<Model>().is_ok());
        assert!("m".repeat(Model::MAX_CHARS).parse::<Model>().is_ok());
        assert!("m".repeat(Model::MAX_CHARS + 1).parse::<Model>().is_err());
        for bad in ["", "gpt 5", "opus;rm", "ópus", "a/b"] {
            assert!(bad.parse::<Model>().is_err(), "{bad}");
        }
        assert_eq!(
            "Intel-GPU".parse::<Capability>().map(Capability::into_inner),
            Ok("intel-gpu".to_owned())
        );
        assert!("c".repeat(Capability::MAX_CHARS + 1).parse::<Capability>().is_err());
        assert!("two words".parse::<Capability>().is_err());
    }

    #[test]
    fn profile_names() {
        assert_eq!(
            " App-Test ".parse::<ProfileName>().map(ProfileName::into_inner),
            Ok("app-test".to_owned())
        );
        assert!("p".repeat(ProfileName::MAX_CHARS).parse::<ProfileName>().is_ok());
        assert!("p".repeat(ProfileName::MAX_CHARS + 1).parse::<ProfileName>().is_err());
        for bad in ["", "app_test", "app.test", "../x", "a b", "ñ"] {
            assert!(bad.parse::<ProfileName>().is_err(), "{bad}");
        }
    }
}
