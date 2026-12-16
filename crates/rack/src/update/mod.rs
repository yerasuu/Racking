//! `rack update` (and `--check`) installs the newest `rack` the origin
//! publishes for this build's target, then the newest `racking-mcp` when one is
//! installed next to `rack` (task #138); `rack publish` puts either there.
//!
//! Integrity: the SHA-256 in the origin's manifest guards the transfer (decision
//! #21, option B); the owner's minisign signature, which `rack publish --sig`
//! sends and the origin stores and shows, is checked against the key pinned on
//! this machine (decision #128, `verify`) before the new file ever runs. Without
//! a pinned key whoever controls the origin controls the binary, and `rack
//! update` says so.
//! What this module does guarantee is that a failed update never leaves the
//! machine without a working `rack`: the new file is checked (size, hash, and
//! that it runs and reports the expected version) before it replaces anything.
//! `racking-mcp` gets the same checks, and is never replaced when its own version
//! cannot be read. An MCP server already running keeps the old binary (mapped on
//! Unix, renamed aside on Windows) until its client starts it again.

mod origin;
mod replace;
mod verify;
mod version;

use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use rack::layout::{Install, Layout};

use crate::client::{self, Client, RackError, Result, local};
use origin::{Available, Release};
pub use origin::{Channel, Program};
pub use verify::UpdateKey;
pub use version::Version;

const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// Set by build.rs from Cargo's `TARGET`.
pub const TARGET: &str = env!("RACK_TARGET");
/// The largest `.minisig` file `rack publish --sig` sends; the server holds the same bound.
const SIG_MAX_BYTES: u64 = 1024;
/// A healthy `rack --version` answers at once; this only bounds a broken binary.
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);

/// Why an update stopped, and what the user can do about it.
struct Failure {
    why: String,
    hint: &'static str,
}

pub fn check(c: &Client, channel: Channel) -> Result<()> {
    let current = current()?;
    let manifest = origin::manifest(c)?;
    let available = origin::available(&manifest, Program::Rack, TARGET, channel)?;
    let mut lines = check_lines(&current, &available, channel);
    // Without the running rack's directory there is no installed racking-mcp to compare.
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let installed = installed_mcp(dir);
        let mcp = origin::available(&manifest, Program::RackingMcp, TARGET, channel);
        if let Some(line) = mcp_check_line(&current, &available, channel, &installed, &mcp) {
            lines.push_str(&line);
        }
    }
    rack::out!("{lines}");
    Ok(())
}

/// What is next to the running `rack` under the name `racking-mcp`.
enum Installed {
    Missing,
    /// It is there but does not tell its version; `rack update` leaves it alone.
    Unreadable(String),
    At(Version),
}

fn installed_mcp(dir: &Path) -> Installed {
    installed_mcp_as(dir, None)
}

fn installed_mcp_as(dir: &Path, run_as: Option<(u32, u32)>) -> Installed {
    let exe = dir.join(Program::RackingMcp.exe_name());
    if !exe.is_file() {
        return Installed::Missing;
    }
    match reported_version_as(Program::RackingMcp, &exe, run_as) {
        Ok(v) => Installed::At(v),
        Err(why) => Installed::Unreadable(why),
    }
}

/// The `racking-mcp` line of `rack update --check`, only when it says something the `rack`
/// lines do not: absent when racking-mcp runs the same version as rack and the server
/// offers both the same one, so the output of a machine in step is the one before #138.
fn mcp_check_line(
    current: &Version,
    rack: &Available,
    channel: Channel,
    installed: &Installed,
    mcp: &Result<Available>,
) -> Option<String> {
    let head = format!("racking-mcp ({TARGET})");
    let mcp = match mcp {
        Ok(mcp) => mcp,
        Err(e) => return Some(format!("{head}: {}; rack update leaves it alone\n", one_line(e))),
    };
    let offered = pick(mcp, channel);
    let run = match channel {
        Channel::Stable => "rack update",
        Channel::Pre => "rack update --pre",
    };
    match installed {
        Installed::Missing => offered.map(|r| {
            format!(
                "{head}, available {}: not installed next to rack, rack update leaves it alone\n",
                r.version
            )
        }),
        Installed::Unreadable(why) => Some(format!(
            "{head}: cannot tell its version ({why}); rack update leaves it alone\n"
        )),
        Installed::At(v) => {
            let in_step = *v == *current && offered.map(|r| &r.version) == pick(rack, channel).map(|r| &r.version);
            if in_step {
                return None;
            }
            let head = format!("racking-mcp {v} ({TARGET})");
            Some(match offered {
                None => format!("{head}, available: none published, no update\n"),
                Some(r) if r.version > *v => {
                    format!("{head}, available {}: update available, run `{run}`\n", r.version)
                }
                Some(r) => format!("{head}, available {}: up to date\n", r.version),
            })
        }
    }
}

