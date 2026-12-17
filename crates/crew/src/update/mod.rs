//! `crew update` (and `--check`) installs the newest `crew` the origin
//! publishes for this build's target, then the newest `crewwire-mcp` when one is
//! installed next to `crew` (task #138); `crew publish` puts either there.
//!
//! Integrity: the SHA-256 in the origin's manifest guards the transfer (decision
//! #21, option B); the owner's minisign signature, which `crew publish --sig`
//! sends and the origin stores and shows, is checked against the key pinned on
//! this machine (decision #128, `verify`) before the new file ever runs. Without
//! a pinned key whoever controls the origin controls the binary, and `crew
//! update` says so.
//! What this module does guarantee is that a failed update never leaves the
//! machine without a working `crew`: the new file is checked (size, hash, and
//! that it runs and reports the expected version) before it replaces anything.
//! `crewwire-mcp` gets the same checks, and is never replaced when its own version
//! cannot be read. An MCP server already running keeps the old binary (mapped on
//! Unix, renamed aside on Windows) until its client starts it again.

mod offer;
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

use crew::layout::{Install, Layout};

use crate::client::{self, Client, CrewError, Result, local};
pub use offer::offered;
use origin::{Available, Release};
pub use origin::{Channel, Program};
pub use verify::UpdateKey;
pub use version::Version;

const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// Set by build.rs from Cargo's `TARGET`.
pub const TARGET: &str = env!("CREW_TARGET");
/// The largest `.minisig` file `crew publish --sig` sends; the server holds the same bound.
const SIG_MAX_BYTES: u64 = 1024;
/// A healthy `crew --version` answers at once; this only bounds a broken binary.
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);

/// Why an update stopped, and what the user can do about it.
struct Failure {
    why: String,
    hint: &'static str,
}

pub fn check(c: &Client, channel: Channel) -> Result<()> {
    let current = current()?;
    let manifest = origin::manifest(c)?;
    let available = origin::available(&manifest, Program::Crew, TARGET, channel)?;
    let mut lines = check_lines(&current, &available, channel);
    // Without the running crew's directory there is no installed crewwire-mcp to compare.
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let installed = installed_mcp(dir);
        let mcp = origin::available(&manifest, Program::CrewwireMcp, TARGET, channel);
        if let Some(line) = mcp_check_line(&current, &available, channel, &installed, &mcp) {
            lines.push_str(&line);
        }
    }
    crew::out!("{lines}");
    Ok(())
}

/// What is next to the running `crew` under the name `crewwire-mcp`.
enum Installed {
    Missing,
    /// It is there but does not tell its version; `crew update` leaves it alone.
    Unreadable(String),
    At(Version),
}

fn installed_mcp(dir: &Path) -> Installed {
    installed_mcp_as(dir, None)
}

fn installed_mcp_as(dir: &Path, run_as: Option<(u32, u32)>) -> Installed {
    let exe = dir.join(Program::CrewwireMcp.exe_name());
    if !exe.is_file() {
        return Installed::Missing;
    }
    match reported_version_as(Program::CrewwireMcp, &exe, run_as) {
        Ok(v) => Installed::At(v),
        Err(why) => Installed::Unreadable(why),
    }
}

