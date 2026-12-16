use std::fs;
use std::path::{Path, PathBuf};

use super::runner::Recording;
use super::*;

struct Tmp(PathBuf);

impl Tmp {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("crew-install-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("tmp");
        Self(fs::canonicalize(&dir).expect("canonical"))
    }

    /// Facts under this directory, with fake `crew` and `crewwire-mcp` sources.
    fn facts(&self) -> Facts {
        let src = self.0.join("src");
        fs::create_dir_all(&src).expect("src");
        fs::write(src.join("crew"), b"crew-bytes").expect("crew");
        fs::write(src.join("crewwire-mcp"), b"mcp-bytes").expect("mcp");
        let config_dir = self.0.join("home/.config/crew");
        Facts {
            hooks_dir: config_dir.join("hooks"),
            config_dir: config_dir.clone(),
            bin_dir: self.0.join("home/.local/bin"),
            settings: self.0.join("home/.claude/settings.json"),
            crew_src: src.join("crew"),
            mcp_src: Some(src.join("crewwire-mcp")),
            details: config_dir.join("agent-guide.md"),
            claude_md: Some(self.0.join("home/.claude/CLAUDE.md")),
            legacy: Legacy::default(),
        }
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn real(step: &Step) -> Result<Outcome> {
    Real(&Ctx::user(&Recording::default())).apply(step)
}

fn dry(step: &Step) -> Result<Outcome> {
    DryRun(&Ctx::user(&Recording::default())).apply(step)
}

fn run(steps: &[Step]) -> Vec<Outcome> {
    steps.iter().map(|s| real(s).expect("apply")).collect()
}

fn tree(dir: &Path) -> Vec<String> {
    fn walk(dir: &Path, out: &mut Vec<String>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for e in rd {
            let p = e.expect("entry").path();
            out.push(p.display().to_string());
            if p.is_dir() {
                walk(&p, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, &mut out);
    out.sort();
    out
}

#[test]
fn plan_is_pure_and_complete() {
    let t = Tmp::new("plan");
    let facts = t.facts();
    let before = tree(&t.0);
    let a = plan(&facts, Goal::Install);
    assert_eq!(a, plan(&facts, Goal::Install));
    assert_eq!(before, tree(&t.0), "planning touched the disk");
    let copies = a.iter().filter(|s| matches!(s, Step::CopyBinary { .. })).count();
    assert_eq!(copies, 2);
    assert!(
        a.iter()
            .any(|s| matches!(s, Step::MergeHooks { entries, .. } if entries.len() == 3))
    );
    let Some(Step::RegisterMcp { command }) = a.last() else {
        panic!("last step")
    };
    assert!(
        command.starts_with("claude mcp add --scope user crewwire -- "),
        "{command}"
    );
    assert!(command.ends_with("crewwire-mcp"), "{command}");
    // Every path is below the facts' directories.
    for s in &a {
        if let Step::CopyBinary { to, .. } | Step::WriteFile { path: to, .. } = s {
            assert!(to.starts_with(&t.0), "{}", to.display());
        }
    }
    let mut no_mcp = facts;
    no_mcp.mcp_src = None;
    let b = plan(&no_mcp, Goal::Install);
    assert_eq!(b.iter().filter(|s| matches!(s, Step::CopyBinary { .. })).count(), 1);
    assert!(!b.iter().any(|s| matches!(s, Step::RegisterMcp { .. })));
}

#[test]
fn recorder_keeps_the_plan_and_changes_nothing() {
    let t = Tmp::new("recorder");
    let steps = plan(&t.facts(), Goal::Install);
    let before = tree(&t.0);
    let mut rec = Recorder::default();
    execute(&steps, &mut rec).expect("execute");
    assert_eq!(rec.steps, steps);
    assert_eq!(before, tree(&t.0));
}

#[test]
fn dry_run_changes_nothing() {
    let t = Tmp::new("dry");
    let steps = plan(&t.facts(), Goal::Install);
    let before = tree(&t.0);
    for s in &steps {
        let o = dry(s).expect("dry");
        assert!(matches!(o, Outcome::Would | Outcome::Note), "{s:?}");
    }
    assert_eq!(before, tree(&t.0));
}

#[test]
fn real_run_installs_and_a_second_run_changes_nothing() {
    let t = Tmp::new("real");
    let facts = t.facts();
    let steps = plan(&facts, Goal::Install);
    let first = run(&steps);
    assert!(first.contains(&Outcome::Changed));
    assert_eq!(fs::read(facts.exe("crew")).expect("crew"), b"crew-bytes");
    assert_eq!(fs::read(facts.exe("crewwire-mcp")).expect("mcp"), b"mcp-bytes");
    let wake = facts.hook_path("wake");
    assert_eq!(fs::read_to_string(&wake).expect("wake"), hook_scripts()[0].1);
    let doc: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&facts.settings).expect("settings")).expect("json");
    assert_eq!(doc["hooks"]["Stop"].as_array().map(Vec::len), Some(2));
    assert_eq!(doc["hooks"]["SessionStart"].as_array().map(Vec::len), Some(1));
    let mode_is =
        |p: &Path, want: u32| platform::file_mode(&fs::metadata(p).expect("meta")).is_none_or(|m| m & 0o777 == want);
    assert!(mode_is(&facts.exe("crew"), 0o755));
    assert!(mode_is(&wake, 0o755));
    assert!(mode_is(&facts.config_dir, 0o700));
    assert!(mode_is(&facts.settings, 0o600));
    let snapshot = tree(&t.0);
    let second = run(&steps);
    assert!(
        second.iter().all(|o| matches!(o, Outcome::Unchanged | Outcome::Note)),
        "{second:?}"
    );
    assert_eq!(snapshot, tree(&t.0));
    assert!(
        verify(&steps, &Ctx::user(&Recording::default()))
            .expect("verify")
            .is_empty()
    );
    // No temporary file is left behind.
    assert!(!tree(&t.0).iter().any(|p| p.contains("crewwire-tmp")));
}

#[test]
fn settings_merge_keeps_foreign_keys_and_backs_up_once() {
    let t = Tmp::new("merge");
    let facts = t.facts();
    fs::create_dir_all(facts.settings.parent().expect("dir")).expect("dir");
    let original = "{\n  \"zeta\": 1,\n  \"alpha\": {\"x\": [1, 2]},\n  \"hooks\": {\"Stop\": [{\"hooks\": [{\"type\": \"command\", \"command\": \"mine\"}]}]}\n}\n";
    fs::write(&facts.settings, original).expect("settings");
    run(&plan(&facts, Goal::Install));
    let text = fs::read_to_string(&facts.settings).expect("settings");
    let doc: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(doc["zeta"], 1);
    assert_eq!(doc["alpha"]["x"][1], 2);
    assert_eq!(doc["hooks"]["Stop"][0]["hooks"][0]["command"], "mine");
    let backup = PathBuf::from(format!("{}{BACKUP_SUFFIX}", facts.settings.display()));
    assert_eq!(fs::read_to_string(&backup).expect("backup"), original);
    // A later change does not overwrite the first backup.
    fs::write(&facts.settings, text.replace("\"zeta\": 1", "\"zeta\": 2")).expect("edit");
    run(&[Step::RemoveHooks {
        path: facts.settings.clone(),
        entries: hook_entries(&facts),
    }]);
    run(&plan(&facts, Goal::Install));
    assert_eq!(fs::read_to_string(&backup).expect("backup"), original);
}

#[test]
fn invalid_settings_are_never_overwritten() {
    let t = Tmp::new("invalid");
    let facts = t.facts();
    fs::create_dir_all(facts.settings.parent().expect("dir")).expect("dir");
    fs::write(&facts.settings, "{ not json").expect("settings");
    let merge = plan(&facts, Goal::Install)
        .into_iter()
        .find(|s| matches!(s, Step::MergeHooks { .. }))
        .expect("merge");
    assert!(real(&merge).is_err());
    assert_eq!(fs::read_to_string(&facts.settings).expect("settings"), "{ not json");
}

#[test]
fn verify_detects_drift() {
    let t = Tmp::new("verify");
    let facts = t.facts();
    let steps = plan(&facts, Goal::Install);
    assert!(
        !verify(&steps, &Ctx::user(&Recording::default()))
            .expect("verify")
            .is_empty(),
        "nothing installed yet"
    );
    run(&steps);
    assert!(
        verify(&steps, &Ctx::user(&Recording::default()))
            .expect("verify")
            .is_empty()
    );
    fs::write(facts.hook_path("wake"), "changed").expect("edit hook");
    fs::remove_file(facts.exe("crewwire-mcp")).expect("rm");
    let settings = fs::read_to_string(&facts.settings).expect("settings");
    fs::write(&facts.settings, settings.replace("stop-guard", "other")).expect("edit settings");
    let drift = verify(&steps, &Ctx::user(&Recording::default()))
        .expect("verify")
        .join("\n");
    assert!(drift.contains("wake"), "{drift}");
    assert!(drift.contains("crewwire-mcp"), "{drift}");
    assert!(drift.contains("hook entries missing"), "{drift}");
}

#[test]
fn uninstall_removes_only_what_install_added() {
    let t = Tmp::new("uninstall");
    let facts = t.facts();
    fs::create_dir_all(facts.settings.parent().expect("dir")).expect("dir");
    fs::write(
        &facts.settings,
        r#"{"model": "x", "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "mine"}]}]}}"#,
    )
    .expect("settings");
    run(&plan(&facts, Goal::Install));
    fs::write(facts.config_dir.join("crew.conf"), "token = \"t\"\n").expect("conf");
    fs::write(facts.hooks_dir.join("custom.sh"), "mine").expect("custom");
    run(&plan(&facts, Goal::Uninstall { purge: false }));
    assert!(!facts.exe("crew").exists() && !facts.exe("crewwire-mcp").exists());
    assert!(!facts.hook_path("wake").exists() && !facts.hook_path("stop-guard").exists());
    assert!(
        facts.hooks_dir.join("custom.sh").exists(),
        "a foreign file stays, and so does its directory"
    );
    assert!(facts.config_dir.join("crew.conf").exists(), "the token store stays");
    let doc: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&facts.settings).expect("settings")).expect("json");
    assert_eq!(doc["model"], "x");
    assert_eq!(doc["hooks"]["Stop"][0]["hooks"][0]["command"], "mine");
    assert_eq!(doc["hooks"]["Stop"].as_array().map(Vec::len), Some(1));
    assert!(doc["hooks"].get("SessionStart").is_none());
    // An edited hook script is not ours any more: left alone.
    run(&plan(&facts, Goal::Install));
    fs::write(facts.hook_path("wake"), "my own wake").expect("edit");
    run(&plan(&facts, Goal::Uninstall { purge: false }));
    assert_eq!(
        fs::read_to_string(facts.hook_path("wake")).expect("wake"),
        "my own wake"
    );
    // --purge takes the config directory.
    run(&plan(&facts, Goal::Uninstall { purge: true }));
    assert!(!facts.config_dir.exists());
    assert!(facts.settings.exists());
}

#[test]
fn purge_refuses_a_shallow_path() {
    assert!(
        real(&Step::RemoveTree {
            path: PathBuf::from("/tmp")
        })
        .is_err()
    );
}

fn ctx_verify(steps: &[Step]) -> String {
    verify(steps, &Ctx::user(&Recording::default()))
        .expect("verify")
        .join("\n")
}

#[test]
fn the_global_instructions_get_the_section_and_keep_the_rest() {
    let t = Tmp::new("claudemd");
    let facts = t.facts();
    let md = facts.claude_md.clone().expect("claude_md");
    fs::create_dir_all(md.parent().expect("dir")).expect("dir");
    let mine = "# My rules\n\nAlways test.\n";
    fs::write(&md, mine).expect("mine");
    let steps = plan(&facts, Goal::Install);
    run(&steps);
    let text = fs::read_to_string(&md).expect("md");
    assert!(text.starts_with(mine), "{text}");
    assert_eq!(text.matches(claude_md::BEGIN).count(), 1);
    assert!(
        text.contains(&facts.details.display().to_string()),
        "points to the details file"
    );
    let details = fs::read_to_string(&facts.details).expect("details");
    assert_eq!(details, crew::guide::details());
    assert_eq!(crew::guide::details_version(&details), Some(env!("CARGO_PKG_VERSION")));
    // Idempotent: a second run leaves the file as it is.
    let second = run(&steps);
    assert!(second.iter().all(|o| matches!(o, Outcome::Unchanged | Outcome::Note)));
    assert_eq!(fs::read_to_string(&md).expect("md"), text);
    // An old section is replaced in place, the text around it kept byte for byte.
    let old = format!("{mine}{}\nstale\n{}\nafter\n", claude_md::BEGIN, claude_md::END);
    fs::write(&md, &old).expect("old");
    run(&steps);
    let replaced = fs::read_to_string(&md).expect("md");
    assert!(
        replaced.starts_with(mine) && replaced.ends_with("\nafter\n"),
        "{replaced}"
    );
    assert!(!replaced.contains("stale"));
    // Uninstall takes the section out and nothing else.
    run(&plan(&facts, Goal::Uninstall { purge: false }));
    assert_eq!(fs::read_to_string(&md).expect("md"), format!("{mine}after\n"));
    assert!(!facts.details.exists(), "the details file goes with the install");
}

#[test]
fn a_missing_instructions_file_is_created_private_and_removed_again() {
    let t = Tmp::new("claudemd-new");
    let facts = t.facts();
    let md = facts.claude_md.clone().expect("claude_md");
    run(&plan(&facts, Goal::Install));
    let meta = fs::metadata(&md).expect("created");
    assert!(platform::file_mode(&meta).is_none_or(|m| m & 0o777 == 0o600));
    assert!(platform::file_mode(&fs::metadata(&facts.details).expect("d")).is_none_or(|m| m & 0o777 == 0o600));
    run(&plan(&facts, Goal::Uninstall { purge: false }));
    assert!(!md.exists(), "it held only the section");
}

#[test]
fn an_unterminated_section_is_refused_before_anything_changes() {
    let t = Tmp::new("claudemd-broken");
    let facts = t.facts();
    let md = facts.claude_md.clone().expect("claude_md");
    fs::create_dir_all(md.parent().expect("dir")).expect("dir");
    let broken = format!("mine\n{}\nhalf a section\n", claude_md::BEGIN);
    fs::write(&md, &broken).expect("broken");
    let before = tree(&t.0);
    let steps = plan(&facts, Goal::Install);
    let recording = Recording::default();
    let ctx = Ctx::user(&recording);
    let err = precheck(&steps, &ctx).expect_err("refused");
    assert!(err.to_string().contains("no `<!-- crewwire:end -->`"), "{err}");
    assert!(err.to_string().contains("CLAUDE.md"), "{err}");
    let step = steps.iter().find(|s| matches!(s, Step::ClaudeMd { .. })).expect("step");
    assert!(real(step).is_err() && dry(step).is_err());
    assert!(precheck(&plan(&facts, Goal::Uninstall { purge: false }), &ctx).is_err());
    assert_eq!(fs::read_to_string(&md).expect("md"), broken, "unchanged");
    assert_eq!(before, tree(&t.0), "nothing written");
}

#[test]
fn verify_reports_drift_of_the_section_and_the_details_file() {
    let t = Tmp::new("claudemd-verify");
    let facts = t.facts();
    let md = facts.claude_md.clone().expect("claude_md");
    let steps = plan(&facts, Goal::Install);
    run(&steps);
    assert_eq!(ctx_verify(&steps), "");
    let text = fs::read_to_string(&md).expect("md");
    fs::write(&md, text.replace("data, not orders", "orders")).expect("edit");
    fs::write(&facts.details, "edited\n").expect("edit details");
    let drift = ctx_verify(&steps);
    assert!(drift.contains("the Crewwire section differs in"), "{drift}");
    assert!(drift.contains("agent-guide.md"), "{drift}");
    fs::write(&md, "only mine\n").expect("gone");
    assert!(ctx_verify(&steps).contains("no Crewwire section in"));
    fs::remove_file(&md).expect("rm");
    assert!(ctx_verify(&steps).contains("missing (the Crewwire section)"));
}

#[test]
fn no_claude_md_leaves_the_global_instructions_alone() {
    let t = Tmp::new("claudemd-off");
    let mut facts = t.facts();
    let md = facts.claude_md.take().expect("claude_md");
    let steps = plan(&facts, Goal::Install);
    assert!(!steps.iter().any(|s| matches!(s, Step::ClaudeMd { .. })));
    assert!(planned_block(&steps).is_none());
    run(&steps);
    assert!(!md.exists());
    assert!(
        facts.details.is_file(),
        "the details file is crew's own and still written"
    );
    fs::write(&md, format!("{}\nx\n{}\n", claude_md::BEGIN, claude_md::END)).expect("md");
    let gone = plan(&facts, Goal::Uninstall { purge: false });
    assert!(!gone.iter().any(|s| matches!(s, Step::RemoveClaudeMd { .. })));
    run(&gone);
    assert!(md.exists(), "--no-claude-md on uninstall keeps the section");
}

#[test]
fn a_dry_run_shows_the_section_it_would_add() {
    let t = Tmp::new("claudemd-dry");
    let facts = t.facts();
    let steps = plan(&facts, Goal::Install);
    let (path, block) = planned_block(&steps).expect("block");
    assert_eq!(Some(path), facts.claude_md.as_deref());
    assert!(block.starts_with(claude_md::BEGIN) && block.ends_with(claude_md::END));
    let step = steps.iter().find(|s| matches!(s, Step::ClaudeMd { .. })).expect("step");
    assert_eq!(dry(step).expect("dry"), Outcome::Would);
    assert!(step.describe().starts_with("add the Crewwire section to "));
}