/// One line on the stable channel; with `--pre`, one per slot, so the test
/// build shows even when it is not the one `rack update --pre` would take.
fn check_lines(current: &Version, available: &Available, channel: Channel) -> String {
    let head = format!("rack {current} ({TARGET})");
    let Channel::Pre = channel else {
        return match &available.stable {
            None => format!("{head}, available: none published, no update\n"),
            Some(r) if r.version > *current => {
                format!("{head}, available {}: update available, run `rack update`\n", r.version)
            }
            Some(r) => format!("{head}, available {}: up to date\n", r.version),
        };
    };
    let stable = match &available.stable {
        None => format!("{head}, stable: none published"),
        Some(r) if r.version > *current => {
            format!("{head}, stable {}: update available, run `rack update`", r.version)
        }
        Some(r) => format!("{head}, stable {}: up to date", r.version),
    };
    let pre = match (&available.pre, &available.stable) {
        (None, _) => format!("{head}, pre: none published"),
        (Some(p), Some(s)) if p.version <= s.version => format!(
            "{head}, pre {}: not newer than stable {}, ignored",
            p.version, s.version
        ),
        (Some(p), _) if p.version > *current => {
            format!("{head}, pre {}: update available, run `rack update --pre`", p.version)
        }
        (Some(p), _) => format!("{head}, pre {}: up to date", p.version),
    };
    format!("{stable}\n{pre}\n")
}

/// The release `rack update` installs on `channel`, if one is newer than `current`.
/// On `Pre` the higher of both slots wins, the stable one on a tie, so a test
/// build `X.Y.Z-N` moves on to its stable `X.Y.Z` once that is published.
fn pick(available: &Available, channel: Channel) -> Option<&Release> {
    let stable = available.stable.as_ref();
    match (channel, stable, available.pre.as_ref()) {
        (Channel::Pre, Some(s), Some(p)) if p.version > s.version => Some(p),
        (Channel::Pre, None, pre) => pre,
        _ => stable,
    }
}

/// How signatures count on one run (decision #128): the key pinned on this machine, if any, and
/// `[update] require_signature` of rack.conf.
pub struct Signing {
    pub key: Option<UpdateKey>,
    /// Unset: a signature is required exactly when a key is pinned.
    pub require: Option<bool>,
}

/// What an update did, for a caller that acts on it (the daemon restarts on a new `rack`).
pub struct Outcome {
    /// The version `rack` was replaced with, if it was.
    pub rack: Option<String>,
    /// How the `racking-mcp` half went; `rack` keeps its update either way.
    pub mcp: Result<()>,
}

/// How `rack root-update` (decision #128, task #131) differs from `rack update`: root replaces
/// root's binaries for the worker of a system install, so it takes only what the pinned key signed,
/// never less than the version the worker asked for, keeps the previous binaries as `.old`, and
/// runs a new binary (its `--version`) only as the worker, never as root.
pub struct AsRoot {
    /// The version in the worker's request: a manifest offering an older one is refused.
    pub at_least: Version,
    /// The worker's uid and gid, for every `--version` run.
    pub run_as: (u32, u32),
}

/// One run of `rack update`: where it says what it does (stdout for the command, the daemon's
/// stderr), and the one warning it gives per run.
struct Run<'a> {
    client: &'a Client,
    signing: &'a Signing,
    /// The origin serves signed binaries only (`signed_only` of the manifest).
    signed_only: bool,
    say: &'a mut dyn FnMut(&str),
    warned: bool,
    /// `rack root-update`'s rules, when root runs it.
    as_root: Option<&'a AsRoot>,
}

impl Run<'_> {
    fn run_as(&self) -> Option<(u32, u32)> {
        self.as_root.map(|r| r.run_as)
    }
}

/// `rack update`: updates the running `rack`, then `racking-mcp` next to it, saying on stdout what
/// it does; a failed `racking-mcp` update is the command's error once `rack` is updated.
pub fn update(c: &Client, channel: Channel, signing: &Signing) -> Result<()> {
    let current = current()?;
    let exe = std::env::current_exe().map_err(|e| {
        failed(
            Program::Rack,
            &current,
            Failure {
                why: format!("cannot locate the running rack: {e}"),
                hint: "download it by hand from GET /dist/manifest",
            },
        )
    })?;
    update_at(c, channel, signing, &exe, &mut |line| rack::outln!("{line}"))?.mcp
}

/// Updates the `rack` at `exe`, then `racking-mcp` next to it (task #138). A failed `rack` update
/// stops there, before `racking-mcp`, and is the error; a failed `racking-mcp` update leaves
/// `rack` updated and is reported in `Outcome::mcp`. Each line it has to say goes to `say`.
pub fn update_at(
    c: &Client,
    channel: Channel,
    signing: &Signing,
    exe: &Path,
    say: &mut dyn FnMut(&str),
) -> Result<Outcome> {
    update_with(c, channel, signing, exe, None, say)
}

/// `rack root-update`'s update of root's `rack` at `exe` and the `racking-mcp` beside it: the
/// stable channel, a pinned key and a signature always required (whatever rack.conf says), the
/// rules of `AsRoot`. Everything else is `update_at`'s.
///
/// # Errors
///
/// No key is pinned or a signature is not required; or as `update_at`.
pub fn update_as_root(
    c: &Client,
    signing: &Signing,
    exe: &Path,
    as_root: &AsRoot,
    say: &mut dyn FnMut(&str),
) -> Result<Outcome> {
    if signing.key.is_none() || signing.require != Some(true) {
        return Err(RackError::Local(
            "the root updater applies signed binaries only, and needs the pinned key /etc/rack/update.pub".to_owned(),
        ));
    }
    update_with(c, Channel::Stable, signing, exe, Some(as_root), say)
}

