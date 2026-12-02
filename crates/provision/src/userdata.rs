//! cloud-init user data → `neurox.toml` (ADR 0012 "Cloud / VM").
//!
//! Neurox reads user data itself instead of running cloud-init: the data is
//! either the TOML itself or a `#neurox-config` header line followed by it.
//! A `#cloud-config` document (or any other cloud-init format) is not ours;
//! it is reported and ignored.

/// Largest user data accepted (cloud providers cap it at 16–64 KiB).
pub const MAX_USER_DATA: usize = 1024 * 1024;

pub const NEUROX_HEADER: &str = "#neurox-config";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserData {
    /// `neurox.toml` text (not yet validated).
    Config(String),
    /// Nothing there.
    Empty,
    /// A cloud-init format Neurox does not read (`#cloud-config`,
    /// `#!` scripts, MIME multipart, …); the name is for the log.
    Foreign(&'static str),
}

/// Classifies user data.
pub fn classify(data: &[u8]) -> UserData {
    let Ok(text) = std::str::from_utf8(data) else {
        // gzip-compressed or binary user data.
        return UserData::Foreign("binary (not UTF-8) data");
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let trimmed = text.trim_start();
    if trimmed.trim().is_empty() {
        return UserData::Empty;
    }
    let first_line = trimmed.lines().next().unwrap_or("").trim_end();
    if first_line == NEUROX_HEADER {
        let rest = trimmed.split_once('\n').map_or("", |(_, rest)| rest);
        return UserData::Config(rest.to_owned());
    }
    for (prefix, name) in [
        ("#cloud-config", "#cloud-config"),
        ("#cloud-boothook", "#cloud-boothook"),
        ("#include", "#include"),
        ("#part-handler", "#part-handler"),
        ("#!", "a shell script"),
        ("## template:", "a Jinja template"),
        ("Content-Type:", "MIME multipart"),
        ("MIME-Version:", "MIME multipart"),
    ] {
        if first_line.starts_with(prefix) {
            return UserData::Foreign(name);
        }
    }
    UserData::Config(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_toml_is_a_config() {
        let data = b"[user]\nname = \"me\"\n";
        assert_eq!(
            classify(data),
            UserData::Config("[user]\nname = \"me\"\n".to_owned())
        );
        // A comment line first is still TOML.
        assert!(matches!(
            classify(b"# my server\n[agent]\n"),
            UserData::Config(_)
        ));
    }

    #[test]
    fn header_is_stripped() {
        let data = b"\n#neurox-config\n[agent]\ndefault = \"codex\"\n";
        assert_eq!(
            classify(data),
            UserData::Config("[agent]\ndefault = \"codex\"\n".to_owned())
        );
        assert_eq!(
            classify(b"#neurox-config\r\n[user]\r\n"),
            UserData::Config("[user]\r\n".to_owned())
        );
        assert_eq!(classify(b"#neurox-config"), UserData::Config(String::new()));
    }

    #[test]
    fn cloud_init_formats_are_foreign() {
        assert_eq!(
            classify(b"#cloud-config\nusers: []\n"),
            UserData::Foreign("#cloud-config")
        );
        assert_eq!(
            classify(b"#!/bin/sh\necho hi\n"),
            UserData::Foreign("a shell script")
        );
        assert_eq!(
            classify(b"Content-Type: multipart/mixed; boundary=x\n"),
            UserData::Foreign("MIME multipart")
        );
        assert!(matches!(
            classify(&[0x1f, 0x8b, 0xff]),
            UserData::Foreign(_)
        ));
    }

    #[test]
    fn empty_and_bom() {
        assert_eq!(classify(b""), UserData::Empty);
        assert_eq!(classify(b"  \n\n"), UserData::Empty);
        assert_eq!(
            classify("\u{feff}[user]\n".as_bytes()),
            UserData::Config("[user]\n".to_owned())
        );
    }
}
