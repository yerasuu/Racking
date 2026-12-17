use std::fs;
use std::path::{Path, PathBuf};

use super::super::runner::{Ran, Recording};
use super::super::source::Program;
use super::super::{DryRun, Executor, Outcome, Real, execute, verify};
use super::*;

/// A staged root in a temporary directory, with account files that make the test's own user
/// root and the worker (a test cannot chown to anyone else).
struct Stage {
    dir: PathBuf,
    uid: u32,
    gid: u32,
}

impl Stage {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("crew-sysinst-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("etc")).expect("etc");
        let dir = fs::canonicalize(&dir).expect("canonical");
        let meta = fs::metadata(&dir).expect("meta");
        let uid = platform::file_uid(&meta).unwrap_or(1000);
        let gid = platform::file_gid(&meta).unwrap_or(1000);
        fs::create_dir_all(dir.join("src")).expect("src");
        fs::write(dir.join("src/crew"), b"crew-bytes").expect("crew");
        fs::write(dir.join("src/crewwire-mcp"), b"mcp-bytes").expect("mcp");
        Self { dir, uid, gid }
    }

    /// `root` and, when `worker`, `crew-worker` and `crew` in the account files.
    fn accounts(&self, worker: bool) {
        let (u, g) = (self.uid, self.gid);
        let mut passwd = format!(
            "root:x:{u}:{g}:root:/root:/bin/bash\nana:x:{}:{g}::/home/ana:/bin/bash\n",
            u + 7
        );
        let mut group = format!("root:x:{g}:\n");
        if worker {
            passwd.push_str(&format!(
                "crew-worker:x:{u}:{g}:Crewwire worker:/var/lib/crew/home:/usr/sbin/nologin\n"
            ));
            group.push_str(&format!("crew:x:{g}:\n"));
        }
        fs::write(self.dir.join("etc/passwd"), passwd).expect("passwd");
        fs::write(self.dir.join("etc/group"), group).expect("group");
        // The test's own uid plays the worker: a system account on this stage.
        fs::write(self.dir.join("etc/login.defs"), format!("UID_MIN {}\n", u + 1)).expect("login.defs");
    }

    fn root(&self) -> SystemRoot {
        SystemRoot::under(&self.dir, self.uid)
    }

    fn facts(&self, sudo: Sudo) -> SystemFacts {
        let accounts = Accounts::read(Some(&self.dir));
        SystemFacts {
            places: Places {
                prefix: Some(self.dir.clone()),
            },
            supported: true,
            euid: Some(self.uid),
            root_uid: self.uid,
            claude: None,
            missing: Vec::new(),
            accounts,
            sudo,
            environment: (sudo == Sudo::Full).then(|| Ok("rtx".to_owned())),
            actions: Ok(String::new()),
            settings: Ok("{}\n".to_owned()),
            existing_sudoers: None,
            user_daemon: None,
            crew_src: Program::read(&self.dir.join("src/crew"), &[self.uid]).expect("crew"),
            mcp_src: Some(Program::read(&self.dir.join("src/crewwire-mcp"), &[self.uid]).expect("mcp")),
            has_crew_conf: false,
            has_policy: false,
            shell: "/usr/sbin/nologin".to_owned(),
            installed_at: "2026-12-15T18:00:00Z".to_owned(),
            installer_version: "0.0.0-test".to_owned(),
            claude_md: true,
            new_key: None,
            has_update_key: false,
            old: super::super::migration::OldInstall::default(),
        }
    }