fn update_with(
    c: &Client,
    channel: Channel,
    signing: &Signing,
    exe: &Path,
    as_root: Option<&AsRoot>,
    say: &mut dyn FnMut(&str),
) -> Result<Outcome> {
    let current = current()?;
    let rack = Program::Rack;
    let read_failure = |e: RackError| {
        failed(
            rack,
            &current,
            Failure {
                why: format!("cannot read the manifest: {}", one_line(&e)),
                hint: "check RACK_URL and RACK_TOKEN with `rack whoami`, then retry",
            },
        )
    };
    let manifest = origin::manifest(c).map_err(read_failure)?;
    let available = origin::available(&manifest, rack, TARGET, channel).map_err(read_failure)?;
    let release = pick(&available, channel).ok_or_else(|| {
        failed(
            rack,
            &current,
            Failure {
                why: format!("no rack published for {TARGET}"),
                hint: "an admin agent publishes one with `rack publish`",
            },
        )
    })?;
    let Some(dir) = exe.parent() else {
        return Err(failed(
            rack,
            &current,
            Failure {
                why: format!("{} has no directory", exe.display()),
                hint: "run rack from its install path",
            },
        ));
    };
    if let Some(r) = as_root
        && release.version < r.at_least
    {
        return Err(failed(
            rack,
            &current,
            Failure {
                why: format!(
                    "the manifest offers {}, older than the requested {}",
                    release.version, r.at_least
                ),
                hint: "the request is only a hint; publish the release it names, or let the daemon ask again",
            },
        ));
    }
    let mut run = Run {
        client: c,
        signing,
        signed_only: origin::signed_only(&manifest),
        say,
        warned: false,
        as_root,
    };
    let mut updated = None;
    if release.version <= current {
        (run.say)(&format!("rack {current} is up to date (available {})", release.version));
    } else {
        run.install_checked(rack, release, exe)
            .map_err(|f| failed(rack, &current, f))?;
        (run.say)(&format!("rack updated {current} -> {}", release.version));
        refresh_details(exe, run.say);
        updated = Some(release.version.to_string());
    }
    let mcp = run.update_mcp(&manifest, channel, dir);
    Ok(Outcome { rack: updated, mcp })
}

