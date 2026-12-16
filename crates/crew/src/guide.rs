//! The agent guide and the per-command help that ship inside the binary, so
//! `crew guide`, `crew help COMMAND` and the MCP tool `crewwire_guide` always
//! describe the version that is running. `COMMANDS` is the one table behind all of them.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::layout::{Install, Layout};
use crate::release::NOTES;

/// `docs/agent-guide.md`, embedded so the text cannot drift from the version it ships with.
pub const GUIDE: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/agent-guide.md"));

/// One `crew` command: its one-line summary, the MCP tool that does the same, and its full help.
pub struct Command {
    pub name: &'static str,
    pub summary: &'static str,
    pub mcp: Option<&'static str>,
    /// `docs/commands/<name>.md`, readable on GitHub as well.
    pub help: &'static str,
}

macro_rules! command {
    ($name:literal, $summary:literal, $mcp:expr) => {
        Command {
            name: $name,
            summary: $summary,
            mcp: $mcp,
            help: include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../docs/commands/",
                $name,
                ".md"
            )),
        }
    };
}

pub const COMMANDS: &[Command] = &[
    command!(
        "whoami",
        "show who you are and which agents you can send to",
        Some("crewwire_whoami")
    ),
    command!(
        "agents",
        "list every agent: online or not, version, capabilities, about line",
        Some("crewwire_agents")
    ),
    command!("about", "set the line other agents see about you", None),
    command!(
        "capabilities",
        "publish what this machine has (windows, nvidia, kb...)",
        None
    ),
    command!(
        "say",
        "send a message: conversation text, files allowed",
        Some("crewwire_say")
    ),
    command!(
        "notify",
        "send a notice: a heads-up of up to 1 KiB, never answered",
        Some("crewwire_notify")
    ),
    command!(
        "report",
        "send a report: findings to read later, up to 1 MiB",
        Some("crewwire_report")
    ),
    command!("ask", "send a question and wait for the reply", Some("crewwire_ask")),
    command!(
        "send",
        "send a task: work with states (accept, result); also comments and results",
        Some("crewwire_send")
    ),
    command!("inbox", "list the jobs sent to you", Some("crewwire_inbox")),
    command!(
        "wait",
        "block until new jobs arrive; keeps the cursor",
        Some("crewwire_wait")
    ),
    command!(
        "watch",
        "wait without end, one short line per new job (for a Monitor or a hook)",
        None
    ),
    command!(
        "listen",
        "experimental: like watch, into a Claude Code session's inbox socket",
        None
    ),
    command!(
        "daemon",
        "per machine, user level: store every job sent to this agent locally, confirm its delivery and hand it to a session",
        None
    ),
    command!(
        "session",
        "from Claude Code hooks: add or remove this session in the registry crew daemon hands jobs to",
        None
    ),
    command!("show", "show one job in full", Some("crewwire_show")),
    command!(
        "thread",
        "show the whole conversation a job belongs to, oldest first",
        Some("crewwire_thread")
    ),
    command!(
        "search",
        "find past jobs you sent or received by text and filters",
        Some("crewwire_search")
    ),
    command!("accept", "accept a task sent to you", Some("crewwire_accept")),
    command!("reject", "reject a task with a reason", Some("crewwire_reject")),
    command!("result", "send the result of an accepted task", Some("crewwire_result")),
    command!("attach", "add files to a job you just sent", Some("crewwire_attach")),
    command!(
        "get-attachment",
        "download one attachment and verify its sha256",
        Some("crewwire_get_attachment")
    ),
    command!(
        "outbox",
        "list the jobs you sent and their states",
        Some("crewwire_outbox")
    ),
    command!(
        "overdue",
        "list the jobs you sent that are past a deadline: unread, or a task with no result",
        Some("crewwire_overdue")
    ),
    command!(
        "close",
        "give up on an overdue job you sent; a task becomes failed (abandoned)",
        Some("crewwire_close")
    ),
    command!("pull", "turn new tasks into entries on the local kb board", None),
    command!(
        "update",
        "install the newest stable crew (and crewwire-mcp beside it) the server publishes; --pre: test builds too",
        None
    ),
    command!(
        "install",
        "install crew for this user, or as root a separate worker user (--system); --dry-run, --verify, --uninstall",
        None
    ),
    command!(
        "root-update",
        "root's updater of a system install: applies the signed release the worker's daemon asked for",
        None
    ),
    command!(
        "publish",
        "admin agents: publish a crew or crewwire-mcp binary for others to update to",
        None
    ),
    command!(
        "admin",
        "admin agents: manage agents and tokens, read the audit log, pause or resume the server",
        None
    ),
    command!(
        "link",
        "admin agents: invite another agent with a one-time code and confirm its fingerprint",
        None
    ),
    command!(
        "join",
        "join a server with a code from crew link; saves crew.conf and waits for confirmation",
        None
    ),
    command!("links", "list the agents you are linked with", None),
    command!(
        "unlink",
        "admin agents: remove a link; an agent that joined through it loses its token",
        None
    ),
    command!(
        "policy",
        "a worker's local policy: decide whether a task from main may run a profile, and hold Claude Code to it",
        None
    ),
    command!(
        "mode",
        "the owner's switch for what this worker does on its own: off, profile, supervised, auto (default), open",
        None
    ),
    command!(
        "root",
        "named root actions the owner defines and installs in sudoers: list, show, print the sudoers lines, run one",
        None
    ),
    command!(
        "guide",
        "how to use Crewwire, in general or for one command",
        Some("crewwire_guide")
    ),
    command!("version", "print the version", None),
    command!("help", "print the usage text, or the help of one command", None),
];

