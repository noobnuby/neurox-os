//! SSH public keys as the key screen shows them: checked, with the
//! fingerprint `ssh-keygen -l` prints (`SHA256:` + unpadded base64 of the
//! SHA-256 of the key blob).

use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use base64::Engine as _;
use neurox_core::system_config::{check_ssh_key, looks_like_secret};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    #[error("that looks like a private key or token, not a public key")]
    Secret,
    #[error("not a public key: {0}")]
    Format(&'static str),
    #[error("the key data does not match its type")]
    Mismatch,
}

/// A checked public key line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicKey {
    pub line: String,
    pub kind: String,
    pub fingerprint: String,
    pub comment: Option<String>,
}

impl PublicKey {
    pub fn parse(line: &str) -> Result<Self, KeyError> {
        let line = line.trim();
        if check_ssh_key(line).is_err() && (looks_like_secret(line) || line.contains("PRIVATE")) {
            return Err(KeyError::Secret);
        }
        check_ssh_key(line).map_err(KeyError::Format)?;
        let mut parts = line.split_whitespace();
        let (Some(kind), Some(body)) = (parts.next(), parts.next()) else {
            return Err(KeyError::Format("expected `<type> <base64> [comment]`"));
        };
        let blob = STANDARD
            .decode(body)
            .map_err(|_| KeyError::Format("the key data is not base64"))?;
        // The blob starts with the key type as an SSH string.
        if blob_type(&blob) != Some(kind.as_bytes()) {
            return Err(KeyError::Mismatch);
        }
        let comment: Vec<&str> = parts.collect();
        Ok(Self {
            line: line.to_owned(),
            kind: kind_label(kind).to_owned(),
            fingerprint: fingerprint_of_blob(&blob),
            comment: (!comment.is_empty()).then(|| comment.join(" ")),
        })
    }

    /// `SHA256:… ED25519 comment`, as one line for lists.
    pub fn describe(&self) -> String {
        match &self.comment {
            Some(c) => format!("{} {} {c}", self.fingerprint, self.kind),
            None => format!("{} {}", self.fingerprint, self.kind),
        }
    }
}

fn blob_type(blob: &[u8]) -> Option<&[u8]> {
    let len = u32::from_be_bytes(blob.get(..4)?.try_into().ok()?) as usize;
    blob.get(4..4usize.checked_add(len)?)
}

fn fingerprint_of_blob(blob: &[u8]) -> String {
    format!("SHA256:{}", STANDARD_NO_PAD.encode(Sha256::digest(blob)))
}

/// The fingerprint of a public key line, as `ssh-keygen -lf` shows it.
pub fn fingerprint(line: &str) -> Option<String> {
    let body = line.split_whitespace().nth(1)?;
    STANDARD
        .decode(body)
        .ok()
        .map(|blob| fingerprint_of_blob(&blob))
}

fn kind_label(kind: &str) -> &'static str {
    match kind {
        "ssh-ed25519" => "ED25519",
        "ssh-rsa" => "RSA",
        "sk-ssh-ed25519@openssh.com" => "ED25519-SK",
        "sk-ecdsa-sha2-nistp256@openssh.com" => "ECDSA-SK",
        k if k.starts_with("ecdsa-") => "ECDSA",
        _ => "?",
    }
}

/// Generated with `ssh-keygen -t ed25519 -C test`; `ssh-keygen -lf` prints
/// `256 SHA256:RtoQjJPl2/ATpJbPxrmp105YDfxRD57yCalZuVGIVDE test (ED25519)`.
#[cfg(test)]
pub(crate) const TEST_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOxzgBnspvoYe5m0kdozaq63csuuQVlioJ6DAlSSskCY test";

#[cfg(test)]
mod tests {
    use super::*;

    use super::TEST_KEY as ED25519;
    // `ssh-keygen -t rsa -b 2048 -C r`; `2048 SHA256:2DrZrZZ31hlx22PlDiAmwgO9WfynFoIIk2EujocyH70 r (RSA)`.
    const RSA: &str = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQCq+Rj9GaunymwYrN8HsrxN8G4i/CbrV+Nkk8HryRxqDw52JXgmgimLpDO3B5/Z7sx7bVvNgM4mfY5mNBpaL0S+yDRANXkGgK0sJzpWwCX1ko+D0jgL9gLYCgbzGzm3eq2kydKQ7K1YPy+sdkRZWp2Fz0hZfvP1fVl1mESk/VPnXkphnz5AYZMjS34nNB4JiJAZPDz/647uIQwbB14UjcM5GFjijBWtG2na0FA+7Q7GlcWmLxAJXyaM4S840s549x8go6CkJKEbmVJEda6zuWKtxD1LtHWA9k+8eN3DXXAqYWRxqvrbhAu+YroRKwxsD4AyK1TMrdE40hSKfDrW1hn1 r";

    #[test]
    fn fingerprints_match_ssh_keygen() -> Result<(), KeyError> {
        let key = PublicKey::parse(ED25519)?;
        assert_eq!(
            key.fingerprint,
            "SHA256:RtoQjJPl2/ATpJbPxrmp105YDfxRD57yCalZuVGIVDE"
        );
        assert_eq!(key.kind, "ED25519");
        assert_eq!(key.comment.as_deref(), Some("test"));
        assert_eq!(
            PublicKey::parse(RSA)?.describe(),
            "SHA256:2DrZrZZ31hlx22PlDiAmwgO9WfynFoIIk2EujocyH70 RSA r"
        );
        assert_eq!(fingerprint(RSA), Some(PublicKey::parse(RSA)?.fingerprint));
        Ok(())
    }

    #[test]
    fn rejects_what_is_not_a_public_key() {
        assert_eq!(
            PublicKey::parse("sk-ant-api03-abcdefghijklmnop"),
            Err(KeyError::Secret)
        );
        assert_eq!(
            PublicKey::parse("-----BEGIN OPENSSH PRIVATE KEY-----"),
            Err(KeyError::Secret)
        );
        assert!(matches!(
            PublicKey::parse("hello world"),
            Err(KeyError::Format(_))
        ));
        // An RSA blob labelled as ed25519.
        let body = RSA.split_whitespace().nth(1).unwrap_or_default();
        assert_eq!(
            PublicKey::parse(&format!("ssh-ed25519 {body}")),
            Err(KeyError::Mismatch)
        );
    }
}