impl Run<'_> {
    /// The `racking-mcp` half of `rack update`: only one installed next to `rack`, only
    /// to a newer version than the one it reports, with the checks `rack` gets.
    fn update_mcp(&mut self, manifest: &serde_json::Value, channel: Channel, dir: &Path) -> Result<()> {
        let mcp = Program::RackingMcp;
        let available = origin::available(manifest, mcp, TARGET, channel).map_err(|e| {
            RackError::Local(format!(
                "racking-mcp update failed: {}; racking-mcp left in place (hint: ask the owner to publish it again)",
                one_line(&e)
            ))
        })?;
        let Some(release) = pick(&available, channel) else {
            (self.say)(&format!(
                "racking-mcp: none published for {TARGET}, only rack was updated"
            ));
            return Ok(());
        };
        let exe = dir.join(mcp.exe_name());
        let installed = match installed_mcp_as(dir, self.run_as()) {
            Installed::Missing => {
                (self.say)(&format!(
                    "racking-mcp: not installed next to rack ({}), not updated; `rack install` puts it there",
                    dir.display()
                ));
                return Ok(());
            }
            Installed::Unreadable(why) => {
                return Err(RackError::Local(format!(
                    "racking-mcp update failed: {} does not tell its version ({why}); left in place (hint: \
                     reinstall it with `rack install` from a new release)",
                    exe.display()
                )));
            }
            Installed::At(v) => v,
        };
        if release.version <= installed {
            (self.say)(&format!(
                "racking-mcp {installed} is up to date (available {})",
                release.version
            ));
            return Ok(());
        }
        self.install_checked(mcp, release, &exe)
            .map_err(|f| failed(mcp, &installed, f))?;
        (self.say)(&format!(
            "racking-mcp updated {installed} -> {}; MCP servers already running keep the old one until their \
             client restarts them",
            release.version
        ));
        Ok(())
    }

    /// Downloads `release` of `program` next to `exe`, checks it and puts it in place of `exe`;
    /// removes the download when anything fails, so the old binary stays as it was.
    fn install_checked(&mut self, program: Program, release: &Release, exe: &Path) -> std::result::Result<(), Failure> {
        let Some(dir) = exe.parent() else {
            return Err(Failure {
                why: format!("{} has no directory", exe.display()),
                hint: "run rack from its install path",
            });
        };
        self.before_download(program, release)?;
        // Same directory as the executable, so the final rename never crosses file systems.
        let tmp = dir.join(format!(
            ".{program}-update-{}{}",
            std::process::id(),
            std::env::consts::EXE_SUFFIX
        ));
        let result = self.install(program, release, exe, &tmp);
        if result.is_err()
            && let Err(e) = fs::remove_file(&tmp)
            && e.kind() != io::ErrorKind::NotFound
        {
            eprintln!("rack: could not remove {}: {e}", tmp.display());
        }
        result
    }

    /// Whether `release` may be installed at all, as far as signatures go, before a byte of it is
    /// downloaded: without a pinned key only when nothing asks for a signature (with the run's one
    /// warning), with a key only signed, unless the owner set `require_signature = false`.
    fn before_download(&mut self, program: Program, release: &Release) -> std::result::Result<(), Failure> {
        const PIN: &str = "pin the owner's key with `rack update --set-key FILE` (docs/signing.md)";
        match (&self.signing.key, self.signing.require, release.signature.is_some()) {
            (None, Some(true), _) => Err(Failure {
                why: "rack.conf sets [update] require_signature = true but no update key is pinned".to_owned(),
                hint: PIN,
            }),
            (None, _, _) if self.signed_only => Err(Failure {
                why: "the server publishes signed binaries only, and no update key is pinned here to check them"
                    .to_owned(),
                hint: PIN,
            }),
            (None, _, _) => {
                if !self.warned {
                    self.warned = true;
                    (self.say)(
                        "warning: no update key is pinned (rack update --set-key FILE): this update is checked by \
                         the server's sha256 only, not by the owner's signature",
                    );
                }
                Ok(())
            }
            (Some(_), _, true) => Ok(()),
            (Some(key), Some(false), false) => {
                (self.say)(&format!(
                    "warning: {program} {} is not signed; installed on its sha256 only, since rack.conf sets \
                     [update] require_signature = false (pinned key {})",
                    release.version,
                    key.id()
                ));
                Ok(())
            }
            (Some(key), _, false) => Err(Failure {
                why: format!(
                    "{program} {} is not signed, and this machine pins update key {}",
                    release.version,
                    key.id()
                ),
                hint: "ask the owner to sign it (docs/signing.md) and publish it again with `rack publish --sig`",
            }),
        }
    }

    /// Checks the downloaded file against the manifest's signature with the pinned key, before
    /// anything runs it.
    fn verify(&self, program: Program, release: &Release, tmp: &Path) -> std::result::Result<(), Failure> {
        let (Some(key), Some(signature)) = (&self.signing.key, &release.signature) else {
            return Ok(());
        };
        let bytes = fs::read(tmp).map_err(|e| Failure {
            why: format!("cannot read {}: {e}", tmp.display()),
            hint: "check the permissions of the install directory",
        })?;
        let expect = verify::Expect {
            program,
            version: &release.version,
            target: TARGET,
        };
        verify::verify(key, &bytes, signature, &expect).map_err(|why| Failure {
            why: format!("signature refused: {why}"),
            hint: "do not run it; ask the owner to check the server and publish the signed binary again",
        })
    }

    fn install(
        &mut self,
        program: Program,
        release: &Release,
        exe: &Path,
        tmp: &Path,
    ) -> std::result::Result<(), Failure> {
        const REPUBLISH: &str = "retry; if it repeats, ask the owner to publish the binary again";
        origin::fetch(self.client, TARGET, release, tmp).map_err(|e| Failure {
            why: format!("download: {}", one_line(&e)),
            hint: REPUBLISH,
        })?;
        let size = fs::metadata(tmp).map(|m| m.len()).map_err(|e| Failure {
            why: format!("cannot read {}: {e}", tmp.display()),
            hint: REPUBLISH,
        })?;
        if size != release.size {
            return Err(Failure {
                why: format!("downloaded {size} bytes, the manifest says {}", release.size),
                hint: REPUBLISH,
            });
        }
        let sha = client::sha256_file(tmp).map_err(|e| Failure {
            why: one_line(&e),
            hint: REPUBLISH,
        })?;
        if sha != release.sha256 {
            return Err(Failure {
                why: format!("sha256 {sha} differs from the manifest's {}", release.sha256),
                hint: "do not run it; ask the owner to check the service and publish again",
            });
        }
        self.verify(program, release, tmp)?;
        // The running binary's permissions are the ones that work here (executable on Unix).
        let perms = fs::metadata(exe).map(|m| m.permissions()).map_err(|e| Failure {
            why: format!("cannot read {}: {e}", exe.display()),
            hint: "check the permissions of the install directory",
        })?;
        fs::set_permissions(tmp, perms).map_err(|e| Failure {
            why: format!("cannot make {} executable: {e}", tmp.display()),
            hint: "check the permissions of the install directory",
        })?;
        let reported = reported_version_as(program, tmp, self.run_as()).map_err(|why| Failure {
            why: format!("the new binary does not run: {why}"),
            hint: "it may be built for another platform; ask the owner to publish the right target",
        })?;
        if reported != release.version {
            return Err(Failure {
                why: format!(
                    "the new binary reports {reported}, the manifest says {}",
                    release.version
                ),
                hint: "ask the owner to publish the binary with its own version",
            });
        }
        let old = exe.with_file_name(format!("{program}.old"));
        let replaced = if rack::platform::RUNNING_EXE_LOCKED {
            replace::replace_windows(tmp, exe, &old)
        } else if self.as_root.is_some() {
            // The owner can go back by hand (`mv rack.old rack`) until the next update.
            replace::keep_old(exe, &old).and_then(|()| replace::replace_unix(tmp, exe))
        } else {
            replace::replace_unix(tmp, exe)
        };
        replaced.map_err(|why| Failure {
            why,
            hint: "check the permissions of the install directory",
        })
    }
}