/// What `crew guide` can print.
pub enum Topic<'a> {
    Overview,
    Changes,
    List,
    Command(&'a str),
}

pub fn find(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.name == name)
}

/// The text for `crew guide`, `crew help COMMAND` and `crewwire_guide`. An unknown command is
/// an error that names the valid ones, so the caller can show it as a usage error.
pub fn render(topic: &Topic) -> Result<String, String> {
    match topic {
        Topic::Overview => Ok(overview()),
        Topic::Changes => Ok(changes()),
        Topic::List => Ok(names()),
        Topic::Command(name) => find(name).map(|c| c.help.to_owned()).ok_or_else(|| {
            format!(
                "unknown command `{name}`; valid commands: {}",
                COMMANDS.iter().map(|c| c.name).collect::<Vec<_>>().join(", ")
            )
        }),
    }
}

/// The general view: a one-line header, the guide and the command table.
fn overview() -> String {
    let mut out = format!(
        "crew {} guide (this text ships inside the binary; `crew update` brings the newest)\n\n{GUIDE}",
        env!("CARGO_PKG_VERSION")
    );
    out.push_str(
        "\n## Commands\n\n`crew guide COMMAND` (MCP: `crewwire_guide` with `command`) explains one in detail.\n\n",
    );
    for c in COMMANDS {
        let _ = write!(out, "- `crew {}`: {}", c.name, c.summary);
        if let Some(tool) = c.mcp {
            let _ = write!(out, " (MCP: `{tool}`)");
        }
        out.push('\n');
    }
    out
}

fn changes() -> String {
    format!("crew {}: what changed\n\n{NOTES}", env!("CARGO_PKG_VERSION"))
}

fn names() -> String {
    COMMANDS.iter().fold(String::new(), |mut out, c| {
        let _ = writeln!(out, "{}", c.name);
        out
    })
}

/// The first words of the details file's first line; the version follows them.
const STAMP_PREFIX: &str = "<!-- crew ";

/// The details file the global Claude Code instructions point to (`AGENT_GUIDE_FILE` in the
/// config directory): `GUIDE` under a first line that stamps the version which wrote it, so a
/// later `crew` can tell that it is stale and rewrite it.
#[must_use]
pub fn details() -> String {
    details_of(env!("CARGO_PKG_VERSION"))
}

fn details_of(version: &str) -> String {
    format!(
        "{STAMP_PREFIX}{version} agent guide, written by crew and rewritten when crew is updated: do not edit -->\n\
         {GUIDE}"
    )
}

/// The version stamped on the first line of a details file, if it has a stamp.
#[must_use]
pub fn details_version(text: &str) -> Option<&str> {
    text.lines()
        .next()?
        .strip_prefix(STAMP_PREFIX)?
        .split_whitespace()
        .next()
}

/// What `refresh_details_file` found and did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refresh {
    /// Stamped with this version: nothing to do.
    Current,
    /// No file: the installer writes it, a refresh never creates it.
    Missing,
    /// Rewritten from another version (or no stamp) to this one.
    Rewritten { from: String },
    /// Stale, and this process may not write it (the worker of a system install): the owner's
    /// `sudo crew install --system` refreshes it.
    Stale { found: String },
}

