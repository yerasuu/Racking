//! `[updates] public_key`: the owner's minisign public key, which the server offers to an agent once
//! its link is confirmed (`update_public_key` in `GET /join/status`), so the joiner's owner can pin
//! it after comparing its id (decision #153). The server never signs or verifies with it: it only
//! checks at load that the text is a minisign Ed25519 public key, in the same format `crew update
//! --set-key` reads, so a secret key, a signature or garbage pasted by mistake stops the start.

/// The decoded size of a minisign public key: the algorithm `Ed`, an 8-byte key id, 32 key bytes.
const KEY_BYTES: usize = 42;

/// A checked minisign public key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateKey {
    /// The key's base64 line, as minisign writes it (56 characters).
    line: String,
    /// The key id as minisign prints it (16 uppercase hex digits).
    id: String,
}

impl UpdateKey {
    /// Reads the text of a minisign `.pub` file (an `untrusted comment:` line and the key) or the
    /// key's base64 line alone.
    ///
    /// # Errors
    ///
    /// Anything else, with the reason in a few words.
    pub fn parse(text: &str) -> Result<Self, String> {
        let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        let line = match lines.as_slice() {
            [comment, key] if comment.starts_with("untrusted comment:") => *key,
            [key] => *key,
            _ => {
                return Err("not a minisign public key: expected the key's base64 line, or an \
                            `untrusted comment:` line and the key"
                    .to_owned());
            }
        };
        let bytes = decode(line).ok_or("not a minisign public key: its line is not base64 of 42 bytes")?;
        if bytes.get(..2) != Some(b"Ed".as_slice()) {
            return Err("not a minisign Ed25519 public key (it does not start with `Ed`)".to_owned());
        }
        let id = bytes
            .get(2..10)
            .ok_or("not a minisign public key: too short")?
            .iter()
            .rev()
            .map(|b| format!("{b:02X}"))
            .collect();
        Ok(Self {
            line: line.to_owned(),
            id,
        })
    }

    /// The base64 line, what the server sends.
    pub fn line(&self) -> &str {
        &self.line
    }

    /// The key id as minisign prints it.
    pub fn id(&self) -> &str {
        &self.id
    }
}

/// Strict standard base64 of exactly `KEY_BYTES` bytes: 56 characters, no padding needed.
fn decode(line: &str) -> Option<Vec<u8>> {
    if line.len() != KEY_BYTES / 3 * 4 {
        return None;
    }
    let mut bytes = Vec::with_capacity(KEY_BYTES);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in line.bytes() {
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
            bytes.push(u8::try_from((acc >> bits) & 0xff).ok()?);
            acc &= (1 << bits) - 1;
        }
    }
    (bytes.len() == KEY_BYTES).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PUB: &str = include_str!("../../../testdata/minisign/test.pub");
    const OTHER: &str = include_str!("../../../testdata/minisign/other.pub");
    /// minisign-verify's README key, the one the client's tests read too.
    const README_KEY: &str = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";

    #[test]
    fn reads_minisign_s_format_with_the_ids_minisign_prints() {
        let k = UpdateKey::parse(PUB).expect("test.pub");
        assert_eq!(k.id(), "95546C2D8A39262F");
        assert_eq!(k.line(), PUB.lines().nth(1).expect("key line"));
        assert_eq!(UpdateKey::parse(README_KEY).expect("bare").id(), "E7620F1842B4E81F");
        assert_eq!(
            UpdateKey::parse(&format!("\n  {README_KEY}  \n\n"))
                .expect("spaced")
                .id(),
            "E7620F1842B4E81F"
        );
        assert_ne!(UpdateKey::parse(OTHER).expect("other.pub").id(), k.id());
    }

    #[test]
    fn refuses_anything_else() {
        let signature = "untrusted comment: signature from minisign secret key\n\
             RUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=";
        // The same 42 bytes with another algorithm than `Ed`.
        let not_ed = format!("RX{}", &README_KEY[2..]);
        for bad in [
            "",
            "untrusted comment: x",
            &README_KEY[..40],
            &format!("{README_KEY}A"),
            &format!("{}=", &README_KEY[..55]),
            "untrusted comment: x\nnot base64 at all",
            &format!("comment\n{README_KEY}"),
            &format!("untrusted comment: a\n{README_KEY}\n{README_KEY}"),
            signature,
            &not_ed,
        ] {
            assert!(UpdateKey::parse(bad).is_err(), "{bad:?}");
        }
    }
}