    fn ctx<'a>(&self, runner: &'a dyn Runner) -> Ctx<'a> {
        Ctx {
            prefix: Some(self.dir.clone()),
            root_uid: self.uid,
            root_gid: self.gid,
            runner,
        }
    }

    fn at(&self, p: &str) -> PathBuf {
        self.dir.join(p.trim_start_matches('/'))
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn enabled() -> Recording {
    Recording {
        answers: vec![(
            "systemctl --root=",
            Ran {
                code: Some(0),
                stdout: "enabled\n".to_owned(),
                stderr: String::new(),
            },
        )],
        ..Recording::default()
    }
}

fn mode_of(p: &Path) -> u32 {
    platform::file_mode(&fs::symlink_metadata(p).expect("meta")).expect("mode") & 0o7777
}

fn position(steps: &[Step], pred: impl Fn(&Step) -> bool) -> usize {
    steps.iter().position(pred).expect("step")
}

#[test]
fn the_plan_is_pure_ordered_and_ends_with_install_toml() {
    let s = Stage::new("plan");
    s.accounts(false);
    let mut f = s.facts(Sudo::Actions);
    let before = fs::read_dir(&s.dir).expect("dir").count();
    let steps = plan(&f, Goal::Install);
    assert_eq!(steps, plan(&f, Goal::Install));
    assert_eq!(before, fs::read_dir(&s.dir).expect("dir").count(), "planning wrote");
    fn run(name: &'static str) -> impl Fn(&Step) -> bool {
        move |st| matches!(st, Step::Run { program, .. } if *program == name)
    }
    let group = position(&steps, run("groupadd"));
    let user = position(&steps, run("useradd"));
    let dirs = position(&steps, |st| matches!(st, Step::OwnedDir { .. }));
    let bins = position(&steps, |st| {
        matches!(
            st,
            Step::OwnedFile {
                content: Content::Program(_),
                ..
            }
        )
    });
    let settings = position(
        &steps,
        |st| matches!(st, Step::OwnedFile { path, .. } if path.ends_with(WORKER_SETTINGS)),
    );
    let unit = position(
        &steps,
        |st| matches!(st, Step::OwnedFile { path, .. } if path.ends_with(UNIT_NAME)),
    );
    let sudoers = position(&steps, |st| matches!(st, Step::Sudoers { .. }));
    let enable = position(&steps, run("systemctl"));
    let toml = position(&steps, |st| matches!(st, Step::InstallToml { .. }));
    let order = [group, user, dirs, bins, settings, unit, enable, sudoers, toml];
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?}");
    assert_eq!(sudoers + 1, toml, "the grant goes in right before install.toml");
    // The plan shows the hash of the very bytes it installs.
    assert!(
        steps[bins].describe().contains(&format!(
            "sha256 {}",
            crew::client::hex(&<sha2::Sha256 as sha2::Digest>::digest(b"crew-bytes"))
        )),
        "{}",
        steps[bins].describe()
    );
    assert!(
        steps[toml + 1..].iter().all(|st| matches!(st, Step::Note { .. })),
        "only notes after install.toml"
    );
    // Staged: useradd works on the stage's files, systemctl offline, no daemon-reload.
    let Step::Run { args, .. } = &steps[user] else { panic!() };
    assert_eq!(args[..2], ["--prefix".to_owned(), s.dir.display().to_string()]);
    let Step::Run { args, .. } = &steps[enable] else {
        panic!()
    };
    assert_eq!(args[0], format!("--root={}", s.dir.display()));
    assert!(
        !steps
            .iter()
            .any(|st| matches!(st, Step::Run { args, .. } if args.contains(&"daemon-reload".to_owned())))
    );
    // On the real root: daemon-reload before install.toml, no prefixes, real paths.
    f.places.prefix = None;
    let real = plan(&f, Goal::Install);
    let reload = position(
        &real,
        |st| matches!(st, Step::Run { args, .. } if args == &["daemon-reload"]),
    );
    assert!(reload < position(&real, |st| matches!(st, Step::InstallToml { .. })));
    assert!(
        real.iter()
            .any(|st| matches!(st, Step::Sudoers { path, .. } if path == Path::new(SYSTEM_SUDOERS)))
    );
    assert!(
        real.iter()
            .any(|st| matches!(st, Step::InstallToml { path, .. } if path == Path::new(INSTALL_FILE)))
    );
}

#[test]
fn sudoers_and_unit_follow_the_grant() {
    let s = Stage::new("texts");
    s.accounts(false);
    let mut f = s.facts(Sudo::Actions);
    f.actions = Ok("# action apt: x\ncrew-worker ALL=(root) NOPASSWD: /usr/bin/apt-get update\n".to_owned());
    let actions = f.sudoers_text();
    assert!(actions.starts_with(SUDOERS_MARKER), "{actions}");
    assert!(actions.contains("NOPASSWD: /usr/bin/apt-get update"));
    assert!(!actions.contains("NOPASSWD: ALL"));
    assert!(f.unit_text().contains("\nNoNewPrivileges=yes\n"));
    assert!(f.unit_text().contains("\nUser=crew-worker\n"));
    assert!(f.unit_text().contains("\nExecStart=/usr/local/bin/crew daemon\n"));
    // The daemon sends READY=1 and WATCHDOG=1 (daemon::service), so the unit may wait for them;
    // exit 1 stays down, a local error (75) is restarted.
    for line in [
        "Type=notify",
        "WatchdogSec=120",
        "Restart=on-failure",
        "RestartPreventExitStatus=1",
        "KillMode=mixed",
        "TimeoutStopSec=120",
    ] {
        assert!(f.unit_text().contains(&format!("\n{line}\n")), "{line}");
    }
    assert!(!f.unit_text().contains("Type=simple"));
    let full = s.facts(Sudo::Full);
    assert!(
        full.sudoers_text()
            .contains("\ncrew-worker ALL=(ALL:ALL) NOPASSWD: ALL\n")
    );
    assert!(full.sudoers_text().contains("environment rtx"));
    assert!(!full.unit_text().contains("NoNewPrivileges=yes"));
    // full never without a declared machine: refused, and the text falls back to actions.
    let mut undeclared = s.facts(Sudo::Full);
    undeclared.environment = Some(Err("no".to_owned()));
    assert!(!undeclared.sudoers_text().contains("NOPASSWD: ALL"));
}

