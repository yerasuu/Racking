//! `crew link` and `crew join` as two real processes against an in-process server:
//! the inviter waits, the joiner redeems, both show the same words, and only a
//! confirmation lets the new agent talk.
#![cfg(unix)]

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

const LINUX: &str = "linux-token-0123456789abcdef";
const WINDOWS: &str = "windows-token-0123456789abcdef";

struct Env {
    root: PathBuf,
    url: String,
    server: Option<crewwire_server::Running>,
}

impl Env {
    fn new() -> Self {
        Self::new_named("ok")
    }

    fn new_named(tag: &str) -> Self {
        Self::with_extra(tag, "")
    }

    /// A server whose config ends with `extra`.
    fn with_extra(tag: &str, extra: &str) -> Self {
        let root = std::env::temp_dir().join(format!("crew-link-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("root");
        let config = crewwire_server::Config::parse(&format!(
            "bind = \"127.0.0.1:0\"\ndata_dir = {:?}\n[agents.linux]\ntoken = \"{LINUX}\"\nrole = \"main\"\n\
             admin = true\n[agents.windows]\ntoken = \"{WINDOWS}\"\n\
             [agents.pc2]\ntoken = \"pc2-token-0123456789abcdef\"\n{extra}",
            root.join("data").display().to_string()
        ))
        .expect("config");
        let server = crewwire_server::start(&config).expect("start");
        let url = format!("http://{}", server.addr());
        Self {
            root,
            url,
            server: Some(server),
        }
    }

    /// `crew` with no credentials at all but what the caller adds.
    fn bare(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_crew"));
        cmd.args(args)
            .env_remove("CREW_URL")
            .env_remove("CREW_TOKEN")
            .env_remove("CREW_CONFIG")
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("home/.config"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// `crew` as the admin agent `linux`.
    fn admin(&self, args: &[&str]) -> Output {
        self.bare(args)
            .env("CREW_URL", &self.url)
            .env("CREW_TOKEN", LINUX)
            .output()
            .expect("crew")
    }

    /// `crew` with the credentials a join saved in `dir`.
    fn joined(&self, dir: &Path, args: &[&str]) -> Output {
        self.bare(args)
            .env("CREW_CONFIG", dir.join("crew.conf"))
            .output()
            .expect("crew")
    }

    /// Starts `crew join` and reads its output up to the fingerprint, which it prints before waiting.
    fn start_join(&self, code: &str, dir: &Path) -> (Child, String) {
        let child = self
            .bare(&[
                "join",
                code,
                "--server",
                &self.url,
                "--config-dir",
                &dir.display().to_string(),
            ])
            .spawn()
            .expect("crew join");
        wait_for_fingerprint(child)
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        if let Some(s) = self.server.take() {
            s.stop();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The code and invite id from `crew link ... --no-wait`.
fn invite(env: &Env, args: &[&str]) -> (String, String) {
    let out = env.admin(args);
    let all = text(&out);
    assert!(out.status.success(), "{all}");
    let code = all
        .lines()
        .find_map(|l| l.strip_prefix("code: "))
        .unwrap_or_default()
        .to_owned();
    let id = all.split_whitespace().nth(1).unwrap_or_default().to_owned();
    assert_eq!(code.len(), 19, "{all}");
    (code, id)
}

#[test]
fn link_and_join_from_two_terminals() {
    let env = Env::new();
    let mac = env.root.join("mac");

    let (code, id) = invite(&env, &["link", "mac", "--role", "worker", "--no-wait"]);
    let listed = text(&env.admin(&["link", "--list"]));
    assert!(
        listed.contains("mac worker open") && !listed.contains(&code),
        "{listed}"
    );

    let (join, fingerprint) = env.start_join(&code, &mac);
    assert_eq!(fingerprint.split(' ').count(), 4);
    let pending = env.joined(&mac, &["inbox"]);
    assert!(text(&pending).contains("not_confirmed"), "{}", text(&pending));

    let confirm = env.admin(&["link", "--resume", &id, "--yes-if-fingerprint", &fingerprint]);
    let said = text(&confirm);
    assert!(confirm.status.success(), "{said}");
    assert!(said.contains(&fingerprint), "the inviter shows the same words: {said}");
    assert!(said.contains("confirmed: linked with mac"), "{said}");

    let joined = join.wait_with_output().expect("join ends");
    let joined_text = text(&joined);
    assert!(joined.status.success(), "{joined_text}");
    assert!(joined_text.contains("linked with linux"), "{joined_text}");
    assert!(
        joined_text.contains("claude mcp add") && joined_text.contains("crew guide"),
        "{joined_text}"
    );
    assert!(joined_text.contains("crossSessionInbound"), "a worker gets the note");

    let conf = fs::read_to_string(mac.join("crew.conf")).expect("crew.conf");
    let token = conf
        .lines()
        .find_map(|l| l.strip_prefix("token = \""))
        .map(|t| t.trim_end_matches('"'))
        .unwrap_or_default()
        .to_owned();
    assert_eq!(token.len(), 64);
    assert!(!joined_text.contains(&token), "the token is never printed");
    assert!(!said.contains(&token));
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(mac.join("crew.conf")).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let hello = env.joined(&mac, &["say", "linux", "hello from mac"]);
    assert!(hello.status.success(), "{}", text(&hello));
    let inbox = text(&env.admin(&["inbox"]));
    assert!(inbox.contains("hello from mac"), "{inbox}");
    let back = env.admin(&["say", "mac", "welcome"]);
    assert!(back.status.success(), "{}", text(&back));
    let links = text(&env.joined(&mac, &["links"]));
    assert!(links.contains("linux main, via invite, confirmed"), "{links}");
    assert!(links.contains("windows worker, via config"), "{links}");

    let again = env
        .bare(&[
            "join",
            &code,
            "--server",
            &env.url,
            "--config-dir",
            &mac.display().to_string(),
        ])
        .output()
        .expect("crew join");
    assert_eq!(again.status.code(), Some(2), "crew.conf exists: {}", text(&again));

    let gone = env.admin(&["unlink", "mac"]);
    assert!(text(&gone).contains("its token no longer works"), "{}", text(&gone));
    let dead = env.joined(&mac, &["whoami"]);
    assert!(!dead.status.success() && text(&dead).contains("401"), "{}", text(&dead));
}

#[test]
fn denied_or_refused_joins_leave_nothing_usable() {
    let env = Env::new_named("deny");
    let pc = env.root.join("pc");
    let (code, id) = invite(&env, &["link", "--role", "worker", "--no-wait"]);

    fs::create_dir_all(&pc).expect("dir");
    fs::write(pc.join("crew.conf"), "url = \"http://old\"\n").expect("old conf");
    let refused = env
        .bare(&[
            "join",
            &code,
            "--server",
            &env.url,
            "--config-dir",
            &pc.display().to_string(),
        ])
        .output()
        .expect("crew join");
    assert_eq!(refused.status.code(), Some(2), "{}", text(&refused));
    assert!(
        text(&env.admin(&["link", "--list"])).contains(" open"),
        "the code was not used"
    );

    let (join, _) = {
        let mut cmd = env.bare(&[
            "join",
            &code,
            "--server",
            &env.url,
            "--config-dir",
            &pc.display().to_string(),
            "--force",
            "--name",
            "pc",
        ]);
        let child = cmd.spawn().expect("crew join");
        wait_for_fingerprint(child)
    };
    let deny = env.admin(&["link", "--resume", &id, "--yes-if-fingerprint", "x x x x"]);
    assert_eq!(deny.status.code(), Some(1), "{}", text(&deny));
    assert!(text(&deny).contains("denied: pc"), "{}", text(&deny));
    let ended = join.wait_with_output().expect("join ends");
    assert_eq!(ended.status.code(), Some(1), "{}", text(&ended));
    assert!(text(&ended).contains("denied"));
    assert_eq!(
        fs::read_to_string(pc.join("crew.conf")).expect("restored"),
        "url = \"http://old\"\n",
        "the old crew.conf is back"
    );

    let (_, id2) = invite(&env, &["link", "--no-wait"]);
    let cancel = env.admin(&["link", "--cancel", &id2]);
    assert!(cancel.status.success(), "{}", text(&cancel));
    let bad = env
        .bare(&[
            "join",
            "2222-3333-4444-5555",
            "--server",
            &env.url,
            "--config-dir",
            &env.root.join("x").display().to_string(),
        ])
        .output()
        .expect("crew join");
    assert_eq!(bad.status.code(), Some(1));
    assert!(text(&bad).contains("bad_code"));
    let https = env
        .bare(&["join", "2222-3333-4444-5555", "--server", "https://127.0.0.1:1"])
        .output()
        .expect("crew");
    assert_eq!(https.status.code(), Some(2));
}

/// The server offers its `[updates] public_key` once the link is confirmed; a join with no one to
/// ask shows it with its id and the `crew update --set-key` hint and pins nothing, and a join next
/// to a pinned key never replaces it.
#[test]
fn an_offered_update_key_is_shown_never_pinned_unasked() {
    let key = include_str!("../../../testdata/minisign/test.pub");
    let other = include_str!("../../../testdata/minisign/other.pub");
    let line = key.lines().nth(1).unwrap_or_default();
    let env = Env::with_extra("key", &format!("[updates]\npublic_key = \"{line}\"\n"));
    let pinned = env.root.join("home/.config/crew/update.pub");

    let join = |name: &str| {
        let (code, id) = invite(&env, &["link", name, "--role", "worker", "--no-wait"]);
        let dir = env.root.join(name);
        let (child, fingerprint) = env.start_join(&code, &dir);
        let confirm = env.admin(&["link", "--resume", &id, "--yes-if-fingerprint", &fingerprint]);
        assert!(confirm.status.success(), "{}", text(&confirm));
        let out = child.wait_with_output().expect("join ends");
        assert!(out.status.success(), "{}", text(&out));
        text(&out)
    };

    let said = join("mac");
    assert!(
        said.contains(line) && said.contains("key id: 95546C2D8A39262F"),
        "{said}"
    );
    assert!(
        said.contains("Not pinned (") && said.contains("crew update --set-key FILE"),
        "{said}"
    );
    assert!(said.contains("claude mcp add"), "the next steps follow: {said}");
    assert!(!pinned.exists(), "nothing pinned without the owner's yes");

    let other_file = env.root.join("other.pub");
    fs::write(&other_file, other).expect("other.pub");
    let set = env
        .bare(&["update", "--set-key", &other_file.display().to_string()])
        .output()
        .expect("crew");
    assert!(set.status.success(), "{}", text(&set));
    let said = join("pc");
    assert!(said.contains("differs from the update key pinned here"), "{said}");
    assert_eq!(
        fs::read_to_string(&pinned).expect("pinned"),
        other,
        "the pinned key is kept"
    );
}

/// Reads `crew join`'s output up to the fingerprint, which it prints before it waits.
fn wait_for_fingerprint(mut child: Child) -> (Child, String) {
    let mut out = BufReader::new(child.stdout.take().expect("stdout"));
    let mut seen = String::new();
    let mut line = String::new();
    let mut fingerprint = String::new();
    while out.read_line(&mut line).expect("read") > 0 {
        seen.push_str(&line);
        if let Some(words) = line.strip_prefix("fingerprint: ") {
            fingerprint = words.trim().to_owned();
            break;
        }
        line.clear();
    }
    assert!(!fingerprint.is_empty(), "crew join printed no fingerprint: {seen}");
    // The rest is read once the process ends.
    child.stdout = Some(out.into_inner());
    (child, fingerprint)
}

#[test]
fn pair_says_when_the_workers_still_cannot_send() {
    let env = Env::new_named("pair");
    let out = env.admin(&["link", "--pair", "windows", "pc2"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "linked windows and pc2\n");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(
            "note: windows cannot send to pc2: the role rules allow a worker to write only to main; \
             set send = { windows = [\"pc2\"] } under [permissions] in the server config"
        ) && err.contains("note: pc2 cannot send to windows"),
        "{err}"
    );
}

/// A server from before the `sends` field answers only the old fields.
#[test]
fn pair_prints_no_note_for_a_server_without_the_field() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    let fake = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().expect("accept");
        // The whole request first: answering and closing after a partial read makes the client see a
        // reset and retry on a new connection, which this one-shot server no longer accepts.
        let mut request = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = conn.read(&mut buf).expect("read the request");
            request.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&request).to_ascii_lowercase();
            if let Some(end) = text.find("\r\n\r\n") {
                let len = text[..end]
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if request.len() >= end + 4 + len {
                    break;
                }
            }
            if n == 0 {
                break;
            }
        }
        let body = r#"{"a":"windows","b":"pc2","state":"confirmed","via":"admin"}"#;
        let _ = write!(
            conn,
            "HTTP/1.1 201 Created\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
    });
    let out = Command::new(env!("CARGO_BIN_EXE_crew"))
        .args(["link", "--pair", "windows", "pc2"])
        .env("CREW_URL", &url)
        .env("CREW_TOKEN", LINUX)
        .env_remove("CREW_CONFIG")
        .stdin(Stdio::null())
        .output()
        .expect("crew");
    fake.join().expect("fake server");
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "linked windows and pc2\n");
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
}