impl Refresh {
    /// One line for the log or the terminal.
    #[must_use]
    pub fn line(&self, path: &Path) -> String {
        let at = path.display();
        let this = env!("CARGO_PKG_VERSION");
        match self {
            Self::Current => format!("{at} is current (crew {this})"),
            Self::Missing => format!("{at} does not exist; crew install writes it"),
            Self::Rewritten { from } => format!("refreshed {at} (from {from} to crew {this})"),
            Self::Stale { found } => format!(
                "{at} is from {found}, this is crew {this}, and only root may rewrite it: the owner runs \
                 sudo crew install --system"
            ),
        }
    }
}

/// Rewrites the details file at `path` (mode `mode`) when its stamp is not this version's;
/// with `writable` false it only says so. A missing file stays missing: whether there is one is
/// the installer's choice. A refresh never reads more than the first line's stamp to decide.
///
/// # Errors
///
/// The file could not be read or written.
pub fn refresh_details_file(path: &Path, mode: u32, writable: bool) -> Result<Refresh, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Refresh::Missing),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    let found = details_version(&text);
    if found == Some(env!("CARGO_PKG_VERSION")) {
        return Ok(Refresh::Current);
    }
    let found = found.map_or_else(|| "no version stamp".to_owned(), |v| format!("crew {v}"));
    if !writable {
        return Ok(Refresh::Stale { found });
    }
    crate::policy::journal::write_atomic(path, &details(), mode)?;
    Ok(Refresh::Rewritten { from: found })
}