#[test]
fn install_toml_renders_what_layout_accepts() {
    let spec = InstallSpec {
        sudo: Sudo::Full,
        environment: Some("rtx".to_owned()),
        installed_at: rfc3339(1_797_336_000),
        installer_version: "1.2.3".to_owned(),
    };
    assert_eq!(spec.installed_at, "2026-12-15T12:00:00Z");
    let i = parse_install(&spec.render(990)).expect("parses");
    assert_eq!(
        (i.worker_user.as_str(), i.worker_uid, i.sudo),
        (WORKER_USER, 990, Sudo::Full)
    );
    assert_eq!(i.environment.as_deref(), Some("rtx"));
}

#[test]
fn every_refusal_has_its_reason() {
    let s = Stage::new("refuse");
    s.accounts(false);
    let ok = s.facts(Sudo::Actions);
    assert!(refusal(&ok, Task::Install, false).is_none());
    type Spoil = fn(&mut SystemFacts);
    let cases: [(&str, Task, Spoil); 11] = [
        ("Linux only", Task::Install, |f| f.supported = false),
        ("must run as root", Task::Verify, |f| f.euid = Some(f.root_uid + 1)),
        ("Claude Code session", Task::Uninstall { purge: false }, |f| {
            f.claude = Some("CLAUDECODE is set".to_owned());
        }),
        ("needs visudo, systemctl", Task::Install, |f| {
            f.missing = vec!["visudo", "systemctl"]
        }),
        ("needs this machine declared", Task::Install, |f| {
            f.sudo = Sudo::Full;
            f.environment = Some(Err("no entry".to_owned()));
        }),
        ("login shell /bin/bash", Task::Install, |f| {
            f.accounts = Accounts::parse("crew-worker:x:990:990::/var/lib/crew/home:/bin/bash\n", "crew:x:990:\n");
        }),
        ("has other members (ana)", Task::Install, |f| {
            f.accounts = Accounts::parse(
                "crew-worker:x:990:990::/var/lib/crew/home:/usr/sbin/nologin\nana:x:1000:1000::/home/ana:/bin/bash\n",
                "crew:x:990:ana\n",
            );
        }),
        ("crew did not write it", Task::Install, |f| {
            f.existing_sudoers = Some("ana ALL=(ALL) ALL\n".to_owned());
        }),
        ("own crew daemon runs", Task::Install, |f| {
            f.user_daemon = Some("ana's own crew daemon runs".to_owned());
        }),
        ("root will not install it", Task::Install, |f| {
            if let Some(m) = f.mcp_src.as_mut() {
                m.problem = Some("crewwire-mcp is owned by uid 1234, neither root nor you".to_owned());
            }
        }),
        ("fix the policy", Task::Install, |f| {
            f.actions = Err("policy.toml has problems".to_owned())
        }),
    ];
    for (want, task, spoil) in cases {
        let mut f = s.facts(Sudo::Actions);
        spoil(&mut f);
        let err = refusal(&f, task, false).expect(want);
        assert!(err.to_string().contains(want), "{want}: {err}");
        let exit2 = matches!(err, CrewError::Usage(_));
        assert_eq!(exit2, want != "fix the policy", "{want}");
    }
    // A Claude Code session may still --verify (it reads only).
    let mut f = s.facts(Sudo::Actions);
    f.claude = Some("CLAUDECODE is set".to_owned());
    assert!(refusal(&f, Task::Verify, false).is_none());
    // A foreign sudoers file goes with --force; crew's own is replaced without it.
    let mut f = s.facts(Sudo::Actions);
    f.existing_sudoers = Some("ana ALL=(ALL) ALL\n".to_owned());
    assert!(refusal(&f, Task::Install, true).is_none());
    f.existing_sudoers = Some(format!("{SUDOERS_MARKER} old\n"));
    assert!(refusal(&f, Task::Install, false).is_none());
    // A worker crew made before is fine.
    s.accounts(true);
    let f = s.facts(Sudo::Actions);
    assert!(refusal(&f, Task::Install, false).is_none());
}