/// The update key pinned on this machine (`Layout::update_key`), if any. It must pass the rule of
/// the owner's files (`Layout::owner_writes`: mode 600 in a user install, root's in a system one),
/// since whoever can rewrite it decides which binaries pass. No config directory: none pinned.
///
/// # Errors
///
/// The file exists but fails that rule, cannot be read, or is not a minisign public key.
pub fn pinned_key(layout: &Layout) -> Result<Option<UpdateKey>> {
    let Ok(path) = layout.update_key() else {
        return Ok(None);
    };
    match fs::metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(local(&format!("read the update key {}", path.display()), e)),
        Ok(meta) if !meta.is_file() => {
            return Err(RackError::Local(format!(
                "the update key {} is not a file",
                path.display()
            )));
        }
        Ok(_) => {}
    }
    if let Some(why) = layout.owner_writes().check(&path) {
        return Err(RackError::Local(format!("the update key cannot be trusted: {why}")));
    }
    read_key(&path).map(Some)
}

/// A minisign public key file, at most `verify::KEY_MAX_BYTES`.
///
/// # Errors
///
/// The file cannot be read, is too large, or is not a minisign public key.
pub fn read_key(path: &Path) -> Result<UpdateKey> {
    let shown = path.display();
    let file = fs::File::open(path).map_err(|e| local(&format!("read the update key {shown}"), e))?;
    let mut text = String::new();
    file.take(verify::KEY_MAX_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| RackError::Local(format!("{shown}: not a minisign public key ({e})")))?;
    if text.len() as u64 > verify::KEY_MAX_BYTES {
        return Err(RackError::Local(format!(
            "{shown}: over {} bytes, not a minisign public key",
            verify::KEY_MAX_BYTES
        )));
    }
    UpdateKey::parse(&text).map_err(|why| RackError::Local(format!("{shown}: {why}")))
}

/// `rack update --set-key FILE`: pins the owner's minisign public key for this user's install
/// (mode 600, atomically). A system install's key is root's file, which root puts there.
pub fn set_key(layout: &Layout, file: &Path) -> Result<()> {
    let path = layout.update_key()?;
    if layout.install() != Install::User {
        return Err(RackError::Usage(format!(
            "rack update --set-key is for a user install; in a system install the key is root's {}: as root, \
             `install -o root -g root -m 644 FILE {}`",
            path.display(),
            path.display()
        )));
    }
    let key = read_key(file).map_err(|e| match e {
        RackError::Local(m) => RackError::Usage(format!("--set-key {m}")),
        other => other,
    })?;
    let before = pinned_key(layout).ok().flatten();
    if let Some(dir) = path.parent() {
        layout.dirs().check(dir)?;
    }
    rack::policy::journal::write_private(&path, &key.file_text()).map_err(RackError::Local)?;
    let replaced = match before {
        Some(old) if old.id() != key.id() => format!(" (it replaces key {})", old.id()),
        Some(_) => " (the same key as before)".to_owned(),
        None => String::new(),
    };
    rack::outln!("pinned update key {} in {}{replaced}", key.id(), path.display());
    Ok(())
}

/// `rack update --show-key`: the pinned key's id, or that none is pinned.
pub fn show_key(layout: &Layout) -> Result<()> {
    let path = layout.update_key()?;
    match pinned_key(layout)? {
        Some(key) => rack::outln!("update key {} ({})", key.id(), path.display()),
        None => rack::outln!(
            "no update key pinned ({}): rack update checks the server's sha256 only; pin the owner's key with \
             `rack update --set-key FILE`",
            path.display()
        ),
    }
    Ok(())
}

/// What `rack publish` sends besides the file.
pub struct Publish<'a> {
    pub program: Program,
    pub target: &'a str,
    pub version: Option<&'a str>,
    /// The `.minisig` file `minisign -Sm FILE` wrote; the server stores and shows it.
    pub sig: Option<&'a Path>,
}

