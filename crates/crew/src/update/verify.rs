//! The owner's minisign signature of an update (decision #128), checked against the public key
//! pinned on this machine (`update.pub`, `crew update --set-key`), never one the server sends: a
//! compromised server or admin token can swap a binary and its SHA-256, not sign it.
//!
//! A signature binds the bytes. Its trusted comment, which the signature covers too, binds the
//! version: the release script signs with `crewwire VERSION TARGET PROGRAM`, and a comment in that
//! form must name the version the manifest offers (and the target and program, when it names
//! them), so an older signed binary cannot be served as a newer one. Signatures made before the
//! rename (decision #135) start with `racking` and name `rack` or `racking-mcp`: read the same
//! way, either name of a program counts as that program. A comment in another form
//! (minisign's default `timestamp:... file:...`) binds nothing beyond the bytes; the version check
//! of the running binary (`--version`) and the strictly-newer rule still hold.

use minisign_verify::{Error, PublicKey, Signature};

use super::origin::Program;
use super::version::Version;

/// More than any key file minisign writes (two lines, about 110 bytes).
pub const KEY_MAX_BYTES: u64 = 1024;

/// A pinned minisign public key.
pub struct UpdateKey {
    key: PublicKey,
    /// The key's base64 line, as minisign writes it.
    line: String,
    /// The key id as minisign prints it (`minisign public key 95546C2D8A39262F`).
    id: String,
}