#[test]
fn a_real_run_installs_with_owners_and_modes_and_a_second_changes_nothing() {
    let s = Stage::new("real");
    // The accounts exist already, as if useradd had run: the test cannot run the real one.
    s.accounts(true);
    let f = s.facts(Sudo::Actions);
    // Swapped after the plan was made: root installs the bytes the plan read, not these.
    fs::write(s.at("/src/crew"), b"swapped").expect("swap");
    fs::create_dir_all(s.at("/etc/crew")).expect("etc/crew");
    fs::write(s.at("/etc/crew/crew.conf"), "url = \"http://x\"\ntoken = \"t\"\n").expect("conf");
    platform::set_mode(&s.at("/etc/crew/crew.conf"), 0o600).expect("mode");
    let runner = enabled();
    let ctx = s.ctx(&runner);
    let steps = plan(&f, Goal::Install);
    execute(&steps, &mut Real(&ctx)).expect("install");
    let calls = runner.calls.borrow().clone();
    assert!(
        !calls
            .iter()
            .any(|c| c.starts_with("useradd") || c.starts_with("groupadd")),
        "{calls:?}"
    );
    let visudo = calls
        .iter()
        .position(|c| c.starts_with("visudo -cf "))
        .expect("visudo ran");
    assert!(
        calls[visudo].contains(".50-crew-worker.crewwire-tmp-"),
        "checked the staged file"
    );
    assert!(
        calls
            .iter()
            .any(|c| c == &format!("systemctl --root={} enable {UNIT_NAME}", s.dir.display()))
    );
    assert_eq!(fs::read(s.at("/usr/local/bin/crew")).expect("crew"), b"crew-bytes");
    for (path, mode) in [
        ("/etc/crew", 0o755),
        ("/var/lib/crew", 0o750),
        ("/var/lib/crew/home", 0o700),
        ("/usr/local/bin/crew", 0o755),
        ("/etc/crew/crew.conf", 0o640),
        ("/etc/crew/worker-settings.json", 0o644),
        ("/etc/systemd/system/crew-daemon.service", 0o644),
        ("/etc/sudoers.d/50-crew-worker", 0o440),
        ("/etc/crew/install.toml", 0o644),
    ] {
        assert_eq!(mode_of(&s.at(path)), mode, "{path}");
    }
    let toml = fs::read_to_string(s.at("/etc/crew/install.toml")).expect("toml");
    assert_eq!(parse_install(&toml).expect("parses").worker_uid, s.uid);
    // What crew itself resolves from it: the root-file checks pass on the stage.
    assert_eq!(Trust::Root(s.root()).check(&s.at("/etc/crew/install.toml")), None);
    assert!(verify(&steps, &ctx).expect("verify").is_empty());
    let extra = verify_extra(&f, &s.root(), &runner).expect("extra");
    assert!(extra.is_empty(), "{extra:?}");
    // A second run changes nothing but the systemctl call it always makes.
    for st in &steps {
        let o = Real(&ctx).apply(st).expect("again");
        let always = matches!(st, Step::Run { when: When::Always, .. });
        assert!(
            always || matches!(o, Outcome::Unchanged | Outcome::Note),
            "{st:?}: {o:?}"
        );
    }
    let names: Vec<String> = fs::read_dir(s.at("/etc/sudoers.d"))
        .expect("dir")
        .map(|e| e.expect("e").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["50-crew-worker"], "no temporary file left");
    // Drift: a loosened mode, a changed sudoers, the unit disabled.
    platform::set_mode(&s.at("/etc/crew/install.toml"), 0o666).expect("chmod");
    fs::remove_file(s.at("/etc/sudoers.d/50-crew-worker")).expect("rm sudoers");
    fs::write(
        s.at("/etc/sudoers.d/50-crew-worker"),
        "crew-worker ALL=(ALL) NOPASSWD: ALL\n",
    )
    .expect("sudoers");
    let drift = verify(&steps, &ctx).expect("verify").join("\n");
    assert!(drift.contains("install.toml has mode 666"), "{drift}");
    assert!(
        drift.contains("different content") && drift.contains("50-crew-worker"),
        "{drift}"
    );
    let off = Recording::default();
    let extra = verify_extra(&f, &s.root(), &off).expect("extra").join("\n");
    assert!(extra.contains("not enabled"), "{extra}");
    assert!(extra.contains("group and others may not write"), "{extra}");
}

#[test]
fn a_sudoers_file_visudo_refuses_is_never_installed() {
    let s = Stage::new("visudo");
    s.accounts(true);
    let f = s.facts(Sudo::Actions);
    let runner = Recording {
        answers: vec![(
            "visudo",
            Ran {
                code: Some(1),
                stdout: String::new(),
                stderr: "syntax error near line 3".to_owned(),
            },
        )],
        ..Recording::default()
    };
    let ctx = s.ctx(&runner);
    let steps = plan(&f, Goal::Install);
    let err = execute(&steps, &mut Real(&ctx)).expect_err("refused");
    assert!(err.to_string().contains("syntax error near line 3"), "{err}");
    let dir = s.at("/etc/sudoers.d");
    assert_eq!(fs::read_dir(&dir).expect("dir").count(), 0, "nothing in sudoers.d");
    assert!(
        !s.at("/etc/crew/install.toml").exists(),
        "install.toml comes after, so not written"
    );
}

#[test]
fn a_run_cut_short_never_leaves_a_grant() {
    let s = Stage::new("cut");
    s.accounts(true);
    let f = s.facts(Sudo::Actions);
    let steps = plan(&f, Goal::Install);
    let sudoers = s.at("/etc/sudoers.d/50-crew-worker");
    // systemctl fails: the run stops before the sudoers step.
    let failing = Recording {
        answers: vec![(
            "systemctl --root=",
            Ran {
                code: Some(1),
                stdout: String::new(),
                stderr: "unit broken".to_owned(),
            },
        )],
        ..Recording::default()
    };
    let err = execute(&steps, &mut Real(&s.ctx(&failing))).expect_err("systemctl failed");
    assert!(err.to_string().contains("unit broken"), "{err}");
    assert!(!sudoers.exists(), "no grant written");
    // install.toml cannot be written (a directory in its place): the grant written just before
    // is removed.
    fs::create_dir_all(s.at("/etc/crew/install.toml")).expect("in the way");
    let runner = enabled();
    let err = execute(&steps, &mut Real(&s.ctx(&runner))).expect_err("install.toml failed");
    assert!(
        err.to_string().contains("so the cut-short install grants nothing"),
        "{err}"
    );
    assert!(!sudoers.exists(), "the grant was taken back");
    assert!(
        runner.calls.borrow().iter().any(|c| c.starts_with("visudo -cf ")),
        "it was written"
    );
}

