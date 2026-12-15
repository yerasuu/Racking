//! Local accounts, read from `/etc/passwd` and `/etc/group` (under the installer's root prefix):
//! the worker user and its group the installer creates, and what makes an existing worker
//! account suspicious. Only local files count, since `useradd` makes local accounts.

use std::path::{Path, PathBuf};

/// The program a worker's login shell must be: it never logs in.
const NO_LOGIN: &[&str] = &["nologin", "false"];
/// Groups that give their members root through `sudo` or `su` on common distributions.
const ADMIN_GROUPS: &[&str] = &["sudo", "wheel", "admin", "root", "adm"];
/// The first uid of a person's account when `/etc/login.defs` sets no `UID_MIN`, as on common
/// distributions; system accounts lie below.
const FIRST_PERSON_UID: u32 = 1000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct User {
    pub(crate) name: String,
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    pub(crate) home: PathBuf,
    pub(crate) shell: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Group {
    pub(crate) name: String,
    pub(crate) gid: u32,
    pub(crate) members: Vec<String>,
}

/// The passwd and group databases of one root.
#[derive(Clone, Debug, Default)]
pub(crate) struct Accounts {
    pub(crate) users: Vec<User>,
    pub(crate) groups: Vec<Group>,
    /// `UID_MIN` of `/etc/login.defs`: the first uid `useradd` gives a person.
    pub(crate) first_person_uid: u32,
}

impl Accounts {
    /// `/etc/passwd`, `/etc/group` and `/etc/login.defs` under `prefix` (the real ones without);
    /// a missing file is empty.
    pub(crate) fn read(prefix: Option<&Path>) -> Self {
        let at = |p: &str| prefix.map_or_else(|| PathBuf::from(p), |r| r.join(p.trim_start_matches('/')));
        let text = |p: &str| std::fs::read_to_string(at(p)).unwrap_or_default();
        let mut accounts = Self::parse(&text("/etc/passwd"), &text("/etc/group"));
        accounts.first_person_uid = uid_min(&text("/etc/login.defs"));
        accounts
    }

    pub(crate) fn parse(passwd: &str, group: &str) -> Self {
        let users = passwd
            .lines()
            .filter_map(|line| {
                let f: Vec<&str> = line.split(':').collect();
                (f.len() >= 7).then_some(())?;
                Some(User {
                    name: f[0].to_owned(),
                    uid: f[2].parse().ok()?,
                    gid: f[3].parse().ok()?,
                    home: PathBuf::from(f[5]),
                    shell: f[6].to_owned(),
                })
            })
            .collect();
        let groups = group
            .lines()
            .filter_map(|line| {
                let f: Vec<&str> = line.split(':').collect();
                (f.len() >= 4).then_some(())?;
                Some(Group {
                    name: f[0].to_owned(),
                    gid: f[2].parse().ok()?,
                    members: f[3].split(',').filter(|m| !m.is_empty()).map(str::to_owned).collect(),
                })
            })
            .collect();
        Self {
            users,
            groups,
            first_person_uid: FIRST_PERSON_UID,
        }
    }

    pub(crate) fn user(&self, name: &str) -> Option<&User> {
        self.users.iter().find(|u| u.name == name)
    }

    pub(crate) fn group(&self, name: &str) -> Option<&Group> {
        self.groups.iter().find(|g| g.name == name)
    }

    pub(crate) fn user_by_uid(&self, uid: u32) -> Option<&User> {
        self.users.iter().find(|u| u.uid == uid)
    }

    /// Why an existing account `name` cannot be taken as the worker, if it cannot: the installer
    /// would hand the system install to whoever already uses it. Root, a person's uid, a login
    /// shell, a home other than `home`, or membership of a group that gives root all count.
    pub(crate) fn suspicious(&self, name: &str, home: &Path) -> Option<String> {
        let u = self.user(name)?;
        let shell_name = u.shell.rsplit('/').next().unwrap_or(&u.shell);
        // A primary gid that also bears a harmless name (only on a test stage, where root's and
        // the worker's group share the test's gid) is not counted as an admin group.
        let primary_admin = self
            .groups
            .iter()
            .filter(|g| g.gid == u.gid)
            .all(|g| ADMIN_GROUPS.contains(&g.name.as_str()));
        let admin = self.groups.iter().find(|g| {
            ADMIN_GROUPS.contains(&g.name.as_str())
                && ((g.gid == u.gid && primary_admin) || g.members.iter().any(|m| m == name))
        });
        let why = if u.uid == 0 {
            "has uid 0".to_owned()
        } else if u.uid >= self.first_person_uid {
            format!("has uid {}, a person's account, not a system one", u.uid)
        } else if !NO_LOGIN.contains(&shell_name) {
            format!("has the login shell {}", u.shell)
        } else if u.home != home {
            format!("has its home at {}, not {}", u.home.display(), home.display())
        } else {
            format!("is in the group {}, which gives root", admin?.name)
        };
        Some(format!(
            "the user {name} already exists and {why}; rack will not take it over as the worker (remove or rename \
             it first)"
        ))
    }
}

/// `UID_MIN` of a `login.defs` text, else `FIRST_PERSON_UID`.
fn uid_min(text: &str) -> u32 {
    text.lines()
        .find_map(|l| {
            let mut words = l.split_whitespace();
            (words.next() == Some("UID_MIN")).then(|| words.next()?.parse().ok())?
        })
        .unwrap_or(FIRST_PERSON_UID)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/bash\n\
                          rack-worker:x:990:990:Racking worker:/var/lib/rack/home:/usr/sbin/nologin\n\
                          ana:x:1000:1000::/home/ana:/bin/bash\n";
    const GROUP: &str = "root:x:0:\nwheel:x:10:ana\nrack:x:990:\n";

    #[test]
    fn parses_and_finds() {
        let a = Accounts::parse(PASSWD, GROUP);
        assert_eq!(a.user("rack-worker").map(|u| u.uid), Some(990));
        assert_eq!(
            a.group("wheel").map(|g| g.members.clone()),
            Some(vec!["ana".to_owned()])
        );
        assert_eq!(a.user_by_uid(1000).map(|u| u.name.as_str()), Some("ana"));
        assert!(a.user("nobody").is_none());
    }

    #[test]
    fn uid_min_comes_from_login_defs() {
        assert_eq!(uid_min("# c\nUID_MIN\t\t 500\nUID_MAX 6000\n"), 500);
        assert_eq!(uid_min("UID_MAX 6000\n"), 1000);
    }

    #[test]
    fn an_existing_worker_must_look_like_one_rack_made() {
        let home = Path::new("/var/lib/rack/home");
        let ok = Accounts::parse(PASSWD, GROUP);
        assert_eq!(ok.suspicious("rack-worker", home), None);
        assert_eq!(ok.suspicious("absent", home), None);
        let line = "rack-worker:x:990:990:Racking worker:/var/lib/rack/home:/usr/sbin/nologin";
        for (bad, group, why) in [
            (line.replace(":990:990:", ":1001:990:"), GROUP.to_owned(), "uid 1001"),
            (line.replace(":990:990:", ":0:990:"), GROUP.to_owned(), "uid 0"),
            (
                line.replace("/usr/sbin/nologin", "/bin/bash"),
                GROUP.to_owned(),
                "login shell",
            ),
            (
                line.replace("/var/lib/rack/home", "/home/ana"),
                GROUP.to_owned(),
                "home at /home/ana",
            ),
            (
                line.to_owned(),
                GROUP.replace("wheel:x:10:ana", "wheel:x:10:ana,rack-worker"),
                "group wheel",
            ),
            (
                line.replace(":990:990:", ":990:27:"),
                format!("{GROUP}sudo:x:27:\n"),
                "group sudo",
            ),
        ] {
            let a = Accounts::parse(&bad, &group);
            let got = a.suspicious("rack-worker", home).expect(why);
            assert!(got.contains(why), "{why}: {got}");
        }
    }
}
