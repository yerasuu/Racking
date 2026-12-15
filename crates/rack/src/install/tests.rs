use std::fs;
use std::path::{Path, PathBuf};

use super::runner::Recording;
use super::*;

struct Tmp(PathBuf);

impl Tmp {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rack-install-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("tmp");
        Self(fs::canonicalize(&dir).expect("canonical"))
    }

    /// Facts under this directory, with fake `rack` and `racking-mcp` sources.
    fn facts(&self) -> Facts {
        let src = self.0.join("src");
        fs::create_dir_all(&src).expect("src");
        fs::write(src.join("rack"), b"rack-bytes").expect("rack");
        fs::write(src.join("racking-mcp"), b"mcp-bytes").expect("mcp");
        let config_dir = self.0.join("home/.config/rack");
        Facts {
            hooks_dir: config_dir.join("hooks"),
            config_dir,
            bin_dir: self.0.join("home/.local/bin"),
            settings: self.0.join("home/.claude/settings.json"),
            rack_src: src.join("rack"),
            mcp_src: Some(src.join("racking-mcp")),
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
        command.starts_with("claude mcp add --scope user racking -- "),
        "{command}"
    );
    assert!(command.ends_with("racking-mcp"), "{command}");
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
    assert_eq!(fs::read(facts.exe("rack")).expect("rack"), b"rack-bytes");
    assert_eq!(fs::read(facts.exe("racking-mcp")).expect("mcp"), b"mcp-bytes");
    let wake = facts.hook_path("wake");
    assert_eq!(fs::read_to_string(&wake).expect("wake"), hook_scripts()[0].1);
    let doc: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&facts.settings).expect("settings")).expect("json");
    assert_eq!(doc["hooks"]["Stop"].as_array().map(Vec::len), Some(2));
    assert_eq!(doc["hooks"]["SessionStart"].as_array().map(Vec::len), Some(1));
    let mode_is =
        |p: &Path, want: u32| platform::file_mode(&fs::metadata(p).expect("meta")).is_none_or(|m| m & 0o777 == want);
    assert!(mode_is(&facts.exe("rack"), 0o755));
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
    assert!(!tree(&t.0).iter().any(|p| p.contains("racking-tmp")));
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
    fs::remove_file(facts.exe("racking-mcp")).expect("rm");
    let settings = fs::read_to_string(&facts.settings).expect("settings");
    fs::write(&facts.settings, settings.replace("stop-guard", "other")).expect("edit settings");
    let drift = verify(&steps, &Ctx::user(&Recording::default()))
        .expect("verify")
        .join("\n");
    assert!(drift.contains("wake"), "{drift}");
    assert!(drift.contains("racking-mcp"), "{drift}");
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
    fs::write(facts.config_dir.join("rack.conf"), "token = \"t\"\n").expect("conf");
    fs::write(facts.hooks_dir.join("custom.sh"), "mine").expect("custom");
    run(&plan(&facts, Goal::Uninstall { purge: false }));
    assert!(!facts.exe("rack").exists() && !facts.exe("racking-mcp").exists());
    assert!(!facts.hook_path("wake").exists() && !facts.hook_path("stop-guard").exists());
    assert!(
        facts.hooks_dir.join("custom.sh").exists(),
        "a foreign file stays, and so does its directory"
    );
    assert!(facts.config_dir.join("rack.conf").exists(), "the token store stays");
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
