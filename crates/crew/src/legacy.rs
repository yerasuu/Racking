//! The names from before the rename of Racking to crewwire (decision #135), kept for one release so
//! an old install reaches the new version: `rack` runs as an alias of `crew`, `RACK_*` variables
//! are read when their `CREW_*` twin is unset, an old user config directory is copied to the new
//! one (`migrate`), the system installer moves an old system install (`install::migration`), and
//! the user install renames the old variables in the shell startup files (`install::shell_env`).
//! Every old name the client still knows lives here, so dropping the alias is one deletion.

use std::ffi::OsString;
use std::sync::atomic::{AtomicBool, Ordering};

/// The old command, now an alias of `crew`.
pub const PROGRAM: &str = "rack";
/// The old MCP server's program, now `crewwire-mcp`.
pub const MCP_PROGRAM: &str = "racking-mcp";
/// The old name of `crew.conf`.
pub const CONF: &str = "rack.conf";
/// The old name of the user config directory (`~/.config/rack`, `%APPDATA%\rack`).
pub const CONFIG_DIR: &str = "rack";
/// The old MCP server name in Claude Code (`claude mcp add ... racking`).
pub const MCP_SERVER: &str = "racking";
/// The first word of the trusted comment of a signature made before the rename.
pub const SIGNATURE_PREFIX: &str = "racking";
/// The markers of the global instructions' section before the rename.
pub const CLAUDE_MD_BEGIN: &str = "<!-- racking:begin -->";
pub const CLAUDE_MD_END: &str = "<!-- racking:end -->";

/// The old system install (decision #101), moved by `sudo crew install --system`.
pub mod system {
    pub const WORKER_USER: &str = "rack-worker";
    pub const WORKER_GROUP: &str = "rack";
    pub const POLICY_DIR: &str = "/etc/rack";
    pub const STATE_DIR: &str = "/var/lib/rack";
    pub const ROOT_UPDATE_DIR: &str = "/var/lib/rack-update";
    pub const INSTALL_FILE: &str = "/etc/rack/install.toml";
    pub const UNIT: &str = "rack-daemon.service";
    pub const PATH_UNIT: &str = "rack-update.path";
    pub const SERVICE_UNIT: &str = "rack-update.service";
    pub const SUDOERS: &str = "/etc/sudoers.d/50-rack-worker";
}

/// What the name this binary was started by says about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invoked {
    /// `crew`, or any other name.
    Crew,
    /// `rack` (`rack.exe`): the alias, which says once on stderr that the name is old.
    Alias,
    /// `.rack-update-PID`, the file an old `rack update` stages and asks for `--version`: it must
    /// answer `rack X.Y.Z` and do nothing else, or the old client refuses the update.
    OldUpdateProbe,
}

impl Invoked {
    /// From `argv[0]`.
    #[must_use]
    pub fn of(argv0: Option<&str>) -> Self {
        let stem = stem(argv0.unwrap_or_default());
        if stem == PROGRAM {
            Self::Alias
        } else if stem.starts_with(&format!(".{PROGRAM}-update-")) {
            Self::OldUpdateProbe
        } else {
            Self::Crew
        }
    }

    /// The program name `--version` prints: the old one wherever an old client may be reading it.
    #[must_use]
    pub fn version_name(self) -> &'static str {
        match self {
            Self::Crew => "crew",
            Self::Alias | Self::OldUpdateProbe => PROGRAM,
        }
    }
}

/// The name `crewwire-mcp --version` prints: `racking-mcp` when started by that name or as the
/// `.racking-mcp-update-PID` an old `rack update` stages, whose check reads the old name.
#[must_use]
pub fn mcp_version_name(argv0: Option<&str>) -> &'static str {
    let stem = stem(argv0.unwrap_or_default());
    if stem == MCP_PROGRAM || stem.starts_with(&format!(".{MCP_PROGRAM}-update-")) {
        MCP_PROGRAM
    } else {
        "crewwire-mcp"
    }
}

/// The file name of `argv0` without `.exe`, whichever separator it was written with.
fn stem(argv0: &str) -> &str {
    let name = argv0.rsplit(['/', '\\']).next().unwrap_or(argv0);
    name.strip_suffix(".exe").unwrap_or(name)
}

/// The one line `rack` prints on stderr before it runs as `crew`.
pub const ALIAS_NOTICE: &str = "crew: `rack` is the old name of `crew` and stays an alias for this release only; \
                                run `crew` (and `crew install --user` once, if it is not on PATH yet)";

static WARNED: AtomicBool = AtomicBool::new(false);

/// `std::env::var_os` with the old spelling as a fallback for one release: `CREW_X` (or
/// `CREWWIRE_X`) unset reads `RACK_X` (`RACKING_X`), with one deprecation line on stderr per
/// process. The test hooks (`CREW_TEST_*`) have no old spelling: a debug build's tests set the new
/// ones only.
#[must_use]
pub fn var_os(name: &str) -> Option<OsString> {
    var_os_with(name, &|n| std::env::var_os(n), &mut |line| {
        if !WARNED.swap(true, Ordering::Relaxed) {
            eprintln!("{line}");
        }
    })
}