/// `rack publish`: uploads `file` as the release of `program` for `target`. Without
/// `version`, the file's own `--version` output names it.
pub fn publish(c: &Client, p: &Publish<'_>, file: &Path) -> Result<()> {
    let Publish {
        program,
        target,
        version,
        sig,
    } = *p;
    // The target goes into the URL path; the service checks it against its list of targets.
    if target.is_empty()
        || !target
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(RackError::Usage(format!("--target `{target}` must be a target triple")));
    }
    let version: Version = match version {
        Some(v) => v.parse().map_err(|e| RackError::Usage(format!("--version: {e}")))?,
        None => reported_version(program, file).map_err(|why| {
            RackError::Usage(format!(
                "pass --version: {} does not run here to tell its own ({why})",
                file.display()
            ))
        })?,
    };
    let sig_hex = sig.map(read_signature).transpose()?.map(|text| hex(text.as_bytes()));
    if version.is_prerelease() || sig_hex.is_some() || program != Program::Rack {
        let support = origin::support(c)?;
        // A service from before programs knows no racking-mcp path; say why before the upload.
        if program != Program::Rack && !support.programs {
            return Err(RackError::Local(format!(
                "the server distributes rack only and has no place for {program}; update racking-server first"
            )));
        }
        // A service from before the test slot stores every upload as the release, so a
        // test build sent there would reach everyone running a plain `rack update`.
        if version.is_prerelease() && !support.test_slot {
            return Err(RackError::Local(format!(
                "the server keeps no test builds apart and would publish {version} as the stable release; \
                 update racking-server first, or publish a stable X.Y.Z"
            )));
        }
        if sig_hex.is_some() && !support.signatures {
            return Err(RackError::Local(
                "the server does not store signatures and would publish the binary unsigned; update \
                 racking-server first, or publish without --sig"
                    .to_owned(),
            ));
        }
    }
    let v = version.to_string();
    let mut headers = vec![("X-Version", v.as_str())];
    if let Some(sig) = &sig_hex {
        headers.push(("X-Minisig", sig));
    }
    // The program is the file segment, which a server from before programs refuses for
    // anything but rack, rather than a query parameter it would ignore.
    let published: Value = c.put_file(&format!("/dist/{target}/{program}"), file, &headers)?;
    let signed = !published["signature"].is_null();
    if sig_hex.is_some() && !signed {
        return Err(RackError::Local(format!(
            "the server published {program} {v} for {target} without the signature; publish it again \
             with a racking-server that stores signatures"
        )));
    }
    rack::outln!(
        "published {program} {v} for {target} in the {} slot: {} bytes, sha256 {}, {}",
        published["slot"].as_str().unwrap_or("stable"),
        published["size"],
        published["sha256"].as_str().unwrap_or("?"),
        if signed { "signed" } else { "unsigned" }
    );
    Ok(())
}