#[test]
fn a_dry_run_changes_nothing() {
    let s = Stage::new("dry");
    s.accounts(false);
    let f = s.facts(Sudo::Actions);
    let runner = Recording::default();
    let ctx = s.ctx(&runner);
    execute(&plan(&f, Goal::Install), &mut DryRun(&ctx)).expect("dry");
    assert!(runner.calls.borrow().is_empty(), "a dry run runs nothing");
    assert!(!s.at("/etc/crew").exists() && !s.at("/usr/local").exists());
}

#[test]
fn uninstall_takes_sudoers_first_and_purge_the_worker() {
    let s = Stage::new("uninstall");
    s.accounts(true);
    let f = s.facts(Sudo::Actions);
    let runner = enabled();
    let ctx = s.ctx(&runner);
    execute(&plan(&f, Goal::Install), &mut Real(&ctx)).expect("install");
    fs::write(s.at("/var/lib/crew/policy-audit.log"), "x").expect("log");
    let steps = plan(&f, Goal::Uninstall { purge: false });
    assert!(matches!(&steps[0], Step::RemoveFile { path, .. } if path.ends_with("50-crew-worker")));
    let disable = position(
        &steps,
        |st| matches!(st, Step::Run { args, .. } if args.contains(&"disable".to_owned())),
    );
    let toml = position(
        &steps,
        |st| matches!(st, Step::RemoveFile { path, .. } if path.ends_with("install.toml")),
    );
    let bin = position(
        &steps,
        |st| matches!(st, Step::RemoveFile { path, .. } if path.ends_with("bin/crew")),
    );
    assert!(0 < disable && disable < toml && toml < bin);
    runner.calls.borrow_mut().clear();
    execute(&steps, &mut Real(&ctx)).expect("uninstall");
    assert!(!s.at("/etc/sudoers.d/50-crew-worker").exists());
    assert!(!s.at("/etc/crew/install.toml").exists() && !s.at("/usr/local/bin/crew").exists());
    assert!(
        s.at("/var/lib/crew/policy-audit.log").exists(),
        "state stays without --purge"
    );
    assert!(s.at("/etc/crew").is_dir(), "the owner's directory stays");
    assert_eq!(
        runner.calls.borrow().clone(),
        [format!("systemctl --root={} disable {UNIT_NAME}", s.dir.display())]
    );
    runner.calls.borrow_mut().clear();
    execute(&plan(&f, Goal::Uninstall { purge: true }), &mut Real(&ctx)).expect("purge");
    assert!(!s.at("/var/lib/crew").exists());
    let prefix = s.dir.display().to_string();
    assert_eq!(
        runner.calls.borrow().clone(),
        [
            format!("userdel --prefix {prefix} crew-worker"),
            format!("groupdel --prefix {prefix} crew")
        ],
        "the unit is gone already, so no disable"
    );
}

#[test]
fn a_held_daemon_lock_is_seen() {
    let s = Stage::new("lock");
    let path = s.dir.join("daemon.lock");
    assert!(!lock_held(&path), "missing");
    let file = File::create(&path).expect("lock file");
    assert!(!lock_held(&path), "nobody holds it");
    file.try_lock().expect("lock");
    assert!(lock_held(&path), "held");
    drop(file);
    assert!(!lock_held(&path), "released");
}

#[test]
fn a_user_daemon_blocks_only_for_the_same_agent() {
    let s = Stage::new("daemon");
    s.accounts(false);
    let ana = s.uid + 7;
    let user_dir = s.at("/home/ana/.config/crew");
    fs::create_dir_all(&user_dir).expect("user dir");
    fs::create_dir_all(s.at("/etc/crew")).expect("etc/crew");
    let conf = "url = \"http://srv\"\ntoken = \"t1\"\n";
    fs::write(user_dir.join("crew.conf"), conf).expect("user conf");
    fs::write(s.at("/etc/crew/crew.conf"), conf).expect("system conf");
    let places = Places {
        prefix: Some(s.dir.clone()),
    };
    let accounts = Accounts::read(Some(&s.dir));
    assert_eq!(user_daemon(&places, &accounts, Some(ana)), None, "no daemon runs");
    let lock = File::create(user_dir.join("daemon.lock")).expect("lock");
    lock.try_lock().expect("hold");
    let why = user_daemon(&places, &accounts, Some(ana)).expect("same agent");
    assert!(why.contains("ana's own crew daemon runs"), "{why}");
    assert_eq!(
        user_daemon(&places, &accounts, None),
        None,
        "no SUDO_UID: no owner to ask about"
    );
    fs::write(s.at("/etc/crew/crew.conf"), "url = \"http://srv\"\ntoken = \"t2\"\n").expect("other agent");
    assert_eq!(user_daemon(&places, &accounts, Some(ana)), None, "another agent");
}