/// The `crewwire-mcp` line of `crew update --check`, only when it says something the `crew`
/// lines do not: absent when crewwire-mcp runs the same version as crew and the server
/// offers both the same one, so the output of a machine in step is the one before #138.
fn mcp_check_line(
    current: &Version,
    crew: &Available,
    channel: Channel,
    installed: &Installed,
    mcp: &Result<Available>,
) -> Option<String> {
    let head = format!("crewwire-mcp ({TARGET})");
    let mcp = match mcp {
        Ok(mcp) => mcp,
        Err(e) => return Some(format!("{head}: {}; crew update leaves it alone\n", one_line(e))),
    };
    let offered = pick(mcp, channel);
    let run = match channel {
        Channel::Stable => "crew update",
        Channel::Pre => "crew update --pre",
    };
    match installed {
        Installed::Missing => offered.map(|r| {
            format!(
                "{head}, available {}: not installed next to crew, crew update leaves it alone\n",
                r.version
            )
        }),
        Installed::Unreadable(why) => Some(format!(
            "{head}: cannot tell its version ({why}); crew update leaves it alone\n"
        )),
        Installed::At(v) => {
            let in_step = *v == *current && offered.map(|r| &r.version) == pick(crew, channel).map(|r| &r.version);
            if in_step {
                return None;
            }
            let head = format!("crewwire-mcp {v} ({TARGET})");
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
/// build shows even when it is not the one `crew update --pre` would take.
fn check_lines(current: &Version, available: &Available, channel: Channel) -> String {
    let head = format!("crew {current} ({TARGET})");
    let Channel::Pre = channel else {
        return match &available.stable {
            None => format!("{head}, available: none published, no update\n"),
            Some(r) if r.version > *current => {
                format!("{head}, available {}: update available, run `crew update`\n", r.version)
            }
            Some(r) => format!("{head}, available {}: up to date\n", r.version),
        };
    };
    let stable = match &available.stable {
        None => format!("{head}, stable: none published"),
        Some(r) if r.version > *current => {
            format!("{head}, stable {}: update available, run `crew update`", r.version)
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
            format!("{head}, pre {}: update available, run `crew update --pre`", p.version)
        }
        (Some(p), _) => format!("{head}, pre {}: up to date", p.version),
    };
    format!("{stable}\n{pre}\n")
}

/// The release `crew update` installs on `channel`, if one is newer than `current`.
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
/// `[update] require_signature` of crew.conf.
pub struct Signing {
    pub key: Option<UpdateKey>,
    /// Unset: a signature is required exactly when a key is pinned.
    pub require: Option<bool>,
}

/// What an update did, for a caller that acts on it (the daemon restarts on a new `crew`).
pub struct Outcome {
    /// The version `crew` was replaced with, if it was.
    pub crew: Option<String>,
    /// How the `crewwire-mcp` half went; `crew` keeps its update either way.
    pub mcp: Result<()>,
}

/// How `crew root-update` (decision #128, task #131) differs from `crew update`: root replaces
/// root's binaries for the worker of a system install, so it takes only what the pinned key signed,
/// never less than the version the worker asked for, keeps the previous binaries as `.old`, and
/// runs a new binary (its `--version`) only as the worker, never as root.
pub struct AsRoot {
    /// The version in the worker's request: a manifest offering an older one is refused.
    pub at_least: Version,
    /// The worker's uid and gid, for every `--version` run.
    pub run_as: (u32, u32),
    /// `Pre` only when root's own crew.conf says `[update] pre = true`; on `Pre` a stable release
    /// newer than the test build still wins (`pick`).
    pub channel: Channel,
}

/// One run of `crew update`: where it says what it does (stdout for the command, the daemon's
/// stderr), and the one warning it gives per run.
struct Run<'a> {
    client: &'a Client,
    signing: &'a Signing,
    /// The origin serves signed binaries only (`signed_only` of the manifest).
    signed_only: bool,
    say: &'a mut dyn FnMut(&str),
    warned: bool,
    /// `crew root-update`'s rules, when root runs it.
    as_root: Option<&'a AsRoot>,
}

impl Run<'_> {
    fn run_as(&self) -> Option<(u32, u32)> {
        self.as_root.map(|r| r.run_as)
    }
}

/// `crew update`: updates the running `crew`, then `crewwire-mcp` next to it, saying on stdout what
/// it does; a failed `crewwire-mcp` update is the command's error once `crew` is updated.
pub fn update(c: &Client, channel: Channel, signing: &Signing) -> Result<()> {
    let current = current()?;
    let exe = std::env::current_exe().map_err(|e| {
        failed(
            Program::Crew,
            &current,
            Failure {
                why: format!("cannot locate the running crew: {e}"),
                hint: "download it by hand from GET /dist/manifest",
            },
        )
    })?;
    update_at(c, channel, signing, &exe, &mut |line| crew::outln!("{line}"))?.mcp
}

/// Updates the `crew` at `exe`, then `crewwire-mcp` next to it (task #138). A failed `crew` update
/// stops there, before `crewwire-mcp`, and is the error; a failed `crewwire-mcp` update leaves
/// `crew` updated and is reported in `Outcome::mcp`. Each line it has to say goes to `say`.
pub fn update_at(
    c: &Client,
    channel: Channel,
    signing: &Signing,
    exe: &Path,
    say: &mut dyn FnMut(&str),
) -> Result<Outcome> {
    update_with(c, channel, signing, exe, None, say)
}

/// `crew root-update`'s update of root's `crew` at `exe` and the `crewwire-mcp` beside it: the
/// channel of `AsRoot`, a pinned key and a signature always required (whatever crew.conf says),
/// the rules of `AsRoot`. Everything else is `update_at`'s.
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
        return Err(CrewError::Local(
            "the root updater applies signed binaries only, and needs the pinned key /etc/crew/update.pub".to_owned(),
        ));
    }
    update_with(c, as_root.channel, signing, exe, Some(as_root), say)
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
    let crew = Program::Crew;
    let read_failure = |e: CrewError| {
        failed(
            crew,
            &current,
            Failure {
                why: format!("cannot read the manifest: {}", one_line(&e)),
                hint: "check CREW_URL and CREW_TOKEN with `crew whoami`, then retry",
            },
        )
    };
    let manifest = origin::manifest(c).map_err(read_failure)?;
    let available = origin::available(&manifest, crew, TARGET, channel).map_err(read_failure)?;
    let release = pick(&available, channel).ok_or_else(|| {
        failed(
            crew,
            &current,
            Failure {
                why: format!("no crew published for {TARGET}"),
                hint: "an admin agent publishes one with `crew publish`",
            },
        )
    })?;
    let Some(dir) = exe.parent() else {
        return Err(failed(
            crew,
            &current,
            Failure {
                why: format!("{} has no directory", exe.display()),
                hint: "run crew from its install path",
            },
        ));
    };
    if let Some(r) = as_root
        && release.version < r.at_least
    {
        return Err(failed(
            crew,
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
        (run.say)(&format!("crew {current} is up to date (available {})", release.version));
    } else {
        run.install_checked(crew, release, exe)
            .map_err(|f| failed(crew, &current, f))?;
        (run.say)(&format!("crew updated {current} -> {}", release.version));
        refresh_details(exe, run.say);
        updated = Some(release.version.to_string());
    }
    let mcp = run.update_mcp(&manifest, channel, dir);
    Ok(Outcome { crew: updated, mcp })
}

impl Run<'_> {
    /// The `crewwire-mcp` half of `crew update`: only one installed next to `crew`, only
    /// to a newer version than the one it reports, with the checks `crew` gets.
    fn update_mcp(&mut self, manifest: &serde_json::Value, channel: Channel, dir: &Path) -> Result<()> {
        let mcp = Program::CrewwireMcp;
        let available = origin::available(manifest, mcp, TARGET, channel).map_err(|e| {
            CrewError::Local(format!(
                "crewwire-mcp update failed: {}; crewwire-mcp left in place (hint: ask the owner to publish it again)",
                one_line(&e)
            ))
        })?;
        let Some(release) = pick(&available, channel) else {
            (self.say)(&format!(
                "crewwire-mcp: none published for {TARGET}, only crew was updated"
            ));
            return Ok(());
        };
        let exe = dir.join(mcp.exe_name());
        let installed = match installed_mcp_as(dir, self.run_as()) {
            Installed::Missing => {
                (self.say)(&format!(
                    "crewwire-mcp: not installed next to crew ({}), not updated; `crew install` puts it there",
                    dir.display()
                ));
                return Ok(());
            }
            Installed::Unreadable(why) => {
                return Err(CrewError::Local(format!(
                    "crewwire-mcp update failed: {} does not tell its version ({why}); left in place (hint: \
                     reinstall it with `crew install` from a new release)",
                    exe.display()
                )));
            }
            Installed::At(v) => v,
        };
        if release.version <= installed {
            (self.say)(&format!(
                "crewwire-mcp {installed} is up to date (available {})",
                release.version
            ));
            return Ok(());
        }
        self.install_checked(mcp, release, &exe)
            .map_err(|f| failed(mcp, &installed, f))?;
        (self.say)(&format!(
            "crewwire-mcp updated {installed} -> {}; MCP servers already running keep the old one until their \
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
                hint: "run crew from its install path",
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
            eprintln!("crew: could not remove {}: {e}", tmp.display());
        }
        result
    }

    /// Whether `release` may be installed at all, as far as signatures go, before a byte of it is
    /// downloaded: without a pinned key only when nothing asks for a signature (with the run's one
    /// warning), with a key only signed, unless the owner set `require_signature = false`.
    fn before_download(&mut self, program: Program, release: &Release) -> std::result::Result<(), Failure> {
        const PIN: &str = "pin the owner's key with `crew update --set-key FILE` (docs/signing.md)";
        match (&self.signing.key, self.signing.require, release.signature.is_some()) {
            (None, Some(true), _) => Err(Failure {
                why: "crew.conf sets [update] require_signature = true but no update key is pinned".to_owned(),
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
                        "warning: no update key is pinned (crew update --set-key FILE): this update is checked by \
                         the server's sha256 only, not by the owner's signature",
                    );
                }
                Ok(())
            }
            (Some(_), _, true) => Ok(()),
            (Some(key), Some(false), false) => {
                (self.say)(&format!(
                    "warning: {program} {} is not signed; installed on its sha256 only, since crew.conf sets \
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
                hint: "ask the owner to sign it (docs/signing.md) and publish it again with `crew publish --sig`",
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
        let replaced = if crew::platform::RUNNING_EXE_LOCKED {
            replace::replace_windows(tmp, exe, &old)
        } else if self.as_root.is_some() {
            // The owner can go back by hand (`mv crew.old crew`) until the next update.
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
            return Err(CrewError::Local(format!(
                "the update key {} is not a file",
                path.display()
            )));
        }
        Ok(_) => {}
    }
    if let Some(why) = layout.owner_writes().check(&path) {
        return Err(CrewError::Local(format!("the update key cannot be trusted: {why}")));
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
        .map_err(|e| CrewError::Local(format!("{shown}: not a minisign public key ({e})")))?;
    if text.len() as u64 > verify::KEY_MAX_BYTES {
        return Err(CrewError::Local(format!(
            "{shown}: over {} bytes, not a minisign public key",
            verify::KEY_MAX_BYTES
        )));
    }
    UpdateKey::parse(&text).map_err(|why| CrewError::Local(format!("{shown}: {why}")))
}

/// `crew update --set-key FILE`: pins the owner's minisign public key for this user's install
/// (mode 600, atomically). A system install's key is root's file, which root puts there.
pub fn set_key(layout: &Layout, file: &Path) -> Result<()> {
    let path = layout.update_key()?;
    if layout.install() != Install::User {
        return Err(CrewError::Usage(format!(
            "crew update --set-key is for a user install; in a system install the key is root's {}: as root, \
             `install -o root -g root -m 644 FILE {}`",
            path.display(),
            path.display()
        )));
    }
    let key = read_key(file).map_err(|e| match e {
        CrewError::Local(m) => CrewError::Usage(format!("--set-key {m}")),
        other => other,
    })?;
    let before = pinned_key(layout).ok().flatten();
    pin(layout, &key)?;
    let replaced = match before {
        Some(old) if old.id() != key.id() => format!(" (it replaces key {})", old.id()),
        Some(_) => " (the same key as before)".to_owned(),
        None => String::new(),
    };
    crew::outln!("pinned update key {} in {}{replaced}", key.id(), path.display());
    Ok(())
}

/// Writes `key` as this user's `update.pub` (mode 600, atomically) and returns its path. The
/// caller has checked that the install is a user one.
fn pin(layout: &Layout, key: &UpdateKey) -> Result<std::path::PathBuf> {
    let path = layout.update_key()?;
    if let Some(dir) = path.parent() {
        layout.dirs().check(dir)?;
    }
    crew::policy::journal::write_private(&path, &key.file_text()).map_err(CrewError::Local)?;
    Ok(path)
}

/// `crew update --show-key`: the pinned key's id, or that none is pinned.
pub fn show_key(layout: &Layout) -> Result<()> {
    let path = layout.update_key()?;
    match pinned_key(layout)? {
        Some(key) => crew::outln!("update key {} ({})", key.id(), path.display()),
        None => crew::outln!(
            "no update key pinned ({}): crew update checks the server's sha256 only; pin the owner's key with \
             `crew update --set-key FILE`",
            path.display()
        ),
    }
    Ok(())
}

/// What `crew publish` sends besides the file.
pub struct Publish<'a> {
    pub program: Program,
    pub target: &'a str,
    pub version: Option<&'a str>,
    /// The `.minisig` file `minisign -Sm FILE` wrote; the server stores and shows it.
    pub sig: Option<&'a Path>,
}

/// `crew publish`: uploads `file` as the release of `program` for `target`. Without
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
        return Err(CrewError::Usage(format!("--target `{target}` must be a target triple")));
    }
    let version: Version = match version {
        Some(v) => v.parse().map_err(|e| CrewError::Usage(format!("--version: {e}")))?,
        None => reported_version(program, file).map_err(|why| {
            CrewError::Usage(format!(
                "pass --version: {} does not run here to tell its own ({why})",
                file.display()
            ))
        })?,
    };
    let sig_hex = sig.map(read_signature).transpose()?.map(|text| hex(text.as_bytes()));
    if version.is_prerelease() || sig_hex.is_some() || program != Program::Crew {
        let support = origin::support(c)?;
        // A service from before programs knows no crewwire-mcp path; say why before the upload.
        if program != Program::Crew && !support.programs {
            return Err(CrewError::Local(format!(
                "the server distributes crew only and has no place for {program}; update crewwire-server first"
            )));
        }
        // A service from before the test slot stores every upload as the release, so a
        // test build sent there would reach everyone running a plain `crew update`.
        if version.is_prerelease() && !support.test_slot {
            return Err(CrewError::Local(format!(
                "the server keeps no test builds apart and would publish {version} as the stable release; \
                 update crewwire-server first, or publish a stable X.Y.Z"
            )));
        }
        if sig_hex.is_some() && !support.signatures {
            return Err(CrewError::Local(
                "the server does not store signatures and would publish the binary unsigned; update \
                 crewwire-server first, or publish without --sig"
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
    // anything but crew, rather than a query parameter it would ignore.
    let published: Value = c.put_file(&format!("/dist/{target}/{program}"), file, &headers)?;
    let signed = !published["signature"].is_null();
    if sig_hex.is_some() && !signed {
        return Err(CrewError::Local(format!(
            "the server published {program} {v} for {target} without the signature; publish it again \
             with a crewwire-server that stores signatures"
        )));
    }
    crew::outln!(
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
    let file = fs::File::open(path).map_err(|e| CrewError::Local(format!("--sig {shown}: {e}")))?;
    let mut bytes = Vec::new();
    file.take(SIG_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| CrewError::Local(format!("--sig {shown}: {e}")))?;
    if bytes.len() as u64 > SIG_MAX_BYTES {
        return Err(CrewError::Usage(format!(
            "--sig {shown} is over {SIG_MAX_BYTES} bytes: pass the .minisig file `minisign -Sm FILE` wrote"
        )));
    }
    match String::from_utf8(bytes) {
        Ok(text) if !text.is_empty() && !text.chars().any(|c| c.is_control() && c != '\n' && c != '\t') => Ok(text),
        _ => Err(CrewError::Usage(format!(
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

/// `name` is `crew`, or `rack` when an old client may be reading the line (`legacy::Invoked`).
pub fn print_version(name: &str) {
    crew::outln!("{}", version_line(name, CURRENT));
}

/// What `crew --version` prints and `reported_version` reads back: the whole
/// version, pre-release part included, since `crew update` checks the new binary by it.
fn version_line(name: &str, version: &str) -> String {
    format!("{name} {version}")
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
    let mut child = spawn_probe(exe, args, run_as)?;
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

/// How long a spawn refused with a retryable error (`platform::spawn_retryable`) waits before its
/// one retry: a file just written and chmod-ed may briefly refuse an exec.
const SPAWN_RETRY: Duration = Duration::from_millis(200);

/// Starts `exe ARGS` for `run_briefly_as`, retrying once after `SPAWN_RETRY` when the spawn fails
/// with EPERM, EBUSY or ETXTBSY. A spawn that still fails says why followed by the facts on one
/// line (`spawn_facts`), so the journal of `crew root-update` explains it.
fn spawn_probe(
    exe: &Path,
    args: &[&str],
    run_as: Option<(u32, u32)>,
) -> std::result::Result<std::process::Child, String> {
    let spawn = || {
        let mut cmd = Command::new(exe);
        if let Some((uid, gid)) = run_as {
            cmd.env_clear().env("PATH", "/usr/bin:/bin").current_dir("/");
            crew::platform::run_as(&mut cmd, uid, gid)?;
        }
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
    };
    let first = match spawn() {
        Ok(child) => return Ok(child),
        Err(e) => e,
    };
    if !crew::platform::spawn_retryable(&first) {
        return Err(format!("{first} [{}]", spawn_facts(exe, run_as, &first, None)));
    }
    std::thread::sleep(SPAWN_RETRY);
    spawn().map_err(|second| format!("{second} [{}]", spawn_facts(exe, run_as, &first, Some(&second))))
}

/// The facts of a failed spawn, one line: each attempt's errno and kind, who asked to run as
/// whom, the candidate's mode, owner and size, and with `run_as` which step of the drop fails
/// (`platform::drop_check`).
fn spawn_facts(exe: &Path, run_as: Option<(u32, u32)>, first: &io::Error, second: Option<&io::Error>) -> String {
    let errno = |e: &io::Error| match e.raw_os_error() {
        Some(n) => format!("errno {n} {:?}", e.kind()),
        None => format!("no errno, {:?}", e.kind()),
    };
    let attempts = match second {
        None => format!("spawn: {}", errno(first)),
        Some(second) => format!(
            "spawn: {}, again after {} ms: {}",
            errno(first),
            SPAWN_RETRY.as_millis(),
            errno(second)
        ),
    };
    let euid = crew::platform::effective_uid().map_or_else(|| "?".to_owned(), |u| u.to_string());
    let who = match run_as {
        Some((uid, gid)) => format!("as uid {uid} gid {gid} from euid {euid}"),
        None => format!("as this process, euid {euid}"),
    };
    let file = match fs::metadata(exe) {
        Ok(meta) => {
            let id = |v: Option<u32>| v.map_or_else(|| "?".to_owned(), |v| v.to_string());
            let mode = crew::platform::file_mode(&meta).map_or_else(|| "?".to_owned(), |m| format!("{m:o}"));
            format!(
                "candidate {}: mode {mode} owner {}:{} size {}",
                exe.display(),
                id(crew::platform::file_uid(&meta)),
                id(crew::platform::file_gid(&meta)),
                meta.len()
            )
        }
        Err(e) => format!("candidate {}: stat failed: {}", exe.display(), errno(&e)),
    };
    let mut facts = format!("{attempts}; {who}; {file}");
    if let Some((uid, gid)) = run_as {
        facts.push_str("; ");
        facts.push_str(&crew::platform::drop_check(uid, gid));
    }
    facts
}

/// The most lines of the new `crew guide --refresh` an update repeats: the details file, the
/// Crewwire section, and the shell startup files' lines (`install::shell_env`).
const REFRESH_LINES: usize = 16;

/// After an update: the new binary rewrites the details file of the global instructions and the
/// Crewwire section in them (`crew guide --refresh`, one line for each, then any line about the old
/// variables in the shell startup files), since only it holds the
/// new text. A failure leaves the update done and says so; the next `crew daemon` start (or, for the
/// details file, `crew install --verify`) tries again.
fn refresh_details(exe: &Path, say: &mut dyn FnMut(&str)) {
    match run_briefly(exe, &["guide", "--refresh"]) {
        Ok(out) => out
            .lines()
            .filter(|l| !l.trim().is_empty())
            .take(REFRESH_LINES)
            .for_each(say),
        Err(why) => say(&format!(
            "note: the agent guide was not refreshed ({why}); run `crew guide --refresh`"
        )),
    }
}

/// Either name of the program counts: a `crew` started under its old name answers `rack X.Y.Z`
/// (`crew::legacy::Invoked`), and a binary published to the old slot is a `crew`.
fn parse_reported(program: Program, out: &str) -> std::result::Result<Version, String> {
    let line = out.lines().next().unwrap_or_default().trim();
    program
        .names()
        .into_iter()
        .find_map(|name| line.strip_prefix(name).and_then(|rest| rest.strip_prefix(' ')))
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
        .map_err(|e| CrewError::Local(format!("this build's own version: {e}")))
}

fn failed(program: Program, current: &Version, f: Failure) -> CrewError {
    let what = match program {
        Program::Crew | Program::Rack => "update failed",
        Program::CrewwireMcp | Program::RackingMcp => "crewwire-mcp update failed",
    };
    CrewError::Local(format!(
        "{what}: {}; {program} {current} left in place (hint: {})",
        f.why, f.hint
    ))
}

fn one_line(e: &CrewError) -> String {
    e.to_string().replace('\n', "; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_files_are_bounded_text() {
        let dir = std::env::temp_dir().join(format!("crew-sig-test-{}", std::process::id()));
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
        assert!(matches!(read_signature(&big), Err(CrewError::Usage(m)) if m.contains("over 1024 bytes")));
        let at_limit = write("limit.minisig", &[b'a'; 1024]);
        assert!(
            read_signature(&at_limit).is_ok(),
            "the bound is inclusive; the server judges the shape"
        );
        let binary = write("crew", b"\x7fELF\x02\x01\x01\x00");
        assert!(matches!(read_signature(&binary), Err(CrewError::Usage(m)) if m.contains("not text")));
        let crlf = write("crlf.minisig", minisig.replace('\n', "\r\n").as_bytes());
        assert!(matches!(read_signature(&crlf), Err(CrewError::Usage(_))));
        let empty = write("empty.minisig", b"");
        assert!(matches!(read_signature(&empty), Err(CrewError::Usage(_))));
        assert!(matches!(read_signature(&dir.join("missing")), Err(CrewError::Local(_))));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reported_version_lines() {
        assert_eq!(
            parse_reported(Program::Crew, "crew 1.2.3\n").map(|v| v.to_string()),
            Ok("1.2.3".to_owned())
        );
        assert!(parse_reported(Program::Crew, "crewwire-server 1.2.3\n").is_err());
        assert!(parse_reported(Program::Crew, "crewwire-mcp 1.2.3\n").is_err());
        assert!(parse_reported(Program::Crew, "").is_err());
        assert!(parse_reported(Program::Crew, "crew latest").is_err());
        assert_eq!(
            parse_reported(Program::CrewwireMcp, "crewwire-mcp 1.2.3-1\n").map(|v| v.to_string()),
            Ok("1.2.3-1".to_owned())
        );
        assert!(parse_reported(Program::CrewwireMcp, "crew 1.2.3\n").is_err());
        assert!(parse_reported(Program::CrewwireMcp, "crewwire-mcp1.2.3\n").is_err());
    }

    fn probe_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("crew-probe-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        dir
    }

    /// A candidate that is not there: the message keeps std's reason and adds the facts on one
    /// line; ENOENT is not retried, and with no `run_as` there is no drop to check.
    #[test]
    fn a_missing_candidate_says_why_with_the_facts() {
        let dir = probe_dir("missing");
        let gone = dir.join("crew-new");
        let why = reported_version_as(Program::Crew, &gone, None).expect_err("not there");
        assert!(!why.contains('\n'), "{why}");
        assert!(
            why.contains("[spawn: errno 2 NotFound; as this process, euid "),
            "{why}"
        );
        assert!(
            why.contains(&format!("candidate {}: stat failed: errno 2 NotFound]", gone.display())),
            "{why}"
        );
        assert!(!why.contains("again after"), "ENOENT is not retried: {why}");
        assert!(!why.contains("drop check"), "{why}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// A file with no execute bit: EACCES, not retried, and its mode, owner and size are shown.
    #[cfg(unix)]
    #[test]
    fn a_candidate_that_is_not_executable_shows_its_mode_owner_and_size() {
        let dir = probe_dir("noexec");
        let file = dir.join("crew-new");
        fs::write(&file, "#!/bin/sh\necho crew 1.2.3\n").expect("write");
        crew::platform::set_mode(&file, 0o644).expect("chmod");
        let meta = fs::metadata(&file).expect("meta");
        let owner = format!(
            "{}:{}",
            crew::platform::file_uid(&meta).expect("uid"),
            crew::platform::file_gid(&meta).expect("gid")
        );
        let why = reported_version_as(Program::Crew, &file, None).expect_err("not executable");
        assert!(
            why.contains("[spawn: errno 13 PermissionDenied; as this process"),
            "{why}"
        );
        assert!(
            why.contains(&format!(
                "candidate {}: mode 100644 owner {owner} size {}]",
                file.display(),
                meta.len()
            )),
            "{why}"
        );
        assert!(!why.contains("again after"), "EACCES is not retried: {why}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// `run_as` this process's own uid and gid needs no root: the drop works, so the facts say the
    /// exec of the candidate itself was refused.
    #[cfg(unix)]
    #[test]
    fn a_failed_spawn_as_a_user_checks_the_drop() {
        let dir = probe_dir("as");
        let me = fs::metadata(&dir).expect("meta");
        let (uid, gid) = (
            crew::platform::file_uid(&me).expect("uid"),
            crew::platform::file_gid(&me).expect("gid"),
        );
        let gone = dir.join("crew-new");
        let why = reported_version_as(Program::Crew, &gone, Some((uid, gid))).expect_err("not there");
        assert!(!why.contains('\n'), "{why}");
        assert!(
            why.contains(&format!("; as uid {uid} gid {gid} from euid {uid}; ")),
            "{why}"
        );
        assert!(why.contains("; drop check with "), "{why}");
        assert!(
            why.contains(&format!("gid {gid} alone ok, as {uid}:{gid} ok: the drop works")),
            "{why}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// A candidate still open for writing refuses the exec (ETXTBSY): the probe waits and tries
    /// once more, which passes once the writer is gone, and otherwise reports both attempts.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_busy_candidate_is_tried_once_more() {
        use std::io::Write as _;
        let dir = probe_dir("busy");
        let open = |name: &str| {
            let path = dir.join(name);
            let mut file = fs::File::create(&path).expect("create");
            file.write_all(b"#!/bin/sh\necho crew 1.2.3\n").expect("write");
            crew::platform::set_mode(&path, 0o755).expect("chmod");
            (path, file)
        };
        let (stuck, _writer) = open("stuck");
        let why = reported_version_as(Program::Crew, &stuck, None).expect_err("busy");
        assert!(
            why.contains("[spawn: errno 26 ExecutableFileBusy, again after 200 ms: errno 26 ExecutableFileBusy;"),
            "{why}"
        );
        let (freed, writer) = open("freed");
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(writer);
        });
        let reported = reported_version_as(Program::Crew, &freed, None);
        release.join().expect("join");
        assert_eq!(reported.map(|v| v.to_string()), Ok("1.2.3".to_owned()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn own_version_and_target() {
        assert!(current().is_ok());
        assert!(!TARGET.is_empty(), "build.rs embeds the target triple");
    }

    #[test]
    fn version_line_keeps_the_prerelease_part() {
        // What a binary built with `version = "0.1.4-1"` prints, and reads back when it is the new one.
        assert_eq!(version_line("crew", "0.1.4-1"), "crew 0.1.4-1");
        assert_eq!(
            parse_reported(Program::Crew, &format!("{}\n", version_line("crew", "0.1.4-1"))).map(|v| v.to_string()),
            Ok("0.1.4-1".to_owned())
        );
        assert_eq!(
            version_line("crew", CURRENT),
            format!("crew {}", env!("CARGO_PKG_VERSION"))
        );
    }

    fn v(s: &str) -> Version {
        s.parse().unwrap_or_else(|e: String| panic!("{e}"))
    }

    fn release(version: &str, channel: Channel) -> Release {
        Release {
            version: v(version),
            channel,
            file: "crew".to_owned(),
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
        let head = format!("crew 0.1.3 ({TARGET})");
        let both = offer(Some("0.1.3"), Some("0.1.4-2"));
        assert_eq!(
            check_lines(&v("0.1.3"), &both, Channel::Stable),
            format!("{head}, available 0.1.3: up to date\n")
        );
        assert_eq!(
            check_lines(&v("0.1.3"), &both, Channel::Pre),
            format!(
                "{head}, stable 0.1.3: up to date\n\
                 {head}, pre 0.1.4-2: update available, run `crew update --pre`\n"
            )
        );
        assert_eq!(
            check_lines(&v("0.1.3"), &offer(Some("0.1.4"), Some("0.1.4-2")), Channel::Pre),
            format!(
                "{head}, stable 0.1.4: update available, run `crew update`\n\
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
        let crew = offer(Some("0.2.0"), None);
        let at = |s: &str| Installed::At(v(s));
        let mcp = |stable: Option<&str>| -> Result<Available> { Ok(offer(stable, None)) };
        let line = |installed: &Installed, offered: &Result<Available>| {
            mcp_check_line(&v("0.1.0"), &crew, Channel::Stable, installed, offered)
        };
        // In step with crew: nothing added, the output is the one before crewwire-mcp updates.
        assert_eq!(line(&at("0.1.0"), &mcp(Some("0.2.0"))), None);
        assert_eq!(line(&Installed::Missing, &mcp(None)), None);
        assert_eq!(
            line(&at("0.1.0"), &mcp(None)),
            Some(format!(
                "crewwire-mcp 0.1.0 ({TARGET}), available: none published, no update\n"
            ))
        );
        assert_eq!(
            line(&at("0.0.9"), &mcp(Some("0.2.0"))),
            Some(format!(
                "crewwire-mcp 0.0.9 ({TARGET}), available 0.2.0: update available, run `crew update`\n"
            ))
        );
        assert_eq!(
            line(&at("0.2.0"), &mcp(Some("0.2.0"))),
            Some(format!("crewwire-mcp 0.2.0 ({TARGET}), available 0.2.0: up to date\n"))
        );
        assert!(
            line(&Installed::Missing, &mcp(Some("0.2.0"))).is_some_and(|l| l.contains("not installed next to crew"))
        );
        assert!(
            line(&Installed::Unreadable("exit 1".to_owned()), &mcp(Some("0.2.0")))
                .is_some_and(|l| l.contains("cannot tell its version (exit 1)"))
        );
        let broken = Err(CrewError::Transport("the update manifest is invalid: x".to_owned()));
        assert!(line(&at("0.1.0"), &broken).is_some_and(|l| l.contains("leaves it alone")));
        assert!(
            mcp_check_line(&v("0.1.0"), &crew, Channel::Pre, &at("0.0.9"), &mcp(Some("0.2.0")))
                .is_some_and(|l| l.ends_with("run `crew update --pre`\n"))
        );
    }
}
