//! The update key a server offers once `crew join` is confirmed (decision #153): the owner's
//! minisign public key from the server config's `[updates] public_key`, sent as
//! `update_public_key` in `GET /join/status`.
//!
//! The server is not trusted to choose the key: whoever controls it could offer their own. So the
//! offer is data, checked (at most `OFFER_MAX_BYTES`, a minisign public key) before it is shown;
//! it is shown with its key id for the owner to compare with their offline key; and it is pinned
//! only when the owner answers yes on the terminal, in a user install with no key pinned yet. A
//! key already pinned is never replaced from here (rotating stays `crew update --set-key`), a run
//! with no one to ask only prints how to pin it, and a system install only prints root's command:
//! the worker cannot write `/etc/crew/update.pub`.

use serde_json::Value;

use crew::layout::{Install, Layout};

use super::{UpdateKey, pin, pinned_key};
use crate::client::Result;

/// The longest offer read: a key line is 56 bytes, a `.pub` file about 110.
pub const OFFER_MAX_BYTES: usize = 512;

/// What became of an offer; the tests read it, the user reads what was printed.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The server sent no key.
    None,
    /// What the server sent is not a key, so nothing was shown as one.
    Invalid,
    /// The same key is pinned already.
    Same,
    /// Another key is pinned, or the pinned one cannot be read: left as it is.
    Kept,
    /// A system or broken install: only root's command was printed.
    Root,
    /// The owner said no, or there was no one to ask: only the hint was printed.
    NotPinned,
    /// Pinned on the owner's yes.
    Pinned,
}

/// Shows the key `status` offers, if any, and pins it when `ask` returns yes. `ask` puts the
/// question to the owner; an error means there is no one to ask. Never fails the join: whatever
/// goes wrong is printed and the key is left unpinned.
pub fn offered(layout: &Layout, status: &Value, ask: &mut dyn FnMut(&str) -> Result<bool>) -> Outcome {
    let Some(field) = status.get("update_public_key").filter(|v| !v.is_null()) else {
        return Outcome::None;
    };
    let key = match parse_offer(field) {
        Ok(key) => key,
        Err(why) => {
            eprintln!("crew: warning: the server's update_public_key is ignored: {why}");
            return Outcome::Invalid;
        }
    };
    crew::outln!(
        "\nThe server offers this update public key, for crew update to check the owner's signatures:\n\
         {}key id: {}",
        indent(&key.file_text()),
        key.id()
    );
    match pinned_key(layout) {
        Err(e) => {
            eprintln!(
                "crew: warning: the pinned update key cannot be checked ({e}), so the offered one is not pinned; \
                 see crew update --show-key"
            );
            return Outcome::Kept;
        }
        Ok(Some(pinned)) if pinned.file_text() == key.file_text() => {
            crew::outln!("It is the update key pinned here already.");
            return Outcome::Same;
        }
        Ok(Some(pinned)) => {
            crew::outln!(
                "It differs from the update key pinned here ({}), so it is ignored. If the owner rotated the key, \
                 compare the new id with the offline key and pin it with `crew update --set-key FILE`.",
                pinned.id()
            );
            return Outcome::Kept;
        }
        Ok(None) => {}
    }
    if layout.install() != Install::User {
        crew::outln!("{}", root_hint(layout));
        return Outcome::Root;
    }
    let question = format!(
        "Pin update key {} for crew update? Say yes only if it is the id of the owner's offline key \
         (the comment line of its .pub file) [y/N] ",
        key.id()
    );
    match ask(&question) {
        Ok(true) => match pin(layout, &key) {
            Ok(path) => {
                crew::outln!(
                    "pinned update key {} in {}: crew update now installs only binaries it signed",
                    key.id(),
                    path.display()
                );
                Outcome::Pinned
            }
            Err(e) => {
                eprintln!("crew: warning: the update key is not pinned: {e}");
                crew::outln!("{}", SET_KEY_HINT);
                Outcome::NotPinned
            }
        },
        Ok(false) => {
            crew::outln!("Not pinned. {SET_KEY_HINT}");
            Outcome::NotPinned
        }
        Err(e) => {
            crew::outln!("Not pinned ({e}). {SET_KEY_HINT}");
            Outcome::NotPinned
        }
    }
}

const SET_KEY_HINT: &str = "To pin it later, once its id matches the owner's offline key: save the two lines \
                            above to a file and run `crew update --set-key FILE`.";

/// The owner's command in a system install, where the key is root's file.
fn root_hint(layout: &Layout) -> String {
    let path = layout
        .update_key()
        .map_or_else(|_| "/etc/crew/update.pub".to_owned(), |p| p.display().to_string());
    format!(
        "Not pinned: in a system install the update key is root's {path}, which this account cannot write. \
         Once its id matches the owner's offline key, the owner saves the two lines above to a file in their \
         home, e.g. ~/crewwire-update.pub, and runs:\n  sudo crew install --system --update-key ~/crewwire-update.pub"
    )
}