#[test]
fn the_worker_gets_the_section_in_its_own_home_and_the_details_are_roots() {
    let s = Stage::new("claudemd");
    s.accounts(true);
    let mut f = s.facts(Sudo::Actions);
    let steps = plan(&f, Goal::Install);
    let (path, block) = super::super::planned_block(&steps).expect("section");
    assert_eq!(
        path,
        s.at("/var/lib/crew/home/.claude/CLAUDE.md"),
        "the worker's, not root's"
    );
    // The path the worker's own crew resolves for it, under the same root.
    let root = s.root();
    assert_eq!(
        crew::layout::claude_md(&root.path(Path::new("/var/lib/crew")).join(crew::layout::WORKER_HOME)),
        path
    );
    assert!(
        block.contains("/etc/crew/agent-guide.md"),
        "the real path, not the stage's"
    );
    // The same text root's `crew guide --refresh` keeps there (`claude_md::system_block`).
    assert_eq!(block, super::claude_md::system_block());
    assert!(block.contains("Managed by crew: it is replaced between these markers on update"));
    assert!(steps.iter().any(|st| matches!(
        st,
        Step::ClaudeMd { anchor: Some(a), .. } if *a == s.at("/var/lib/crew")
    )));
    assert!(steps.iter().any(|st| matches!(
        st,
        Step::OwnedFile { path, owner: Owner::Root, mode: 0o644, .. } if *path == s.at("/etc/crew/agent-guide.md")
    )));
    // The section comes after the home exists.
    let home = position(
        &steps,
        |st| matches!(st, Step::OwnedDir { path, .. } if path.ends_with("home")),
    );
    let section = position(&steps, |st| matches!(st, Step::ClaudeMd { .. }));
    assert!(home < section);

    // A real run: the worker's own instructions kept, the section added, the details root's 644.
    let worker_md = s.at("/var/lib/crew/home/.claude/CLAUDE.md");
    fs::create_dir_all(worker_md.parent().expect("dir")).expect("dir");
    fs::write(&worker_md, "worker notes\n").expect("md");
    let runner = enabled();
    let ctx = s.ctx(&runner);
    execute(&steps, &mut Real(&ctx)).expect("install");
    let text = fs::read_to_string(&worker_md).expect("md");
    assert!(text.starts_with("worker notes\n\n<!-- crewwire:begin -->"), "{text}");
    assert_eq!(mode_of(&s.at("/etc/crew/agent-guide.md")), 0o644);
    assert_eq!(
        fs::read_to_string(s.at("/etc/crew/agent-guide.md")).expect("details"),
        crew::guide::details()
    );
    assert!(verify(&steps, &ctx).expect("verify").is_empty());
    let extra = verify_extra(&f, &s.root(), &runner).expect("extra");
    assert!(extra.is_empty(), "{extra:?}");
    fs::write(&worker_md, "worker notes\n").expect("section removed by hand");
    fs::write(s.at("/etc/crew/agent-guide.md"), "edited").expect("details edited");
    let drift = verify(&steps, &ctx).expect("verify").join("\n");
    assert!(drift.contains("no Crewwire section in"), "{drift}");
    assert!(drift.contains("agent-guide.md"), "{drift}");
    execute(&steps, &mut Real(&ctx)).expect("repair");
    // Uninstall takes out the section and the details file only.
    execute(&plan(&f, Goal::Uninstall { purge: false }), &mut Real(&ctx)).expect("uninstall");
    assert_eq!(fs::read_to_string(&worker_md).expect("md"), "worker notes\n");
    assert!(!s.at("/etc/crew/agent-guide.md").exists());

    // --no-claude-md: no section, but the details file still.
    f.claude_md = false;
    let off = plan(&f, Goal::Install);
    assert!(!off.iter().any(|st| matches!(st, Step::ClaudeMd { .. })));
    assert!(
        off.iter()
            .any(|st| matches!(st, Step::OwnedFile { path, .. } if path.ends_with("agent-guide.md")))
    );
    assert!(
        !plan(&f, Goal::Uninstall { purge: false })
            .iter()
            .any(|st| matches!(st, Step::RemoveClaudeMd { .. }))
    );
}

#[test]
fn a_dry_run_before_the_worker_exists_says_the_section_is_missing() {
    let s = Stage::new("claudemd-dry");
    s.accounts(false);
    let f = s.facts(Sudo::Actions);
    let runner = Recording::default();
    let ctx = s.ctx(&runner);
    let steps = plan(&f, Goal::Install);
    super::super::precheck(&steps, &ctx).expect("nothing to refuse");
    let step = steps
        .iter()
        .find(|st| matches!(st, Step::ClaudeMd { .. }))
        .expect("step");
    assert_eq!(DryRun(&ctx).apply(step).expect("dry"), Outcome::Would);
    assert!(!s.at("/var/lib/crew").exists());
}

const TEST_PUB: &str = include_str!("../../../../testdata/minisign/test.pub");