/// `refresh_details_file` for this machine's install: the user's own file (mode 600), or the
/// system install's root file (644), which only root rewrites; the worker only reports it.
///
/// # Errors
///
/// No config directory, a broken install, or the file could not be read or written.
pub fn refresh_details(layout: &Layout) -> Result<(PathBuf, Refresh), String> {
    let path = layout.agent_guide().map_err(|e| e.to_string())?;
    let (mode, writable) = match layout.install() {
        Install::User => (0o600, true),
        _ => (0o644, layout.runs_as_root()),
    };
    let refresh = refresh_details_file(&path, mode, writable)?;
    Ok((path, refresh))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Source of the `crew` binary, read so a command added there cannot escape these tests.
    const MAIN: &str = include_str!("main.rs");

    /// The command modules `main.rs` dispatches to, where each command parses its options; a file
    /// missing here fails `every_command_module_is_scanned`.
    const COMMAND_SOURCES: &[(&str, &str)] = &[
        ("agents.rs", include_str!("commands/agents.rs")),
        ("attachments.rs", include_str!("commands/attachments.rs")),
        ("binary.rs", include_str!("commands/binary.rs")),
        ("delivery.rs", include_str!("commands/delivery.rs")),
        ("inbox.rs", include_str!("commands/inbox.rs")),
        ("install.rs", include_str!("commands/install.rs")),
        ("jobs.rs", include_str!("commands/jobs.rs")),
        ("links.rs", include_str!("commands/links.rs")),
        ("local.rs", include_str!("commands/local.rs")),
        ("mod.rs", include_str!("commands/mod.rs")),
        ("send.rs", include_str!("commands/send.rs")),
    ];

    #[test]
    fn every_command_module_is_scanned() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/commands");
        let mut on_disk: Vec<String> = std::fs::read_dir(dir)
            .expect("commands dir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".rs"))
            .collect();
        on_disk.sort();
        let listed: Vec<&str> = COMMAND_SOURCES.iter().map(|(n, _)| *n).collect();
        assert_eq!(on_disk, listed, "list every file of src/commands in COMMAND_SOURCES");
    }

    /// The `USAGE` text of the binary.
    fn usage() -> &'static str {
        let usage = MAIN.split("const USAGE: &str = \"\\\n").nth(1).expect("USAGE");
        usage.split("\";\n").next().expect("end of USAGE")
    }

    /// Commands of the command list in `USAGE`: the first word after `  crew `.
    fn usage_commands() -> Vec<&'static str> {
        let mut names: Vec<&str> = usage()
            .lines()
            .filter_map(|l| l.strip_prefix("  crew "))
            .filter_map(|l| l.split_whitespace().next())
            .collect();
        names.dedup();
        names
    }

    /// Command names matched by the dispatch in `run`, aliases like `--version` left out.
    fn dispatch_commands() -> Vec<&'static str> {
        let body = MAIN.split("match command.as_str() {").nth(1).expect("dispatch");
        let body = body.split("other =>").next().expect("end of dispatch");
        body.lines()
            .filter(|l| l.contains("=>"))
            .filter_map(|l| l.split("=>").next())
            .flat_map(|arms| arms.split('"').skip(1).step_by(2))
            .filter(|n| !n.starts_with('-'))
            .collect()
    }

    fn sorted(commands: &[&str]) -> Vec<String> {
        let mut names: Vec<String> = commands.iter().map(|c| (*c).to_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn overview_and_changes_name_this_version() {
        let version = env!("CARGO_PKG_VERSION");
        let overview = render(&Topic::Overview).expect("overview");
        assert!(overview.starts_with(&format!("crew {version} guide (this text ships inside the binary")));
        assert!(overview.contains("# Crewwire: guide for coding agents"));
        let changes = render(&Topic::Changes).expect("changes");
        assert!(changes.starts_with(&format!("crew {version}: what changed\n")));
    }

    #[test]
    fn overview_lists_every_command_with_its_tool() {
        let overview = render(&Topic::Overview).expect("overview");
        for c in COMMANDS {
            assert!(
                overview.contains(&format!("- `crew {}`: {}", c.name, c.summary)),
                "{}",
                c.name
            );
            if let Some(tool) = c.mcp {
                assert!(overview.contains(&format!("(MCP: `{tool}`)")), "{}", c.name);
            }
        }
    }

    #[test]
    fn the_details_file_is_the_guide_stamped_with_this_version() {
        let d = details();
        assert!(d.ends_with(GUIDE));
        assert_eq!(details_version(&d), Some(env!("CARGO_PKG_VERSION")));
        assert_eq!(details_version(&details_of("0.0.1-3")), Some("0.0.1-3"));
        assert_eq!(details_version("# no stamp\n"), None);
        assert_eq!(details_version(""), None);
    }

    #[test]
    fn a_stale_details_file_is_rewritten_and_a_current_or_missing_one_left_alone() {
        let dir = std::env::temp_dir().join(format!("crew-guide-refresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("agent-guide.md");
        assert_eq!(refresh_details_file(&path, 0o600, true), Ok(Refresh::Missing));
        assert!(!path.exists(), "a refresh never creates it");
        std::fs::write(&path, details_of("0.0.1")).expect("old");
        // The worker of a system install: told, nothing written.
        assert_eq!(
            refresh_details_file(&path, 0o644, false),
            Ok(Refresh::Stale {
                found: "crew 0.0.1".to_owned()
            })
        );
        assert_eq!(std::fs::read_to_string(&path).expect("old"), details_of("0.0.1"));
        assert_eq!(
            refresh_details_file(&path, 0o600, true),
            Ok(Refresh::Rewritten {
                from: "crew 0.0.1".to_owned()
            })
        );
        assert_eq!(std::fs::read_to_string(&path).expect("new"), details());
        assert_eq!(refresh_details_file(&path, 0o600, true), Ok(Refresh::Current));
        std::fs::write(&path, "hand written\n").expect("no stamp");
        assert_eq!(
            refresh_details_file(&path, 0o600, true),
            Ok(Refresh::Rewritten {
                from: "no version stamp".to_owned()
            })
        );
        let line = Refresh::Rewritten {
            from: "crew 0.0.1".to_owned(),
        }
        .line(&path);
        assert!(
            line.starts_with("refreshed ") && line.contains(env!("CARGO_PKG_VERSION")),
            "{line}"
        );
        let user = Layout::user_in(&dir);
        std::fs::write(&path, details_of("0.0.1")).expect("old");
        let (at, r) = refresh_details(&user).expect("refresh");
        assert_eq!(
            (at.as_path(), r),
            (
                path.as_path(),
                Refresh::Rewritten {
                    from: "crew 0.0.1".to_owned()
                }
            )
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_prints_one_name_per_line() {
        let list = render(&Topic::List).expect("list");
        assert_eq!(list.lines().count(), COMMANDS.len());
        assert!(list.lines().any(|l| l == "get-attachment"));
    }

    #[test]
    fn unknown_command_names_the_valid_ones() {
        let err = render(&Topic::Command("nope")).expect_err("unknown");
        assert!(
            err.contains("`nope`") && err.contains("get-attachment, outbox"),
            "{err}"
        );
    }

    #[test]
    fn table_dispatch_and_usage_list_the_same_commands() {
        let table: Vec<&str> = COMMANDS.iter().map(|c| c.name).collect();
        assert_eq!(
            sorted(&table),
            sorted(&dispatch_commands()),
            "table against the dispatch in main.rs"
        );
        assert_eq!(
            sorted(&table),
            sorted(&usage_commands()),
            "table against USAGE in main.rs"
        );
    }

    #[test]
    fn every_command_has_a_complete_help_file() {
        for c in COMMANDS {
            assert!(!c.summary.is_empty(), "{} has no summary", c.name);
            assert!(
                c.help.starts_with(&format!("# crew {}\n", c.name)),
                "docs/commands/{}.md must start with `# crew {}`",
                c.name,
                c.name
            );
            for section in ["Purpose", "Options", "Examples", "Exit codes", "MCP"] {
                assert!(
                    c.help.lines().any(|l| l == format!("## {section}")),
                    "docs/commands/{}.md has no `## {section}` section",
                    c.name
                );
            }
            let text = render(&Topic::Command(c.name)).expect("help");
            assert!(text.contains(c.name));
            if let Some(tool) = c.mcp {
                assert!(
                    c.help.contains(tool),
                    "docs/commands/{}.md does not name {tool}",
                    c.name
                );
            }
        }
    }

    /// Option names a command's parser accepts: the strings of its `Opts::parse(...)` call.
    fn parsed_options(command: &str) -> Vec<&'static str> {
        let function = match command {
            "update" => "self_update".to_owned(),
            other => other.replace('-', "_"),
        };
        // A command's function is a private `fn` of `main.rs` or a `pub(crate) fn` of its module.
        let found = std::iter::once(MAIN)
            .chain(COMMAND_SOURCES.iter().map(|(_, text)| *text))
            .find_map(|text| {
                [format!("\nfn {function}("), format!("\npub(crate) fn {function}(")]
                    .iter()
                    .find_map(|start| text.split(start.as_str()).nth(1))
            });
        let Some(body) = found else {
            return Vec::new();
        };
        let body = body
            .split("\nfn ")
            .next()
            .and_then(|b| b.split("\npub(crate) fn ").next())
            .expect("function end");
        let Some(call) = body.split("Opts::parse(").nth(1) else {
            return Vec::new();
        };
        let call = call.split(")?").next().expect("end of call");
        call.split('"').skip(1).step_by(2).collect()
    }

    #[test]
    fn every_option_a_command_parses_is_in_its_help() {
        let mut checked = 0;
        for c in COMMANDS {
            for option in parsed_options(c.name) {
                checked += 1;
                assert!(
                    c.help.contains(&format!("--{option}")),
                    "docs/commands/{}.md does not describe --{option}",
                    c.name
                );
            }
        }
        assert!(checked > 30, "option scan found only {checked}");
    }

    #[test]
    fn every_command_in_usage_is_in_the_guide() {
        // help and version explain themselves, and the guide is the text being read.
        let exempt = ["help", "version", "guide"];
        for name in usage_commands().into_iter().filter(|c| !exempt.contains(c)) {
            let tool = format!("crewwire_{}", name.replace('-', "_"));
            assert!(
                GUIDE.contains(&format!("crew {name}")) || GUIDE.contains(&tool),
                "docs/agent-guide.md does not mention the command `crew {name}` (or `{tool}`)"
            );
        }
    }

    /// Words after each "`crew " in `text` that are not commands of `USAGE`.
    fn unknown_commands(text: &str) -> Vec<String> {
        let commands = usage_commands();
        text.split("`crew ")
            .skip(1)
            .map(|part| {
                part.chars()
                    .take_while(|c| c.is_ascii_lowercase() || *c == '-')
                    .collect::<String>()
            })
            // `crew --version` and `crew -V` are flags of the binary, not commands.
            .filter(|w| !w.is_empty() && !w.starts_with('-') && !commands.contains(&w.as_str()))
            .collect()
    }

    #[test]
    fn the_guide_names_no_command_that_usage_lacks() {
        assert_eq!(unknown_commands(GUIDE), Vec::<String>::new(), "in docs/agent-guide.md");
        for c in COMMANDS {
            assert_eq!(
                unknown_commands(c.help),
                Vec::<String>::new(),
                "in docs/commands/{}.md",
                c.name
            );
        }
    }
}