/// The offered value, checked as data from another machine: a string of at most
/// `OFFER_MAX_BYTES` that reads as a minisign public key.
fn parse_offer(field: &Value) -> std::result::Result<UpdateKey, String> {
    let text = field.as_str().ok_or("it is not a string")?;
    if text.len() > OFFER_MAX_BYTES {
        return Err(format!("it is over {OFFER_MAX_BYTES} bytes"));
    }
    UpdateKey::parse(text)
}

fn indent(text: &str) -> String {
    text.lines().map(|l| format!("  {l}\n")).collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;
    use crate::client::CrewError;

    const PUB: &str = include_str!("../../../../testdata/minisign/test.pub");
    const OTHER: &str = include_str!("../../../../testdata/minisign/other.pub");

    struct Dir(PathBuf);

    impl Dir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("crew-offer-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn line(text: &str) -> &str {
        text.lines().nth(1).unwrap_or_default()
    }

    fn offer(layout: &Layout, value: Value, answer: Option<bool>) -> (Outcome, Option<String>) {
        let mut asked = None;
        let outcome = offered(
            layout,
            &json!({ "state": "confirmed", "update_public_key": value }),
            &mut |q| {
                asked = Some(q.to_owned());
                answer.ok_or_else(|| CrewError::Local("no terminal".to_owned()))
            },
        );
        (outcome, asked)
    }

    fn pinned(layout: &Layout) -> Option<String> {
        fs::read_to_string(layout.update_key().ok()?).ok()
    }

    #[test]
    fn pins_only_on_the_owner_s_yes() {
        let dir = Dir::new("yes");
        let layout = Layout::user_in(&dir.0);
        let (outcome, asked) = offer(&layout, json!(line(PUB)), Some(false));
        assert_eq!(outcome, Outcome::NotPinned);
        assert!(
            asked.is_some_and(|q| q.contains("95546C2D8A39262F")),
            "the question names the id"
        );
        assert_eq!(pinned(&layout), None, "no is no");
        assert_eq!(
            offer(&layout, json!(line(PUB)), None).0,
            Outcome::NotPinned,
            "no one to ask"
        );
        assert_eq!(pinned(&layout), None);
        assert_eq!(offer(&layout, json!(line(PUB)), Some(true)).0, Outcome::Pinned);
        assert_eq!(pinned(&layout).as_deref(), Some(PUB));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = layout.update_key().expect("path");
            assert_eq!(fs::metadata(path).expect("meta").permissions().mode() & 0o777, 0o600);
        }
        let (outcome, asked) = offer(&layout, json!(PUB), Some(true));
        assert_eq!(
            (outcome, asked),
            (Outcome::Same, None),
            "the .pub text form reads the same"
        );
    }

    #[test]
    fn never_replaces_a_pinned_key() {
        let dir = Dir::new("other");
        let layout = Layout::user_in(&dir.0);
        assert_eq!(offer(&layout, json!(line(OTHER)), Some(true)).0, Outcome::Pinned);
        let (outcome, asked) = offer(&layout, json!(line(PUB)), Some(true));
        assert_eq!((outcome, asked), (Outcome::Kept, None), "not even asked");
        assert_eq!(pinned(&layout).as_deref(), Some(OTHER));
    }

    #[test]
    fn anything_but_a_key_is_ignored_unasked() {
        let dir = Dir::new("bad");
        let layout = Layout::user_in(&dir.0);
        let long = format!("{}{}", "\n".repeat(OFFER_MAX_BYTES), line(PUB));
        for bad in [
            json!(42),
            json!(""),
            json!("RWQ-not-a-key"),
            json!(long),
            json!(format!("untrusted comment: x\n{}\n{}", line(PUB), line(OTHER))),
            json!(["RWQ"]),
        ] {
            let (outcome, asked) = offer(&layout, bad.clone(), Some(true));
            assert_eq!((outcome, asked), (Outcome::Invalid, None), "{bad}");
        }
        assert_eq!(pinned(&layout), None);
        let none = offered(&layout, &json!({ "state": "confirmed" }), &mut |_| Ok(true));
        assert_eq!(none, Outcome::None, "an older server sends no field");
        let null = offered(&layout, &json!({ "update_public_key": null }), &mut |_| Ok(true));
        assert_eq!(null, Outcome::None);
        assert_eq!(pinned(&layout), None);
    }

    #[test]
    fn the_system_hint_is_root_s_command_and_no_path_from_the_server() {
        let hint = root_hint(&Layout::user_in(std::path::Path::new("/nowhere")));
        assert!(
            hint.contains("sudo crew install --system --update-key ~/crewwire-update.pub"),
            "{hint}"
        );
    }
}