fn has_file(steps: &[Step], name: &str) -> bool {
    steps
        .iter()
        .any(|st| matches!(st, Step::OwnedFile { path, .. } if path.ends_with(name)))
}

#[test]
fn the_root_updater_comes_with_a_key_and_only_with_one() {
    let s = Stage::new("updater-plan");
    s.accounts(false);
    let mut f = s.facts(Sudo::Actions);
    // No key: no updater, units of an earlier install taken away, and a note saying so.
    let none = plan(&f, Goal::Install);
    assert!(!has_file(&none, updater::PATH_UNIT) && !has_file(&none, updater::SERVICE_UNIT));
    assert!(!has_file(&none, "update.pub"));
    assert!(none.iter().any(|st| matches!(
        st,
        Step::RemoveFile { path, .. } if path.ends_with(updater::PATH_UNIT)
    )));
    assert!(
        none.iter()
            .any(|st| matches!(st, Step::Note { text } if text.contains("no update key")))
    );
    // A key given: the key, root's directory and both units, enabled after the daemon's unit.
    f.new_key = Some(Ok(TEST_PUB.to_owned()));
    let with = plan(&f, Goal::Install);
    assert_eq!(with, plan(&f, Goal::Install), "pure");
    let key = position(&with, |st| {
        matches!(
            st,
            Step::OwnedFile { path, owner: Owner::Root, mode: 0o644, content: Content::Text(t) }
                if path == &s.at("/etc/crew/update.pub") && t == TEST_PUB
        )
    });
    let dir = position(
        &with,
        |st| matches!(st, Step::OwnedDir { path, owner: Owner::Root, mode: 0o755 } if path == &s.at("/var/lib/crew-update")),
    );
    let service = position(
        &with,
        |st| matches!(st, Step::OwnedFile { path, .. } if path.ends_with(updater::SERVICE_UNIT)),
    );
    let path_unit = position(
        &with,
        |st| matches!(st, Step::OwnedFile { path, .. } if path.ends_with(updater::PATH_UNIT)),
    );
    let enable = position(
        &with,
        |st| matches!(st, Step::Run { args, .. } if args.last().is_some_and(|a| a == updater::PATH_UNIT)),
    );
    let sudoers = position(&with, |st| matches!(st, Step::Sudoers { .. }));
    assert!(key < dir && dir < service && service < path_unit && path_unit < enable && enable < sudoers);
    let Step::Run { args, .. } = &with[enable] else {
        panic!()
    };
    assert_eq!(args[0], format!("--root={}", s.dir.display()), "offline on a stage");
    assert!(!args.contains(&"--now".to_owned()));
    assert!(
        !with
            .iter()
            .any(|st| matches!(st, Step::Note { text } if text.contains("no update key")))
    );
    // A key already there: kept as it is (owner and mode set), the updater stays.
    f.new_key = None;
    f.has_update_key = true;
    let kept = plan(&f, Goal::Install);
    assert!(has_file(&kept, updater::PATH_UNIT));
    assert!(kept.iter().any(|st| matches!(
        st,
        Step::FixMeta { path, owner: Owner::Root, mode: 0o644 } if path.ends_with("update.pub")
    )));
    // On the real root the path unit is started too, after daemon-reload.
    f.places.prefix = None;
    let real = plan(&f, Goal::Install);
    let reload = position(
        &real,
        |st| matches!(st, Step::Run { args, .. } if args == &["daemon-reload"]),
    );
    let enable = position(
        &real,
        |st| matches!(st, Step::Run { args, .. } if args == &["enable", "--now", updater::PATH_UNIT]),
    );
    assert!(reload < enable);
}

#[test]
fn the_unit_texts_run_root_update_hardened() {
    let service = updater::service_unit_text();
    for line in [
        "Type=oneshot",
        "ExecStart=/usr/local/bin/crew root-update",
        "ProtectSystem=strict",
        "ReadWritePaths=/usr/local/bin /var/lib/crew /var/lib/crew-update /etc/crew /run",
        "PrivateTmp=yes",
        "NoNewPrivileges=yes",
        "TimeoutStartSec=600",
    ] {
        assert!(service.contains(&format!("\n{line}\n")), "{line}");
    }
    assert!(!service.contains("PrivateNetwork"), "it downloads from the LAN server");
    // `User=` (even `User=root`) makes systemd take away the right to setuid: the probe of the new
    // binary as the worker got EPERM on a real machine (task #175).
    assert!(
        !service
            .lines()
            .any(|l| l.starts_with("User=") || l.starts_with("Group=")),
        "no User= or Group= in the root updater's unit"
    );
    let path = updater::path_unit_text();
    assert!(path.contains("\nPathChanged=/var/lib/crew/update-request.json\n"));
    assert!(path.contains("\nUnit=crew-update.service\n"));
}