/// Reads a `.minisig` file for `--sig`: at most `SIG_MAX_BYTES`, UTF-8 text with
/// no control characters but tabs and newlines. The server checks the minisign
/// shape itself; this catches a wrong file (the binary, a key) before the upload.
fn read_signature(path: &Path) -> Result<String> {
    let shown = path.display();
    let file = fs::File::open(path).map_err(|e| RackError::Local(format!("--sig {shown}: {e}")))?;
    let mut bytes = Vec::new();
    file.take(SIG_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| RackError::Local(format!("--sig {shown}: {e}")))?;
    if bytes.len() as u64 > SIG_MAX_BYTES {
        return Err(RackError::Usage(format!(
            "--sig {shown} is over {SIG_MAX_BYTES} bytes: pass the .minisig file `minisign -Sm FILE` wrote"
        )));
    }
    match String::from_utf8(bytes) {
        Ok(text) if !text.is_empty() && !text.chars().any(|c| c.is_control() && c != '\n' && c != '\t') => Ok(text),
        _ => Err(RackError::Usage(format!(
            "--sig {shown} is not text: pass the .minisig file `minisign -Sm FILE` wrote"
        ))),
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

pub fn print_version() {
    rack::outln!("{}", version_line(CURRENT));
}

/// What `rack --version` prints and `reported_version` reads back: the whole
/// version, pre-release part included, since `rack update` checks the new binary by it.
fn version_line(version: &str) -> String {
    format!("rack {version}")
}

/// Runs `exe --version` with a deadline and reads the `PROGRAM X.Y.Z` it prints.
fn reported_version(program: Program, exe: &Path) -> std::result::Result<Version, String> {
    reported_version_as(program, exe, None)
}

/// `reported_version`, as `run_as` (uid, gid) when given.
fn reported_version_as(
    program: Program,
    exe: &Path,
    run_as: Option<(u32, u32)>,
) -> std::result::Result<Version, String> {
    parse_reported(program, &run_briefly_as(exe, &["--version"], run_as)?)
}

/// Runs `exe ARGS` with a deadline (`VERSION_TIMEOUT`) and returns the start of what it printed.
fn run_briefly(exe: &Path, args: &[&str]) -> std::result::Result<String, String> {
    run_briefly_as(exe, args, None)
}

/// `run_briefly`; with `run_as`, as that uid and gid with no supplementary group, an empty
/// environment but a system `PATH`, in `/`: what root starts from a new binary gets none of root's
/// rights or context.
fn run_briefly_as(exe: &Path, args: &[&str], run_as: Option<(u32, u32)>) -> std::result::Result<String, String> {
    let what = args.join(" ");
    let mut cmd = Command::new(exe);
    if let Some((uid, gid)) = run_as {
        cmd.env_clear().env("PATH", "/usr/bin:/bin").current_dir("/");
        rack::platform::run_as(&mut cmd, uid, gid).map_err(|e| e.to_string())?;
    }
    let mut child = cmd
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + VERSION_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{what} did not answer in {} s", VERSION_TIMEOUT.as_secs()));
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    if !status.success() {
        return Err(format!("{what} failed ({status})"));
    }
    let mut out = String::new();
    if let Some(stdout) = child.stdout.take() {
        stdout
            .take(4096)
            .read_to_string(&mut out)
            .map_err(|e| format!("{what} output: {e}"))?;
    }
    Ok(out)
}

/// After an update: the new binary rewrites the details file of the global instructions
/// (`rack guide --refresh`), since only it holds the new text. A failure leaves the update done
/// and says so; the next `rack daemon` start or `rack install --verify` tries again.
fn refresh_details(exe: &Path, say: &mut dyn FnMut(&str)) {
    match run_briefly(exe, &["guide", "--refresh"]) {
        Ok(out) => {
            if let Some(line) = out.lines().next().filter(|l| !l.trim().is_empty()) {
                say(line);
            }
        }
        Err(why) => say(&format!(
            "note: the agent guide was not refreshed ({why}); run `rack guide --refresh`"
        )),
    }
}

fn parse_reported(program: Program, out: &str) -> std::result::Result<Version, String> {
    let line = out.lines().next().unwrap_or_default().trim();
    line.strip_prefix(program.name())
        .and_then(|rest| rest.strip_prefix(' '))
        .ok_or_else(|| {
            format!(
                "--version printed `{}`, not `{program} X.Y.Z`",
                line.chars().take(60).collect::<String>()
            )
        })?
        .parse()
}

fn current() -> Result<Version> {
    CURRENT
        .parse()
        .map_err(|e| RackError::Local(format!("this build's own version: {e}")))
}

fn failed(program: Program, current: &Version, f: Failure) -> RackError {
    let what = match program {
        Program::Rack => "update failed",
        Program::RackingMcp => "racking-mcp update failed",
    };
    RackError::Local(format!(
        "{what}: {}; {program} {current} left in place (hint: {})",
        f.why, f.hint
    ))
}

fn one_line(e: &RackError) -> String {
    e.to_string().replace('\n', "; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_files_are_bounded_text() {
        let dir = std::env::temp_dir().join(format!("rack-sig-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        let minisig = include_str!("../../../../testdata/test.minisig");
        let write = |name: &str, bytes: &[u8]| {
            let path = dir.join(name);
            fs::write(&path, bytes).expect("write");
            path
        };
        let good = write("good.minisig", minisig.as_bytes());
        assert_eq!(read_signature(&good).ok().as_deref(), Some(minisig));
        assert_eq!(hex(b"\n\xff"), "0aff");

        let big = write("big.minisig", &[b'a'; 1025]);
        assert!(matches!(read_signature(&big), Err(RackError::Usage(m)) if m.contains("over 1024 bytes")));
        let at_limit = write("limit.minisig", &[b'a'; 1024]);
        assert!(
            read_signature(&at_limit).is_ok(),
            "the bound is inclusive; the server judges the shape"
        );
        let binary = write("rack", b"\x7fELF\x02\x01\x01\x00");
        assert!(matches!(read_signature(&binary), Err(RackError::Usage(m)) if m.contains("not text")));
        let crlf = write("crlf.minisig", minisig.replace('\n', "\r\n").as_bytes());
        assert!(matches!(read_signature(&crlf), Err(RackError::Usage(_))));
        let empty = write("empty.minisig", b"");
        assert!(matches!(read_signature(&empty), Err(RackError::Usage(_))));
        assert!(matches!(read_signature(&dir.join("missing")), Err(RackError::Local(_))));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reported_version_lines() {
        assert_eq!(
            parse_reported(Program::Rack, "rack 1.2.3\n").map(|v| v.to_string()),
            Ok("1.2.3".to_owned())
        );
        assert!(parse_reported(Program::Rack, "racking-server 1.2.3\n").is_err());
        assert!(parse_reported(Program::Rack, "racking-mcp 1.2.3\n").is_err());
        assert!(parse_reported(Program::Rack, "").is_err());
        assert!(parse_reported(Program::Rack, "rack latest").is_err());
        assert_eq!(
            parse_reported(Program::RackingMcp, "racking-mcp 1.2.3-1\n").map(|v| v.to_string()),
            Ok("1.2.3-1".to_owned())
        );
        assert!(parse_reported(Program::RackingMcp, "rack 1.2.3\n").is_err());
        assert!(parse_reported(Program::RackingMcp, "racking-mcp1.2.3\n").is_err());
    }

    #[test]
    fn own_version_and_target() {
        assert!(current().is_ok());
        assert!(!TARGET.is_empty(), "build.rs embeds the target triple");
    }

    #[test]
    fn version_line_keeps_the_prerelease_part() {
        // What a binary built with `version = "0.1.4-1"` prints, and reads back when it is the new one.
        assert_eq!(version_line("0.1.4-1"), "rack 0.1.4-1");
        assert_eq!(
            parse_reported(Program::Rack, &format!("{}\n", version_line("0.1.4-1"))).map(|v| v.to_string()),
            Ok("0.1.4-1".to_owned())
        );
        assert_eq!(version_line(CURRENT), format!("rack {}", env!("CARGO_PKG_VERSION")));
    }

    fn v(s: &str) -> Version {
        s.parse().unwrap_or_else(|e: String| panic!("{e}"))
    }

    fn release(version: &str, channel: Channel) -> Release {
        Release {
            version: v(version),
            channel,
            file: "rack".to_owned(),
            size: 1,
            sha256: "0".repeat(64),
            signature: None,
        }
    }

    fn offer(stable: Option<&str>, pre: Option<&str>) -> Available {
        Available {
            stable: stable.map(|s| release(s, Channel::Stable)),
            pre: pre.map(|p| release(p, Channel::Pre)),
        }
    }

    fn picked(available: &Available, channel: Channel) -> Option<String> {
        pick(available, channel).map(|r| r.version.to_string())
    }

    #[test]
    fn pick_follows_the_channel() {
        let both = offer(Some("0.1.3"), Some("0.1.4-2"));
        assert_eq!(picked(&both, Channel::Stable).as_deref(), Some("0.1.3"));
        assert_eq!(picked(&both, Channel::Pre).as_deref(), Some("0.1.4-2"));
        assert!(pick(&both, Channel::Pre).is_some_and(|r| r.channel == Channel::Pre));

        // Once 0.1.4 is out, the stale 0.1.4-2 left in the pre slot is passed over.
        let released = offer(Some("0.1.4"), Some("0.1.4-2"));
        assert_eq!(picked(&released, Channel::Pre).as_deref(), Some("0.1.4"));
        assert!(pick(&released, Channel::Pre).is_some_and(|r| r.channel == Channel::Stable));
        let tie = offer(Some("0.1.4"), Some("0.1.4"));
        assert!(pick(&tie, Channel::Pre).is_some_and(|r| r.channel == Channel::Stable));

        assert_eq!(
            picked(&offer(None, Some("0.1.4-1")), Channel::Pre).as_deref(),
            Some("0.1.4-1")
        );
        assert_eq!(picked(&offer(None, Some("0.1.4-1")), Channel::Stable), None);
        assert_eq!(picked(&offer(None, None), Channel::Pre), None);
    }

    #[test]
    fn a_test_build_updates_to_its_stable_release() {
        // Running 0.1.4-1, the default channel installs 0.1.4 because 0.1.4 > 0.1.4-1.
        let running = v("0.1.4-1");
        let released = offer(Some("0.1.4"), Some("0.1.4-1"));
        for channel in [Channel::Stable, Channel::Pre] {
            assert!(pick(&released, channel).is_some_and(|r| r.version > running));
        }
        // And never steps back to an older stable one.
        let older = offer(Some("0.1.3"), Some("0.1.4-1"));
        assert!(pick(&older, Channel::Stable).is_some_and(|r| r.version < running));
    }

    #[test]
    fn check_prints_one_line_per_channel() {
        let head = format!("rack 0.1.3 ({TARGET})");
        let both = offer(Some("0.1.3"), Some("0.1.4-2"));
        assert_eq!(
            check_lines(&v("0.1.3"), &both, Channel::Stable),
            format!("{head}, available 0.1.3: up to date\n")
        );
        assert_eq!(
            check_lines(&v("0.1.3"), &both, Channel::Pre),
            format!(
                "{head}, stable 0.1.3: up to date\n\
                 {head}, pre 0.1.4-2: update available, run `rack update --pre`\n"
            )
        );
        assert_eq!(
            check_lines(&v("0.1.3"), &offer(Some("0.1.4"), Some("0.1.4-2")), Channel::Pre),
            format!(
                "{head}, stable 0.1.4: update available, run `rack update`\n\
                 {head}, pre 0.1.4-2: not newer than stable 0.1.4, ignored\n"
            )
        );
        assert_eq!(
            check_lines(&v("0.1.3"), &offer(None, None), Channel::Pre),
            format!("{head}, stable: none published\n{head}, pre: none published\n")
        );
    }

    #[test]
    fn the_mcp_check_line_shows_only_when_it_differs() {
        let rack = offer(Some("0.2.0"), None);
        let at = |s: &str| Installed::At(v(s));
        let mcp = |stable: Option<&str>| -> Result<Available> { Ok(offer(stable, None)) };
        let line = |installed: &Installed, offered: &Result<Available>| {
            mcp_check_line(&v("0.1.0"), &rack, Channel::Stable, installed, offered)
        };
        // In step with rack: nothing added, the output is the one before racking-mcp updates.
        assert_eq!(line(&at("0.1.0"), &mcp(Some("0.2.0"))), None);
        assert_eq!(line(&Installed::Missing, &mcp(None)), None);
        assert_eq!(
            line(&at("0.1.0"), &mcp(None)),
            Some(format!(
                "racking-mcp 0.1.0 ({TARGET}), available: none published, no update\n"
            ))
        );
        assert_eq!(
            line(&at("0.0.9"), &mcp(Some("0.2.0"))),
            Some(format!(
                "racking-mcp 0.0.9 ({TARGET}), available 0.2.0: update available, run `rack update`\n"
            ))
        );
        assert_eq!(
            line(&at("0.2.0"), &mcp(Some("0.2.0"))),
            Some(format!("racking-mcp 0.2.0 ({TARGET}), available 0.2.0: up to date\n"))
        );
        assert!(
            line(&Installed::Missing, &mcp(Some("0.2.0"))).is_some_and(|l| l.contains("not installed next to rack"))
        );
        assert!(
            line(&Installed::Unreadable("exit 1".to_owned()), &mcp(Some("0.2.0")))
                .is_some_and(|l| l.contains("cannot tell its version (exit 1)"))
        );
        let broken = Err(RackError::Transport("the update manifest is invalid: x".to_owned()));
        assert!(line(&at("0.1.0"), &broken).is_some_and(|l| l.contains("leaves it alone")));
        assert!(
            mcp_check_line(&v("0.1.0"), &rack, Channel::Pre, &at("0.0.9"), &mcp(Some("0.2.0")))
                .is_some_and(|l| l.ends_with("run `rack update --pre`\n"))
        );
    }
}
