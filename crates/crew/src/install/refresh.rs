//! The other half of `crew guide --refresh` (run after `crew update`, at every daemon start and by
//! root's updater): the Crewwire section of the same install's global instructions. The details
//! file is `crew::guide::refresh_details`; this keeps the section's text the running version's,
//! between its markers only, and only where a well-formed section already is (`claude_md::refresh`).
//!
//! Who may write it: the user install's `~/.claude/CLAUDE.md` is the user's, so the user's `crew`
//! (the daemon, `crew update`) rewrites it. A system install's worker file is rewritten only by
//! root, through the descriptor-checked walk of the installer; the worker's own daemon only says
//! that it is stale.
//!
//! The same runs rename the old `RACK_*` variables in the user install's shell startup files
//! (`shell`, `super::shell_env`); never for a system install or as root.

use std::path::{Path, PathBuf};

use crew::layout::{Install, Layout, Trust};
use crew::platform;

use super::Ctx;
use super::claude_md::{self, Place, Section};
use super::runner::PathRunner;

/// Where the section was looked for and what the refresh did, or why it could not look.
pub(crate) type Outcome = std::result::Result<(PathBuf, Section), String>;

/// Refreshes the section of this machine's install, with the user install's home from the
/// environment (as `crew install --user` finds it).
pub(crate) fn section(layout: &Layout) -> Outcome {
    section_with(layout, user_home().as_deref())
}

/// The user install's home, as `crew install --user` finds it.
fn user_home() -> Option<PathBuf> {
    std::env::var_os(platform::HOME_VAR)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// The third part of the refresh: the old `RACK_*` variables in the user's shell startup files
/// (`shell_env`), one line per change or per line left by hand; nothing when there is none, and
/// nothing for a system install or root.
pub(crate) fn shell(layout: &Layout) -> Vec<String> {
    super::shell_env::refresh(layout, user_home().as_deref())
}

fn section_with(layout: &Layout, home: Option<&Path>) -> Outcome {
    let runner = PathRunner::from_env();
    match layout.install() {
        Install::User => {
            let home =
                home.ok_or_else(|| format!("cannot find the home directory: {} is not set", platform::HOME_VAR))?;
            let details = layout.agent_guide().map_err(|e| e.to_string())?;
            let path = crew::layout::claude_md(home);
            let place = Place {
                path: &path,
                anchor: None,
            };
            let done = claude_md::refresh(place, &claude_md::block(&details), &Ctx::user(&runner), true);
            let done = done.map_err(|e| e.to_string())?;
            Ok((path, done))
        }
        Install::System => {
            let path = layout
                .worker_claude_md()
                .ok_or_else(|| "the system install names no worker home".to_owned())?;
            let block = claude_md::system_block();
            let done = if layout.runs_as_root() {
                let Trust::Root(root) = layout.owner_writes() else {
                    return Err("the system install names no root".to_owned());
                };
                let state = layout.state_dir().map_err(|e| e.to_string())?;
                let place = Place {
                    path: &path,
                    anchor: Some(state),
                };
                let root_runner = PathRunner::for_root(root.uid());
                claude_md::refresh(place, &block, &Ctx::for_root(root, &root_runner), true)
            } else {
                // The worker reads its own file as itself, and never decides for root.
                let place = Place {
                    path: &path,
                    anchor: None,
                };
                claude_md::refresh(place, &block, &Ctx::user(&runner), false)
            };
            let done = done.map_err(|e| e.to_string())?;
            Ok((path, done))
        }
        _ => Err(layout.broken_reason().map_or_else(
            || "the install is broken".to_owned(),
            |why| format!("the install is broken: {why}"),
        )),
    }
}

/// One line for the terminal or the log.
pub(crate) fn line(outcome: &Outcome) -> String {
    let this = env!("CARGO_PKG_VERSION");
    let (path, section) = match outcome {
        Ok(done) => done,
        Err(why) => return format!("the Crewwire section was not refreshed: {why}"),
    };
    let at = path.display();
    match section {
        Section::NoFile => format!("{at} does not exist; a refresh never creates it"),
        Section::Absent => format!("{at} has no Crewwire section; a refresh never adds one"),
        Section::Current => format!("the Crewwire section in {at} is current (crew {this})"),
        Section::Replaced => format!("replaced the Crewwire section in {at} with crew {this}'s"),
        Section::Stale => format!(
            "the Crewwire section in {at} is not crew {this}'s, and only root may rewrite it: the owner runs \
             sudo crew guide --refresh"
        ),
        Section::Malformed(why) => format!(
            "left {at} alone: {why}; crew replaces its section only between one pair of markers, so fix them by hand"
        ),
    }
}

/// Whether the daemon logs the outcome: a change, a stale section or a problem, not a quiet one.
pub(crate) fn worth_logging(outcome: &Outcome) -> bool {
    !matches!(outcome, Ok((_, Section::NoFile | Section::Absent | Section::Current)))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("crew-refresh-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("dir");
            Self(fs::canonicalize(&dir).expect("canonical"))
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_user_install_replaces_its_own_section_and_says_so() {
        let d = Dir::new("user");
        let config = d.0.join("config");
        let layout = Layout::user_in(&config);
        let md = crew::layout::claude_md(&d.0);
        fs::create_dir_all(md.parent().expect("dir")).expect("dir");
        let r = section_with(&layout, Some(&d.0));
        assert_eq!(r, Ok((md.clone(), Section::NoFile)));
        assert!(!md.exists(), "never created");
        assert!(!worth_logging(&r));
        fs::write(&md, "mine\n").expect("md");
        assert_eq!(section_with(&layout, Some(&d.0)), Ok((md.clone(), Section::Absent)));
        assert_eq!(fs::read_to_string(&md).expect("md"), "mine\n");
        let old = format!("mine\n{}\nold\n{}\ntail\n", claude_md::BEGIN, claude_md::END);
        fs::write(&md, &old).expect("md");
        let r = section_with(&layout, Some(&d.0));
        assert_eq!(r, Ok((md.clone(), Section::Replaced)));
        assert!(worth_logging(&r));
        assert!(
            line(&r).starts_with("replaced the Crewwire section in "),
            "{}",
            line(&r)
        );
        let block = claude_md::block(&config.join(crew::layout::AGENT_GUIDE_FILE));
        assert_eq!(fs::read_to_string(&md).expect("md"), format!("mine\n{block}\ntail\n"));
        let r = section_with(&layout, Some(&d.0));
        assert_eq!(r, Ok((md.clone(), Section::Current)));
        assert!(line(&r).contains("is current"), "{}", line(&r));
        let no_home = section_with(&layout, None);
        assert!(no_home.is_err() && worth_logging(&no_home));
        assert!(line(&no_home).starts_with("the Crewwire section was not refreshed: "));
    }

    #[test]
    fn every_outcome_has_a_line_naming_the_file() {
        let at = PathBuf::from("/h/.claude/CLAUDE.md");
        for s in [
            Section::NoFile,
            Section::Absent,
            Section::Current,
            Section::Replaced,
            Section::Stale,
            Section::Malformed("two begins".to_owned()),
        ] {
            let l = line(&Ok((at.clone(), s.clone())));
            assert!(l.contains("/h/.claude/CLAUDE.md"), "{l}");
            if s == Section::Stale {
                assert!(l.contains("sudo crew guide --refresh"), "{l}");
            }
        }
    }
}