#[test]
fn a_bad_update_key_is_refused_before_anything() {
    let s = Stage::new("updater-refuse");
    s.accounts(false);
    let mut f = s.facts(Sudo::Actions);
    f.new_key = Some(Err("not a minisign public key".to_owned()));
    let err = refusal(&f, Task::Install, false).expect("refused");
    assert!(
        matches!(&err, CrewError::Usage(m) if m.contains("--update-key not a minisign public key")),
        "{err}"
    );
}

#[test]
fn the_updater_installs_verifies_drifts_and_uninstalls() {
    let s = Stage::new("updater-real");
    s.accounts(true);
    let mut f = s.facts(Sudo::Actions);
    f.new_key = Some(Ok(TEST_PUB.to_owned()));
    let runner = enabled();
    let ctx = s.ctx(&runner);
    let steps = plan(&f, Goal::Install);
    // A dry run first changes nothing.
    execute(&steps, &mut DryRun(&ctx)).expect("dry");
    assert!(!s.at("/etc/crew/update.pub").exists() && runner.calls.borrow().is_empty());
    execute(&steps, &mut Real(&ctx)).expect("install");
    for (path, mode) in [
        ("/etc/crew/update.pub", 0o644),
        ("/var/lib/crew-update", 0o755),
        ("/etc/systemd/system/crew-update.service", 0o644),
        ("/etc/systemd/system/crew-update.path", 0o644),
    ] {
        assert_eq!(mode_of(&s.at(path)), mode, "{path}");
    }
    assert_eq!(fs::read_to_string(s.at("/etc/crew/update.pub")).expect("key"), TEST_PUB);
    assert!(
        runner
            .calls
            .borrow()
            .iter()
            .any(|c| c == &format!("systemctl --root={} enable crew-update.path", s.dir.display()))
    );
    // A later run without --update-key sees the key and keeps everything as it is.
    f.new_key = None;
    f.has_update_key = true;
    let kept = plan(&f, Goal::Install);
    assert!(verify(&kept, &ctx).expect("verify").is_empty());
    let extra = verify_extra(&f, &s.root(), &runner).expect("extra");
    assert!(extra.is_empty(), "{extra:?}");
    assert!(super::super::updater_notes(&f).is_empty());
    // Drift: a unit removed, the key not a key, the path unit disabled.
    fs::remove_file(s.at("/etc/systemd/system/crew-update.path")).expect("rm unit");
    fs::write(s.at("/etc/crew/update.pub"), "not a key\n").expect("spoil key");
    let drift = verify(&kept, &ctx).expect("verify").join("\n");
    assert!(
        drift.contains("missing:") && drift.contains("crew-update.path"),
        "{drift}"
    );
    let disabled = Recording {
        answers: vec![(
            "systemctl --root=",
            Ran {
                code: Some(1),
                stdout: "disabled\n".to_owned(),
                stderr: String::new(),
            },
        )],
        ..Recording::default()
    };
    let extra = verify_extra(&f, &s.root(), &disabled).expect("extra").join("\n");
    assert!(extra.contains("crew-update.path is not enabled (disabled)"), "{extra}");
    assert!(extra.contains("the update key:"), "{extra}");
    // Without any key, --verify says so and calls it no drift.
    let mut bare = s.facts(Sudo::Actions);
    bare.has_update_key = false;
    let notes = super::super::updater_notes(&bare);
    assert!(notes.len() == 1 && notes[0].contains("the root updater"), "{notes:?}");
    // Repair, then uninstall: the units and the .old binaries go, the key stays; --purge takes
    // root's directory.
    fs::write(s.at("/etc/crew/update.pub"), TEST_PUB).expect("key back");
    execute(&kept, &mut Real(&ctx)).expect("repair");
    fs::write(s.at("/usr/local/bin/crew.old"), b"previous").expect("old");
    runner.calls.borrow_mut().clear();
    let gone = plan(&f, Goal::Uninstall { purge: false });
    let disable_daemon = position(
        &gone,
        |st| matches!(st, Step::Run { args, .. } if args.last().is_some_and(|a| a == UNIT_NAME)),
    );
    let disable_updater = position(
        &gone,
        |st| matches!(st, Step::Run { args, .. } if args.last().is_some_and(|a| a == updater::PATH_UNIT)),
    );
    assert!(disable_daemon < disable_updater);
    execute(&gone, &mut Real(&ctx)).expect("uninstall");
    for path in [
        "/etc/systemd/system/crew-update.path",
        "/etc/systemd/system/crew-update.service",
        "/usr/local/bin/crew.old",
    ] {
        assert!(!s.at(path).exists(), "{path}");
    }
    assert!(s.at("/etc/crew/update.pub").exists(), "the key stays with /etc/crew");
    assert!(
        s.at("/var/lib/crew-update").is_dir(),
        "root's record stays without --purge"
    );
    assert_eq!(
        runner.calls.borrow().clone(),
        [
            format!("systemctl --root={} disable {UNIT_NAME}", s.dir.display()),
            format!("systemctl --root={} disable crew-update.path", s.dir.display())
        ]
    );
    execute(&plan(&f, Goal::Uninstall { purge: true }), &mut Real(&ctx)).expect("purge");
    assert!(!s.at("/var/lib/crew-update").exists());
}