/// `var_os` with `env` for the environment and `warn` for stderr.
pub fn var_os_with(name: &str, env: &dyn Fn(&str) -> Option<OsString>, warn: &mut dyn FnMut(&str)) -> Option<OsString> {
    if let Some(v) = env(name) {
        return Some(v);
    }
    let old = old_name(name)?;
    let value = env(&old)?;
    warn(&format!(
        "crew: {old} is deprecated, set {name} instead ({old} is read for this release only)"
    ));
    Some(value)
}

/// The old names of the variables an owner sets for `crew`, `crewwire-mcp` and the hooks, each
/// read (`var_os`, the hooks' own fallback) when its new name (`new_name`) is unset. The one list
/// `crew install --user` and `crew guide --refresh` rename in the shell startup files: the prefix
/// alone is not enough, since `RACK_ENV` and other `RACK_*` names belong to Ruby's Rack.
pub const VARS: &[&str] = &[
    "RACK_URL",
    "RACK_TOKEN",
    CONFIG_VAR,
    "RACK_POLICY",
    "RACK_STATE",
    "RACK_REPO",
    "RACK_MCP_ROOT",
    "RACK_WAKE_SECS",
];

/// The old variable naming the client config file, whose value may be the old file itself.
pub const CONFIG_VAR: &str = "RACK_CONFIG";

/// The name an old variable has now (`RACK_X` is `CREW_X`, `RACKING_X` is `CREWWIRE_X`), the
/// inverse of `old_name`; `None` for any other name and for the test hooks, which have none.
#[must_use]
pub fn new_name(old: &str) -> Option<String> {
    let new = if let Some(rest) = old.strip_prefix("RACKING_") {
        format!("CREWWIRE_{rest}")
    } else {
        format!("CREW_{}", old.strip_prefix("RACK_")?)
    };
    (old_name(&new).as_deref() == Some(old)).then_some(new)
}

/// The spelling `name` had before the rename, if it had one.
#[must_use]
pub fn old_name(name: &str) -> Option<String> {
    if name.starts_with("CREW_TEST_") {
        return None;
    }
    if let Some(rest) = name.strip_prefix("CREWWIRE_") {
        return Some(format!("RACKING_{rest}"));
    }
    name.strip_prefix("CREW_").map(|rest| format!("RACK_{rest}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_alias_is_told_by_its_name() {
        assert_eq!(Invoked::of(Some("/usr/local/bin/crew")), Invoked::Crew);
        assert_eq!(Invoked::of(Some("/usr/local/bin/rack")), Invoked::Alias);
        assert_eq!(Invoked::of(Some(r"C:\bin\rack.exe")).version_name(), "rack");
        assert_eq!(Invoked::of(Some("rack.exe")), Invoked::Alias);
        assert_eq!(
            Invoked::of(Some("/home/u/.local/bin/.rack-update-42")),
            Invoked::OldUpdateProbe
        );
        assert_eq!(Invoked::of(Some("/home/u/.local/bin/.crew-update-42")), Invoked::Crew);
        assert_eq!(Invoked::of(Some("racket")), Invoked::Crew);
        assert_eq!(Invoked::of(None).version_name(), "crew");
        assert_eq!(mcp_version_name(Some("/b/racking-mcp")), "racking-mcp");
        assert_eq!(mcp_version_name(Some("/b/.racking-mcp-update-7.exe")), "racking-mcp");
        assert_eq!(mcp_version_name(Some("/b/crewwire-mcp")), "crewwire-mcp");
        assert_eq!(mcp_version_name(None), "crewwire-mcp");
    }

    #[test]
    fn every_listed_variable_has_a_new_name_that_maps_back() {
        for old in VARS {
            let new = new_name(old).expect("a new name");
            assert!(new.starts_with("CREW_"), "{new}");
            assert_eq!(old_name(&new).as_deref(), Some(*old));
        }
        assert_eq!(new_name("RACKING_MCP_TOOLS").as_deref(), Some("CREWWIRE_MCP_TOOLS"));
        assert_eq!(new_name("RACK_TEST_ROOT"), None);
        assert_eq!(new_name("HOME"), None);
        assert!(!VARS.contains(&"RACK_ENV"), "Ruby's Rack");
    }

    #[test]
    fn old_variables_are_a_fallback_with_a_warning() {
        let env = |n: &str| match n {
            "RACK_URL" => Some(OsString::from("http://old")),
            "CREW_TOKEN" => Some(OsString::from("new")),
            "RACK_TOKEN" => Some(OsString::from("old")),
            "RACK_TEST_ROOT" => Some(OsString::from("/t")),
            "RACKING_MCP_TOOLS" => Some(OsString::from("say")),
            _ => None,
        };
        let mut warned = Vec::new();
        let mut warn = |l: &str| warned.push(l.to_owned());
        assert_eq!(var_os_with("CREW_URL", &env, &mut warn), Some("http://old".into()));
        assert_eq!(
            var_os_with("CREW_TOKEN", &env, &mut warn),
            Some("new".into()),
            "new wins"
        );
        assert_eq!(
            var_os_with("CREW_TEST_ROOT", &env, &mut warn),
            None,
            "no fallback for test hooks"
        );
        assert_eq!(var_os_with("CREWWIRE_MCP_TOOLS", &env, &mut warn), Some("say".into()));
        assert_eq!(var_os_with("HOME", &env, &mut warn), None);
        assert_eq!(warned.len(), 2, "{warned:?}");
        assert!(warned[0].contains("RACK_URL is deprecated, set CREW_URL"), "{warned:?}");
    }
}