impl UpdateKey {
    /// Reads the text of a minisign `.pub` file: an `untrusted comment:` line and the key, or the
    /// key's base64 line alone (`minisign -P`). Anything else is refused, so a secret key or a
    /// signature passed by mistake never becomes the pin.
    pub fn parse(text: &str) -> Result<Self, String> {
        let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        let line = match lines.as_slice() {
            [comment, key] if comment.starts_with("untrusted comment:") => *key,
            [key] => *key,
            _ => {
                return Err("not a minisign public key: expected an `untrusted comment:` line and the key".to_owned());
            }
        };
        let key = PublicKey::from_base64(line).map_err(|e| format!("not a minisign public key ({e})"))?;
        let id = key_id(line).ok_or_else(|| "not a minisign public key (its id cannot be read)".to_owned())?;
        Ok(Self {
            key,
            line: line.to_owned(),
            id,
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// What `update.pub` holds: minisign's own format, so `minisign -Vm FILE -p update.pub` reads it.
    pub fn file_text(&self) -> String {
        format!("untrusted comment: minisign public key {}\n{}\n", self.id, self.line)
    }
}

/// What a signature must vouch for.
pub struct Expect<'a> {
    pub program: Program,
    pub version: &'a Version,
    pub target: &'a str,
}

/// Checks `signature` (the `.minisig` text of the manifest) over `bytes` with `key`, then its
/// trusted comment against `expect`. The error says why, in a few words.
pub fn verify(key: &UpdateKey, bytes: &[u8], signature: &str, expect: &Expect<'_>) -> Result<(), String> {
    let sig = Signature::decode(signature).map_err(|e| format!("the signature cannot be read ({e})"))?;
    // Legacy (not prehashed) signatures are refused: minisign has made prehashed ones by default
    // since 0.8, and the release script makes no other.
    key.key.verify(bytes, &sig, false).map_err(|e| match e {
        Error::UnexpectedKeyId => format!(
            "the signature was made with another key than the pinned one ({})",
            key.id
        ),
        Error::InvalidSignature => "the signature does not match the downloaded bytes".to_owned(),
        Error::UnexpectedAlgorithm => "a legacy minisign signature; sign with minisign 0.8 or later".to_owned(),
        e @ (Error::InvalidEncoding
        | Error::IoError(_)
        | Error::UnsupportedAlgorithm
        | Error::UnsupportedLegacyMode) => {
            format!("the signature cannot be checked ({e})")
        }
    })?;
    check_comment(sig.trusted_comment(), expect)
}

/// The trusted comment's `crewwire VERSION [TARGET [PROGRAM]]` (or `racking ...`, its spelling
/// before the rename), read leniently: words after the program are ignored, and a comment that
/// starts with neither binds nothing.
fn check_comment(comment: &str, expect: &Expect<'_>) -> Result<(), String> {
    let shown = || comment.chars().take(80).collect::<String>().escape_debug().to_string();
    let mut words = comment.split_whitespace();
    if !matches!(words.next(), Some(first) if first == "crewwire" || first == crew::legacy::SIGNATURE_PREFIX) {
        return Ok(());
    }
    let signed: Version = words
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("the signature's trusted comment `{}` names no version", shown()))?;
    if signed != *expect.version {
        return Err(format!(
            "the signature is for version {signed}, the manifest offers {} (an older signed binary served as new?)",
            expect.version
        ));
    }
    if let Some(target) = words.next()
        && target != expect.target
    {
        return Err(format!(
            "the signature is for target {}, this machine needs {}",
            target.escape_debug(),
            expect.target
        ));
    }
    if let Some(program) = words.next()
        && !expect.program.names().contains(&program)
    {
        return Err(format!(
            "the signature is for {}, not {}",
            program.escape_debug(),
            expect.program
        ));
    }
    Ok(())
}

/// The key id of a minisign public key's base64 line (bytes 2 to 10, printed as minisign does:
/// a little-endian number in uppercase hex). Only called on a line `PublicKey` accepted.
fn key_id(line: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(42);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in line.bytes().take_while(|&c| c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push(((acc >> bits) & 0xff) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    let id = bytes.get(2..10)?;
    Some(id.iter().rev().map(|b| format!("{b:02X}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PUB: &str = include_str!("../../../../testdata/minisign/test.pub");
    const OTHER: &str = include_str!("../../../../testdata/minisign/other.pub");
    const BIN: &[u8] = include_bytes!("../../../../testdata/minisign/crew-99.0.0");
    const SIG: &str = include_str!("../../../../testdata/minisign/crew-99.0.0.minisig");
    const SIG_VERSION_ONLY: &str = include_str!("../../../../testdata/minisign/crew-99.0.0.any.minisig");
    const SIG_OLD: &str = include_str!("../../../../testdata/minisign/crew-99.0.0.old.minisig");
    const LINUX: &str = "x86_64-unknown-linux-gnu";

    /// The vectors of minisign-verify's README and tests: a key, and the bytes `test` signed with
    /// it prehashed (the default) and legacy.
    const README_KEY: &str = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
    const README_PREHASHED: &str = "untrusted comment: signature from minisign secret key
RUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=
trusted comment: timestamp:1556193335\tfile:test
y/rUw2y8/hOUYjZU71eHp/Wo1KZ40fGy2VJEDl34XMJM+TX48Ss/17u3IvIfbVR1FkZZSNCisQbuQY+bHwhEBg==";
    const README_LEGACY: &str = "untrusted comment: signature from minisign secret key
RWQf6LRCGA9i59SLOFxz6NxvASXDJeRtuZykwQepbDEGt87ig1BNpWaVWuNrm73YiIiJbq71Wi+dP9eKL8OC351vwIasSSbXxwA=
trusted comment: timestamp:1555779966\tfile:test
QtKMXWyYcwdpZAlPF7tE2ENJkRd1ujvKjlj1m9RtHTBnZPa5WKU5uWRs5GoP5M/VqE81QFuMKI5k/SfNQUaOAA==";

    fn v(s: &str) -> Version {
        s.parse().unwrap_or_else(|e: String| panic!("{e}"))
    }

    fn key(text: &str) -> UpdateKey {
        UpdateKey::parse(text).unwrap_or_else(|e| panic!("{e}"))
    }

    fn check(key: &UpdateKey, bytes: &[u8], sig: &str, version: &str) -> Result<(), String> {
        let version = v(version);
        let expect = Expect {
            program: Program::Crew,
            version: &version,
            target: LINUX,
        };
        verify(key, bytes, sig, &expect)
    }

    #[test]
    fn keys_are_read_in_minisign_s_format_and_their_id_shown_as_minisign_does() {
        let k = key(PUB);
        assert_eq!(k.id(), "95546C2D8A39262F");
        assert_eq!(k.file_text(), PUB, "written back as it came");
        let bare = key(README_KEY);
        // minisign-verify's own test names this key's id in its comment.
        assert_eq!(bare.id(), "E7620F1842B4E81F");
        assert_eq!(key(&format!("\n{README_KEY}\n\n")).id(), "E7620F1842B4E81F");
        for bad in [
            "",
            "untrusted comment: x",
            &README_KEY[..40],
            "untrusted comment: x\nnot base64 at all",
            README_PREHASHED,
            &format!("comment\n{README_KEY}"),
        ] {
            assert!(UpdateKey::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_good_signature_over_the_bytes_with_the_pinned_key_is_accepted() {
        let k = key(PUB);
        assert_eq!(check(&k, BIN, SIG, "99.0.0"), Ok(()));
        assert_eq!(
            check(&k, BIN, SIG_VERSION_ONLY, "99.0.0"),
            Ok(()),
            "no target or program named"
        );
        // minisign's default comment binds the bytes only.
        assert_eq!(check(&key(README_KEY), b"test", README_PREHASHED, "1.0.0"), Ok(()));
        let crlf = SIG.replace('\n', "\r\n");
        assert_eq!(check(&k, BIN, &crlf, "99.0.0"), Ok(()));
    }

    #[test]
    fn tampered_bytes_another_key_and_broken_signatures_are_refused() {
        let k = key(PUB);
        let mut bad = BIN.to_vec();
        bad[20] ^= 1;
        let err = check(&k, &bad, SIG, "99.0.0").expect_err("tampered");
        assert!(err.contains("does not match the downloaded bytes"), "{err}");
        let err = check(&k, &BIN[..BIN.len() - 1], SIG, "99.0.0").expect_err("truncated file");
        assert!(err.contains("does not match"), "{err}");
        let err = check(&key(OTHER), BIN, SIG, "99.0.0").expect_err("other key");
        assert!(err.contains("another key than the pinned one"), "{err}");

        let truncated = &SIG[..SIG.len() - 30];
        assert!(
            check(&k, BIN, truncated, "99.0.0")
                .expect_err("cut")
                .contains("cannot be read")
        );
        let lines: Vec<&str> = SIG.lines().collect();
        assert!(
            check(&k, BIN, &lines[..3].join("\n"), "99.0.0").is_err(),
            "no global signature"
        );
        assert!(check(&k, BIN, "", "99.0.0").is_err());
        // The trusted comment is signed too: editing it breaks the global signature. The test data
        // was signed before the rename, with the old `racking` comment.
        let edited = SIG.replace("racking 99.0.0", "racking 99.0.1");
        assert_ne!(edited, SIG);
        let err = check(&k, BIN, &edited, "99.0.1").expect_err("edited comment");
        assert!(err.contains("does not match"), "{err}");
        // One character of the signature itself changed (past the algorithm and key id).
        let mut sig_line: Vec<char> = lines[1].chars().collect();
        sig_line[40] = if sig_line[40] == 'A' { 'B' } else { 'A' };
        let sig_line: String = sig_line.into_iter().collect();
        let flipped = [lines[0], &sig_line, lines[2], lines[3]].join("\n");
        let err = check(&k, BIN, &flipped, "99.0.0").expect_err("flipped");
        assert!(err.contains("does not match"), "{err}");

        let err = check(&key(README_KEY), b"test", README_LEGACY, "1.0.0").expect_err("legacy");
        assert!(err.contains("legacy"), "{err}");
    }

    #[test]
    fn an_older_signed_release_cannot_pass_for_a_newer_one() {
        let k = key(PUB);
        // Validly signed, but the comment says 98.0.0: the manifest's 99.0.0 is a lie.
        let err = check(&k, BIN, SIG_OLD, "99.0.0").expect_err("replayed");
        assert!(err.contains("for version 98.0.0, the manifest offers 99.0.0"), "{err}");
        assert_eq!(check(&k, BIN, SIG_OLD, "98.0.0"), Ok(()));
        let err = check(&k, BIN, SIG, "99.0.0-1").expect_err("pre");
        assert!(err.contains("for version 99.0.0"), "{err}");
    }

    #[test]
    fn the_trusted_comment_is_read_leniently_but_what_it_names_must_match() {
        let version = v("0.3.0");
        let expect = Expect {
            program: Program::CrewwireMcp,
            version: &version,
            target: LINUX,
        };
        for ok in [
            "crewwire 0.3.0",
            "crewwire 0.3.0 x86_64-unknown-linux-gnu",
            "crewwire  0.3.0\tx86_64-unknown-linux-gnu crewwire-mcp",
            "crewwire 0.3.0 x86_64-unknown-linux-gnu crewwire-mcp signed-by-owner",
            "timestamp:1556193335\tfile:crewwire-mcp",
            "",
            // Signed before the rename (decision #135): the old prefix and the old program name.
            "racking 0.3.0 x86_64-unknown-linux-gnu racking-mcp",
            "racking 0.3.0 x86_64-unknown-linux-gnu crewwire-mcp",
        ] {
            assert_eq!(check_comment(ok, &expect), Ok(()), "{ok:?}");
        }
        for (bad, why) in [
            ("crewwire", "names no version"),
            ("crewwire latest", "names no version"),
            (
                "crewwire 0.2.9 x86_64-unknown-linux-gnu crewwire-mcp",
                "for version 0.2.9",
            ),
            (
                "crewwire 0.3.0 x86_64-pc-windows-gnu crewwire-mcp",
                "for target x86_64-pc-windows-gnu",
            ),
            (
                "crewwire 0.3.0 x86_64-unknown-linux-gnu crew",
                "for crew, not crewwire-mcp",
            ),
            (
                "crewwire 0.3.0 x86_64-unknown-linux-gnu crewwire-server",
                "for crewwire-server",
            ),
            ("racking 0.2.9", "for version 0.2.9"),
            (
                "racking 0.3.0 x86_64-unknown-linux-gnu rack",
                "for rack, not crewwire-mcp",
            ),
        ] {
            let err = check_comment(bad, &expect).expect_err(bad);
            assert!(err.contains(why), "{bad}: {err}");
        }
    }
}
